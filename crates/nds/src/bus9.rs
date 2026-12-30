//! The ARM9's way to memory, and the time it takes, after GBATEK's tables of memory timings.
//!
//! The ARM9 fetches and moves data at once where the two are in different places: the first
//! data access after an opcode fetch takes less time then.

use intact_arm::bus::{Access, Bus};

use crate::cp15::{BUFFERED, CODE_CACHED, DATA_CACHED, Request};
use crate::mem::Unit;
use crate::system::{ARM9, DTCM_SIZE, ITCM_SIZE, MAIN_SIZE, System};

pub struct Bus9<'a>(pub &'a mut System);

/// Ticks to fill a cache line from main memory, and from the BIOS.
pub const FILL_MAIN: u64 = 46;
const FILL_BIOS: u64 = 22;
/// Ticks of writes the write buffer holds before the CPU has to wait: 16 words to main memory.
const BUFFER: u64 = 64;

/// Ticks a 32-bit opcode fetch takes; it is never sequential.
fn code_ticks(addr: u32) -> u64 {
    match addr >> 24 {
        2 => 18,
        5 | 6 => 10,
        8 | 9 => 38,
        _ => 8,
    }
}

/// Ticks a data access takes.
fn data_ticks(addr: u32, size: u32, sequential: bool) -> u64 {
    let word = size == 4;
    match (addr >> 24, sequential) {
        (2, false) => 18 + if word { 2 } else { 0 },
        (2, true) => 2 + if word { 2 } else { 0 },
        (5 | 6, false) => 8 + if word { 2 } else { 0 },
        (5 | 6, true) => 2 + if word { 2 } else { 0 },
        (8 | 9, false) => 26 + if word { 12 } else { 0 },
        (8 | 9, true) => 12 + if word { 12 } else { 0 },
        (0xA, _) => 26,
        (_, false) => 8,
        (_, true) => 2,
    }
}

impl System {
    /// An access of the ARM9's own memories: 1 tick, none when it overlaps the fetch.
    #[inline(always)]
    fn inside9(&mut self) {
        if self.fetched_from.take().is_none() {
            self.now[ARM9] += 1;
        }
    }

    /// The time of an access on the bus. The write buffer empties first.
    #[inline(always)]
    fn outside9(&mut self, addr: u32, ticks: u64) {
        let mut now = self.now[ARM9];
        match self.fetched_from.take() {
            // The fetch's own tick is there to begin in.
            Some(0) => now -= 1,
            Some(region) if region != (addr >> 24) as u8 => now -= 4,
            _ => {}
        }
        // The bus runs at half the CPU's clock.
        self.now[ARM9] = now.max(self.buffer_done).next_multiple_of(2) + ticks;
    }

    /// A write the write buffer takes.
    #[inline(always)]
    fn buffered9(&mut self, ticks: u64) {
        self.inside9();
        self.into_buffer(ticks);
    }

    /// Something that takes `ticks` to write goes into the write buffer, which has to have room.
    #[inline(always)]
    fn into_buffer(&mut self, ticks: u64) {
        let now = self.now[ARM9];
        self.buffer_done = self.buffer_done.max(now) + ticks;
        if self.buffer_done > now + BUFFER {
            self.now[ARM9] = self.buffer_done - BUFFER;
        }
    }

    #[inline(always)]
    fn data_attributes(&self, addr: u32) -> u8 {
        match addr >> 24 {
            2 => self.cp15.main_attributes(addr),
            0xFF => self.cp15.bios,
            _ => 0,
        }
    }

    #[inline(always)]
    pub(crate) fn load9<T: Unit>(&mut self, addr: u32, access: Access) -> T {
        let tcm = self.cp15.reads;
        if addr & tcm.dtcm_mask == tcm.dtcm_base && addr >= tcm.itcm_end {
            self.inside9();
            return T::get(&self.dtcm[..], addr as usize & (DTCM_SIZE - 1));
        }
        if addr < tcm.itcm_end {
            // Never at once with a fetch.
            self.fetched_from = None;
            self.now[ARM9] += 1;
            return T::get(&self.itcm[..], addr as usize & (ITCM_SIZE - 1));
        }
        if self.data_attributes(addr) & DATA_CACHED != 0 {
            if self.cp15.data.has(addr) {
                self.inside9();
            } else {
                self.fill9(addr);
            }
            if addr >> 24 == 2 {
                return T::get(&self.main[..], addr as usize & (MAIN_SIZE - 1));
            }
        } else {
            self.outside9(addr, data_ticks(addr, T::SIZE, access.sequential()));
        }
        self.read9(addr)
    }

    #[inline(never)]
    fn fill9(&mut self, addr: u32) {
        let ticks = if addr >> 24 == 2 {
            FILL_MAIN
        } else {
            FILL_BIOS
        };
        self.outside9(addr, ticks);
        if self.cp15.data.miss(addr) {
            self.write_line_back();
        }
    }

    /// The eight words of a changed line go out through the write buffer.
    fn write_line_back(&mut self) {
        self.into_buffer(18 + 15 * 2);
    }

    #[inline(always)]
    pub(crate) fn store9<T: Unit>(&mut self, addr: u32, value: T, access: Access) {
        let tcm = self.cp15.writes;
        if addr < tcm.itcm_end {
            self.fetched_from = None;
            self.now[ARM9] += 1;
            return value.put(&mut self.itcm[..], addr as usize & (ITCM_SIZE - 1));
        }
        if addr & tcm.dtcm_mask == tcm.dtcm_base {
            self.inside9();
            return value.put(&mut self.dtcm[..], addr as usize & (DTCM_SIZE - 1));
        }
        let ticks = data_ticks(addr, T::SIZE, access.sequential());
        let attributes = self.data_attributes(addr);
        let back = attributes & BUFFERED != 0;
        if attributes & DATA_CACHED != 0 && self.cp15.data.write(addr, back) && back {
            self.inside9();
        } else if attributes & (DATA_CACHED | BUFFERED) != 0 {
            self.buffered9(ticks);
        } else {
            self.outside9(addr, ticks);
        }
        if addr >> 24 == 2 {
            return value.put(&mut self.main[..], addr as usize & (MAIN_SIZE - 1));
        }
        self.write9(addr, value);
    }

    /// `Bus::quick_words`: in the DTCM, and in main memory where the cache has every line.
    #[inline(always)]
    pub(crate) fn words9(&mut self, addr: u32, count: u32, write: bool) -> Option<(&mut [u8], usize)> {
        let (addr, last) = (addr & !3, (addr & !3).wrapping_add(count * 4 - 4));
        let tcm = if write {
            self.cp15.writes
        } else {
            self.cp15.reads
        };
        let own = |addr: u32| addr >= tcm.itcm_end && addr & tcm.dtcm_mask == tcm.dtcm_base;
        if addr > last || addr < tcm.itcm_end {
            return None;
        }
        let ticks = count as u64 - self.fetched_from.is_some() as u64;
        if own(addr) && own(last) {
            self.fetched_from = None;
            self.now[ARM9] += ticks;
            return Some((&mut self.dtcm[..], DTCM_SIZE - 1));
        }
        if own(addr) || own(last) || addr >> 24 != 2 || last >> 24 != 2 {
            return None;
        }
        let needed = DATA_CACHED | if write { BUFFERED } else { 0 };
        let attributes = self.cp15.main_attributes(addr) & self.cp15.main_attributes(last);
        if attributes & needed != needed {
            return None;
        }
        let mut line = addr & !31;
        while line <= last {
            // A line marked changed here is marked again when the words go one by one.
            if !self.cp15.data.write(line, write) {
                return None;
            }
            line += 32;
        }
        self.fetched_from = None;
        self.now[ARM9] += ticks;
        Some((&mut self.main[..], MAIN_SIZE - 1))
    }

    /// The time of an opcode fetch: all are of 32 bits.
    #[inline(always)]
    pub(crate) fn fetch_time(&mut self, addr: u32) {
        let attributes = self.data_attributes(addr);
        if attributes & CODE_CACHED != 0 {
            self.fetched_from = Some(0);
            if addr & !31 == self.cp15.code_line {
                self.now[ARM9] += 1;
                return;
            }
            self.cp15.code_line = addr & !31;
            if self.cp15.code.has(addr) {
                self.now[ARM9] += 1;
            } else {
                self.cp15.code.miss(addr);
                let ticks = if addr >> 24 == 2 {
                    FILL_MAIN
                } else {
                    FILL_BIOS
                };
                self.now[ARM9] = self.now[ARM9].next_multiple_of(2) + ticks;
            }
        } else {
            self.now[ARM9] = self.now[ARM9].next_multiple_of(2) + code_ticks(addr);
            self.fetched_from = Some((addr >> 24) as u8);
        }
    }
}

impl Bus for Bus9<'_> {
    #[inline(always)]
    fn v5(&self) -> bool {
        true
    }

    #[inline(always)]
    fn vectors(&self) -> u32 {
        self.0.cp15.vectors()
    }

    #[inline(always)]
    fn loads_switch(&self) -> bool {
        self.0.cp15.loads_switch()
    }

    #[inline(always)]
    fn loading_many(&mut self) {
        // Code in the ARM9's own memories has a bus to itself all the same.
        if self.0.fetched_from != Some(0) {
            self.0.fetched_from = None;
        }
    }

    fn read_cp15(&mut self, op: u32) -> Option<u32> {
        self.0.cp15.read(op)
    }

    fn write_cp15(&mut self, op: u32, value: u32) -> bool {
        let system = &mut *self.0;
        match system.cp15.write(op, value) {
            Request::None => {}
            Request::Halt => system.halt(ARM9),
            Request::DrainBuffer => {
                system.now[ARM9] = system.now[ARM9].max(system.buffer_done);
            }
            Request::WriteBack => system.write_line_back(),
            Request::Unknown => return false,
        }
        true
    }

    #[inline(always)]
    fn read8(&mut self, addr: u32, access: Access) -> u8 {
        self.0.load9(addr, access)
    }

    #[inline(always)]
    fn read16(&mut self, addr: u32, access: Access) -> u16 {
        self.0.load9(addr, access)
    }

    #[inline(always)]
    fn read32(&mut self, addr: u32, access: Access) -> u32 {
        self.0.load9(addr, access)
    }

    #[inline(always)]
    fn write8(&mut self, addr: u32, value: u8, access: Access) {
        self.0.store9(addr, value, access);
    }

    #[inline(always)]
    fn write16(&mut self, addr: u32, value: u16, access: Access) {
        self.0.store9(addr, value, access);
    }

    #[inline(always)]
    fn write32(&mut self, addr: u32, value: u32, access: Access) {
        self.0.store9(addr, value, access);
    }

    #[inline(always)]
    fn quick_words(
        &mut self,
        addr: u32,
        count: u32,
        // Nothing: the ARM9 has no internal cycle after a load.
        _extra: u64,
        write: bool,
    ) -> Option<(&mut [u8], usize)> {
        self.0.words9(addr, count, write)
    }

    #[inline(always)]
    fn fetch32(&mut self, addr: u32, _access: Access) -> u32 {
        let system = &mut *self.0;
        // The line of the last cached opcode, which the ITCM cannot be over.
        if addr & !31 == system.cp15.code_line && addr >> 24 == 2 {
            system.now[ARM9] += 1;
            system.fetched_from = Some(0);
            return u32::get(&system.main[..], addr as usize & (MAIN_SIZE - 1));
        }
        if addr < system.cp15.reads.itcm_end {
            system.now[ARM9] += 1;
            system.fetched_from = Some(0);
            return u32::get(&system.itcm[..], addr as usize & (ITCM_SIZE - 1));
        }
        system.fetch_time(addr);
        if addr >> 24 == 2 {
            return u32::get(&system.main[..], addr as usize & (MAIN_SIZE - 1));
        }
        system.read9(addr)
    }

    #[inline(always)]
    fn fetch16(&mut self, addr: u32, access: Access) -> u16 {
        let system = &mut *self.0;
        // The line of the last cached opcode, which the ITCM cannot be over.
        if addr & !31 == system.cp15.code_line && addr >> 24 == 2 {
            system.now[ARM9] += 1;
            system.fetched_from = Some(0);
            return u16::get(&system.main[..], addr as usize & (MAIN_SIZE - 1));
        }
        if addr < system.cp15.reads.itcm_end {
            system.now[ARM9] += 1;
            system.fetched_from = Some(0);
            return u16::get(&system.itcm[..], addr as usize & (ITCM_SIZE - 1));
        }
        if addr & 2 != 0 && access.sequential() {
            // It came with the halfword before it.
            system.now[ARM9] += 1;
            system.fetched_from = Some(0);
        } else {
            system.fetch_time(addr);
        }
        if addr >> 24 == 2 {
            return u16::get(&system.main[..], addr as usize & (MAIN_SIZE - 1));
        }
        system.read9(addr)
    }

    #[inline(always)]
    fn idle(&mut self) {
        self.0.now[ARM9] += 1;
    }

    #[inline(always)]
    fn stop_run(&mut self) {
        self.0.stop = true;
    }
}
