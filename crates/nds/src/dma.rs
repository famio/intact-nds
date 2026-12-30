//! The DMA channels, four for each CPU. While one runs, its CPU waits.

use intact_state::snapshot;

use crate::geometry::BURST;
use crate::system::{ARM7, ARM9, MAIN_SIZE, System, irq};

/// What a transfer starts on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    Now,
    VBlank,
    HBlank,
    Display,
    /// The main memory display's FIFO asks for more.
    DisplayFifo,
    Cart,
    GbaSlot,
    Geometry,
}

#[derive(Clone, Debug, Default)]
pub struct Channel {
    source: u32,
    dest: u32,
    /// The word count and the control bits.
    control: u32,
    /// Where the transfer has got to.
    from: u32,
    to: u32,
    left: u32,
    /// Whether the next access follows on from the last.
    sequential: bool,
    /// Words moved since the geometry engine's FIFO last asked.
    moved: u32,
}
snapshot!(Channel {
    source: u32,
    dest: u32,
    control: u32,
    from: u32,
    to: u32,
    left: u32,
    sequential: bool,
    moved: u32,
});

const ENABLE: u32 = 1 << 31;
const IRQ: u32 = 1 << 30;
const WORDS: u32 = 1 << 26;
const REPEAT: u32 = 1 << 25;

impl Channel {
    /// Whether a state left it as it can be, `running` or not.
    pub(crate) fn sane(&self, running: bool) -> bool {
        // One that waits goes on with what is left as soon as it is asked to.
        let on = running || self.control & ENABLE != 0;
        self.left <= 0x20_0000 && (self.left > 0 || !on) && self.moved < BURST
    }

    fn when(&self, cpu: usize) -> When {
        if cpu == ARM9 {
            match self.control >> 27 & 7 {
                0 => When::Now,
                1 => When::VBlank,
                2 => When::HBlank,
                3 => When::Display,
                4 => When::DisplayFifo,
                5 => When::Cart,
                6 => When::GbaSlot,
                _ => When::Geometry,
            }
        } else {
            match self.control >> 28 & 3 {
                0 => When::Now,
                1 => When::VBlank,
                2 => When::Cart,
                _ => When::GbaSlot,
            }
        }
    }

    fn count(&self, cpu: usize, n: usize) -> u32 {
        let most = match (cpu, n) {
            (ARM9, _) => 0x20_0000,
            (_, 3) => 0x1_0000,
            _ => 0x4000,
        };
        match self.control & (most - 1) {
            0 => most,
            count => count,
        }
    }
}

/// How far an address moves, for its two control bits.
fn step(control: u32, size: u32) -> u32 {
    match control & 3 {
        1 => size.wrapping_neg(),
        2 => 0,
        _ => size,
    }
}

/// Bus cycles an access takes: to main memory, video memory or anything else.
fn cycles(addr: u32, words: bool, sequential: bool) -> u64 {
    match addr >> 24 {
        2 => match (sequential, words) {
            (true, true) => 2,
            (true, false) => 1,
            (false, true) => 9,
            (false, false) => 8,
        },
        5 | 6 if words => 2,
        8 | 9 if words => 16,
        8..=0xA => 10,
        _ => 1,
    }
}

#[cfg(test)]
thread_local! {
    /// Leaves all to the usual way.
    pub static ONE_BY_ONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl System {
    pub(crate) fn dma_read(&self, cpu: usize, n: usize, register: u32) -> u32 {
        let channel = &self.dma[cpu][n];
        match register {
            0 => channel.source,
            1 => channel.dest,
            _ => channel.control,
        }
    }

    pub(crate) fn dma_write(&mut self, cpu: usize, n: usize, register: u32, value: u32, mask: u32) {
        let now = self.now[cpu];
        let channel = &mut self.dma[cpu][n];
        match register {
            0 => return crate::mem::merge(&mut channel.source, value & 0x0FFF_FFFF, mask),
            1 => return crate::mem::merge(&mut channel.dest, value & 0x0FFF_FFFF, mask),
            _ => {}
        }
        let was = channel.control;
        crate::mem::merge(&mut channel.control, value, mask);
        if cpu == ARM7 {
            channel.control &= if n == 3 { 0xF7E0_FFFF } else { 0xF7E0_3FFF };
        }
        if (was ^ channel.control) & ENABLE != 0 && channel.when(cpu) == When::DisplayFifo {
            // What was asked of the transfer before is not for the next.
            self.lcd.fifo.forget();
        }
        if channel.control & ENABLE == 0 {
            self.dma_running[cpu] &= !(1 << n);
            return;
        }
        if was & ENABLE != 0 {
            return;
        }
        let align = if channel.control & WORDS != 0 { !3 } else { !1 };
        channel.from = channel.source & align;
        channel.to = channel.dest & align;
        channel.left = channel.count(cpu, n);
        match channel.when(cpu) {
            // Two cycles go by before it starts.
            When::Now => self.start_dma(cpu, n, now + 4),
            When::Geometry => {
                self.dma[cpu][n].moved = 0;
                self.feed_geometry();
            }
            When::Cart if self.cart_ready(cpu) => self.start_dma(cpu, n, now + 4),
            _ => {}
        }
    }

    fn start_dma(&mut self, cpu: usize, n: usize, at: u64) {
        self.dma[cpu][n].sequential = false;
        if self.dma_running[cpu] == 0 {
            self.now[cpu] = self.now[cpu].max(at);
        }
        self.dma_running[cpu] |= 1 << n;
        self.stop = true;
    }

    /// Starts the channels that wait for `when`.
    pub(crate) fn trigger_dma(&mut self, cpu: usize, when: When, at: u64) {
        for n in 0..4 {
            let channel = &self.dma[cpu][n];
            if channel.control & ENABLE != 0
                && channel.when(cpu) == when
                && self.dma_running[cpu] & 1 << n == 0
            {
                self.start_dma(cpu, n, at);
            }
        }
    }

    /// The ARM9's channels that are on for `when`, a bit each.
    pub(crate) fn dma_waiting(&self, when: When) -> u8 {
        (0..4)
            .filter(|&n| {
                let channel = &self.dma[ARM9][n];
                channel.control & ENABLE != 0 && channel.when(ARM9) == when
            })
            .fold(0, |all, n| all | 1 << n)
    }

    /// How much the lowest of `channels` moves at a time.
    pub(crate) fn dma_count(&self, channels: u8) -> u32 {
        let n = channels.trailing_zeros() as usize;
        self.dma[ARM9][n].count(ARM9, n)
    }

    pub(crate) fn stop_display_dma(&mut self) {
        for n in 0..4 {
            let channel = &mut self.dma[ARM9][n];
            if channel.when(ARM9) == When::Display {
                channel.control &= !ENABLE;
            }
        }
    }

    /// Goes on with the running transfers until `end`; the lowest channel goes first.
    pub(crate) fn run_dma(&mut self, cpu: usize, end: u64) {
        while self.dma_running[cpu] != 0
            && self.now[cpu] < end.min(self.next_event)
            && !(cpu == ARM9 && self.geometry.stalled)
        {
            let n = self.dma_running[cpu].trailing_zeros() as usize;
            if cpu == ARM9 && self.feeds_geometry(n) {
                self.feed_words(n, end);
                continue;
            }
            let channel = &mut self.dma[cpu][n];
            let (from, to, control) = (channel.from, channel.to, channel.control);
            let words = control & WORDS != 0;
            let size = if words { 4 } else { 2 };
            channel.from = from.wrapping_add(step(control >> 23, size));
            channel.to = to.wrapping_add(step(control >> 21, size));
            // Within main memory, each access breaks the other's row.
            let sequential = channel.sequential && !(from >> 24 == 2 && to >> 24 == 2);
            channel.sequential = true;
            channel.left -= 1;
            let last = channel.left == 0;
            let taken = cycles(from, words, sequential) + cycles(to, words, sequential);
            self.now[cpu] += taken * 2;
            match (cpu, words) {
                (ARM9, true) => {
                    let value: u32 = self.read9(from);
                    self.write9(to, value);
                }
                (ARM9, false) => {
                    let value: u16 = self.read9(from);
                    self.write9(to, value);
                }
                (_, true) => {
                    let value: u32 = self.read7(from);
                    self.write7(to, value);
                }
                (_, false) => {
                    let value: u16 = self.read7(from);
                    self.write7(to, value);
                }
            }
            if last {
                self.end_dma(cpu, n);
            } else if control >> 27 & 7 == 5 && cpu == ARM9
                || control >> 28 & 3 == 2 && cpu == ARM7
            {
                // A cartridge transfer moves a word each time one is there.
                if !self.cart_ready(cpu) {
                    self.dma_running[cpu] &= !(1 << n);
                }
            } else if cpu == ARM9 && control >> 27 & 7 == 7 {
                let channel = &mut self.dma[cpu][n];
                channel.moved += 1;
                if channel.moved == BURST {
                    channel.moved = 0;
                    if !self.geometry_wants() {
                        self.dma_running[cpu] &= !(1 << n);
                        self.feed_geometry();
                    }
                }
            }
        }
    }

    /// Whether the channel brings lists of commands from main memory, as most games have them.
    fn feeds_geometry(&self, n: usize) -> bool {
        #[cfg(test)]
        if ONE_BY_ONE.get() {
            return false;
        }
        let Channel { from, to, control, sequential, .. } = self.dma[ARM9][n];
        // Words, on and on from main memory to the one place.
        control >> 26 & 0xF == 0xF
            && control >> 21 & 0xF == 0b0010
            && sequential
            && from >> 24 == 2
            && to & !0x3F == 0x0400_0400
            && self.power9(3)
    }

    /// Goes on with such a one while it runs, till `end` at the latest.
    fn feed_words(&mut self, n: usize, end: u64) {
        while self.dma_running[ARM9].trailing_zeros() == n as u32
            && self.now[ARM9] < end.min(self.next_event)
            && !self.geometry.stalled
        {
            let Channel { from, left, moved, .. } = self.dma[ARM9][n];
            if from >> 24 != 2 {
                return;
            }
            const APART: u64 = (2 + 1) * 2;
            // A channel turned to words while it is on may be between two.
            let at = from as usize & (MAIN_SIZE - 1) & !3;
            let time = (end.min(self.next_event) - self.now[ARM9]).div_ceil(APART);
            let most = left.min(BURST.saturating_sub(moved)).max(1);
            let count = time.min(most as u64).min((MAIN_SIZE - at) as u64 / 4);
            let count = self.geometry_words(at, count as usize, APART) as u32;
            let channel = &mut self.dma[ARM9][n];
            channel.from += count * 4;
            channel.left -= count;
            channel.moved += count;
            let last = channel.left == 0;
            let burst = channel.moved == BURST && !last;
            if last {
                self.dma[ARM9][n].moved -= 1;
                self.end_dma(ARM9, n);
            } else if burst {
                self.dma[ARM9][n].moved = 0;
                if !self.geometry_wants() {
                    self.dma_running[ARM9] &= !(1 << n);
                    // Which may start it again, but not in the middle of a row.
                    self.feed_geometry();
                    return;
                }
            }
        }
    }

    fn end_dma(&mut self, cpu: usize, n: usize) {
        self.dma_running[cpu] &= !(1 << n);
        let channel = &mut self.dma[cpu][n];
        let when = channel.when(cpu);
        if channel.control & REPEAT != 0 && when != When::Now && when != When::Geometry {
            channel.left = channel.count(cpu, n);
            if channel.control >> 21 & 3 == 3 {
                let align = if channel.control & WORDS != 0 { !3 } else { !1 };
                channel.to = channel.dest & align;
            }
        } else {
            channel.control &= !ENABLE;
        }
        let control = channel.control;
        if control & IRQ != 0 {
            self.raise(cpu, irq::DMA << n);
        }
        if when == When::Cart && control & ENABLE != 0 && self.cart_ready(cpu) {
            let now = self.now[cpu];
            self.start_dma(cpu, n, now);
        }
        if when == When::DisplayFifo && control & ENABLE != 0 && self.lcd.fifo.owed > 0 {
            self.lcd.fifo.owed -= 1;
            let now = self.now[cpu];
            self.start_dma(cpu, n, now);
        }
        self.stop = true;
    }
}
