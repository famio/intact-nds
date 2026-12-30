//! The ARM9's quick way: ARM code in the ITCM and in cached main memory, where games spend nearly
//! all its time, run from instructions decoded beforehand. Everything it does `Cpu::step` does the
//! same, cycle for cycle; what it leaves to `step` (Thumb code, an instruction it doesn't know, the
//! last few before a run ends) it stops short of, with the CPU and the bus as `step` would have
//! left them.
//!
//! Code may change at any time, and nobody tells: it is decoded in lines of 32 bytes, the caches'
//! own, and each line is compared with memory whenever it is entered. Within one, only the code
//! itself could change what is ahead, and a store near it is left to `step`.
//!
//! Each kind of instruction has a function of its own, which ends by calling that of the next: a
//! row of them runs on until one says why it stops. The calls are the last thing each function
//! does, which an optimised build turns into jumps. Nothing depends on that: a row goes on for
//! `AT_ONCE` at most. A build that isn't optimised returns after each instruction instead.

mod arm;
mod decode;
mod seven;

use intact_arm::cpu::{self, Cpu};

use crate::system::System;
use decode::Code;

/// The most ticks run before all the functions have returned: were every call to take some of
/// the stack, there is room for as many as fit in this. On the web every call does, of a stack that
/// may be small; and the tests' programs seldom go on for long.
const AT_ONCE: u64 = match () {
    _ if cfg!(test) => 160,
    _ if cfg!(target_arch = "wasm32") => 512,
    _ => 4096,
};

/// Whether each instruction's function returns, for the next to be called.
const RETURNS: bool = cfg!(debug_assertions);

/// Registers as an instruction's function has them: as long as a register's number in a byte can
/// go, so that none is looked at twice.
type Registers = [u32; 256];

/// What the quick way keeps between runs. None of it is part of the console's state.
#[derive(Default)]
pub struct Quick {
    /// Made at the first run.
    code: Option<Box<Code>>,
    /// The same for the ARM7.
    seven: Option<Box<seven::Code>>,
    unsettled: Unsettled,
    /// Has the console do without.
    #[cfg(test)]
    pub off: bool,
}

/// Which registers come late for the ARM9's next instruction, which `Cpu` doesn't tell.
#[derive(Clone, Copy)]
struct Unsettled {
    /// How many instructions `step` has to run before none can be late from those before.
    steps: u8,
    /// With none to run, the late ones: a register's bit, and that 16 above it too for one that
    /// comes a tick later still.
    late: u32,
}

impl Default for Unsettled {
    fn default() -> Self {
        Self { steps: 2, late: 0 }
    }
}

impl Clone for Quick {
    fn clone(&self) -> Self {
        Self {
            unsettled: self.unsettled,
            #[cfg(test)]
            off: self.off,
            ..Self::default()
        }
    }

    fn clone_from(&mut self, other: &Self) {
        self.unsettled = other.unsettled;
    }
}

/// Why the quick way stopped.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Left {
    /// The next instruction is for `Cpu::step`.
    Step,
    /// And so is all code here.
    Elsewhere,
}

impl Quick {
    /// Takes over what another console, which stops here, has decoded.
    pub fn inherit(&mut self, old: &mut Self) {
        (self.code, self.seven) = (old.code.take(), old.seven.take());
    }

    /// The CPU is another one from now on.
    pub fn forget(&mut self) {
        self.unsettled = Unsettled::default();
    }

    /// Runs the ARM7's code until something is for `Cpu::step` or the run to `end` is over;
    /// `waiting` is whether an interrupt was as that began, which then lets it in no further.
    #[inline(always)]
    pub fn run_seven(&mut self, cpu: &mut Cpu, system: &mut System, end: u64, waiting: bool) -> Left {
        seven::run(&mut self.seven, cpu, system, end, waiting)
    }

    /// Whether `run` can take over.
    #[inline(always)]
    pub fn ready(&self) -> bool {
        self.unsettled.steps == 0
    }

    /// Notes that `step` is about to run `op`, in ARM state.
    #[inline(always)]
    pub fn steps(&mut self, op: u32) {
        let load = op & 1 << 20 != 0;
        let late = match op >> 25 & 7 {
            0 if op & 0x90 == 0x90 => 2,
            // Multiplies of halfwords and sums that saturate, among the PSR moves.
            0 if op & 0x0190_0000 == 0x0100_0000 => 1,
            2 | 3 if load => 1 + (op >> 22 & 1) as u8,
            4 if load => 1,
            6 | 7 => 1,
            _ => 0,
        };
        let Unsettled { steps, late: known } = self.unsettled;
        let before = steps.max((known != 0) as u8 + (known >> 16 != 0) as u8);
        self.unsettled = Unsettled { steps: late.max(before.saturating_sub(1)), late: 0 };
    }

    /// Notes that `step` ran Thumb code.
    #[inline(always)]
    pub fn stepped_thumb(&mut self) {
        self.unsettled = Unsettled::default();
    }
}

/// The condition flags, each kept as whatever last decided it.
#[derive(Clone, Copy)]
struct Flags {
    /// Bit 31 is N.
    n: u32,
    /// 0 when Z is set.
    z: u32,
    /// 0 or 1.
    c: u32,
    /// Bit 31 is V.
    v: u32,
}

impl Flags {
    #[inline(always)]
    fn of(cpsr: u32) -> Self {
        Self {
            n: cpsr,
            z: !cpsr & cpu::Z,
            c: cpsr >> 29 & 1,
            v: cpsr << 3,
        }
    }

    #[inline(always)]
    fn put(&self, cpsr: u32) -> u32 {
        cpsr & 0x0FFF_FFFF
            | self.n & cpu::N
            | ((self.z == 0) as u32) << 30
            | self.c << 29
            | self.v >> 31 << 28
    }

    #[inline(always)]
    fn nz(&mut self, value: u32) {
        self.n = value;
        self.z = value;
    }

    #[inline(always)]
    fn add(&mut self, a: u32, b: u32) -> u32 {
        let (result, carry) = a.overflowing_add(b);
        self.nz(result);
        self.c = carry as u32;
        self.v = !(a ^ b) & (a ^ result);
        result
    }

    #[inline(always)]
    fn sub(&mut self, a: u32, b: u32) -> u32 {
        let result = a.wrapping_sub(b);
        self.nz(result);
        self.c = (a >= b) as u32;
        self.v = (a ^ b) & (a ^ result);
        result
    }

    #[inline(always)]
    fn adc(&mut self, a: u32, b: u32) -> u32 {
        let wide = a as u64 + b as u64 + self.c as u64;
        let result = wide as u32;
        self.nz(result);
        self.c = (wide >> 32) as u32;
        self.v = !(a ^ b) & (a ^ result);
        result
    }

    /// Whether any condition passes, `ALWAYS` too, with nothing to be guessed on the way.
    #[inline(always)]
    fn pass(&self, cond: u8) -> bool {
        /// For each, a bit for each of NZCV.
        const PASS: [u16; 16] = [
            0xF0F0, 0x0F0F, 0xCCCC, 0x3333, 0xFF00, 0x00FF, 0xAAAA, 0x5555, 0x0C0C, 0xF3F3, 0xAA55,
            0x55AA, 0x0A05, 0xF5FA, 0xFFFF, 0,
        ];
        let nzcv = self.n >> 31 << 3 | ((self.z == 0) as u32) << 2 | self.c << 1 | self.v >> 31;
        PASS[cond as usize & 15] >> nzcv & 1 != 0
    }

    /// Whether a condition passes, numbered as in the instruction, up to 13.
    #[inline(always)]
    fn passes(&self, cond: u32) -> bool {
        let less = ((self.n ^ self.v) as i32) < 0;
        let on = match cond >> 1 {
            0 => self.z == 0,
            1 => self.c != 0,
            2 => (self.n as i32) < 0,
            3 => (self.v as i32) < 0,
            4 => self.c != 0 && self.z != 0,
            5 => !less,
            _ => self.z != 0 && !less,
        };
        on != (cond & 1 != 0)
    }
}

/// A shift by a register's low byte, as the barrel shifter does it: the value and the carry.
#[inline(always)]
fn shift_by(kind: u8, value: u32, amount: u32, carry: u32) -> (u32, u32) {
    if amount == 0 {
        return (value, carry);
    }
    match kind {
        0 => match amount {
            1..=31 => (value << amount, value >> (32 - amount) & 1),
            32 => (0, value & 1),
            _ => (0, 0),
        },
        1 => match amount {
            1..=31 => (value >> amount, value >> (amount - 1) & 1),
            32 => (0, value >> 31),
            _ => (0, 0),
        },
        2 => {
            let sign = ((value as i32) >> 31) as u32;
            match amount {
                1..=31 => (
                    ((value as i32) >> amount) as u32,
                    value >> (amount - 1) & 1,
                ),
                _ => (sign, sign & 1),
            }
        }
        _ => {
            let rotated = value.rotate_right(amount & 31);
            (rotated, rotated >> 31)
        }
    }
}
