//! The timers: four for each CPU, as the GBA's, but for the clock they count.

use intact_state::snapshot;

use crate::system::{Event, NEVER, System, irq};

#[derive(Clone, Debug, Default)]
pub struct Timer {
    reload: u16,
    control: u16,
    /// What it stood at, at `since`: while it runs on the clock, the rest is worked out.
    count: u32,
    since: u64,
}
snapshot!(Timer {
    reload: u16,
    control: u16,
    count: u32,
    since: u64,
});

const ENABLE: u16 = 1 << 7;
const IRQ: u16 = 1 << 6;
const CASCADE: u16 = 1 << 2;

impl Timer {
    /// Whether a state left it as it can be at the tick `now`.
    pub(crate) fn sane(&self, now: u64) -> bool {
        self.since <= now && self.count <= 0xFFFF
    }

    fn shift(&self) -> u32 {
        // Ticks are halves of a cycle.
        [0, 6, 8, 10][self.control as usize & 3] + 1
    }

    fn on_clock(&self) -> bool {
        self.control & (ENABLE | CASCADE) == ENABLE
    }

    fn counted(&self, now: u64) -> u32 {
        if self.on_clock() {
            let more = now.saturating_sub(self.since) >> self.shift();
            self.count.saturating_add(more.min(u32::MAX as u64) as u32)
        } else {
            self.count
        }
    }

    fn overflow_at(&self) -> u64 {
        if self.on_clock() {
            self.since + (((0x1_0000 - self.count) as u64) << self.shift())
        } else {
            NEVER
        }
    }
}

impl System {
    pub(crate) fn timer_read(&self, cpu: usize, n: usize) -> u32 {
        let timer = &self.timers[cpu][n];
        // An overflow due in this very run of instructions has not happened yet.
        let mut count = timer.counted(self.now[cpu]);
        if count > 0xFFFF {
            let period = 0x1_0000 - timer.reload as u32;
            count = timer.reload as u32 + (count - 0x1_0000) % period;
        }
        count | (timer.control as u32) << 16
    }

    pub(crate) fn timer_write(&mut self, cpu: usize, n: usize, value: u32, mask: u32) {
        let now = self.now[cpu];
        let timer = &mut self.timers[cpu][n];
        timer.reload = (timer.reload as u32 & !mask | value & mask) as u16;
        if mask >> 16 == 0 {
            return;
        }
        let was = timer.control;
        let count = timer.counted(now).min(0xFFFF);
        // Timer 0 has nothing before it to count.
        let writable = if n == 0 { 0xC3 } else { 0xC7 };
        crate::mem::merge16(&mut timer.control, value >> 16, mask >> 16, writable);
        if timer.control & ENABLE != 0 {
            timer.count = if was & ENABLE == 0 {
                timer.reload as u32
            } else {
                count
            };
            // A write that changes nothing about the clock keeps what it has of the next count.
            let begun = if timer.on_clock() && (was ^ timer.control) & 0x87 == 0 {
                now.saturating_sub(timer.since) & ((1 << timer.shift()) - 1)
            } else {
                0
            };
            timer.since = now - begun;
        } else {
            timer.count = count;
        }
        let at = timer.overflow_at();
        self.schedule(Event::Timer as usize + cpu * 4 + n, at);
    }

    pub(crate) fn timer_event(&mut self, cpu: usize, n: usize, at: u64) {
        self.overflow(cpu, n, at);
    }

    fn overflow(&mut self, cpu: usize, n: usize, at: u64) {
        let timer = &mut self.timers[cpu][n];
        timer.count = timer.reload as u32;
        timer.since = at;
        let next = timer.overflow_at();
        if timer.control & IRQ != 0 {
            self.raise(cpu, irq::TIMER << n);
        }
        self.schedule(Event::Timer as usize + cpu * 4 + n, next);
        if n < 3 {
            let cascaded = &mut self.timers[cpu][n + 1];
            if cascaded.control & (ENABLE | CASCADE) == ENABLE | CASCADE {
                cascaded.count += 1;
                if cascaded.count > 0xFFFF {
                    self.overflow(cpu, n + 1, at);
                }
            }
        }
    }
}
