//! Everything but the CPUs: memory, the clock and its events, and interrupts.
//!
//! Time is counted in ticks, the ARM9's cycles: two make one cycle of the bus, the ARM7 and all
//! the other hardware.

use intact_state::snapshot;

use crate::mem::cloned;
use crate::cart::Cart;
use crate::cp15::Cp15;
use crate::dma::Channel;
use crate::engine::Engine;
use crate::geometry::Geometry;
use crate::ipc::Side;
use crate::lcd::{LINE, Lcd};
use crate::maths::Maths;
use crate::mem::{Unit, part};
use crate::painter::Painter;
use crate::raster::Raster;
use crate::rtc::Rtc;
use crate::sound::Sound;
use crate::spi::Spi;
use crate::timer::Timer;
use crate::vram::Vram;
use crate::wifi::Wifi;
use crate::download::Download;

pub const ARM9: usize = 0;
pub const ARM7: usize = 1;

pub const MAIN_SIZE: usize = 0x40_0000;
pub const SHARED_SIZE: usize = 0x8000;
pub const WRAM7_SIZE: usize = 0x1_0000;
pub const ITCM_SIZE: usize = 0x8000;
pub const DTCM_SIZE: usize = 0x4000;
/// The palettes', and the OAM's, of both engines.
pub const VIDEO_SIZE: usize = 0x800;

/// A memory whose size the compiler knows, so that a masked address needs no check.
pub type Ram<const SIZE: usize> = Box<[u8; SIZE]>;

pub fn ram<const SIZE: usize>() -> Ram<SIZE> {
    // Not by way of the stack, which main memory would not fit.
    vec![0; SIZE].try_into().unwrap()
}

/// The bits of IE and IF.
pub mod irq {
    pub const VBLANK: u32 = 1 << 0;
    pub const HBLANK: u32 = 1 << 1;
    pub const VCOUNT: u32 = 1 << 2;
    pub const TIMER: u32 = 1 << 3;
    /// The clock, or the serial unit it is wired to.
    pub const SERIAL: u32 = 1 << 7;
    pub const DMA: u32 = 1 << 8;
    pub const KEYS: u32 = 1 << 12;
    pub const IPC_SYNC: u32 = 1 << 16;
    pub const IPC_SEND_EMPTY: u32 = 1 << 17;
    pub const IPC_RECV: u32 = 1 << 18;
    pub const CART: u32 = 1 << 19;
    pub const GEOMETRY: u32 = 1 << 21;
    pub const LID: u32 = 1 << 22;
    pub const SPI: u32 = 1 << 23;
    pub const WIFI: u32 = 1 << 24;
}

/// One CPU's interrupt registers.
#[derive(Clone, Copy, Debug, Default)]
pub struct Interrupts {
    pub master: bool,
    pub enabled: u32,
    pub requested: u32,
}
snapshot!(Interrupts {
    master: bool,
    enabled: u32,
    requested: u32,
});

impl Interrupts {
    #[inline(always)]
    pub fn waiting(&self) -> bool {
        self.enabled & self.requested != 0
    }

    /// Whether the CPU is asked to take one.
    #[inline(always)]
    pub fn line(&self) -> bool {
        self.master && self.waiting()
    }
}

/// Things that happen at a time of their own; each kind has one time, `NEVER` when it is not
/// to happen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Event {
    Lcd = 0,
    /// The timers', the ARM9's four first.
    Timer = 1,
    CartWord = 9,
    CartSpi = 10,
    Spi = 11,
    DisplayFifo = 12,
    Sound = 13,
    Rtc = 14,
    Geometry = 15,
}
const EVENTS: usize = 16;
pub const NEVER: u64 = u64::MAX;

/// The buttons, a set bit being one held.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Keys(pub u16);

#[cfg(test)]
impl Keys {
    pub const A: Self = Self(1 << 0);
    pub const B: Self = Self(1 << 1);
    pub const SELECT: Self = Self(1 << 2);
    pub const START: Self = Self(1 << 3);
    pub const RIGHT: Self = Self(1 << 4);
    pub const LEFT: Self = Self(1 << 5);
    pub const UP: Self = Self(1 << 6);
    pub const DOWN: Self = Self(1 << 7);
    pub const R: Self = Self(1 << 8);
    pub const L: Self = Self(1 << 9);
    pub const X: Self = Self(1 << 10);
    pub const Y: Self = Self(1 << 11);
}

/// Where shared WRAM at `addr` is for the ARM7, if WRAMCNT gives it any.
#[inline(always)]
pub(crate) fn shared7(control: u8, addr: u32) -> Option<usize> {
    let addr = addr as usize;
    match control {
        0 => None,
        1 => Some(addr & 0x3FFF),
        2 => Some(addr & 0x3FFF | 0x4000),
        _ => Some(addr & 0x7FFF),
    }
}

impl std::ops::BitOr for Keys {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

pub struct System {
    /// Each CPU's own time.
    pub now: [u64; 2],
    events: [u64; EVENTS],
    /// The earliest of `events` and the wireless chip's.
    pub next_event: u64,
    /// Asks for the run of instructions in hand to stop.
    pub stop: bool,
    /// Which CPUs wait for an interrupt.
    pub halted: [bool; 2],
    pub irq: [Interrupts; 2],

    pub main: Ram<MAIN_SIZE>,
    pub shared: Ram<SHARED_SIZE>,
    pub wram7: Ram<WRAM7_SIZE>,
    pub itcm: Ram<ITCM_SIZE>,
    pub dtcm: Ram<DTCM_SIZE>,
    pub palette: Ram<VIDEO_SIZE>,
    pub oam: Ram<VIDEO_SIZE>,
    pub bios9: Vec<u8>,
    pub bios7: Vec<u8>,
    pub vram: Vram,
    pub wram_control: u8,

    pub cp15: Cp15,
    /// The ARM9's opcode fetch before the data access to come: where it was (0 in its own
    /// memories), while that access can overlap it.
    pub(crate) fetched_from: Option<u8>,
    /// When the ARM9's write buffer will be empty.
    pub(crate) buffer_done: u64,
    /// Where the ARM7's opcode fetch in hand is, for the BIOS's read protection.
    pub(crate) pc7: u32,

    pub(crate) dma: [[Channel; 4]; 2],
    /// The channels with a transfer under way, a bit each.
    pub(crate) dma_running: [u8; 2],
    pub(crate) dma_fill: [u32; 4],
    pub(crate) timers: [[Timer; 4]; 2],
    pub(crate) ipc: [Side; 2],
    pub(crate) maths: Maths,
    pub lcd: Lcd,
    pub(crate) cart: Cart,
    pub(crate) spi: Spi,

    pub(crate) keys: Keys,
    /// Whether the lid is.
    pub(crate) closed: bool,
    /// What the C5 lines of each cheat on have counted.
    pub(crate) cheat_counters: Vec<u32>,
    pub(crate) key_control: [u16; 2],
    pub(crate) ext_memory: [u16; 2],
    pub(crate) post_flag: [u8; 2],
    pub(crate) power: [u16; 2],
    pub(crate) bios_protect: u32,
    pub(crate) wifi_wait: u16,
    pub(crate) wifi: Wifi,
    /// In a console without a cartridge, until it has a game.
    pub(crate) download: Option<Download>,
    pub(crate) sound: Sound,
    /// The 2D engines, A and B.
    pub(crate) engines: [Engine; 2],
    pub(crate) geometry: Geometry,
    pub(crate) raster: Raster,
    pub(crate) painter: Painter,
    pub(crate) rtc: Rtc,
}
cloned!(System {
    now, events, next_event, stop, halted, irq, main, shared, wram7, itcm, dtcm, palette, oam,
    bios9, bios7, vram, wram_control, cp15, fetched_from, buffer_done, pc7, dma, dma_running,
    dma_fill, timers, ipc, maths, lcd, cart, spi, keys, closed, cheat_counters, key_control,
    ext_memory, post_flag, power, bios_protect, wifi_wait, wifi, download, sound, engines, geometry,
    raster, painter, rtc,
});
snapshot!(System {
    now: [u64; 2],
    events: [u64; EVENTS],
    next_event: u64,
    halted: [bool; 2],
    irq: [Interrupts; 2],
    main: Ram<MAIN_SIZE>,
    shared: Ram<SHARED_SIZE>,
    wram7: Ram<WRAM7_SIZE>,
    itcm: Ram<ITCM_SIZE>,
    dtcm: Ram<DTCM_SIZE>,
    palette: Ram<VIDEO_SIZE>,
    oam: Ram<VIDEO_SIZE>,
    vram: Vram,
    wram_control: u8,
    cp15: Cp15,
    fetched_from: Option<u8>,
    buffer_done: u64,
    pc7: u32,
    dma: [[Channel; 4]; 2],
    dma_running: [u8; 2],
    dma_fill: [u32; 4],
    timers: [[Timer; 4]; 2],
    ipc: [Side; 2],
    maths: Maths,
    lcd: Lcd,
    cart: Cart,
    spi: Spi,
    key_control: [u16; 2],
    ext_memory: [u16; 2],
    post_flag: [u8; 2],
    power: [u16; 2],
    bios_protect: u32,
    wifi_wait: u16,
    wifi: Wifi,
    download: Option<Download>,
    closed: bool,
    cheat_counters: Vec<u32>,
    sound: Sound,
    engines: [Engine; 2],
    geometry: Geometry,
    raster: Raster,
    rtc: Rtc,
} skip { keys, stop, bios9, bios7, painter });

impl System {
    pub fn new(cart: Cart, firmware: Vec<u8>, bios9: Vec<u8>, bios7: Vec<u8>) -> Self {
        let mut system = Self {
            now: [0; 2],
            events: [NEVER; EVENTS],
            next_event: NEVER,
            stop: false,
            halted: [false; 2],
            irq: Default::default(),
            main: ram(),
            shared: ram(),
            wram7: ram(),
            itcm: ram(),
            dtcm: ram(),
            palette: ram(),
            oam: ram(),
            bios9,
            bios7,
            vram: Vram::new(),
            wram_control: 0,
            cp15: Cp15::new(),
            fetched_from: None,
            buffer_done: 0,
            pc7: 0,
            dma: Default::default(),
            dma_running: [0; 2],
            dma_fill: [0; 4],
            timers: Default::default(),
            ipc: Default::default(),
            maths: Maths::default(),
            lcd: Lcd::new(),
            cart,
            spi: Spi::new(firmware),
            keys: Keys::default(),
            closed: false,
            cheat_counters: Vec::new(),
            key_control: [0; 2],
            ext_memory: [0x6000; 2],
            post_flag: [0; 2],
            power: [0, 1],
            bios_protect: 0,
            wifi_wait: 0,
            wifi: Wifi::new(),
            download: None,
            sound: Sound::new(),
            engines: Default::default(),
            geometry: Geometry::new(),
            raster: Raster::new(),
            painter: Painter::default(),
            rtc: Rtc::new(),
        };
        system.start_lcd();
        system
    }

    /// Whether a state left everything where it can be, so that nothing is looked for outside its
    /// place and time goes on.
    pub(crate) fn sane(&self) -> bool {
        let now = self.now[ARM9].min(self.now[ARM7]);
        let latest = self.now[ARM9].max(self.now[ARM7]);
        let due = |event: Event| self.events[event as usize];
        latest < 1 << 62
            && latest - now < LINE
            && self.next_event == self.next_event()
            && self.next_event >= now.saturating_sub(LINE)
            && due(Event::Lcd) <= now + 2 * LINE
            && self.wram_control <= 3
            && self.ipc.iter().all(Side::sane)
            && self.lcd.sane(latest)
            && self.cp15.sane()
            && self.cart.sane(latest)
            && self.maths.sane(latest)
            && self.buffer_done <= latest + LINE
            && self.timers.iter().flatten().all(|timer| timer.sane(latest))
            && (0..2).all(|cpu| {
                let running = self.dma_running[cpu];
                let channels = self.dma[cpu].iter().enumerate();
                running <= 0xF && channels.into_iter().all(|(n, c)| c.sane(running >> n & 1 != 0))
            })
            && self.spi.sane()
            && self.sound.sane(self.now[ARM7] / 4)
            && self.geometry.sane(latest)
            && self.raster.sane()
            && self.rtc.sane(self.now[ARM7])
            && self.wifi.sane(latest)
            && self.download.as_ref().is_none_or(Download::sane)
    }

    // Events.

    #[inline]
    pub(crate) fn schedule(&mut self, event: usize, at: u64) {
        self.events[event] = at;
        self.next_event = self.next_event();
        // The CPU's run in hand may go past it otherwise.
        self.stop = true;
    }

    /// When the next thing happens: one of `events`, or something of the wireless chip's.
    pub(crate) fn next_event(&self) -> u64 {
        self.events.iter().copied().fold(self.wifi.next, u64::min)
    }

    /// The next event's time without those that change nothing the ARM9 could tell while the ARM7
    /// sleeps: they may come late.
    pub(crate) fn next_for_arm9(&mut self) -> u64 {
        let [lcd, sound] = [Event::Lcd as usize, Event::Sound as usize];
        if self.next_event != self.events[lcd].min(self.events[sound]) {
            return self.next_event;
        }
        let mut events = self.events;
        (events[lcd], events[sound]) = (self.lcd_acts(), self.sound_acts());
        events.into_iter().fold(self.wifi.next, u64::min)
    }

    pub(crate) fn event_time(&self, event: usize) -> u64 {
        self.events[event]
    }

    /// Runs what is due by `now`, the earliest first.
    pub(crate) fn run_events(&mut self, now: u64) {
        while self.next_event <= now {
            let at = self.next_event;
            let Some(event) = self.events.iter().position(|&time| time == at) else {
                self.wifi_event(at);
                self.next_event = self.next_event();
                continue;
            };
            self.events[event] = NEVER;
            self.next_event = self.next_event();
            match event {
                0 => self.lcd_event(at),
                1..=8 => self.timer_event((event - 1) / 4, (event - 1) % 4, at),
                9 => self.cart_event(at),
                10 => self.cart_spi_event(),
                11 => self.spi_event(),
                12 => self.fifo_event(at),
                13 => self.sound_event(at),
                14 => self.rtc_event(at),
                _ => self.geometry_event(at),
            }
        }
    }

    // Interrupts.

    /// Requests an interrupt.
    #[inline]
    pub fn raise(&mut self, cpu: usize, bits: u32) {
        self.irq[cpu].requested |= bits;
        self.stop = true;
    }

    /// Whether a halted CPU goes on.
    pub(crate) fn wakes(&self, cpu: usize) -> bool {
        // The ARM9's own halt hangs while IME is clear.
        self.irq[cpu].waiting() && (cpu == ARM7 || self.irq[cpu].master)
    }

    /// Whether a CPU does nothing till something wakes it.
    pub(crate) fn sleeps(&self, cpu: usize) -> bool {
        self.halted[cpu] && !self.wakes(cpu) && self.dma_running[cpu] == 0
    }

    pub(crate) fn halt(&mut self, cpu: usize) {
        self.halted[cpu] = true;
        self.stop = true;
    }

    /// The CPU running did something the other one may be waiting for: the other gets to run
    /// up to here before this one goes on.
    pub(crate) fn meet(&mut self) {
        self.stop = true;
    }

    pub fn set_keys(&mut self, keys: Keys) {
        self.keys = keys;
        self.check_keys(ARM9);
        self.check_keys(ARM7);
    }

    /// Opening the lid wakes a game that went to sleep when it was closed.
    pub(crate) fn set_closed(&mut self, closed: bool) {
        if self.closed && !closed {
            self.raise(ARM7, irq::LID);
        }
        self.closed = closed;
    }

    pub(crate) fn check_keys(&mut self, cpu: usize) {
        let control = self.key_control[cpu];
        let chosen = control & 0x3FF;
        let held = self.keys.0 & chosen;
        let met = if control & 1 << 15 != 0 {
            held == chosen
        } else {
            held != 0
        };
        if control & 1 << 14 != 0 && met {
            self.raise(cpu, irq::KEYS);
        }
    }

    // Memory as each side of the bus sees it, with no time taken.

    #[inline(always)]
    pub(crate) fn power9(&self, bit: u16) -> bool {
        self.power[ARM9] & 1 << bit != 0
    }

    /// Whether the engine whose palette or OAM `addr` is in has power.
    #[inline(always)]
    fn engine_on(&self, addr: u32) -> bool {
        self.power9(if addr & 0x400 != 0 { 9 } else { 1 })
    }

    /// Where shared WRAM at `addr` is for the ARM9, if it has any.
    #[inline(always)]
    fn shared9(&self, addr: u32) -> Option<usize> {
        let addr = addr as usize;
        match self.wram_control {
            0 => Some(addr & 0x7FFF),
            1 => Some(addr & 0x3FFF | 0x4000),
            2 => Some(addr & 0x3FFF),
            _ => None,
        }
    }

    /// What an empty GBA slot gives.
    fn gba_slot<T: Unit>(&self, cpu: usize, addr: u32) -> T {
        if (self.ext_memory[ARM9] >> 7 & 1) as usize != cpu {
            return T::from_word(0);
        }
        if addr >> 24 >= 0xA {
            return T::from_word(!0);
        }
        // The address lines stay on the bus, ORed with rubbish by the 10-cycle access and
        // gone by the 18-cycle one.
        let halfword = |addr: u32| match self.ext_memory[cpu] >> 2 & 3 {
            0 => addr >> 1 & 0xFFFF | 0xFE08,
            3 => 0xFFFF,
            _ => addr >> 1 & 0xFFFF,
        };
        let word = halfword(addr & !3) | halfword(addr & !3 | 2) << 16;
        part(word, addr)
    }

    /// The ARM9's side of the bus: everything but its TCMs.
    pub(crate) fn read9<T: Unit>(&mut self, addr: u32) -> T {
        match addr >> 24 {
            0x2 => T::get(&self.main[..], addr as usize & (MAIN_SIZE - 1)),
            0x3 => match self.shared9(addr) {
                Some(at) => T::get(&self.shared[..], at),
                None => T::from_word(0),
            },
            0x4 => part(self.io_read9(addr & !3), addr),
            0x5 if self.engine_on(addr) => T::get(&self.palette[..], addr as usize & 0x7FF),
            0x6 => self.vram.read9(addr),
            0x7 if self.engine_on(addr) => T::get(&self.oam[..], addr as usize & 0x7FF),
            0x8..=0xA => self.gba_slot(ARM9, addr),
            0xFF if addr >= 0xFFFF_0000 => {
                let at = addr as usize & 0xFFFF;
                if at < self.bios9.len() {
                    T::get(&self.bios9, at)
                } else {
                    T::from_word(0)
                }
            }
            _ => T::from_word(0),
        }
    }

    pub(crate) fn write9<T: Unit>(&mut self, addr: u32, value: T) {
        match addr >> 24 {
            0x2 => value.put(&mut self.main[..], addr as usize & (MAIN_SIZE - 1)),
            0x3 => {
                if let Some(at) = self.shared9(addr) {
                    value.put(&mut self.shared[..], at);
                }
            }
            0x4 => {
                let (value, mask) = crate::mem::spread(value, addr);
                self.io_write9(addr & !3, value, mask);
            }
            // The video memories have no byte writes.
            0x5..=0x7 if T::SIZE == 1 => {}
            0x5 if self.engine_on(addr) => {
                let changed = value.replace(&mut self.palette[..], addr as usize & 0x7FF);
                self.vram.changes.engines[addr as usize >> 10 & 1] += changed as u64;
            }
            0x6 => self.vram.write9(addr, value),
            0x7 if self.engine_on(addr) => {
                let changed = value.replace(&mut self.oam[..], addr as usize & 0x7FF);
                self.vram.changes.engines[addr as usize >> 10 & 1] += changed as u64;
            }
            _ => {}
        }
    }

    pub(crate) fn read7<T: Unit>(&mut self, addr: u32) -> T {
        match addr >> 24 {
            0x0 => self.bios7(addr),
            0x2 => T::get(&self.main[..], addr as usize & (MAIN_SIZE - 1)),
            0x3 => match shared7(self.wram_control, addr) {
                Some(at) if addr & 0x80_0000 == 0 => T::get(&self.shared[..], at),
                _ => T::get(&self.wram7[..], addr as usize & (WRAM7_SIZE - 1)),
            },
            0x4 if addr & 0x80_0000 != 0 => self.wifi_read(addr),
            0x4 => part(self.io_read7(addr & !3), addr),
            0x6 => self.vram.read7(addr),
            0x8..=0xA => self.gba_slot(ARM7, addr),
            _ => T::from_word(0),
        }
    }

    /// The ARM7's BIOS only shows itself to its own code, and its start, up to BIOSPROT, only
    /// to the code there.
    fn bios7<T: Unit>(&self, addr: u32) -> T {
        if addr >= 0x4000 {
            return T::from_word(0);
        }
        let from = self.pc7;
        if from >= 0x4000 || addr < self.bios_protect && from >= self.bios_protect {
            return T::from_word(!0);
        }
        self.fetch_bios7(addr)
    }

    pub(crate) fn fetch_bios7<T: Unit>(&self, addr: u32) -> T {
        let at = addr as usize;
        if at < self.bios7.len() {
            T::get(&self.bios7, at)
        } else {
            T::from_word(0)
        }
    }

    pub(crate) fn write7<T: Unit>(&mut self, addr: u32, value: T) {
        match addr >> 24 {
            0x2 => value.put(&mut self.main[..], addr as usize & (MAIN_SIZE - 1)),
            0x3 => match shared7(self.wram_control, addr) {
                Some(at) if addr & 0x80_0000 == 0 => value.put(&mut self.shared[..], at),
                _ => value.put(&mut self.wram7[..], addr as usize & (WRAM7_SIZE - 1)),
            },
            0x4 if addr & 0x80_0000 != 0 => self.wifi_write(addr, value),
            0x4 => {
                let (value, mask) = crate::mem::spread(value, addr);
                self.io_write7(addr & !3, value, mask);
            }
            0x6 => self.vram.write7(addr, value),
            _ => {}
        }
    }

    /// Writes for the start, on the ARM9's side.
    pub(crate) fn poke<T: Unit>(&mut self, addr: u32, value: T) {
        value.put(&mut self.main[..], addr as usize & (MAIN_SIZE - 1));
    }
}
