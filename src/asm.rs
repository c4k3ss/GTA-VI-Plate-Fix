//! A tiny x64 emitter for the patch stubs: raw bytes, labels for short jumps, and rip-relative operands.

#[derive(Clone, Copy)]
pub struct Label(usize);

pub struct Asm {
    /// Where the first byte will live: rip-relative operands are measured from here.
    base: usize,
    pub buf: Vec<u8>,
    labels: Vec<Option<usize>>,
    /// (offset of a rel8 byte, label it jumps to)
    short: Vec<(usize, usize)>,
}

impl Asm {
    pub fn new(base: usize) -> Self { Asm { base, buf: Vec::new(), labels: Vec::new(), short: Vec::new() } }

    pub fn b(&mut self, bytes: &[u8]) -> &mut Self { self.buf.extend_from_slice(bytes); self }

    /// A disp32 to an absolute address, for an instruction whose last field is this displacement (so the instruction
    /// ends right after it). None when the target is out of rel32 reach.
    pub fn rel32(&mut self, target: usize) -> Option<&mut Self> {
        let end = self.base as i64 + self.buf.len() as i64 + 4;
        let d = i32::try_from(target as i64 - end).ok()?;
        self.buf.extend_from_slice(&d.to_le_bytes());
        Some(self)
    }

    pub fn label(&mut self) -> Label { self.labels.push(None); Label(self.labels.len() - 1) }

    pub fn bind(&mut self, l: Label) { self.labels[l.0] = Some(self.buf.len()); }

    /// A short conditional jump (`op` = 0x74 je/jz, 0x75 jne/jnz) to a label.
    pub fn jcc8(&mut self, op: u8, l: Label) -> &mut Self {
        self.buf.push(op);
        self.short.push((self.buf.len(), l.0));
        self.buf.push(0);
        self
    }

    /// The bytes, with every short jump filled in. None when a label was never bound or is out of rel8 reach.
    pub fn finish(mut self) -> Option<Vec<u8>> {
        for &(at, l) in &self.short {
            let d = self.labels[l]? as i64 - (at as i64 + 1);
            self.buf[at] = i8::try_from(d).ok()? as u8;
        }
        Some(self.buf)
    }
}
