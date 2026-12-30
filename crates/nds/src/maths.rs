//! The division and square root units.

use intact_state::snapshot;

/// Ticks (halves of a bus cycle) a calculation takes.
const DIV_32: u64 = 18 * 2;
const DIV_64: u64 = 34 * 2;
const SQRT: u64 = 13 * 2;

#[derive(Clone, Debug, Default)]
pub struct Maths {
    div_mode: u16,
    numer: u64,
    denom: u64,
    quotient: u64,
    remainder: u64,
    div_done: u64,
    sqrt_mode: u16,
    param: u64,
    root: u32,
    sqrt_done: u64,
}
snapshot!(Maths {
    div_mode: u16,
    numer: u64,
    denom: u64,
    quotient: u64,
    remainder: u64,
    div_done: u64,
    sqrt_mode: u16,
    param: u64,
    root: u32,
    sqrt_done: u64,
});

fn merge64(old: &mut u64, value: u32, mask: u32, high: bool) {
    let shift = if high { 32 } else { 0 };
    *old = *old & !((mask as u64) << shift) | ((value & mask) as u64) << shift;
}

impl Maths {
    /// Whether a state left it as it can be at the tick `now`.
    pub(crate) fn sane(&self, now: u64) -> bool {
        self.div_done.max(self.sqrt_done) <= now + DIV_64
    }

    /// The word at 0x4000280 to 0x40002BC.
    pub fn read(&self, addr: u32, now: u64) -> u32 {
        let high = if addr & 4 != 0 { 32 } else { 0 };
        match addr & 0xFF {
            0x80 => {
                self.div_mode as u32
                    | ((self.denom == 0) as u32) << 14
                    | ((now < self.div_done) as u32) << 15
            }
            0x90 | 0x94 => (self.numer >> high) as u32,
            0x98 | 0x9C => (self.denom >> high) as u32,
            0xA0 | 0xA4 => (self.quotient >> high) as u32,
            0xA8 | 0xAC => (self.remainder >> high) as u32,
            0xB0 => self.sqrt_mode as u32 | ((now < self.sqrt_done) as u32) << 15,
            0xB4 => self.root,
            0xB8 | 0xBC => (self.param >> high) as u32,
            _ => 0,
        }
    }

    pub fn write(&mut self, addr: u32, value: u32, mask: u32, now: u64) {
        let high = addr & 4 != 0;
        match addr & 0xFF {
            0x80 => crate::mem::merge16(&mut self.div_mode, value, mask, 3),
            0x90 | 0x94 => merge64(&mut self.numer, value, mask, high),
            0x98 | 0x9C => merge64(&mut self.denom, value, mask, high),
            0xB0 => crate::mem::merge16(&mut self.sqrt_mode, value, mask, 1),
            0xB8 | 0xBC => merge64(&mut self.param, value, mask, high),
            _ => return,
        }
        if addr & 0xFF >= 0xB0 {
            let param = if self.sqrt_mode & 1 != 0 {
                self.param
            } else {
                self.param & 0xFFFF_FFFF
            };
            self.root = param.isqrt() as u32;
            self.sqrt_done = now + SQRT;
        } else {
            self.divide();
            self.div_done = now + if self.div_mode == 0 { DIV_32 } else { DIV_64 };
        }
    }

    fn divide(&mut self) {
        let narrow = self.div_mode == 0;
        let numer = if narrow {
            self.numer as i32 as i64
        } else {
            self.numer as i64
        };
        let denom = if self.div_mode == 2 {
            self.denom as i64
        } else {
            self.denom as i32 as i64
        };
        let least = if narrow { i32::MIN as i64 } else { i64::MIN };
        // Where there is no right answer, the 32-bit mode extends the sign the wrong way.
        let (quotient, remainder) = if denom == 0 {
            let quotient = if numer < 0 { 1 } else { -1i64 as u64 };
            let wrong = if narrow { 0xFFFF_FFFF << 32 } else { 0 };
            (quotient ^ wrong, numer)
        } else if numer == least && denom == -1 {
            let quotient = if narrow { 0x8000_0000 } else { numer as u64 };
            (quotient, 0)
        } else {
            ((numer / denom) as u64, numer % denom)
        };
        self.quotient = quotient;
        self.remainder = remainder as u64;
    }
}
