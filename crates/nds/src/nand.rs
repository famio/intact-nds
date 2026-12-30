//! The NAND chip some cartridges have for a ROM, part of which the game writes its saves to
//! (GBATEK, "DS Cartridge NAND"). It is never busy here.

use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use intact_state::{Layout, Reader, Snapshot, StateError, snapshot};

use crate::mem::cloned;
use crate::chip::SaveError;

/// Where every chip's writable part ends.
const END: u32 = 0x7A0_0000;
/// What the header counts the parts in.
const UNIT: u32 = 0x2_0000;
/// How much is written at once.
const PAGE: usize = 0x800;
/// The largest writable part taken for one: twice that of any known game that saves in a DS.
const LARGEST: u32 = 0x200_0000;
/// The most a save file may have added at its end.
const TRAILER: usize = 0x200;

/// What the chip in one cartridge of Jam with the Band answers when asked for its ID, as GBATEK has
/// it. The last 16 bytes are also near the end of its writable part, followed there by `AFTER_ID`,
/// of unknown meaning and another in each cartridge; the game looks at both.
#[rustfmt::skip]
const ID: [u8; 0x28] = [
    0xEC, 0xF1, 0x00, 0x95, 0x40, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0xEC, 0x00, 0x3B, 0x5A, 0x32, 0x9B, 0x32, 0x30,
    0x35, 0x35, 0x30, 0x30, 0x19, 0x19, 0x02, 0x0A,
];
const AFTER_ID: [u8; 0x1C] = [
    0, 0, 0, 0, 0xDD, 0x58, 0x84, 0x07, 0xF9, 0x72, 0x19, 0x04, 0x96, 0x8C, 0xFF, 0x67, 0x7F, 0x66,
    0xB9, 0xE5, 0xFD, 0xF7, 0x3F, 0x1A, 0xAE, 0x60, 0x60, 0x00,
];

/// What the writable part holds: up to 32 MB that copies of a console share until one is written,
/// as a link keeps several of each.
#[derive(Clone, Debug, Default, PartialEq)]
struct Shared(Arc<Vec<u8>>);

impl Deref for Shared {
    type Target = Vec<u8>;

    fn deref(&self) -> &Vec<u8> {
        &self.0
    }
}

impl DerefMut for Shared {
    fn deref_mut(&mut self) -> &mut Vec<u8> {
        Arc::make_mut(&mut self.0)
    }
}

impl Snapshot for Shared {
    fn layout(out: &mut String) {
        Vec::<u8>::layout(out);
    }

    fn save_to(&self, out: &mut Vec<u8>) {
        self.0.save_to(out);
    }

    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        (**self).load_from(r, from)
    }
}

/// Without a size for a cartridge that has none.
#[derive(Debug, Default)]
pub struct Nand {
    /// Where the writable part starts, and its size.
    start: u32,
    size: usize,
    /// Whether the last 128 KB can only be read, as in Jam with the Band.
    locked: bool,
    data: Shared,
    /// The data is the game's or a save file's, not the chip's as it was new.
    written: bool,
    /// The 128 KB that can be reached; `None` while the ROM is.
    window: Option<u32>,
    enabled: bool,
    /// What is to be written, and where.
    buffer: Vec<u8>,
    at: u32,
    /// Changes with the data.
    generation: u64,
}
cloned!(Nand { start, size, locked, data, written, window, enabled, buffer, at, generation });
snapshot!(Nand {
    data: Shared,
    written: bool,
    window: Option<u32>,
    enabled: bool,
    buffer: Vec<u8>,
    at: u32,
} skip { start, size, locked, generation });

/// Whether the cartridge is Jam with the Band.
fn is_band(header: &[u8; 0x98]) -> bool {
    header[0xC..0xF] == *b"UXB"
}

/// Where the part starts that the game can write to, if it has one.
fn start(header: &[u8; 0x98]) -> Option<u32> {
    // Those that need a DSi to write are ROMs to a DS.
    if header[0xC] != b'U' || header[0x12] & 2 != 0 {
        return None;
    }
    match (u16::from_le_bytes([header[0x96], header[0x97]]) as u32).saturating_mul(UNIT) {
        // The first game's header leaves it out; its later version has 8 MB.
        0 if is_band(header) => Some(END - 0x80_0000),
        start => (END - LARGEST..END).contains(&start).then_some(start),
    }
}

/// Whether a save file of `len` bytes is one of a part from `start` on.
fn fits(start: u32, len: usize) -> bool {
    (1..(END - start) as usize + TRAILER).contains(&len)
}

/// Whether the cartridge takes a save file of `len` bytes; `rom` is the start of its image.
pub fn save_fits(rom: &[u8], len: usize) -> bool {
    match rom.first_chunk().and_then(start) {
        Some(start) => fits(start, len),
        None => crate::chip::fits(len),
    }
}

/// Puts as much of `bytes` as it has room for at the start of `answer`.
fn begin_with(answer: &mut [u8], bytes: &[u8]) {
    let length = answer.len().min(bytes.len());
    answer[..length].copy_from_slice(&bytes[..length]);
}

impl Nand {
    /// The chip of a cartridge whose header, up to 0x98, is `header`. `rom` reads the image,
    /// which may have the writable part too.
    pub fn new(header: &[u8; 0x98], rom: impl FnOnce(u32, &mut [u8])) -> Self {
        let Some(start) = start(header) else { return Self::default() };
        let locked = is_band(header);
        let size = (END - start) as usize;
        let mut data = vec![0; size];
        rom(start, &mut data);
        let mut nand = Self { start, size, locked, data: Shared(data.into()), ..Self::default() };
        nand.identify();
        nand
    }

    /// Whether `other` has as large a writable part.
    pub fn is_like(&self, other: &Self) -> bool {
        self.size == other.size
    }

    pub fn is_there(&self) -> bool {
        self.size > 0
    }

    /// Puts this chip's ID in a last part that can only be read, whatever chip an image or a save
    /// file is from: Jam with the Band looks at it, and in its cartridges it is what the chip
    /// answers.
    fn identify(&mut self) {
        if self.locked {
            let page = &mut self.data[self.size - PAGE..];
            page.fill(0xFF);
            page[..0x10].copy_from_slice(&ID[0x18..]);
            page[0x10..][..AFTER_ID.len()].copy_from_slice(&AFTER_ID);
        }
    }

    /// The same chip as it is put in.
    pub fn fresh(&self) -> Self {
        Self {
            window: None,
            enabled: false,
            buffer: Vec::new(),
            ..self.clone()
        }
    }

    /// The fourth and the third byte of what the cartridge says it is.
    pub fn flags(&self) -> u32 {
        0x8800 | self.locked as u32
    }

    /// Whether a state left it as it can be.
    pub fn sane(&self) -> bool {
        self.data.len() == self.size
            && self.buffer.len() <= PAGE
            && self.buffer.len().is_multiple_of(0x200)
            && self.window.is_none_or(|window| window >= self.start && window % UNIT == 0)
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Goes on from `old`, whose place a state has given it.
    pub fn follow(&mut self, old: &Self) {
        let same = self.written == old.written && self.data == old.data;
        self.generation = old.generation + !same as u64;
    }

    /// Takes what `other` holds, but stays in the middle of whatever the program is asking of it.
    pub fn hold(&mut self, other: &Self) {
        self.data.clone_from(&other.data);
        self.written = other.written;
        self.generation += 1;
    }

    /// The writable part, once something was written.
    pub fn save(&self) -> Option<&[u8]> {
        self.written.then_some(&self.data[..])
    }

    /// Takes a save file's bytes; what a shorter one lacks is empty.
    pub fn load(&mut self, save: &[u8]) -> Result<(), SaveError> {
        if !fits(self.start, save.len()) {
            return Err(SaveError);
        }
        let save = &save[..save.len().min(self.size)];
        self.data.fill(0xFF);
        self.data[..save.len()].copy_from_slice(save);
        self.identify();
        self.written = true;
        self.generation += 1;
        Ok(())
    }

    /// Runs the command `op`, whose answer goes into `answer`; whether it is the chip's rather
    /// than any ROM's.
    pub fn command(&mut self, op: u8, address: u32, answer: &mut [u8]) -> bool {
        match (op, self.window) {
            (0xB7, None) if address < self.start => return false,
            (0xB7, None) => answer.fill(0xFF),
            (0xB7, Some(window)) => {
                answer.fill(0xFF);
                let from = (address.wrapping_sub(self.start) as usize).min(self.size);
                if address & !(UNIT - 1) == window {
                    let length = answer.len().min(self.size - from);
                    answer[..length].copy_from_slice(&self.data[from..from + length]);
                }
            }
            (0xD6, _) => answer.fill(0x20 | (self.enabled as u8) << 4),
            (0x94, None) => begin_with(answer, &ID),
            // What these two are for is unknown.
            (0xB0, _) => answer.fill(1),
            // From GBATEK too: what a Jam with the Band gives, of unknown meaning.
            (0xBB, None) => begin_with(answer, &[0x17, 0x04, 0x09, 0x20, 0x04]),
            (0xB2, _) if address >= self.start => self.window = Some(address & !(UNIT - 1)),
            (0x8B, _) => self.window = None,
            (0x85, Some(_)) => self.enabled = true,
            (0x87, Some(_)) => self.enabled = false,
            (0x84, Some(_)) => self.buffer.clear(),
            (0x82, Some(window)) => self.commit(window),
            _ => return false,
        }
        true
    }

    /// The command to write at `address`, whose 512 bytes follow: four of them make a page, at
    /// the first one's.
    pub fn begin(&mut self, address: u32) {
        if self.buffer.is_empty() {
            self.at = address;
        }
    }

    /// The bytes of such a command.
    pub fn take(&mut self, data: &[u8]) {
        if self.window.is_some() && self.buffer.len() < PAGE {
            self.buffer.extend_from_slice(data);
        }
    }

    fn commit(&mut self, window: u32) {
        let page = std::mem::take(&mut self.buffer);
        let enabled = std::mem::take(&mut self.enabled);
        let at = self.at & !(PAGE as u32 - 1);
        let end = if self.locked { END - UNIT } else { END };
        if !enabled || page.len() < PAGE || at & !(UNIT - 1) != window || at >= end {
            return;
        }
        self.data[(at - self.start) as usize..][..PAGE].copy_from_slice(&page);
        self.written = true;
        self.generation += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_that_cannot_be_is_told() {
        let mut header = [0; 0x98];
        header[0xC..0x10].copy_from_slice(b"UORJ");
        header[0x96..].copy_from_slice(&0x350_u16.to_le_bytes());
        let nand = Nand::new(&header, |_, out| out.fill(0xFF));
        let sane = |damage: fn(&mut Nand)| {
            let mut nand = nand.clone();
            damage(&mut nand);
            nand.sane()
        };
        assert!(sane(|nand| nand.window = Some(END)));
        assert!(!sane(|nand| nand.window = Some(nand.start - UNIT)));
        assert!(!sane(|nand| nand.window = Some(nand.start + 1)));
        assert!(!sane(|nand| nand.buffer = vec![0; PAGE + 0x200]));
        assert!(!sane(|nand| nand.buffer = vec![0; 1]));
        assert!(!sane(|nand| _ = nand.data.pop()));
        assert!(!sane(|nand| nand.data.clear()));
    }

    #[test]
    fn only_sizes_a_cartridge_can_have_are_taken() {
        let mut header = [0; 0x98];
        header[0xC..0x10].copy_from_slice(b"UORJ");
        for (unit, size) in [(1, 0), (0x2CF, 0), (0x2D0, 32 << 20), (0x3CF, 0x2_0000), (0x3D0, 0)] {
            header[0x96..].copy_from_slice(&(unit as u16).to_le_bytes());
            assert_eq!(Nand::new(&header, |_, _| ()).size, size, "{unit:X}");
        }
    }
}
