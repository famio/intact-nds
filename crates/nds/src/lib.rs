//! A Nintendo DS, in safe Rust.
//!
//! ```no_run
//! use intact_nds::{Buttons, Dumps, HEIGHT, Nds, Settings, WIDTH};
//!
//! let rom = std::fs::read("game.nds")?;
//! let mut nds = Nds::new(rom, &Settings::default(), Dumps::default(), 48_000)?;
//! if let Ok(save) = std::fs::read("game.sav") {
//!     nds.load_battery_save(&save)?;
//! }
//!
//! let mut screens = [(); 2].map(|_| vec![0; WIDTH * HEIGHT * 4]);
//! let mut audio = Vec::new();
//! for _ in 0..60 {
//!     nds.set_buttons(Buttons { start: true, ..Buttons::default() });
//!     nds.set_touch(Some((128, 96)));
//!     nds.run_frame();
//!     for (screen, rgba) in screens.iter_mut().enumerate() {
//!         nds.write_screen(screen, rgba);
//!     }
//!     nds.drain_audio(&mut audio);
//! }
//!
//! if let Some(save) = nds.battery_save() {
//!     std::fs::write("game.sav", save)?;
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # The BIOS and the firmware
//!
//! Games call the console's BIOSes and read the settings in its firmware. Ones made for this crate
//! are there when no dumps of the console's are given, and a game starts at once, without the
//! console's menu. [`Dumps`] takes dumps, and [`Settings`] are those of a console without one of its
//! firmware.
//!
//! # The clock and the microphone
//!
//! The core never reads the time or anything else of the host's. Call [`Nds::catch_up_clock`] with
//! the local time before each frame, and give [`Nds::hear`] what the microphone hears while
//! [`Nds::listens`].
//!
//! # Finer pictures
//!
//! [`gpu`] is for a host that draws the 3D engine's picture again on its GPU, in a higher resolution.
//!
//! # Several consoles
//!
//! [`party::Party`] runs up to four in one program, within reach of each other's wireless play. A
//! console made with an empty ROM has no cartridge, and takes a game that another one offers by DS
//! Download Play.
//!
//! # Threads
//!
//! Where the system has several processor cores, a console draws on threads of its own, which end
//! with it. What comes out doesn't depend on them.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod bios;
mod bus7;
mod bus9;
mod cart;
pub mod cheat;
mod chip;
mod clip;
mod cp15;
mod dma;
mod download;
mod engine;
mod fine;
mod firmware;
mod geometry;
pub mod gpu;
mod io;
mod ipc;
mod lcd;
mod maths;
mod mem;
mod nand;
mod nds;
mod painter;
pub mod party;
mod quick;
mod raster;
mod resample;
mod rtc;
mod shapes;
mod sound;
mod spi;
mod state;
mod system;
mod timer;
mod vram;
mod wifi;

pub use cart::{Rom, SaveMemory};
pub use chip::{SaveError, SaveKind};
pub use download::Progress;
pub use firmware::{Language, Settings};
pub use intact_state::StateError;
pub use nand::save_fits;
pub use nds::{Buttons, Dumps, Nds, StartError};
pub use painter::begin_threads_with;

#[cfg(test)]
mod abuse_tests;
#[cfg(test)]
mod benches;
#[cfg(test)]
mod bios_tests;
#[cfg(test)]
mod download_tests;
#[cfg(test)]
mod geometry_tests;
#[cfg(test)]
mod picture_tests;
#[cfg(test)]
mod quick_tests;
#[cfg(test)]
mod reuse_tests;
#[cfg(test)]
mod rom_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod wifi_tests;

/// Has its example built.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

/// The width of each screen.
pub const WIDTH: usize = 256;
/// The height of each screen.
pub const HEIGHT: usize = 192;
/// The bus's cycles in a second: the ARM7's, half of the ARM9's.
pub const CLOCK_HZ: u32 = 33_513_982;
/// The bus's cycles from one frame to the next: 263 lines of 355 dots, 6 cycles each.
pub const CYCLES_PER_FRAME: u32 = 355 * 6 * 263;
/// Frames a second, about 59.83.
pub const FRAME_RATE: f64 = CLOCK_HZ as f64 / CYCLES_PER_FRAME as f64;
