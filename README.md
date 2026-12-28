<h1 align="center">
  <br>
  GTA VI Plate Fix
  <br>
</h1>

<h4 align="center">Fixes the "BOB RU" licence plate on your cars in GTA VI on PC</h4>

<p align="center">
  <a href="#what-it-fixes">What It Fixes</a> •
  <a href="#requirements">Requirements</a> •
  <a href="#install">Install</a> •
  <a href="#what-it-changes">What It Changes</a> •
  <a href="#how-it-works">How It Works</a> •
  <a href="#tested-layers">Tested Layers</a> •
  <a href="#building-from-source">Building From Source</a> •
  <a href="#license">License</a>
</p>

<p align="center"><img src="https://raw.githubusercontent.com/c4k3ss/GTA-VI-Plate-Fix/main/banner.png" alt="A car with a real Leonida licence plate"></p>

> **Pre-release.** It has been tested on two runtimes so far (see [Tested Layers](#tested-layers)). Back up your save
> before you install it, and tell us how it runs on yours.

## What It Fixes

In GTA VI, cars you own can end up with the licence plate **BOB RU**, and keep it for good. It isn't a real plate: it's
a placeholder the game writes when it saves a car whose plate hasn't loaded yet. When the car comes back, the
placeholder becomes its plate, and every later save keeps it. The plate shop's preview can show it too.

With the mod in:

* **Cars keep their real plate** when the game saves them before their plate has loaded.
* **Cars that already have BOB RU get a real plate** the next time you take them out (from a garage, or by ordering
  them). The game makes it the way it makes any car's plate, from a number it keeps for each car, so it's the same
  plate every time. A car that comes with its own vanity plate gets that one back.
* **The plate shop's preview** shows a real plate instead of BOB RU.
* **Real plates, and plates you bought, stay as they are.**

The new plates are saved by the game like any other, so they stay after you save and load.

Not fixed: a car that shows no plate at all. That's a different problem.

## Requirements

* GTA VI, the Xbox Series build **1.0.2.1**, running on PC under a runtime that loads .asi files, from its own `mods`
  folder or through an .asi loader. The mod finds the game by its code; on any other game build it writes that in its
  log and changes nothing.
* **Windows 10 or 11**

## Install

1. Download `vi_platefix.zip` from [Releases](../../releases) and check its SHA-256 against `SHA256SUMS.txt`.
2. Close the game, and **back up your save**: the mod changes what the game saves for your cars (see
   [What It Changes](#what-it-changes)).
3. Copy `vi_platefix.asi` into the folder your runtime loads .asi files from:
   * **A runtime with its own `mods` folder**: that folder (make it if it isn't there).
   * **Other runtimes**: an .asi loader such as [VISE](https://github.com/letilav0/VISE) (its `plugins\` folder) or
     [ViceASI](https://github.com/PEVsufferer/ViceASI) (its own folder, `plugins\` or `scripts\`).
4. Start the game, and take out a car that has BOB RU.

There are no settings. The mod doesn't update itself: new versions are on the [Releases](../../releases) page.

**Uninstall:** delete `vi_platefix.asi` and `vi_platefix.log`. Plates it already fixed stay fixed, since they're in
your save, but the game can start writing BOB RU again.

**Something wrong?** [Open an issue](../../issues) and attach `vi_platefix.log` (next to `vi_platefix.asi`); it says
what the mod did.

## What It Changes

* **Three calls in the game's code, in memory only.** Before it changes anything, it checks the game's code at five
  places byte for byte; if one doesn't match, it changes nothing. No game file is changed.
* **One small block of memory** next to the game, for its own code.
* **What the game saves for your cars:** a real plate, or no plate text (which the game then fills in), where it would
  have saved BOB RU. Nothing else in your save changes.
* **`vi_platefix.log`**, next to the .asi: a few lines when it starts, and totals every 10 seconds when its counters change.

It doesn't connect to the internet, and it reads no other files.

## How It Works

When the game stores a car (one you own, one at the mechanic, the plate shop's preview), it copies the text of the
car's plate into a record. If the plate isn't loaded at that moment, or has no text yet, it writes the placeholder
"BOB  RU" instead. When the car is put back from that record, the text becomes the car's own plate text, so every
later store copies it again.

The mod changes where three of the game's calls go:

1. **Storing a car whose plate isn't loaded:** it stores the plate text the car itself keeps (the game keeps a copy to
   rebuild the plate), or no text, never the placeholder.
2. **Storing a car whose plate reads BOB RU:** it stores no text.
3. **Putting back a car stored with BOB RU:** it clears the placeholder from the record first, so the car gets no text.

A car with no plate text gets a plate from the game when its plate loads, made from the car's plate number, as for a
car that never had one.

Each change only swaps where one existing call goes, written in a single step, so the game never runs a half-changed
instruction. A second copy of the mod sees that the fix is already in and only reports. The mod stays loaded until the
game closes.

What the log lines mean:

| Log line | Means |
| --- | --- |
| `fix in: 3 places patched` | The fix is in. |
| `stored a car whose plate wasn't loaded: ...` | The game stored a car before its plate loaded; the mod kept the car's own plate text, or stored none, instead of BOB RU. |
| `stored a car whose plate read "BOB  RU": ...` | A car with BOB RU on its plate was stored without text. |
| `put back a car stored with "BOB  RU": ...` | A car stored with BOB RU came back without text; the game makes it a real plate. |
| `the fix is already in ...` | Another copy of the mod put the fix in; this one only reports. Keep one copy. |
| `waiting: ... differs at ...`, `gave up after 15 minutes` | This isn't build 1.0.2.1, or the game's code isn't what the mod expects; nothing was changed. |
| `not patched: ...` | Something stopped it (another mod changed the same code, for example). The rest of the line says whether changes were undone or part of the fix remains. |

## Tested Layers

| Runtime | Loaded by | Mod version | Result | Reported by |
| --- | --- | --- | --- | --- |
| VODKA 0.9.1 | its `mods` folder | v0.2.0-rc.1 | Works | [@c4k3ss](https://github.com/c4k3ss) |
| VODKA continued 1.1.3 | its `mods` folder | v0.2.0-rc.1 | Works | [@c4k3ss](https://github.com/c4k3ss) |

Tried it on another runtime? [Tell us how it went](../../issues/new?template=layer_report.yml), working or not.

## Building From Source

You need [Rust](https://rustup.rs). `rust-toolchain.toml` pins the compiler the releases are built with (1.100.1), and
rustup fetches it.

```
cargo build --release
cargo test --release
```

The mod is `target\release\vi_platefix.dll`; rename it to `vi_platefix.asi`. The tests run the mod's patch code for
real, with stand-ins for the game's code.

## License

The [Wavestar Noncommercial License 1.0](LICENSE). It's free: anyone can use it, change it and share it, changed or
not, for anything noncommercial. Selling it, paid reuploads, paid packs that include it and paywalled downloads aren't
allowed. Videos and streams are fine, monetized ones too, as long as the mod itself isn't sold. A changed version needs
its own name. Contributions: [CONTRIBUTING.md](CONTRIBUTING.md). Third-party notices:
[THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt).

Grand Theft Auto and GTA are trademarks of their owners. This project isn't affiliated with or endorsed by Rockstar
Games or Take-Two Interactive.
