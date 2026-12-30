//! The console: the two CPUs taking turns, and the start of a cartridge.

use intact_arm::cpu::{Cpu, I, Mode, T};

use crate::mem::cloned;
use crate::bios;
use crate::bus7::Bus7;
use crate::bus9::Bus9;
use crate::cart::{Cart, Rom, SaveMemory};
use crate::cheat::{Cheat, Cheats};
use crate::chip::{SaveError, SaveKind};
use crate::firmware::{self, Settings};
use crate::download::{Download, Progress};
use crate::lcd::{LINE, LINES};
use crate::quick::{Left, Quick};
use crate::resample::Resampler;
use crate::system::{ARM7, ARM9, Keys, MAIN_SIZE, NEVER, System};
use crate::{HEIGHT, WIDTH};

/// The most ticks one CPU runs before the other catches up.
const TURN: u64 = 128;

/// Why a ROM doesn't start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum StartError {
    /// Too short, or its header points outside it.
    NotARom,
    /// The start of its code is still encrypted, as it comes from the cartridge. This crate doesn't
    /// decrypt it; most dumps have it decrypted.
    Encrypted,
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotARom => "not a Nintendo DS ROM, or a damaged one",
            Self::Encrypted => "the ROM's secure area is encrypted",
        })
    }
}

impl std::error::Error for StartError {}

/// Dumps of a console's own memories, each to run on in place of what this crate has for it. One of
/// another size than it can have counts as none. Whose they are isn't checked.
#[derive(Clone, Default)]
pub struct Dumps {
    /// The ARM9's BIOS, 4 KiB, or 32 with nothing after those.
    pub bios9: Option<Vec<u8>>,
    /// The ARM7's BIOS, 16 KiB.
    pub bios7: Option<Vec<u8>>,
    /// The firmware's flash, 128 KiB or a larger power of two. Only its settings are used: a game
    /// starts at once, without the console's menu.
    pub firmware: Option<Vec<u8>>,
}

impl std::fmt::Debug for Dumps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let size = |dump: &Option<Vec<u8>>| dump.as_ref().map(Vec::len);
        f.debug_struct("Dumps")
            .field("bios9", &size(&self.bios9))
            .field("bios7", &size(&self.bios7))
            .field("firmware", &size(&self.firmware))
            .finish()
    }
}

/// The buttons held.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Buttons {
    pub a: bool,
    pub b: bool,
    pub select: bool,
    pub start: bool,
    pub right: bool,
    pub left: bool,
    pub up: bool,
    pub down: bool,
    pub r: bool,
    pub l: bool,
    pub x: bool,
    pub y: bool,
}

impl Buttons {
    pub(crate) fn keys(self) -> Keys {
        let held = [
            self.a, self.b, self.select, self.start, self.right, self.left, self.up, self.down, self.r,
            self.l, self.x, self.y,
        ];
        Keys(held.iter().enumerate().fold(0, |bits, (n, &on)| bits | (on as u16) << n))
    }

    pub(crate) fn held(keys: Keys) -> Self {
        let [a, b, select, start, right, left, up, down, r, l, x, y] =
            std::array::from_fn(|n| keys.0 >> n & 1 != 0);
        Self { a, b, select, start, right, left, up, down, r, l, x, y }
    }
}

/// A Nintendo DS with its cartridge.
///
/// A clone goes on just as this would, but for the finer picture, which it starts without.
pub struct Nds {
    pub(crate) arm9: Cpu,
    pub(crate) arm7: Cpu,
    pub(crate) system: System,
    pub(crate) quick: Quick,
    resampler: Resampler,
    /// Tells the game from others, and which dumps the console runs on, a bit each: a state may
    /// be in the middle of their code.
    pub(crate) identity: u64,
    pub(crate) dumps: u8,
    cheats: Cheats,
    /// The number of the frame begun, and when it is over at the latest.
    frame: (u64, u64),
}
impl std::fmt::Debug for Nds {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Nds").finish_non_exhaustive()
    }
}
cloned!(Nds { arm9, arm7, system, quick, resampler, identity, dumps, cheats, frame });

/// The parts of the cartridge's header the start needs.
struct Header {
    bytes: [u8; 0x170],
}

impl Header {
    fn word(&self, at: usize) -> u32 {
        u32::from_le_bytes(self.bytes[at..at + 4].try_into().unwrap())
    }
}

/// One CPU's code in the ROM: where it is, where it goes and starts, and its size.
struct Code {
    offset: u32,
    entry: u32,
    to: u32,
    size: u32,
}

impl Nds {
    /// A console with the cartridge in, right where its BIOS hands over to the game. With an empty
    /// ROM there is no cartridge: it takes a game from another console, as DS Download Play does.
    /// `settings` are the console's own unless `dumps` has a firmware. `sample_rate` is that of the
    /// sound it makes, such as the audio device's 44100 or 48000.
    ///
    /// # Panics
    ///
    /// With a `sample_rate` of 0, or above 768000.
    pub fn new(
        rom: impl Rom + 'static,
        settings: &Settings,
        dumps: Dumps,
        sample_rate: u32,
    ) -> Result<Self, StartError> {
        assert!((1..=768_000).contains(&sample_rate), "a sample rate of {sample_rate}");
        let mut nds = Self::start(Box::new(rom), settings, dumps)?;
        nds.resampler = Resampler::new(sample_rate);
        Ok(nds)
    }

    fn start(mut rom: Box<dyn Rom>, settings: &Settings, dumps: Dumps) -> Result<Self, StartError> {
        let size = rom.size();
        let mut header = Header { bytes: [0; 0x170] };
        if size == 0 {
            return Ok(Self::with(Cart::new(rom), settings, dumps, b"no cartridge").without_a_game());
        }
        if size < 0x200 {
            return Err(StartError::NotARom);
        }
        rom.read(0, &mut header.bytes);
        let code = |at: usize| Code {
            offset: header.word(at),
            entry: header.word(at + 4),
            to: header.word(at + 8),
            size: header.word(at + 12),
        };
        let codes = [code(0x20), code(0x30)];
        let mut images = Vec::new();
        for code in &codes {
            let end = code.offset.checked_add(code.size);
            if end.is_none_or(|end| end > size) || !fits(code.to, code.size) {
                return Err(StartError::NotARom);
            }
            let mut image = vec![0; code.size as usize];
            rom.read(code.offset, &mut image);
            if image.starts_with(b"encryObj") {
                // The mark's place once the BIOS is through with it.
                image[..8].copy_from_slice(&[0xFF, 0xDE, 0xFF, 0xE7, 0xFF, 0xDE, 0xFF, 0xE7]);
            }
            images.push(image);
        }
        // The first 2 KB of the secure area come encrypted from the cartridge; a dump mostly has
        // them decrypted, with the mark the BIOS leaves there.
        if (0x4000..0x8000).contains(&codes[ARM9].offset) && !secure_area_ready(&images[ARM9]) {
            return Err(StartError::Encrypted);
        }
        let mut known = header.bytes.to_vec();
        known.extend(size.to_le_bytes());
        images.iter().for_each(|image| known.extend(image));
        let mut nds = Self::with(Cart::new(rom), settings, dumps, &known);
        nds.hand_over(&header, &codes, &images);
        nds.system.now = [0; 2];
        Ok(nds)
    }

    /// A console before its BIOS starts; `known` is what its game goes by.
    fn with(cart: Cart, settings: &Settings, dumps: Dumps, known: &[u8]) -> Self {
        let flash = dumps
            .firmware
            .filter(|flash| flash.len().is_power_of_two() && flash.len() >= 0x2_0000)
            .unwrap_or_else(|| firmware::make(settings));
        // The ARM9's is 4 KB, with zeros after it in the 32 KB some dumps have.
        let dumped = |bios: &Option<Vec<u8>>, sizes: &[usize]| {
            bios.as_ref().is_some_and(|bios| sizes.contains(&bios.len()))
        };
        let real = dumped(&dumps.bios9, &[0x1000, 0x8000]) as u8
            | (dumped(&dumps.bios7, &[0x4000]) as u8) << 1;
        let bios9 = dumps
            .bios9
            .filter(|bios| matches!(bios.len(), 0x1000 | 0x8000))
            .unwrap_or_else(bios::arm9);
        let bios7 = dumps
            .bios7
            .filter(|bios| bios.len() == 0x4000)
            .unwrap_or_else(bios::arm7);
        let system = System::new(cart, flash, bios9, bios7);
        Self {
            arm9: Cpu::new(),
            arm7: Cpu::new(),
            system,
            quick: Quick::default(),
            resampler: Resampler::new(48_000),
            identity: intact_state::fingerprint(known),
            dumps: real,
            cheats: Cheats::default(),
            frame: (0, 0),
        }
    }

    fn without_a_game(mut self) -> Self {
        self.system.halted = [true; 2];
        self.system.download = Some(Default::default());
        self
    }

    /// What a console without a cartridge is at, until it has a game.
    pub fn download(&self) -> Option<Progress> {
        self.system.download.as_ref().map(Download::progress)
    }

    /// Starts the game that has come from another console, once it all has.
    #[cold]
    #[inline(never)]
    fn start_download(&mut self) {
        let Some(download) = &self.system.download else { return };
        let Some(game) = download.game(&self.system) else { return };
        let origin = download.origin();
        let mut header = Header { bytes: [0; 0x170] };
        header.bytes[..game.header.len()].copy_from_slice(&game.header);
        let code = |(entry, to, bytes): &(u32, u32, Vec<u8>)| Code {
            offset: 0,
            entry: *entry,
            to: *to,
            size: bytes.len() as u32,
        };
        let codes = [code(&game.codes[ARM9]), code(&game.codes[ARM7])];
        self.system.download = None;
        Download::end(&mut self.system);
        self.hand_over(&header, &codes, &game.codes.map(|(_, _, bytes)| bytes));
        for (n, byte) in origin.into_iter().enumerate() {
            self.system.poke(0x027F_FC40 + n as u32, byte);
        }
        self.system.halted = [false; 2];
    }

    /// Leaves memory and registers as the BIOS and the firmware do.
    fn hand_over(&mut self, header: &Header, codes: &[Code; 2], images: &[Vec<u8>]) {
        let system = &mut self.system;
        system.cp15.after_boot();
        system.wram_control = 3;
        system.power = [0x820F, 1];
        system.post_flag = [1, 1];
        system.bios_protect = 0x1204;
        system.wifi_wait = 0x30;
        system.sound.write(0x504, 0x200, 0x3FF);
        for (n, &byte) in images[ARM9].iter().enumerate() {
            system.write9(codes[ARM9].to.wrapping_add(n as u32), byte);
        }
        for (n, &byte) in images[ARM7].iter().enumerate() {
            system.write7(codes[ARM7].to.wrapping_add(n as u32), byte);
        }

        let id = system.cart.chip_id();
        let short = |at: usize| u16::from_le_bytes([header.bytes[at], header.bytes[at + 1]]);
        for base in [0x027F_F800, 0x027F_FC00] {
            system.poke(base, id);
            system.poke(base + 4, id);
            system.poke(base + 8, short(0x15E));
            system.poke(base + 0xA, short(0x6C));
        }
        // The ARM7 BIOS's checksum, as GBATEK's "BIOS RAM Usage" gives it, which the firmware leaves
        // twice.
        system.poke(0x027F_F850, 0x5835u16);
        system.poke(0x027F_FC10, 0x5835u16);
        system.poke(0x027F_F880, 7u32);
        system.poke(0x027F_F884, 6u32);
        // A normal start, from the cartridge.
        system.poke(0x027F_FC40, 1u16);
        for (n, &byte) in header.bytes.iter().enumerate() {
            system.poke(0x027F_FE00 + n as u32, byte);
        }
        if let Some((at, settings)) = firmware::settings(&system.spi.flash.data) {
            let settings = settings.to_vec();
            system.poke(0x027F_F868, at as u32);
            for (n, byte) in settings.into_iter().enumerate() {
                system.poke(0x027F_FC80 + n as u32, byte);
            }
        }

        start(
            &mut self.arm9,
            codes[ARM9].entry,
            [0x0300_2F7C, 0x0300_3F80, 0x0300_3FC0],
        );
        start(
            &mut self.arm7,
            codes[ARM7].entry,
            [0x0380_FD80, 0x0380_FF80, 0x0380_FFC0],
        );
        self.arm9.flush(&mut Bus9(&mut self.system));
        self.arm7.flush(&mut Bus7(&mut self.system));
        self.system.fetched_from = None;
    }

    /// Holds these buttons from now on, and no others. A state leaves them out: one is gone on from
    /// as it was only with the same buttons set before it is loaded.
    pub fn set_buttons(&mut self, buttons: Buttons) {
        self.set_keys(buttons.keys());
    }

    /// The buttons held.
    pub fn buttons(&self) -> Buttons {
        Buttons::held(self.system.keys)
    }

    /// Where the pen is on the lower screen from now on, across and down in pixels, or `None` where
    /// it doesn't touch it. As the buttons, it is left out of a state.
    pub fn set_touch(&mut self, touch: Option<(u8, u8)>) {
        self.system.spi.touch = touch;
    }

    pub(crate) fn set_keys(&mut self, keys: Keys) {
        if self.system.keys != keys {
            self.system.set_keys(keys);
        }
    }

    /// Closes or opens the lid. A state loaded takes on how it is.
    pub fn set_lid(&mut self, closed: bool) {
        self.system.set_closed(closed);
    }

    /// Tells whether anybody sees the screens. Unwatched, the picture stays as it was, and the game
    /// goes on just the same with less work.
    pub fn set_watched(&mut self, watched: bool) {
        // Else what was not drawn is missing from the first picture.
        if watched && !self.system.lcd.watched {
            self.system.finish_painting();
            self.system.draw_put_off();
        }
        self.system.lcd.watched = watched;
    }

    /// Whether it draws: see [`Nds::set_watched`].
    pub fn is_watched(&self) -> bool {
        self.system.lcd.watched
    }

    /// The last picture as the console has it: [`WIDTH`] by [`HEIGHT`] pixels of the upper screen
    /// from the top left, then those of the lower one. Each has 6 bits a channel, from bit 0 red, from
    /// bit 8 green and from bit 16 blue.
    pub fn picture(&self) -> &[u32] {
        self.system.lcd.picture()
    }

    /// Writes a screen's last picture, 0 for the upper one and 1 for the lower one, over `out`: 4
    /// bytes a pixel, red, green, blue and an alpha of 255.
    ///
    /// # Panics
    ///
    /// With another `screen`, or unless `out` has [`WIDTH`] * [`HEIGHT`] * 4 bytes.
    pub fn write_screen(&self, screen: usize, out: &mut [u8]) {
        assert!(screen < 2 && out.len() == WIDTH * HEIGHT * 4, "screen {screen}, {} bytes", out.len());
        let picture = &self.picture()[screen * WIDTH * HEIGHT..][..WIDTH * HEIGHT];
        for (&color, out) in picture.iter().zip(out.as_chunks_mut::<4>().0) {
            let wide = color << 2 | color >> 4 & 0x03_0303;
            *out = (wide | 0xFF00_0000).to_le_bytes();
        }
    }

    /// How many pictures the console has finished since it was started.
    pub fn frames(&self) -> u64 {
        self.system.lcd.frames
    }

    /// Whether the console is among a picture's lines, so that the upper ones there are of the
    /// next picture already: before its first frame, after one that ended without a V-blank, or in a
    /// [`Party`](crate::party::Party), where consoles are found in the middle of a frame: see
    /// [`Party::between_frames`](crate::party::Party::between_frames).
    pub fn is_drawing(&self) -> bool {
        (self.system.lcd.line as usize) < HEIGHT
    }

    /// The byte at `addr` in main memory, read without the console's knowing; 0 elsewhere.
    pub fn peek(&self, addr: u32) -> u8 {
        if addr >> 24 != 2 {
            return 0;
        }
        self.system.main[addr as usize & (MAIN_SIZE - 1)]
    }

    /// The firmware's flash, with the console's address in it.
    pub fn firmware(&self) -> &[u8] {
        &self.system.spi.flash.data
    }

    /// What tells the console from others on the air. Two alike can't hear each other.
    pub fn address(&self) -> [u8; 6] {
        firmware::address(self.firmware())
    }

    /// Gives the console another address; before the game starts, as a game keeps it.
    pub fn set_address(&mut self, address: [u8; 6]) {
        firmware::set_address(&mut self.system.spi.flash.data, address);
    }

    /// A number for all that the console's state is, to tell whether two went the same way.
    pub fn check_hash(&mut self) -> u64 {
        self.system.finish_painting();
        let mut state = Vec::new();
        // A picture that nobody watches may not have been drawn: where a capture takes it, it's in
        // VRAM too.
        let picture = std::mem::take(&mut self.system.raster.picture);
        self.save_snapshot(&mut state);
        self.system.raster.picture = picture;
        // Four words side by side: a state is megabytes, and hashed while the game plays.
        let mut lanes = [1, 2, 3, state.len() as u64];
        let mix = |lane: u64, word: u64| {
            (lane ^ word).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(29)
        };
        state.resize(state.len().next_multiple_of(32), 0);
        for words in state.as_chunks::<8>().0.as_chunks::<4>().0 {
            lanes = std::array::from_fn(|n| mix(lanes[n], u64::from_le_bytes(words[n])));
        }
        lanes.into_iter().fold(0, mix)
    }

    /// Whether the game has the microphone's amplifier on.
    pub fn listens(&self) -> bool {
        self.system.spi.listens()
    }

    /// What the microphone hears over the next frame, at any rate; silence without.
    pub fn hear(&mut self, sound: &[i16]) {
        let heard = &mut self.system.spi.microphone.sound;
        heard.clear();
        heard.extend_from_slice(sound);
    }

    /// Turns on these cheats, and off any others. What they have counted starts again, and is in a
    /// state, so set them before loading one.
    pub fn set_cheats(&mut self, cheats: &[Cheat]) {
        self.cheats = Cheats::new(cheats);
        self.system.cheat_counters.clear();
    }

    /// Runs until the next V-blank, or for a frame's time where a game that keeps setting the
    /// line has none.
    pub fn run_frame(&mut self) {
        self.begin_frame(self.system.keys, self.system.spi.touch);
        while !self.frame_over() {
            self.turn(NEVER);
        }
        self.end_frame();
        // Nobody hears it.
        self.system.wifi.alone();
    }

    /// Gives the console what is pressed over the frame to come.
    pub(crate) fn begin_frame(&mut self, keys: Keys, touch: Option<(u8, u8)>) {
        self.set_keys(keys);
        self.system.spi.touch = touch;
        self.system.spi.microphone.since = self.system.now[ARM7];
        let lcd = &self.system.lcd;
        self.frame = (lcd.frames, lcd.since + (LINES as u64 + 1) * LINE);
    }

    pub(crate) fn frame_over(&self) -> bool {
        let (frame, end) = self.frame;
        self.system.lcd.frames != frame || self.system.lcd.since >= end
    }

    pub(crate) fn end_frame(&mut self) {
        self.system.finish_painting();
        self.system.geometry.settle();
        // There is one only where the frame ended before the V-blank, and a state has it in.
        self.system.draw_put_off();
        self.system.spi.microphone.sound.clear();
        if self.system.lcd.frames != self.frame.0 {
            self.cheats.run(&mut self.system);
            // One may have sent the save memory a byte.
            if self.system.cart.sending {
                self.system.cart_sent(self.arm7.r[15]);
            }
        }
        let system = &mut self.system;
        system.run_sound(system.now[ARM7].min(system.now[ARM9]));
        // The clock runs when it is asked, and a host that asks between frames must not show in
        // the console's state.
        system.settle_rtc();
        if system.download.is_some() {
            system.download_ticks();
        }
        for sample in system.sound.out.drain(..) {
            self.resampler.push(sample);
        }
        if self.system.download.is_some() {
            self.start_download();
        }
    }

    /// Appends the sound made since the last call, left and right in turn from -1 to 1. A
    /// host that plays none still has to call it, or the samples pile up.
    pub fn drain_audio(&mut self, out: &mut Vec<f32>) {
        self.resampler.drain(out);
    }

    /// Which chip the cartridge keeps its saves in, as far as the game has shown. A game that saves
    /// to its ROM's chip has [`SaveKind::None`]: see [`Nds::saves_to_rom`].
    pub fn save_kind(&self) -> SaveKind {
        self.system.cart.save.kind()
    }

    /// Changes whenever the save memory does.
    pub fn save_generation(&self) -> u64 {
        self.system.cart.save_generation()
    }

    /// What the save memory holds; `None` until the game has saved once.
    pub fn battery_save(&self) -> Option<&[u8]> {
        self.system.cart.battery_save()
    }

    /// Puts back what the save memory held, from a save file, before the game starts. What some
    /// emulators add at its end, less than 512 bytes, is left out.
    pub fn load_battery_save(&mut self, save: &[u8]) -> Result<(), SaveError> {
        self.system.cart.load_save(save)
    }

    /// Whether the game saves to its ROM's chip: megabytes, which are in every state too.
    pub fn saves_to_rom(&self) -> bool {
        self.system.cart.nand.is_there()
    }

    /// The save memory as it is, for [`Nds::hold_save`].
    pub fn save_memory(&self) -> Option<SaveMemory> {
        self.system.cart.save_memory()
    }

    /// Puts back what the save memory held at another time. One of another game that this cartridge
    /// can't hold changes nothing.
    pub fn hold_save(&mut self, save: &SaveMemory) {
        self.system.cart.hold_save(save);
    }

    /// Runs the console's clock up to the host's local time, in ms since 1970, when it is
    /// `at_least_ms` or more behind, or back when far ahead; whether it did. The first call sets
    /// the clock.
    pub fn catch_up_clock(&mut self, local_ms: u64, at_least_ms: u64) -> bool {
        self.system.catch_up_clock(local_ms, at_least_ms)
    }

    /// Tells the clock how many times faster than time frames are run, 1 to 8, so that it
    /// keeps time in fast-forward.
    pub fn set_clock_speed(&mut self, speed: u32) {
        self.system.set_clock_speed(speed);
    }

    /// Makes this many times the sample rate [`Nds::new`] was given, from 0.5 to 2, for a host to
    /// keep pace with its audio device's clock.
    pub fn set_resample_ratio(&mut self, ratio: f64) {
        self.resampler.set_ratio(ratio);
    }

    /// The tiles on screen in engine A's background 0, its rows of 32, as `letter` reads their
    /// numbers: how the test ROMs report.
    #[cfg(test)]
    pub(crate) fn text(&self, letter: impl Fn(u16) -> char) -> Vec<String> {
        let engine = &self.system.engines[0];
        let (control, bg0) = (engine.read(0, 0), engine.read(0, 8));
        let screens = (control >> 27 & 7) * 0x1_0000;
        let map = 0x0600_0000 + screens + (bg0 >> 8 & 31) * 0x800;
        let tile = |at: u32| self.system.vram.read9::<u16>(map + at * 2) & 0x3FF;
        (0..24)
            .map(|y| (0..32).map(|x| letter(tile(y * 32 + x))).collect())
            .collect()
    }

    /// How far the console has got: everything before that has happened.
    pub(crate) fn reached(&self) -> u64 {
        self.system.now[ARM9].min(self.system.now[ARM7])
    }

    /// Lets the CPU that is behind run for a while, neither past `limit` but for what it has in
    /// hand.
    pub(crate) fn turn(&mut self, limit: u64) {
        let system = &mut self.system;
        let next = system.next_event.min(limit);
        let asleep = [ARM9, ARM7].map(|cpu| {
            system.sleeps(cpu) || cpu == ARM9 && system.geometry.stalled
        });
        if asleep == [true; 2] {
            system.now = system.now.map(|now| now.max(next));
        } else {
            let cpu = match asleep {
                [true, _] => ARM7,
                [_, true] => ARM9,
                _ if system.now[ARM7] < system.now[ARM9] => ARM7,
                _ => ARM9,
            };
            let other = ARM9 + ARM7 - cpu;
            // With the other asleep, nothing keeps this one from going on to the next event.
            let end = if asleep[other] {
                if cpu == ARM9 { system.next_for_arm9().min(limit) } else { next }
            } else {
                next.min(system.now[other] + TURN)
            };
            if cpu == ARM9 {
                run::<ARM9>(&mut self.arm9, system, &mut self.quick, end);
                if system.cart.sending {
                    system.cart_sent(self.arm9.r[15]);
                }
            } else {
                run::<ARM7>(&mut self.arm7, system, &mut self.quick, end);
                if system.cart.sending {
                    system.cart_sent(self.arm7.r[15]);
                }
            }
            if asleep[other] {
                system.now[other] = system.now[other].max(system.now[cpu]);
            }
        }
        let reached = self.reached();
        self.system.run_events(reached);
    }
}

/// Whether the code goes to memory a game's may go to.
pub(crate) fn fits(to: u32, size: u32) -> bool {
    let end = to as u64 + size as u64;
    match to {
        0x0200_0000..0x0280_0000 => end <= 0x0280_0000,
        0x037F_8000..0x0381_0000 => end <= 0x0381_0000,
        _ => size == 0,
    }
}

fn secure_area_ready(code: &[u8]) -> bool {
    let word = |at: usize| u32::from_le_bytes(code[at..at + 4].try_into().unwrap());
    if code.len() < 8 {
        return true;
    }
    // Decrypted, or never encrypted: homebrew leaves the first 2 KB empty.
    matches!((word(0), word(4)), (0xE7FF_DEFF, 0xE7FF_DEFF) | (0, 0))
}

fn start(cpu: &mut Cpu, entry: u32, [user, irq, supervisor]: [u32; 3]) {
    for (mode, sp) in [(Mode::Irq, irq), (Mode::Supervisor, supervisor)] {
        cpu.set_cpsr(mode as u32 | I);
        cpu.r[13] = sp;
        cpu.r[14] = 0;
        cpu.set_spsr(0);
    }
    cpu.set_cpsr(Mode::System as u32 | if entry & 1 != 0 { T } else { 0 });
    cpu.r[13] = user;
    cpu.r[12] = entry;
    cpu.r[14] = entry;
    cpu.r[15] = entry & !1;
}

/// Runs a CPU, or its DMA, until `end`, or until something comes up that the other CPU or an
/// event has to see first.
fn run<const CPU: usize>(cpu: &mut Cpu, system: &mut System, quick: &mut Quick, end: u64) {
    system.stop = false;
    if system.dma_running[CPU] != 0 {
        system.run_dma(CPU, end);
        return;
    }
    system.halted[CPU] = false;
    if system.irq[CPU].line() && cpu.cpsr & I == 0 {
        if CPU == ARM9 {
            cpu.interrupt(&mut Bus9(system));
        } else {
            cpu.interrupt(&mut Bus7(system));
        }
    }
    #[cfg(test)]
    if quick.off {
        let waiting = system.irq[CPU].line();
        loop {
            instructions::<CPU>(cpu, system, end, waiting);
            if system.stop || system.now[CPU] >= end || waiting && cpu.cpsr & I == 0 {
                return;
            }
        }
    }
    if CPU == ARM9 {
        arm9(cpu, system, quick, end);
    } else {
        arm7(cpu, system, quick, end);
    }
}

/// `instructions` of the ARM9, the quick way where there is one.
#[inline(never)]
fn arm9(cpu: &mut Cpu, system: &mut System, quick: &mut Quick, end: u64) {
    let waiting = system.irq[ARM9].line();
    loop {
        if cpu.thumb() {
            instructions::<ARM9>(cpu, system, end, waiting);
            quick.stepped_thumb();
        } else {
            let mut left = Left::Step;
            // Not for less than the rest of a line.
            if quick.ready() && system.now[ARM9] + 8 < end {
                left = quick.run(cpu, system, end, waiting);
                if system.stop || system.now[ARM9] >= end {
                    return;
                }
            }
            if cpu.thumb() {
                continue;
            }
            quick.steps(cpu.pipe[0]);
            if left == Left::Step {
                one::<ARM9>(cpu, system);
            } else {
                instructions::<ARM9>(cpu, system, end, waiting);
                quick.forget();
            }
        }
        if system.stop || system.now[ARM9] >= end || waiting && cpu.cpsr & I == 0 {
            return;
        }
    }
}

/// The same of the ARM7.
fn arm7(cpu: &mut Cpu, system: &mut System, quick: &mut Quick, end: u64) {
    let waiting = system.irq[ARM7].line();
    loop {
        // A run whose end has come before it begins is of one instruction.
        let left = if cpu.thumb() || system.now[ARM7] >= end {
            Left::Elsewhere
        } else {
            let left = quick.run_seven(cpu, system, end, waiting);
            if system.stop || system.now[ARM7] >= end {
                return;
            }
            left
        };
        if left == Left::Step {
            one::<ARM7>(cpu, system);
        } else {
            instructions::<ARM7>(cpu, system, end, waiting);
        }
        if system.stop || system.now[ARM7] >= end || waiting && cpu.cpsr & I == 0 {
            return;
        }
    }
}

/// Runs one instruction in ARM state just as `instructions` does, which `Cpu::step` doesn't where
/// one that may not write r15 does.
#[inline(always)]
fn one<const CPU: usize>(cpu: &mut Cpu, system: &mut System) {
    let held = cpu.held();
    let held = if CPU == ARM9 {
        cpu.step_arm(&mut Bus9(system), held)
    } else {
        cpu.step_arm(&mut Bus7(system), held)
    };
    cpu.put_back(held);
    if cpu.branched() {
        cpu.take_swi();
    }
}

/// Runs instructions until `end`, until the system asks to stop, until interrupts are let in where
/// one was `waiting` at first, or until a branch in ARM code. On its own, so that nothing of the
/// console's rest sits in registers it needs.
#[inline(never)]
fn instructions<const CPU: usize>(cpu: &mut Cpu, system: &mut System, end: u64, waiting: bool) {
    let mut held = cpu.held();
    loop {
        // Only a branch switches states without stopping the run.
        if cpu.thumb() {
            loop {
                held = if CPU == ARM9 {
                    cpu.step_thumb(&mut Bus9(system), held)
                } else {
                    cpu.step_thumb(&mut Bus7(system), held)
                };
                if cpu.branched() {
                    break;
                }
                if system.stop || system.now[CPU] >= end {
                    return cpu.put_back(held);
                }
            }
        } else {
            loop {
                held = if CPU == ARM9 {
                    cpu.step_arm(&mut Bus9(system), held)
                } else {
                    cpu.step_arm(&mut Bus7(system), held)
                };
                if cpu.branched() {
                    break;
                }
                if system.stop || system.now[CPU] >= end || waiting && cpu.cpsr & I == 0 {
                    return cpu.put_back(held);
                }
            }
        }
        // The BIOS runs its calls itself.
        cpu.take_swi();
        if !cpu.thumb() || system.stop || system.now[CPU] >= end || waiting && cpu.cpsr & I == 0 {
            return cpu.put_back(held);
        }
    }
}
