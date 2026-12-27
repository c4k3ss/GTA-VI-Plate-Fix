//! vi_platefix: stored cars in GTA VI (Xbox build 1.0.2.1 on a PC runtime) that end up with the licence plate "BOB  RU".
//!
//! When the game stores a car's state (a car you own, a car at the mechanic, the plate shop's preview), it copies the
//! text of the car's plate into the record. When the plate itself isn't loaded at that moment, or has no text, it
//! writes the placeholder "BOB  RU" instead (0x594b1d0, called from the record builder 0x1c729d0). When the car is put
//! back from that record (0x57dfe60), the placeholder becomes the car's own plate text, and every later store copies
//! it again, so the car keeps it for good.
//!
//! Three small patches, each checked byte for byte before anything changes:
//! 1. Store, plate not loaded: use the car's own copy of its plate text (the vehicle component's +0x508, which the game
//!    keeps to rebuild the plate when it loads) in place of "BOB  RU".
//! 2. Store, plate reads "BOB  RU": store no text.
//! 3. Restore, stored text is "BOB  RU": clear it in the record first, so the car gets no text (and the record holds no
//!    placeholder any more).
//! A car with no plate text gets one from the game when its plate loads, made from the car's plate number (stored next
//! to the text and put back with it), as for a car that never had one.
//!
//! Each patch only changes where one of the game's own 5-byte calls goes (its rel32), with one compare-exchange on the
//! aligned 8 bytes that hold it: a game thread sees the old call or the new one, never a mix, and no instruction
//! boundary moves. The stubs live in a page next to the game image and call only the game's own code, so nothing
//! points into this DLL. The DLL pins itself (never unloaded), so its counter thread can't outlive it.

mod asm;

use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use windows_sys::Win32::Foundation::{CloseHandle, BOOL, HANDLE, HINSTANCE, HMODULE, TRUE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
    GET_MODULE_HANDLE_EX_FLAG_PIN};
use windows_sys::Win32::System::Memory::{VirtualAlloc, VirtualProtect, VirtualQuery, MEMORY_BASIC_INFORMATION, MEM_COMMIT,
    MEM_FREE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, PAGE_GUARD, PAGE_NOACCESS};
use windows_sys::Win32::System::ProcessStatus::{EnumProcessModules, GetModuleFileNameExW, GetModuleInformation, MODULEINFO};
use windows_sys::Win32::System::SystemServices::DLL_PROCESS_ATTACH;
use windows_sys::Win32::System::Threading::{CreateMutexW, CreateThread, GetCurrentProcess, GetCurrentProcessId, ReleaseMutex,
    WaitForSingleObject, INFINITE};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The placeholder as the game writes it ("BOB  RU" and a zero byte), and as a plate shows it once it has been put
/// on a car (the zero byte drawn as a space).
pub const BOB_ZERO: u64 = u64::from_le_bytes(*b"BOB  RU\0");
pub const BOB_SPACE: u64 = u64::from_le_bytes(*b"BOB  RU ");

/// Code the fix needs, as it is in 1.0.2.1's image: what it is, where (RVA), and the bytes that must be there. All of
/// them must match in one module before anything changes (except the patched calls' rel32, see `is_rel32`); the module
/// that has them is the game.
const CHECKS: &[(&str, usize, &[u8])] = &[
    // lea rcx, [rdi+0x60]; call 0x594b1d0 (the placeholder)
    ("store: placeholder call", 0x1c72abc, &[0x48, 0x8d, 0x4f, 0x60, 0xe8, 0x0b, 0x87, 0xcd, 0x03]),
    // mov rcx, r14; call 0x12941f0 (plate text); mov rax, [rax]; mov [rdi+0x60], rax; jmp 0x1c72ac5
    ("store: plate text copy", 0x1c72d5f, &[0x4c, 0x89, 0xf1, 0xe8, 0x89, 0x14, 0x62, 0xff, 0x48, 0x8b, 0x00, 0x48, 0x89, 0x47,
        0x60, 0xe9, 0x52, 0xfd, 0xff, 0xff]),
    // mov ecx, [rdi+0x9c]; call 0x4e68150; mov rcx, [rsi+0x60]; mov [rax+0x508], rcx; mov rax, [rsi]
    ("restore: plate text copy", 0x57dff05, &[0x8b, 0x8f, 0x9c, 0x00, 0x00, 0x00, 0xe8, 0x40, 0x82, 0x68, 0xff, 0x48, 0x8b, 0x4e,
        0x60, 0x48, 0x89, 0x88, 0x08, 0x05, 0x00, 0x00, 0x48, 0x8b, 0x06]),
    // mov rax, rcx; mov rdx, "BOB  RU\0"; mov [rax], rdx; ret
    ("the placeholder", 0x594b1d0, &[0x48, 0x89, 0xc8, 0x48, 0xba, 0x42, 0x4f, 0x42, 0x20, 0x20, 0x52, 0x55, 0x00, 0x48, 0x89,
        0x10, 0xc3]),
    // mov eax, ecx; and eax, 0x3e0000; cmp eax, 0x40000 (the vehicle component lookup)
    ("vehicle component lookup", 0x4e68150, &[0x89, 0xc8, 0x25, 0x00, 0x00, 0x3e, 0x00, 0x3d, 0x00, 0x00, 0x04, 0x00]),
];

/// The game functions the patched calls go to.
const PLACEHOLDER: usize = 0x594b1d0;
const GETTER: usize = 0x12941f0;
const LOOKUP: usize = 0x4e68150;

/// A patch: the game's 5-byte call at `rva` goes to `game`; the fix makes it go to the stub at page offset `stub`.
struct Site { what: &'static str, rva: usize, game: usize, stub: usize }
/// In the order they are put in.
const SITES: [Site; 3] = [
    // restore: mov ecx, [rdi+0x9c]; call lookup; mov rcx, [rsi+0x60] (rsi = the record)
    Site { what: "restore", rva: 0x57dff0b, game: LOOKUP, stub: OFF_C },
    // store: mov rcx, r14; call getter (third call to it); mov rax, [rax]; mov [rdi+0x60], rax
    Site { what: "store (plate text)", rva: 0x1c72d62, game: GETTER, stub: OFF_B },
    // store: lea rcx, [rdi+0x60]; call placeholder
    Site { what: "store (placeholder)", rva: 0x1c72ac0, game: PLACEHOLDER, stub: OFF_A },
];

/// The stub page: constants, counters, then the three stubs.
const OFF_BOB_ZERO: usize = 0x00;
const OFF_BOB_SPACE: usize = 0x08;
const OFF_LOOKUP: usize = 0x10;
const OFF_MAGIC: usize = 0x18;
const OFF_COUNTERS: usize = 0x20;
const OFF_GETTER: usize = 0x48;
/// 8 zero bytes nothing ever writes: what stub B hands the game in place of "BOB  RU".
const OFF_ZERO: usize = 0x50;
const OFF_A: usize = 0x80;
const OFF_B: usize = 0x100;
const OFF_C: usize = 0x180;
const PAGE_USED: usize = 0x200;
/// Marks a page as ours, so a second copy of the DLL sees the fix is already in.
const MAGIC: u64 = u64::from_le_bytes(*b"VIPLATE2");

/// Counters, in order at OFF_COUNTERS.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Counts {
    /// Stores with the plate not loaded (stub A ran).
    pub a_run: u64,
    /// ... of which the car's own plate text was used.
    pub a_copy: u64,
    /// ... of which the car's own text was "BOB  RU" too, so no text was stored.
    pub a_bob: u64,
    /// Stores of a car whose plate read "BOB  RU", stored without text.
    pub b_bob: u64,
    /// Restores of a car stored with "BOB  RU", restored without text.
    pub c_bob: u64,
}
const N_COUNTERS: usize = 5;
const _: () = assert!(OFF_COUNTERS + 8 * N_COUNTERS <= OFF_GETTER);

/// The game functions the stubs call (or test stand-ins).
pub struct Targets { pub lookup: usize, pub getter: usize }

/// The 0x200 bytes of the stub page at `page`. None when something is out of reach (never with a page from near_page).
pub fn build_page(page: usize, t: &Targets) -> Option<Vec<u8>> {
    let counter = |i: usize| page + OFF_COUNTERS + 8 * i;
    let (bob0, bob1) = (page + OFF_BOB_ZERO, page + OFF_BOB_SPACE);
    // cmp reg, BOB_ZERO; je hit; cmp reg, BOB_SPACE; jne keep; hit: lock inc [counter]; <on_hit>; keep:
    // reg: 0 = rax, 1 = rcx, 2 = rdx.
    let filter = |a: &mut asm::Asm, reg: u8, count: usize, on_hit: &dyn Fn(&mut asm::Asm) -> Option<()>| -> Option<()> {
        let (hit, keep) = (a.label(), a.label());
        a.b(&[0x48, 0x3b, 0x05 | (reg << 3)]).rel32(bob0)?;
        a.jcc8(0x74, hit);
        a.b(&[0x48, 0x3b, 0x05 | (reg << 3)]).rel32(bob1)?;
        a.jcc8(0x75, keep);
        a.bind(hit);
        a.b(&[0xf0, 0x48, 0xff, 0x05]).rel32(count)?;
        on_hit(a)?;
        a.bind(keep);
        Some(())
    };

    // A, called in place of the placeholder: rcx = the record's plate field, rsi = the vehicle (caller's, kept).
    let mut a = asm::Asm::new(page + OFF_A);
    let store = a.label();
    a.b(&[0xf0, 0x48, 0xff, 0x05]).rel32(counter(0))?; // lock inc a_run
    a.b(&[0x53]); // push rbx
    a.b(&[0x48, 0x83, 0xec, 0x20]); // sub rsp, 0x20
    a.b(&[0x48, 0x89, 0xcb]); // mov rbx, rcx
    a.b(&[0x8b, 0x8e, 0x9c, 0x00, 0x00, 0x00]); // mov ecx, [rsi+0x9c]
    a.b(&[0xff, 0x15]).rel32(page + OFF_LOOKUP)?; // call [lookup]
    a.b(&[0x31, 0xc9]); // xor ecx, ecx
    a.b(&[0x48, 0x85, 0xc0]); // test rax, rax
    a.jcc8(0x74, store);
    a.b(&[0x48, 0x8b, 0x88, 0x08, 0x05, 0x00, 0x00]); // mov rcx, [rax+0x508]
    filter(&mut a, 1, counter(2), &|a| { a.b(&[0x31, 0xc9]); Some(()) })?; // xor ecx, ecx
    a.b(&[0x48, 0x85, 0xc9]); // test rcx, rcx
    a.jcc8(0x74, store);
    a.b(&[0xf0, 0x48, 0xff, 0x05]).rel32(counter(1))?; // lock inc a_copy
    a.bind(store);
    a.b(&[0x48, 0x89, 0x0b]); // mov [rbx], rcx
    a.b(&[0x48, 0x83, 0xc4, 0x20]); // add rsp, 0x20
    a.b(&[0x5b, 0xc3]); // pop rbx; ret
    let stub_a = a.finish()?;

    // B, called in place of the plate text getter (rcx = the plate, passed on): calls it, and when the text it points
    // to is "BOB  RU", hands back a pointer to 8 zero bytes instead. The game then copies 8 bytes from the pointer.
    let mut b = asm::Asm::new(page + OFF_B);
    let zero = page + OFF_ZERO;
    b.b(&[0x48, 0x83, 0xec, 0x28]); // sub rsp, 0x28 (shadow space; rsp was 16n+8 on entry)
    b.b(&[0xff, 0x15]).rel32(page + OFF_GETTER)?; // call [getter]
    b.b(&[0x48, 0x83, 0xc4, 0x28]); // add rsp, 0x28
    b.b(&[0x48, 0x8b, 0x10]); // mov rdx, [rax]
    filter(&mut b, 2, counter(3), &|a| a.b(&[0x48, 0x8d, 0x05]).rel32(zero).map(|_| ()))?; // lea rax, [zero]
    b.b(&[0xc3]); // ret
    let stub_b = b.finish()?;

    // C, called in place of the component lookup (ecx = the entity id, passed on), rsi = the record (caller's): clears a
    // "BOB  RU" in the record's plate field before the game copies it to the car, then goes on to the lookup.
    let mut c = asm::Asm::new(page + OFF_C);
    c.b(&[0x48, 0x8b, 0x46, 0x60]); // mov rax, [rsi+0x60]
    filter(&mut c, 0, counter(4), &|a| { a.b(&[0x48, 0xc7, 0x46, 0x60, 0, 0, 0, 0]); Some(()) })?; // mov qword [rsi+0x60], 0
    c.b(&[0xff, 0x25]).rel32(page + OFF_LOOKUP)?; // jmp [lookup]
    let stub_c = c.finish()?;

    if stub_a.len() > OFF_B - OFF_A || stub_b.len() > OFF_C - OFF_B || stub_c.len() > PAGE_USED - OFF_C { return None; }
    let mut out = vec![0xccu8; PAGE_USED];
    out[OFF_BOB_ZERO..OFF_BOB_ZERO + 8].copy_from_slice(&BOB_ZERO.to_le_bytes());
    out[OFF_BOB_SPACE..OFF_BOB_SPACE + 8].copy_from_slice(&BOB_SPACE.to_le_bytes());
    out[OFF_LOOKUP..OFF_LOOKUP + 8].copy_from_slice(&(t.lookup as u64).to_le_bytes());
    out[OFF_MAGIC..OFF_MAGIC + 8].copy_from_slice(&MAGIC.to_le_bytes());
    out[OFF_COUNTERS..OFF_COUNTERS + 8 * N_COUNTERS].fill(0);
    out[OFF_GETTER..OFF_GETTER + 8].copy_from_slice(&(t.getter as u64).to_le_bytes());
    out[OFF_ZERO..OFF_ZERO + 8].fill(0);
    out[OFF_A..OFF_A + stub_a.len()].copy_from_slice(&stub_a);
    out[OFF_B..OFF_B + stub_b.len()].copy_from_slice(&stub_b);
    out[OFF_C..OFF_C + stub_c.len()].copy_from_slice(&stub_c);
    Some(out)
}

pub unsafe fn counts(page: usize) -> Counts {
    let r = |i: usize| AtomicU64::from_ptr((page + OFF_COUNTERS + 8 * i) as *mut u64).load(Ordering::Relaxed);
    Counts { a_run: r(0), a_copy: r(1), a_bob: r(2), b_bob: r(3), c_bob: r(4) }
}

// ---------------------------------------------------------------------------------------------------------------------

static mut OUR_MODULE: HMODULE = std::ptr::null_mut();
static STARTED: AtomicBool = AtomicBool::new(false);

fn our_path() -> std::path::PathBuf {
    let mut buf = [0u16; 1024];
    let n = unsafe { GetModuleFileNameW(OUR_MODULE, buf.as_mut_ptr(), buf.len() as u32) } as usize;
    std::path::PathBuf::from(String::from_utf16_lossy(&buf[..n]))
}

fn log(msg: &str) {
    let dir = our_path().parent().map(|d| d.to_path_buf()).unwrap_or_else(|| ".".into());
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("vi_platefix.log")) {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let _ = f.write_all(format!("{:>6} {}\n", t % 100000, msg).as_bytes());
    }
}

/// `len` bytes at `a` are committed and readable.
unsafe fn readable(a: usize, len: usize) -> bool {
    let mut p = a;
    while p < a + len {
        let mut mbi: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        if VirtualQuery(p as *const _, &mut mbi, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) == 0 { return false; }
        if mbi.State != MEM_COMMIT || mbi.Protect & (PAGE_NOACCESS | PAGE_GUARD) != 0 || mbi.Protect == 0 { return false; }
        p = mbi.BaseAddress as usize + mbi.RegionSize;
    }
    true
}

unsafe fn bytes_at(a: usize, len: usize) -> Option<Vec<u8>> {
    if !readable(a, len) { return None; }
    Some(std::slice::from_raw_parts(a as *const u8, len).to_vec())
}

/// The byte at `rva` is part of a patched call's rel32: it differs once the fix is in (from this or another copy).
fn is_rel32(rva: usize) -> bool { SITES.iter().any(|s| rva > s.rva && rva <= s.rva + 4) }

/// The first check that doesn't match the module at `base` (size `size`), ignoring the patched calls' rel32.
unsafe fn first_difference(base: usize, size: usize) -> Option<&'static str> {
    CHECKS.iter().find(|(_, rva, want)| {
        if rva + want.len() > size { return true; }
        match bytes_at(base + rva, want.len()) {
            None => true,
            Some(have) => have.iter().zip(want.iter()).enumerate().any(|(i, (h, w))| h != w && !is_rel32(rva + i)),
        }
    }).map(|c| c.0)
}

enum Scan {
    /// The module with all of CHECKS: base and name.
    Game(usize, String),
    /// A runtime's game image (`*-image-*`, 16 MB or more) without them: its name and the first check that differs.
    Other(String, &'static str),
    Nothing,
}

unsafe fn scan() -> Scan {
    let proc = GetCurrentProcess();
    let mut mods = vec![std::ptr::null_mut::<core::ffi::c_void>(); 2048];
    let mut needed = 0u32;
    if EnumProcessModules(proc, mods.as_mut_ptr() as *mut HMODULE, (mods.len() * 8) as u32, &mut needed) == 0 { return Scan::Nothing; }
    let mut other = Scan::Nothing;
    for &m in &mods[..(needed as usize / 8).min(mods.len())] {
        let mut info = MODULEINFO { lpBaseOfDll: std::ptr::null_mut(), SizeOfImage: 0, EntryPoint: std::ptr::null_mut() };
        if GetModuleInformation(proc, m as HMODULE, &mut info, std::mem::size_of::<MODULEINFO>() as u32) == 0 { continue; }
        let (base, size) = (info.lpBaseOfDll as usize, info.SizeOfImage as usize);
        if size < 16 << 20 { continue; }
        let mut name = [0u16; 260];
        let n = GetModuleFileNameExW(proc, m as HMODULE, name.as_mut_ptr(), 260) as usize;
        let full = String::from_utf16_lossy(&name[..n]);
        let short = full.rsplit(['\\', '/']).next().unwrap_or(&full).to_string();
        match first_difference(base, size) {
            None => return Scan::Game(base, short),
            Some(what) if short.to_lowercase().contains("-image-") => other = Scan::Other(short, what),
            _ => {}
        }
    }
    other
}

/// Where the 5-byte call at `at` goes, or None when there is no call there.
unsafe fn call_target(at: usize) -> Option<usize> {
    let b = bytes_at(at, 5)?;
    if b[0] != 0xe8 { return None; }
    Some((at as i64 + 5 + i32::from_le_bytes(b[1..5].try_into().ok()?) as i64) as usize)
}

enum State {
    /// All three calls go to the game's functions.
    Clean,
    /// All three go to the stubs in this page (from another copy of this DLL).
    Ours(usize),
    /// Some go to our stubs, some don't (another copy is putting the fix in right now, or couldn't take it out).
    Partly,
    /// This call goes somewhere else (another mod?).
    Foreign(&'static str),
}

unsafe fn state(image: usize) -> State {
    let mut pages = [None; 3];
    for (i, s) in SITES.iter().enumerate() {
        let Some(to) = call_target(image + s.rva) else { return State::Foreign(s.what) };
        if to == image + s.game { continue; }
        let page = to & !0xfff;
        if to != page + s.stub || bytes_at(page + OFF_MAGIC, 8).as_deref() != Some(&MAGIC.to_le_bytes()[..]) { return State::Foreign(s.what); }
        pages[i] = Some(page);
    }
    match pages {
        [None, None, None] => State::Clean,
        [Some(a), Some(b), Some(c)] if a == b && b == c => State::Ours(a),
        _ => State::Partly,
    }
}

/// One RWX page within rel32 reach of every patch site and of the code the stubs call: the first free 64 KB-aligned
/// spot after the image start, else the nearest one before it.
unsafe fn near_page(image: usize) -> Option<usize> {
    const REACH: usize = 0x7000_0000; // from the image start; the image is about 0xb10_0000 bytes
    const GRAN: usize = 0x10000;
    let alloc = |at: usize| VirtualAlloc(at as *const _, 0x1000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as usize;
    let len = std::mem::size_of::<MEMORY_BASIC_INFORMATION>();
    let mut mbi: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
    let mut a = image;
    while a < image + REACH {
        if VirtualQuery(a as *const _, &mut mbi, len) == 0 { break; }
        let b = mbi.BaseAddress as usize;
        if mbi.State == MEM_FREE {
            let want = (b + GRAN - 1) & !(GRAN - 1);
            if want + 0x1000 <= b + mbi.RegionSize && want < image + REACH { let p = alloc(want); if p != 0 { return Some(p); } }
        }
        a = b + mbi.RegionSize;
    }
    let lo = image.saturating_sub(REACH);
    let mut want = (image & !(GRAN - 1)).checked_sub(GRAN)?;
    while want >= lo && want >= GRAN {
        if VirtualQuery(want as *const _, &mut mbi, len) == 0 { return None; }
        if mbi.State == MEM_FREE {
            let p = alloc(want);
            if p != 0 { return Some(p); }
            want -= GRAN;
        } else {
            want = ((mbi.AllocationBase as usize) & !(GRAN - 1)).min(want).checked_sub(GRAN)?;
        }
    }
    None
}

fn hex(b: &[u8]) -> String { b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" ") }

/// Make the 5-byte call at `site` go to `to` if it goes to `from` now. Only its rel32 changes, with one
/// compare-exchange on the aligned 8 bytes that hold the whole call but its last byte or more (opcode and rel32 for
/// every site here), so a thread running the code sees the old call or the new one.
unsafe fn redirect(site: usize, from: usize, to: usize) -> Result<(), String> {
    let q = (site + 1) & !7;
    let k = site + 1 - q;
    if !(1..=4).contains(&k) { return Err("the call's opcode and address aren't inside one aligned 8-byte block".into()); }
    let rel = |t: usize| i32::try_from(t as i64 - (site as i64 + 5)).ok();
    let (old, new) = (rel(from).ok_or("out of reach")?, rel(to).ok_or("out of reach")?);
    if !readable(q, 8) { return Err("not readable".into()); }
    if call_target(site) != Some(from) {
        return Err(format!("bytes changed to {}", bytes_at(site, 5).map(|b| hex(&b)).unwrap_or_else(|| "(unreadable)".into())));
    }
    let cell = AtomicU64::from_ptr(q as *mut u64);
    let cur = cell.load(Ordering::SeqCst);
    let mut bytes = cur.to_le_bytes();
    if bytes[k - 1] != 0xe8 || bytes[k..k + 4] != old.to_le_bytes() { return Err("bytes changed while patching".into()); }
    bytes[k..k + 4].copy_from_slice(&new.to_le_bytes());
    let mut prot = 0u32;
    if VirtualProtect(q as *const _, 8, PAGE_EXECUTE_READWRITE, &mut prot) == 0 { return Err("VirtualProtect failed".into()); }
    let swapped = cell.compare_exchange(cur, u64::from_le_bytes(bytes), Ordering::SeqCst, Ordering::SeqCst);
    let mut tmp = 0u32;
    if VirtualProtect(q as *const _, 8, prot, &mut tmp) == 0 {
        log(&format!("note: the game's code at {q:#x} could not be made read-only again (it stays writable)"));
    }
    FlushInstructionCache(GetCurrentProcess(), q as *const _, 8);
    swapped.map(|_| ()).map_err(|_| "bytes changed while patching".into())
}

unsafe fn install(image: usize) -> Result<usize, String> {
    let page = near_page(image).ok_or("no free memory near the game for the patch code")?;
    let t = Targets { lookup: image + LOOKUP, getter: image + GETTER };
    let code = build_page(page, &t).ok_or("the patch code doesn't fit or can't reach the game")?;
    std::ptr::copy_nonoverlapping(code.as_ptr(), page as *mut u8, code.len());
    FlushInstructionCache(GetCurrentProcess(), page as *const _, code.len());
    let mut done: Vec<&Site> = Vec::new();
    for s in &SITES {
        if let Err(e) = redirect(image + s.rva, image + s.game, page + s.stub) {
            // take back what's in, newest first; the page stays (a call that couldn't be taken back still uses it)
            let stuck: Vec<String> = done.iter().rev()
                .filter_map(|d| redirect(image + d.rva, page + d.stub, image + d.game).err().map(|e2| format!("{} ({e2})", d.what)))
                .collect();
            let after = if stuck.is_empty() { "nothing is left changed".to_string() }
                else { format!("could not take back: {}; the fix stays in there", stuck.join(", ")) };
            return Err(format!("{} at image+{:#x}: {e}; {after}", s.what, s.rva));
        }
        done.push(s);
    }
    Ok(page)
}

/// Held while deciding and putting the fix in, so copies of this DLL in one process take turns (each one changes the
/// game's page protection around its write). Released when dropped.
struct InstallLock(HANDLE);
impl InstallLock {
    fn take() -> Result<Self, &'static str> {
        let name: Vec<u16> = format!("Local\\vi_platefix_{}", unsafe { GetCurrentProcessId() }).encode_utf16().chain([0]).collect();
        let h = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if h.is_null() { return Err("CreateMutexW failed"); }
        match unsafe { WaitForSingleObject(h, INFINITE) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(InstallLock(h)),
            _ => { unsafe { CloseHandle(h); } Err("waiting for the install lock failed") }
        }
    }
}
impl Drop for InstallLock {
    fn drop(&mut self) { if !self.0.is_null() { unsafe { ReleaseMutex(self.0); CloseHandle(self.0); } } }
}

fn run() {
    log(&format!("vi_platefix {VERSION} loaded from {}", our_path().parent().map(|p| p.display().to_string()).unwrap_or_default()));
    let t0 = std::time::Instant::now();
    let mut said_other = false;
    let image = loop {
        match unsafe { scan() } {
            Scan::Game(base, name) => { log(&format!("game: {name} at {base:#x} has 1.0.2.1's code at all {} places", CHECKS.len())); break base; }
            Scan::Other(name, what) => {
                // a runtime fills the image in after start: only a lasting difference means another game build
                if t0.elapsed().as_secs() >= 120 && !said_other {
                    log(&format!("waiting: {name} differs at \"{what}\" (another game build than 1.0.2.1, or not filled in yet)"));
                    said_other = true;
                }
            }
            Scan::Nothing => {}
        }
        if t0.elapsed().as_secs() >= 900 { log("gave up after 15 minutes: no module has 1.0.2.1's code; nothing changed"); return; }
        std::thread::sleep(std::time::Duration::from_millis(250));
    };
    let lock = match InstallLock::take() {
        Ok(lock) => lock,
        Err(e) => { log(&format!("not patched: {e}; nothing changed")); return; }
    };
    let page = match unsafe { state(image) } {
        State::Ours(page) => { log(&format!("the fix is already in (patch code at {page:#x}, from another copy of vi_platefix); this copy only reports")); page }
        State::Partly => { log("the fix is partly in (another copy of vi_platefix is putting it in, or couldn't take it out); this copy does nothing"); return; }
        State::Foreign(what) => { log(&format!("not patched: the call at \"{what}\" goes somewhere else (another mod?); nothing changed")); return; }
        State::Clean => match unsafe { install(image) } {
            Ok(page) => { log(&format!("fix in: 3 places patched, patch code at {page:#x}")); page }
            Err(e) => { log(&format!("not patched: {e}")); return; }
        },
    };
    drop(lock);
    // Report what the fix did, when it changes.
    let mut last = Counts::default();
    loop {
        std::thread::sleep(std::time::Duration::from_secs(10));
        let now = unsafe { counts(page) };
        if now == last { continue; }
        if now.a_run != last.a_run {
            log(&format!("stored a car whose plate wasn't loaded: {} time(s) in all; {} took the car's own plate text, {} had \"BOB  RU\" \
                there too and were stored without text, the rest had no text yet", now.a_run, now.a_copy, now.a_bob));
        }
        if now.b_bob != last.b_bob {
            log(&format!("stored a car whose plate read \"BOB  RU\": {} time(s) in all, stored without text", now.b_bob));
        }
        if now.c_bob != last.c_bob {
            log(&format!("put back a car stored with \"BOB  RU\": {} time(s) in all, without text: the game makes it a plate from the \
                car's plate number", now.c_bob));
        }
        last = now;
    }
}

unsafe extern "system" fn main_thread(_: *mut core::ffi::c_void) -> u32 {
    if let Err(p) = std::panic::catch_unwind(run) {
        let msg = p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_default();
        log(&format!("internal error (the game goes on): {msg}"));
    }
    0
}

/// Started by any .asi loader. Pins itself and starts one thread; everything else happens there.
#[no_mangle]
#[allow(non_snake_case)]
pub unsafe extern "system" fn DllMain(hinst: HINSTANCE, reason: u32, _: *mut core::ffi::c_void) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        OUR_MODULE = hinst as HMODULE;
        if !STARTED.swap(true, Ordering::SeqCst) {
            let mut pinned: HMODULE = std::ptr::null_mut();
            GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_PIN | GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, DllMain as *const u16, &mut pinned);
            let _ = CreateThread(std::ptr::null(), 0, Some(main_thread), std::ptr::null(), 0, std::ptr::null_mut());
        }
    }
    TRUE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_lock_failure_stops_installation() {
        unsafe {
            // Named events share the mutex namespace: this forces CreateMutexW to fail.
            let name: Vec<u16> = format!("Local\\vi_platefix_{}", GetCurrentProcessId()).encode_utf16().chain([0]).collect();
            let event = windows_sys::Win32::System::Threading::CreateEventW(std::ptr::null(), 0, 0, name.as_ptr());
            assert!(!event.is_null());
            let result = InstallLock::take();
            CloseHandle(event);
            assert!(result.is_err());
            let _lock = InstallLock::take().expect("lock works once the conflicting event is gone");
        }
    }

    /// The stubs, run for real: a test page with stand-ins for the game's code. Trampolines set the registers the game
    /// would have (rsi, rcx, ecx) and call the stub like the game's call does (with shadow space). Spies in front of the
    /// stand-ins note rsp (and ecx) on entry and write all four home slots, as a Win64 callee may, to check the stack
    /// alignment and shadow space the stubs hand on and the id stub C passes through.
    struct Rig { page: usize, tramp_a: usize, tramp_b: usize, tramp_c: usize, spy: usize }
    /// Spy slots: rsp at the lookup, ecx at the lookup, rsp at the getter, then the stand-ins' addresses.
    const SPY_LOOKUP_RSP: usize = 0;
    const SPY_LOOKUP_ECX: usize = 1;
    const SPY_GETTER_RSP: usize = 2;
    /// mov [rsp+8], rcx; mov [rsp+0x10], rdx; mov [rsp+0x18], r8; mov [rsp+0x20], r9
    const HOME: [u8; 20] = [0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x89, 0x54, 0x24, 0x10, 0x4c, 0x89, 0x44, 0x24, 0x18, 0x4c, 0x89,
        0x4c, 0x24, 0x20];

    static mut COMPONENT: [u8; 0x510] = [0; 0x510];
    /// Stand-in for the vehicle component lookup: id 7 has a component, any other id none.
    extern "win64" fn fake_lookup(id: u32) -> *mut u8 {
        if id == 7 { std::ptr::addr_of_mut!(COMPONENT) as *mut u8 } else { std::ptr::null_mut() }
    }
    /// Stand-in for the plate text getter: the "plate" is a pointer to its 8 bytes of text.
    extern "win64" fn fake_getter(plate: *const u64) -> *const u64 { plate }

    fn rig() -> Rig {
        unsafe {
            let mem = VirtualAlloc(std::ptr::null(), 0x2000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as usize;
            assert_ne!(mem, 0);
            let (page, other) = (mem, mem + 0x1000);
            let spy = other + 0xf00;
            (spy as *mut u64).add(3).write(fake_lookup as *const () as u64);
            (spy as *mut u64).add(4).write(fake_getter as *const () as u64);
            let mut s = asm::Asm::new(other);
            let lookup_spy = other;
            s.b(&[0x48, 0x89, 0x25]).rel32(spy + 8 * SPY_LOOKUP_RSP).unwrap(); // mov [slot], rsp
            s.b(&[0x89, 0x0d]).rel32(spy + 8 * SPY_LOOKUP_ECX).unwrap(); // mov [slot], ecx
            s.b(&HOME); // mov [rsp+8..0x20], rcx/rdx/r8/r9
            s.b(&[0xff, 0x25]).rel32(spy + 8 * 3).unwrap(); // jmp [fake_lookup]
            let getter_spy = other + s.buf.len();
            s.b(&[0x48, 0x89, 0x25]).rel32(spy + 8 * SPY_GETTER_RSP).unwrap(); // mov [slot], rsp
            s.b(&HOME); // mov [rsp+8..0x20], rcx/rdx/r8/r9
            s.b(&[0xff, 0x25]).rel32(spy + 8 * 4).unwrap(); // jmp [fake_getter]
            // A: (rcx = the plate field, rdx = vehicle) push rsi; sub rsp, 0x20; mov rsi, rdx; call A; add rsp, 0x20;
            // pop rsi; ret
            let tramp_a = other + s.buf.len();
            s.b(&[0x56, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xd6, 0xe8]).rel32(page + OFF_A).unwrap();
            s.b(&[0x48, 0x83, 0xc4, 0x20, 0x5e, 0xc3]);
            // B: (rcx = plate) sub rsp, 0x28; call B; add rsp, 0x28; mov rax, [rax]; ret (the 8 bytes the game would store)
            let tramp_b = other + s.buf.len();
            s.b(&[0x48, 0x83, 0xec, 0x28, 0xe8]).rel32(page + OFF_B).unwrap();
            s.b(&[0x48, 0x83, 0xc4, 0x28, 0x48, 0x8b, 0x00, 0xc3]);
            // C: (ecx = id, rdx = record) push rsi; sub rsp, 0x20; mov rsi, rdx; call C; add rsp, 0x20; pop rsi; ret
            // (the component)
            let tramp_c = other + s.buf.len();
            s.b(&[0x56, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xd6, 0xe8]).rel32(page + OFF_C).unwrap();
            s.b(&[0x48, 0x83, 0xc4, 0x20, 0x5e, 0xc3]);
            let tr = s.finish().unwrap();
            assert!(tr.len() < 0xf00);
            std::ptr::copy_nonoverlapping(tr.as_ptr(), other as *mut u8, tr.len());
            let code = build_page(page, &Targets { lookup: lookup_spy, getter: getter_spy }).expect("page builds");
            std::ptr::copy_nonoverlapping(code.as_ptr(), page as *mut u8, code.len());
            FlushInstructionCache(GetCurrentProcess(), mem as *const _, 0x2000);
            Rig { page, tramp_a, tramp_b, tramp_c, spy }
        }
    }

    fn text(s: &[u8; 8]) -> u64 { u64::from_le_bytes(*s) }

    // One test: the stand-in component is shared.
    #[test]
    fn the_stubs_do_what_they_should() {
        let r = rig();
        let call_a: extern "win64" fn(*mut u64, *const u8) = unsafe { std::mem::transmute(r.tramp_a) };
        let call_b: extern "win64" fn(*const u64) -> u64 = unsafe { std::mem::transmute(r.tramp_b) };
        let call_c: extern "win64" fn(u32, *mut u8) -> *mut u8 = unsafe { std::mem::transmute(r.tramp_c) };
        let spy = |i: usize| unsafe { ((r.spy + 8 * i) as *mut u64).read_volatile() };
        let clear_spies = || unsafe { for i in 0..3 { ((r.spy + 8 * i) as *mut u64).write_volatile(0) } };
        let set_own = |v: u64| unsafe { (std::ptr::addr_of_mut!(COMPONENT) as *mut u8).add(0x508).cast::<u64>().write_unaligned(v) };
        let component = std::ptr::addr_of_mut!(COMPONENT) as *mut u8;
        let mut vehicle = [0u8; 0x100];
        let mut out = 0x1111u64;

        // A: the car's own text is used; the lookup gets [vehicle+0x9c] and a 16n+8 rsp like any callee
        vehicle[0x9c] = 7;
        set_own(text(b"AB1  23C"));
        clear_spies();
        call_a(&mut out, vehicle.as_ptr());
        assert_eq!(out, text(b"AB1  23C"));
        assert_eq!(spy(SPY_LOOKUP_RSP) & 0xf, 8, "stack alignment at the lookup (A)");
        assert_eq!(spy(SPY_LOOKUP_ECX) as u32, 7);
        // A: own text is the placeholder (either form): nothing stored
        for bob in [BOB_ZERO, BOB_SPACE] {
            set_own(bob); out = 0x1111;
            call_a(&mut out, vehicle.as_ptr());
            assert_eq!(out, 0);
        }
        // A: no text yet
        set_own(0); out = 0x1111;
        call_a(&mut out, vehicle.as_ptr());
        assert_eq!(out, 0);
        // A: no component
        vehicle[0x9c] = 8; out = 0x1111;
        call_a(&mut out, vehicle.as_ptr());
        assert_eq!(out, 0);

        // B: a real plate is handed on, the placeholder is not; the getter gets a 16n+8 rsp
        let plate = text(b"FK9  19V");
        clear_spies();
        assert_eq!(call_b(&plate), plate);
        assert_eq!(spy(SPY_GETTER_RSP) & 0xf, 8, "stack alignment at the getter (B)");
        for bob in [BOB_ZERO, BOB_SPACE] {
            assert_eq!(call_b(&bob), 0);
        }
        assert_eq!(call_b(&text(b"BOB  RUX")), text(b"BOB  RUX"));

        // C: the lookup gets the same id and rsp, its result comes back; a real plate in the record stays
        let mut record = [0u8; 0xe0];
        let read60 = |rec: &[u8; 0xe0]| u64::from_le_bytes(rec[0x60..0x68].try_into().unwrap());
        record[0x60..0x68].copy_from_slice(&plate.to_le_bytes());
        clear_spies();
        assert_eq!(call_c(7, record.as_mut_ptr()), component);
        assert_eq!(spy(SPY_LOOKUP_ECX) as u32, 7);
        assert_eq!(spy(SPY_LOOKUP_RSP) & 0xf, 8, "stack alignment at the lookup (C)");
        assert_eq!(read60(&record), plate);
        // C: the placeholder (either form) is cleared in the record, the rest of the record is untouched
        for bob in [BOB_ZERO, BOB_SPACE] {
            record.fill(0x55);
            record[0x60..0x68].copy_from_slice(&bob.to_le_bytes());
            assert_eq!(call_c(7, record.as_mut_ptr()), component);
            assert_eq!(read60(&record), 0);
            assert!(record[..0x60].iter().chain(&record[0x68..]).all(|&b| b == 0x55));
        }
        // C: a plate that only starts like the placeholder is a plate; no component comes back as none
        let close = text(b"BOB  RUX");
        record[0x60..0x68].copy_from_slice(&close.to_le_bytes());
        clear_spies();
        assert!(call_c(9, record.as_mut_ptr()).is_null());
        assert_eq!(spy(SPY_LOOKUP_ECX) as u32, 9);
        assert_eq!(read60(&record), close);

        let c = unsafe { counts(r.page) };
        assert_eq!(c, Counts { a_run: 5, a_copy: 1, a_bob: 2, b_bob: 2, c_bob: 2 });
        assert_eq!(unsafe { ((r.page + OFF_ZERO) as *const u64).read_volatile() }, 0, "the zero bytes stay zero");
    }

    #[test]
    fn redirect_changes_only_the_call_address() {
        unsafe {
            let mem = VirtualAlloc(std::ptr::null(), 0x1000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as usize;
            assert_ne!(mem, 0);
            std::ptr::write_bytes(mem as *mut u8, 0x90, 0x1000);
            let (x, y) = (mem + 0x800, mem + 0x900);
            let put_call = |site: usize, to: usize| {
                let d = (to as i64 - (site as i64 + 5)) as i32;
                *(site as *mut u8) = 0xe8;
                std::ptr::copy_nonoverlapping(d.to_le_bytes().as_ptr(), (site + 1) as *mut u8, 4);
            };
            // the opcode is the first byte of an aligned 8-byte block / the rel32 ends at the block's end
            for site in [mem + 0x18, mem + 0x2b] {
                put_call(site, x);
                let before = bytes_at(site - 8, 21).unwrap();
                redirect(site, x, y).unwrap();
                assert_eq!(call_target(site), Some(y));
                let after = bytes_at(site - 8, 21).unwrap();
                for i in 0..21 { if !(9..13).contains(&i) { assert_eq!(after[i], before[i], "byte {i} around {site:#x}"); } }
                assert!(redirect(site, x, y).is_err(), "it doesn't go to x any more");
                redirect(site, y, x).unwrap();
                assert_eq!(bytes_at(site - 8, 21).unwrap(), before);
            }
            // a call whose opcode is in the block before, or whose rel32 crosses into the next one, is left alone
            for site in [mem + 0x37, mem + 0x44] {
                put_call(site, x);
                assert!(redirect(site, x, y).is_err());
                assert_eq!(call_target(site), Some(x));
            }
        }
    }

    #[test]
    fn the_patches_change_only_checked_call_addresses() {
        for s in &SITES {
            let mut call = vec![0xe8u8];
            call.extend_from_slice(&((s.game as i64 - (s.rva as i64 + 5)) as i32).to_le_bytes());
            let (_, crva, want) = CHECKS.iter().find(|(_, c, w)| *c <= s.rva && s.rva + 5 <= c + w.len()).expect("site inside a check");
            assert_eq!(&want[s.rva - crva..s.rva - crva + 5], &call[..], "{}", s.what);
            // the image base is 64 KB aligned, so RVA alignment is address alignment
            assert!((1..=4).contains(&((s.rva + 1) & 7)), "{}: opcode and rel32 inside one aligned 8-byte block", s.what);
        }
        // the scan ignores exactly the three rel32 (12 bytes), all inside checks
        let ignored: usize = CHECKS.iter().map(|(_, rva, w)| (0..w.len()).filter(|i| is_rel32(rva + i)).count()).sum();
        assert_eq!(ignored, 12);
        // the placeholder bytes in the check are the constant
        let ph = CHECKS.iter().find(|c| c.1 == PLACEHOLDER).unwrap().2;
        assert_eq!(&ph[5..13], &BOB_ZERO.to_le_bytes());
    }

    #[test]
    fn writes_the_stubs_for_a_disassembler() {
        // for a look with an outside disassembler: target/stubs.bin, page at 0x7ff6_0000_0000, image at 0x7ff5_f000_0000
        let image = 0x7ff5_f000_0000usize;
        let page = 0x7ff6_0000_0000usize;
        let code = build_page(page, &Targets { lookup: image + LOOKUP, getter: image + GETTER }).unwrap();
        let _ = std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/target/stubs.bin"), &code);
        assert_eq!(code.len(), PAGE_USED);
    }
}
