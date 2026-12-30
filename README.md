# intact-nds

A Nintendo DS emulator core in Rust. It has no window, no sound output and no file access: you give
it a ROM, the buttons and the pen, and it gives you pictures and sound. The library is all safe Rust,
and depends only on [intact-arm](https://crates.io/crates/intact-arm), its CPUs, and
[intact-state](https://crates.io/crates/intact-state).

It is still at 0.1, so the API may change.

## Getting started

```sh
cargo add intact-nds
```

It needs Rust 1.89 or later.

Then load a game, and run it a frame at a time, here with sound at 48000 Hz:

```rust,no_run
use intact_nds::{Buttons, Dumps, HEIGHT, Nds, Settings, WIDTH};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let rom = std::fs::read("game.nds")?;
    let mut nds = Nds::new(rom, &Settings::default(), Dumps::default(), 48_000)?;
    if let Ok(save) = std::fs::read("game.sav") {
        nds.load_battery_save(&save)?;
    }

    let mut rgba = vec![0; WIDTH * HEIGHT * 4];
    let mut audio = Vec::new();
    for _ in 0..600 { // about 10 seconds
        nds.set_buttons(Buttons { start: true, ..Buttons::default() });
        nds.set_touch(Some((128, 96))); // the pen in the middle of the lower screen
        nds.run_frame();
        for screen in 0..2 { // the upper one, then the lower one
            nds.write_screen(screen, &mut rgba);
            show(screen, &rgba, (WIDTH, HEIGHT));
        }
        nds.drain_audio(&mut audio);
        play(&audio);
        audio.clear();
    }

    if let Some(save) = nds.battery_save() {
        std::fs::write("game.sav", save)?;
    }
    Ok(())
}

// These two are yours to write, with whatever window and sound library you use.
fn show(_screen: usize, _rgba: &[u8], (_width, _height): (usize, usize)) {}
fn play(_stereo: &[f32]) {} // left and right in turn, 48000 of each a second
```

`cargo doc --open` describes the rest of the API.

Build with optimization: a debug build is many times slower. To keep your own program a debug build
and optimize only its dependencies, put this in its `Cargo.toml`:

```toml
[profile.dev.package."*"]
opt-level = 3
debug-assertions = false
```

## What it runs

- **Games** as dumps with the secure area decrypted, which most have. An encrypted one is refused.
- **Saves:** EEPROM, FRAM and flash, whose kind shows as the game uses it, and the writable part of a
  NAND cartridge's ROM (WarioWare D.I.Y., Jam with the Band), which hasn't been tried with a real game.
- **The console:** both screens in 2D and 3D, sound, the pen, the microphone, the lid and the clock.
- **Local wireless play** between two to four consoles in one program (`party::Party`), and DS Download
  Play, for a console without a cartridge. Unlike the console, it doesn't check who signed the game.
- **Also:** save states, cheats for the Action Replay DS (`cheat::Cheat`), and what a host needs to draw
  the 3D engine's picture in a higher resolution on its GPU (`gpu`).

Not the DSi's own games and features, Nintendo Wi-Fi Connection, a cartridge in the GBA slot, or the
infrared of cartridges that have it, such as Pokémon HeartGold's, though their save memory is reached.

## BIOS and firmware

None of Nintendo's code is included, and none is needed. Games call the console's two BIOSes for
arithmetic, copying, unpacking and waiting, and this crate has its own for all of that. They were
written from a description of what each call does, by an author who didn't look at the originals' code;
they are in [`stand-in`](https://github.com/famio/intact-nds/tree/main/crates/nds/stand-in), with their
source. The firmware's settings are made from a `Settings`; the console's menu isn't there, and a game
starts at once.

If you have dumps of your own console's, `Dumps` takes them.

Three sets of values come from consoles and cartridges by way of GBATEK, which prints them:

- What the flash chip in one cartridge of Jam with the Band answers when asked for its ID, and 28 bytes
  of unknown meaning that follow it in the chip's read-only part. The game looks at them. Then the five
  bytes with which it answers one more command of unknown meaning. ([`src/nand.rs`](https://github.com/famio/intact-nds/blob/main/crates/nds/src/nand.rs))
- Its example of how one console's firmware sets the wireless chip and its radio, as games read
  it. ([`src/firmware.rs`](https://github.com/famio/intact-nds/blob/main/crates/nds/src/firmware.rs))
- The checksum of the ARM7's BIOS, two bytes which the firmware leaves in memory. ([`src/nds.rs`](https://github.com/famio/intact-nds/blob/main/crates/nds/src/nds.rs))

## Accuracy

It passes every test it is run against:

| Test | Result |
|---|---|
| armwrestler, on the ARM9 | All pass |
| arm7wrestler, on the ARM7 | All pass |
| rockwrestler | All pass |
| gbe-plus-nds-tests | All pass |

The ROMs are not included. Few commercial games have been tried so far. Where neither documents nor
tests tell what the console does, a comment says that it is a guess. To run the tests yourself, whose
ROMs are built with Docker:

```sh
tools/fetch-test-data.sh
cargo test --release -- --include-ignored
```

The caches only take time: a program that relies on seeing old data in one doesn't work. Access rights
to memory aren't checked.

## Sources

Written chiefly from [GBATEK](https://problemkaputt.de/gbatek.htm), ARM's manuals and test ROMs; never
from another emulator's source. The source files name the documents each part follows.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT)
at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the
work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any
additional terms or conditions.

This project is not affiliated with Nintendo. Nintendo DS is a trademark of Nintendo.
