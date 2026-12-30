//! The ARM7's way to memory, and the time it takes.

use intact_arm::bus::{Access, Bus};

use crate::mem::Unit;
use crate::system::{ARM7, MAIN_SIZE, SHARED_SIZE, System, WRAM7_SIZE, shared7};

pub struct Bus7<'a>(pub &'a mut System);

/// Ticks an access takes. An access of main memory that is not sequential takes a cycle more
/// for data than for an opcode.
#[inline(always)]
fn ticks(addr: u32, size: u32, access: Access) -> u64 {
    let word = size == 4;
    match addr >> 24 {
        2 => {
            let first = if access.sequential() {
                1
            } else if access.fetches_code() {
                8
            } else {
                9
            };
            2 * (first + word as u64)
        }
        6 if word => 4,
        8 | 9 => {
            let first = if access.sequential() { 6 } else { 10 };
            2 * (first + if word { 6 } else { 0 })
        }
        0xA => 20,
        _ => 2,
    }
}

/// Whether `addr` is in one of the WRAMs, where nearly all the ARM7's code and data is.
#[inline(always)]
pub(crate) fn near7(addr: u32) -> bool {
    addr >> 24 == 3
}

/// Whether it is in the ARM7's own, whatever WRAMCNT says.
#[inline(always)]
fn own7(addr: u32) -> bool {
    addr >> 23 == 0x0380_0000 >> 23
}

impl System {
    /// What is at an address that is `near7`.
    #[inline(always)]
    pub(crate) fn read_near7<T: Unit>(&self, addr: u32) -> T {
        if !own7(addr) && let Some(at) = shared7(self.wram_control, addr) {
            return T::get(&self.shared[..], at % SHARED_SIZE);
        }
        T::get(&self.wram7[..], addr as usize & (WRAM7_SIZE - 1))
    }

    #[inline(always)]
    fn write_near7<T: Unit>(&mut self, addr: u32, value: T) {
        if !own7(addr) && let Some(at) = shared7(self.wram_control, addr) {
            return value.put(&mut self.shared[..], at % SHARED_SIZE);
        }
        value.put(&mut self.wram7[..], addr as usize & (WRAM7_SIZE - 1));
    }

    #[inline(always)]
    pub(crate) fn load7<T: Unit>(&mut self, addr: u32, access: Access) -> T {
        if near7(addr) {
            self.now[ARM7] += 2;
            return self.read_near7(addr);
        }
        self.now[ARM7] += ticks(addr, T::SIZE, access);
        self.read7(addr)
    }

    #[inline(always)]
    pub(crate) fn store7<T: Unit>(&mut self, addr: u32, value: T, access: Access) {
        if near7(addr) {
            self.now[ARM7] += 2;
            return self.write_near7(addr, value);
        }
        self.now[ARM7] += ticks(addr, T::SIZE, access);
        self.write7(addr, value);
    }

    #[inline(always)]
    fn fetch7<T: Unit>(&mut self, addr: u32, access: Access) -> T {
        self.pc7 = addr;
        if near7(addr) {
            self.now[ARM7] += 2;
            return self.read_near7(addr);
        }
        self.now[ARM7] += ticks(addr, T::SIZE, access);
        match addr >> 24 {
            2 => T::get(&self.main[..], addr as usize & (MAIN_SIZE - 1)),
            0 => self.fetch_bios7(addr),
            _ => self.read7(addr),
        }
    }
}

impl Bus for Bus7<'_> {
    #[inline(always)]
    fn read8(&mut self, addr: u32, access: Access) -> u8 {
        self.0.load7(addr, access)
    }

    #[inline(always)]
    fn read16(&mut self, addr: u32, access: Access) -> u16 {
        self.0.load7(addr, access)
    }

    #[inline(always)]
    fn read32(&mut self, addr: u32, access: Access) -> u32 {
        self.0.load7(addr, access)
    }

    #[inline(always)]
    fn write8(&mut self, addr: u32, value: u8, access: Access) {
        self.0.store7(addr, value, access);
    }

    #[inline(always)]
    fn write16(&mut self, addr: u32, value: u16, access: Access) {
        self.0.store7(addr, value, access);
    }

    #[inline(always)]
    fn write32(&mut self, addr: u32, value: u32, access: Access) {
        self.0.store7(addr, value, access);
    }

    #[inline(always)]
    fn quick_words(
        &mut self,
        addr: u32,
        count: u32,
        extra: u64,
        _write: bool,
    ) -> Option<(&mut [u8], usize)> {
        let last = (addr & !3).wrapping_add(count * 4 - 4);
        let system = &mut *self.0;
        if own7(addr) && own7(last) {
            system.now[ARM7] += 2 * (count as u64 + extra);
            return Some((&mut system.wram7[..], WRAM7_SIZE - 1));
        }
        // All of the shared one, as games leave it once they have started.
        if system.wram_control == 3 && addr >> 23 == 6 && last >> 23 == 6 {
            system.now[ARM7] += 2 * (count as u64 + extra);
            return Some((&mut system.shared[..], SHARED_SIZE - 1));
        }
        None
    }

    #[inline(always)]
    fn fetch16(&mut self, addr: u32, access: Access) -> u16 {
        self.0.fetch7(addr, access)
    }

    #[inline(always)]
    fn fetch32(&mut self, addr: u32, access: Access) -> u32 {
        self.0.fetch7(addr, access)
    }

    #[inline(always)]
    fn idle(&mut self) {
        self.0.now[ARM7] += 2;
    }

    #[inline(always)]
    fn stop_run(&mut self) {
        self.0.stop = true;
    }
}
