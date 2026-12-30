//! Reading and writing bytes, halfwords and words in memory.

/// A size the CPUs transfer in. An address past the memory's end is folded by its mask, so the
/// memories' sizes are powers of two, but for the VRAM's.
pub trait Unit: Copy {
    const SIZE: u32;
    fn get(memory: &[u8], at: usize) -> Self;
    fn put(self, memory: &mut [u8], at: usize);
    fn from_word(value: u32) -> Self;
    fn word(self) -> u32;

    /// As `put`, and tells whether there was another value.
    #[inline(always)]
    fn replace(self, memory: &mut [u8], at: usize) -> bool {
        let changed = Self::get(memory, at).word() != self.word();
        self.put(memory, at);
        changed
    }
}

macro_rules! unit {
    ($t:ty, $size:expr) => {
        impl Unit for $t {
            const SIZE: u32 = $size;
            #[inline(always)]
            fn get(memory: &[u8], at: usize) -> Self {
                let at = at & !($size - 1);
                <$t>::from_le_bytes(memory[at..at + $size].try_into().unwrap())
            }
            #[inline(always)]
            fn put(self, memory: &mut [u8], at: usize) {
                let at = at & !($size - 1);
                memory[at..at + $size].copy_from_slice(&self.to_le_bytes());
            }
            #[inline(always)]
            fn from_word(value: u32) -> Self {
                value as $t
            }
            #[inline(always)]
            fn word(self) -> u32 {
                self as u32
            }
        }
    };
}

unit!(u8, 1);
unit!(u16, 2);
unit!(u32, 4);

/// The value at `addr` out of the aligned `word` it is in.
#[inline(always)]
pub fn part<T: Unit>(word: u32, addr: u32) -> T {
    T::from_word(word >> ((addr & 3 & !(T::SIZE - 1)) * 8))
}

/// `value` at `addr` as the aligned word it is in, and the mask of the bits it covers.
#[inline(always)]
pub fn spread<T: Unit>(value: T, addr: u32) -> (u32, u32) {
    let shift = (addr & 3 & !(T::SIZE - 1)) * 8;
    let mask = if T::SIZE == 4 {
        !0
    } else {
        (1 << (T::SIZE * 8)) - 1
    };
    (value.word() << shift, mask << shift)
}

/// Writes the bits of `value` that `mask` covers.
#[inline(always)]
pub fn merge(old: &mut u32, value: u32, mask: u32) {
    *old = *old & !mask | value & mask;
}

/// As `merge`, for a register whose bits outside `writable` stay clear.
#[inline(always)]
pub fn merge16(old: &mut u16, value: u32, mask: u32, writable: u16) {
    *old = (*old as u32 & !mask | value & mask) as u16 & writable;
}

/// `Clone` for a struct with large memories in it, `clone_from` writing over those there rather
/// than making them anew: a host that keeps copies of a console makes one after the other.
macro_rules! cloned {
    ($name:ident { $($field:ident),* $(,)? }) => {
        impl Clone for $name {
            fn clone(&self) -> Self {
                Self { $($field: self.$field.clone()),* }
            }

            fn clone_from(&mut self, other: &Self) {
                $(self.$field.clone_from(&other.$field);)*
            }
        }
    };
}
pub(crate) use cloned;
