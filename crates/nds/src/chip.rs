//! The memory chips on the serial buses: the firmware's flash, and a cartridge's save memory,
//! which nothing tells the kind of before the game writes to it (GBATEK, "DS Cartridge Backup"
//! and "DS Firmware Serial Flash Memory").

use intact_state::{snapshot, snapshot_enum};

/// The kinds of chips that cartridges keep their saves in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum SaveKind {
    /// None seen so far, or a save in the ROM's own chip.
    #[default]
    None,
    /// 512 bytes of EEPROM, addressed by a byte and the command.
    Small,
    /// EEPROM or FRAM up to 64 KB, with 16 bits of address.
    Medium,
    /// 128 KB of EEPROM, with 24.
    Large,
    /// 256 KB and up, whose writes come in pages and may need an erase.
    Flash,
}
snapshot_enum!(SaveKind {
    None,
    Small,
    Medium,
    Large,
    Flash
});

/// The sizes chips come in, up to which a save grows with the addresses it is written at.
const SIZES: [usize; 9] = [
    0x200, 0x2000, 0x8000, 0x1_0000, 0x2_0000, 0x4_0000, 0x8_0000, 0x10_0000, 0x80_0000,
];

/// A save file longer than a chip by less than this has something added at its end, as some
/// emulators' have.
const TRAILER: usize = 0x200;

const WRITE_ENABLED: u8 = 2;
/// The status bits a program may set: the protected part, which is not kept from writes here,
/// and the lock.
const STATUS_WRITABLE: u8 = 0x8C;

/// The cartridge takes no save of this size: it is empty, or larger than any chip. The game keeps
/// what it had.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SaveError;

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the cartridge keeps no save of this size")
    }
}

impl std::error::Error for SaveError {}

/// Whether a save file of `len` bytes is one of any chip.
pub fn fits(len: usize) -> bool {
    (1..SIZES[SIZES.len() - 1] + TRAILER).contains(&len)
}

#[derive(Clone, Debug)]
pub struct Chip {
    pub data: Vec<u8>,
    kind: SaveKind,
    /// Soldered to the console: what it is cannot come into question.
    known: bool,
    /// The kind is only what the save file's size says, which some programs leave larger than
    /// the chip.
    guessed: bool,
    /// The data came from a save file.
    loaded: bool,
    /// Whether the file has nothing of its own past 512 bytes, 64 KB and 128 KB: only one value,
    /// or the same again.
    spare: [bool; 3],
    /// Whether it is one value all through, and still is.
    blank: bool,
    /// Its ID was asked for while its kind was not certain, which only flash has.
    asked: bool,
    status: u8,
    /// Changes with the data.
    generation: u64,

    command: u8,
    /// Bytes sent since the chip was selected.
    sent: u32,
    /// The first of them after the command.
    head: [u8; 4],
    /// What a write brings.
    bytes: Vec<u8>,
    /// Where the program was as it sent the command, and how many bytes it has sent from there
    /// before any from elsewhere.
    from: u32,
    same: u32,
    moved: bool,
}
snapshot!(Chip {
    data: Vec<u8>,
    kind: SaveKind,
    guessed: bool,
    loaded: bool,
    spare: [bool; 3],
    blank: bool,
    asked: bool,
    status: u8,
    command: u8,
    sent: u32,
    head: [u8; 4],
    bytes: Vec<u8>,
    from: u32,
    same: u32,
    moved: bool,
} skip { known, generation });

/// Whether all the bytes are the same.
fn one_value(bytes: &[u8]) -> bool {
    bytes.iter().all(|&byte| byte == bytes[0])
}

/// More bytes than any write has.
const LONGEST: usize = 0x1_0004;

impl Chip {
    /// A cartridge's, with nothing in it.
    pub fn save() -> Self {
        Self {
            data: Vec::new(),
            kind: SaveKind::None,
            known: false,
            guessed: false,
            loaded: false,
            spare: [false; 3],
            blank: false,
            asked: false,
            status: 0,
            generation: 0,
            command: 0,
            sent: 0,
            head: [0; 4],
            bytes: Vec::new(),
            from: 0,
            same: 0,
            moved: false,
        }
    }

    /// The firmware's flash, a power of two bytes.
    pub fn firmware(data: Vec<u8>) -> Self {
        Self {
            data,
            kind: SaveKind::Flash,
            known: true,
            ..Self::save()
        }
    }

    /// Whether a state left it as a chip can be.
    pub fn sane(&self) -> bool {
        let size = self.data.len();
        let fits = match self.kind {
            SaveKind::None => size == 0,
            SaveKind::Small => size == 0x200,
            SaveKind::Medium => (0x2000..=0x1_0000).contains(&size),
            SaveKind::Large => size == 0x2_0000,
            SaveKind::Flash if self.known => size.is_power_of_two(),
            SaveKind::Flash => (0x4_0000..=0x80_0000).contains(&size),
        };
        fits && (self.known || size == 0 || SIZES.contains(&size)) && self.bytes.len() <= LONGEST
    }

    pub fn kind(&self) -> SaveKind {
        self.kind
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Goes on from `old`, whose place a state has given it: the generation tells of any
    /// difference.
    pub fn follow(&mut self, old: &Self) {
        let same = self.kind == old.kind && self.data == old.data;
        self.generation = old.generation + !same as u64;
    }

    /// Takes what `other` holds, but stays in the middle of whatever the program is asking of it.
    pub fn hold(&mut self, other: &Self) {
        self.data.clone_from(&other.data);
        self.kind = other.kind;
        self.guessed = other.guessed;
        self.loaded = other.loaded;
        self.spare = other.spare;
        self.blank = other.blank;
        self.asked = other.asked;
        self.generation += 1;
    }

    /// Takes a save file's bytes; the size tells the chip.
    pub fn load(&mut self, save: &[u8]) -> Result<(), SaveError> {
        if !fits(save.len()) {
            return Err(SaveError);
        }
        let added = |size: &usize| (size + 1..size + TRAILER).contains(&save.len());
        let save = &save[..SIZES.into_iter().find(added).unwrap_or(save.len())];
        let size = SIZES.into_iter().find(|&size| size >= save.len()).ok_or(SaveError)?;
        let generation = self.generation;
        *self = Self::save();
        self.data = save.to_vec();
        self.data.resize(size, 0xFF);
        self.kind = match size {
            0x200 => SaveKind::Small,
            ..=0x1_0000 => SaveKind::Medium,
            0x2_0000 => SaveKind::Large,
            _ => SaveKind::Flash,
        };
        self.guessed = self.kind == SaveKind::Flash;
        self.loaded = true;
        self.spare = [0x200, 0x1_0000, 0x2_0000].map(|size| {
            let (data, rest) = save.split_at(size.min(save.len()));
            one_value(rest) || rest.chunks(size).all(|part| data.starts_with(part))
        });
        self.blank = one_value(save);
        self.generation = generation + 1;
        Ok(())
    }

    /// The bytes a kind's addresses have.
    fn width(&self) -> Option<usize> {
        match self.kind {
            SaveKind::None => None,
            SaveKind::Small => Some(1),
            SaveKind::Medium => Some(2),
            SaveKind::Large | SaveKind::Flash => Some(3),
        }
    }

    /// The address's bytes as the program shows them: Nintendo's code sends the command and
    /// the address from one place, and the data from another.
    fn shown_width(&self) -> Option<usize> {
        if self.known || !self.moved {
            return None;
        }
        match (self.same, self.command) {
            (2..=4, _) => Some(self.same as usize - 1),
            // A fast read's dummy byte after three.
            (5, 0x0B) => Some(3),
            _ => None,
        }
    }

    /// Sends a byte from the program at `from`, and gives the chip's answer.
    pub fn transfer(&mut self, byte: u8, from: u32) -> u8 {
        let n = self.sent as usize;
        self.sent = self.sent.saturating_add(1);
        if n == 0 {
            self.command = byte;
            self.head = [0; 4];
            self.bytes.clear();
            (self.from, self.same, self.moved) = (from, 1, false);
            match byte {
                0x06 => self.status |= WRITE_ENABLED,
                0x04 => self.status &= !WRITE_ENABLED,
                _ => {}
            }
            return 0;
        }
        if from != self.from {
            self.moved = true;
        } else if !self.moved {
            self.same = self.same.saturating_add(1);
        }
        if let Some(head) = self.head.get_mut(n - 1) {
            *head = byte;
        }
        match self.command {
            0x05 if self.kind == SaveKind::Small => self.status & 0xF | 0xF0,
            0x05 => self.status,
            0x9F if self.kind == SaveKind::None || self.guessed => {
                self.asked = true;
                self.id().get(n - 1).copied().unwrap_or(0xFF)
            }
            0x9F => self.id().get(n - 1).copied().unwrap_or(0xFF),
            0x03 | 0x0B => self.read(n - 1),
            0x01 | 0x02 | 0x0A | 0xD8 | 0xDB => {
                if self.bytes.len() < LONGEST {
                    self.bytes.push(byte);
                }
                0
            }
            _ => 0,
        }
    }

    /// Only flash has one. A chip still unknown says it is one, since only a game that knows it
    /// has flash would ask.
    fn id(&self) -> [u8; 3] {
        let size = match (self.kind, self.data.len()) {
            (SaveKind::None, _) => 0x13,
            (SaveKind::Flash, 0..=0x4_0000) => 0x12,
            (SaveKind::Flash, 0x8_0000) => 0x13,
            (SaveKind::Flash, _) => 0x14,
            _ => return [0xFF; 3],
        };
        [0x20, 0x40, size]
    }

    /// The `n`th byte's answer after a read's command.
    fn read(&self, n: usize) -> u8 {
        let shown = self.shown_width().filter(|&width| self.believes(width));
        let Some(width) = shown.or(self.width()) else {
            return 0xFF;
        };
        let flash = width == 3 && self.kind != SaveKind::Large;
        let skipped = width + (flash && self.command == 0x0B) as usize;
        let Some(ahead) = n.checked_sub(skipped) else {
            return 0;
        };
        let at = self.address(width, &self.head).wrapping_add(ahead);
        let at = match self.kind {
            _ if width == 1 => at & 0x1FF,
            _ if self.known => at & (self.data.len() - 1),
            _ => at,
        };
        self.data.get(at).copied().unwrap_or(0xFF)
    }

    fn address(&self, width: usize, bytes: &[u8]) -> usize {
        // The smallest chip has its ninth bit in the command.
        let high = (width == 1 && self.command & 8 != 0) as usize;
        bytes[..width].iter().fold(high, |at, &byte| at << 8 | byte as usize)
    }

    /// The end of a command, on which the chip does its writes.
    pub fn deselect(&mut self) {
        if self.sent == 0 {
            return;
        }
        self.sent = 0;
        if self.status & WRITE_ENABLED == 0 || self.bytes.is_empty() {
            return;
        }
        let bytes = std::mem::take(&mut self.bytes);
        if self.command == 0x01 {
            self.status = bytes[0] & STATUS_WRITABLE;
        } else {
            self.write(&bytes);
        }
        self.bytes = bytes;
    }

    fn write(&mut self, bytes: &[u8]) {
        let erase = matches!(self.command, 0xD8 | 0xDB);
        let width = match (self.shown_width(), self.width()) {
            // Only flash can be erased: that tells it too.
            _ if erase => 3,
            (Some(shown), _) if self.believes(shown) => shown,
            (_, Some(width)) => width,
            // As many as leave a power of two for the data.
            _ => (1..=3)
                .find(|&width| {
                    let data = bytes.len().saturating_sub(width);
                    data > 2 && data.is_power_of_two()
                })
                .unwrap_or(2),
        };
        if bytes.len() < width + !erase as usize {
            return;
        }
        self.status &= !WRITE_ENABLED;
        let at = self.address(width, bytes);
        let data = &bytes[width..];
        let before = self.data.len();
        if !self.known {
            self.settle(width, at + data.len().max(1));
        }
        let size = self.data.len();
        let mut changed = size != before;
        let mut set = |cell: &mut u8, value: u8| {
            changed |= *cell != value;
            *cell = value;
        };
        // Within a page a write goes round. The middle kind may be an FRAM, without pages, or an
        // EEPROM with those of any of three sizes.
        let page = match self.kind {
            SaveKind::Small => 16,
            SaveKind::Flash => 256,
            _ => size,
        };
        let start = at & (size - 1) & !(page - 1);
        match self.command {
            0xDB => self.data[start..start + 0x100].iter_mut().for_each(|c| set(c, 0xFF)),
            0xD8 => {
                let start = start & !0xFFFF;
                self.data[start..start + 0x1_0000].iter_mut().for_each(|c| set(c, 0xFF));
            }
            command => {
                let program = self.kind == SaveKind::Flash && command == 0x02;
                for (n, &byte) in data.iter().enumerate() {
                    let cell = &mut self.data[start + (at + n) % page];
                    set(cell, if program { *cell & byte } else { byte });
                }
            }
        }
        self.generation += changed as u64;
    }

    /// Whether an access that shows `width` bytes of address is believed over what the chip was
    /// taken for: a save file can be larger than the chip, and one that is right must not be
    /// ruined by a program that only looks like this.
    fn believes(&self, width: usize) -> bool {
        match (self.kind, width) {
            (SaveKind::None, _) => true,
            // The file's size alone said so.
            (SaveKind::Flash, _) => self.guessed,
            // Some games try a larger chip before the one they have, and may have been left
            // right after that.
            (SaveKind::Medium, 1) => !self.loaded || self.spare[0],
            (SaveKind::Large, 1 | 2) => self.loaded && self.spare[width - 1],
            // A command the smaller ones have not, or a file with nothing in it to lose.
            (SaveKind::Medium, 3) if self.command == 0x0A => true,
            (SaveKind::Small | SaveKind::Medium, 3) => self.blank,
            _ => false,
        }
    }

    /// Makes the chip one with `width` bytes of address and room up to `end`, as a write shows
    /// that it is.
    fn settle(&mut self, width: usize, end: usize) {
        let flash = self.command != 0x02
            || self.asked
            || end > 0x2_0000
            || self.kind == SaveKind::Flash && !(self.guessed && self.spare[2]);
        let kind = match width {
            1 => SaveKind::Small,
            2 => SaveKind::Medium,
            _ if flash => SaveKind::Flash,
            _ => SaveKind::Large,
        };
        let (least, most) = match kind {
            SaveKind::Small | SaveKind::None => (0x200, 0x200),
            SaveKind::Medium => (0x2000, 0x1_0000),
            SaveKind::Large => (0x2_0000, 0x2_0000),
            // As large as it said it was.
            SaveKind::Flash if self.asked && self.data.is_empty() => (0x8_0000, 0x80_0000),
            SaveKind::Flash => (0x4_0000, 0x80_0000),
        };
        let size = SIZES.into_iter().find(|&size| size >= end).unwrap_or(most);
        let size = size.max(self.data.len()).clamp(least, most);
        self.data.resize(size, 0xFF);
        self.kind = kind;
        self.guessed = false;
        self.blank = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sends `head` from one place and then `data` from another, as Nintendo's code does, and
    /// gives the answers to the second.
    fn send(chip: &mut Chip, head: &[u8], data: &[u8]) -> Vec<u8> {
        head.iter().for_each(|&byte| _ = chip.transfer(byte, 0x100));
        let answer = data.iter().map(|&byte| chip.transfer(byte, 0x200)).collect();
        chip.deselect();
        answer
    }

    fn write(chip: &mut Chip, head: &[u8], data: &[u8]) {
        send(chip, &[6], &[]);
        send(chip, head, data);
    }

    #[test]
    fn a_first_write_tells_the_kind() {
        for (head, kind, size) in [
            (&[2, 0x20][..], SaveKind::Small, 0x200),
            (&[0x0A, 0x20], SaveKind::Small, 0x200),
            (&[2, 0, 0x20], SaveKind::Medium, 0x2000),
            (&[2, 0x20, 0], SaveKind::Medium, 0x8000),
            (&[2, 0xFF, 0], SaveKind::Medium, 0x1_0000),
            (&[2, 0, 0, 0], SaveKind::Large, 0x2_0000),
            (&[2, 2, 0, 0], SaveKind::Flash, 0x4_0000),
            (&[0x0A, 0, 0, 0], SaveKind::Flash, 0x4_0000),
            (&[0x0A, 7, 0xFF, 0], SaveKind::Flash, 0x8_0000),
            (&[0x0A, 0x10, 0, 0], SaveKind::Flash, 0x80_0000),
        ] {
            let mut chip = Chip::save();
            // Reads before it find nothing, whatever they are.
            let mut read = head.to_vec();
            read[0] = 3;
            assert_eq!(send(&mut chip, &read, &[0; 3]), [0xFF; 3]);
            assert_eq!(chip.kind(), SaveKind::None);
            write(&mut chip, head, &[1, 2, 3]);
            assert_eq!((chip.kind(), chip.data.len()), (kind, size), "{head:X?}");
            read[0] = if kind == SaveKind::Small { head[0] | 1 } else { 3 };
            assert_eq!(send(&mut chip, &read, &[0; 4]), [1, 2, 3, 0xFF], "{head:X?}");
            assert_eq!(chip.generation(), 1);
            // And from then on it holds however the program goes about it.
            let mut chip = Chip::save();
            chip.load(&vec![9; size]).unwrap();
            assert_eq!(chip.kind(), kind);
            read.push(0);
            let answers: Vec<u8> = read.iter().map(|&byte| chip.transfer(byte, 0)).collect();
            assert_eq!(*answers.last().unwrap(), 9);
        }
    }

    #[test]
    fn a_save_cut_to_its_chip_by_a_write_that_changes_no_byte_has_changed() {
        let mut save = vec![0xFF; 0x2000];
        save[0x20] = 5;
        let mut chip = Chip::save();
        chip.load(&save).unwrap();
        let before = chip.generation();
        write(&mut chip, &[2, 0x20], &[5]);
        assert_eq!((chip.kind(), chip.data.len()), (SaveKind::Small, 0x200));
        assert_eq!(chip.generation(), before + 1);
        write(&mut chip, &[2, 0x20], &[5]);
        assert_eq!(chip.generation(), before + 1);
    }

    #[test]
    fn what_was_added_at_the_end_of_a_save_is_left_out() {
        for size in SIZES {
            let mut save: Vec<u8> = (0..size).map(|n| (n * 7 % 251) as u8).collect();
            let mut plain = Chip::save();
            plain.load(&save).unwrap();
            save.extend(b"|<--Snip above here to create a raw sav|");
            save.resize(size + 122, 0);
            let mut chip = Chip::save();
            chip.load(&save).unwrap();
            assert_eq!(chip.kind(), plain.kind());
            assert!(chip.data == plain.data && chip.spare == plain.spare, "{size:X}");
        }
    }

    #[test]
    fn what_another_holds_is_taken_in_the_middle_of_an_access() {
        let mut other = Chip::save();
        write(&mut other, &[2, 0, 0x20], &[1, 2, 3]);
        let mut chip = Chip::save();
        [3, 0].into_iter().for_each(|byte| _ = chip.transfer(byte, 0x100));
        chip.hold(&other);
        assert_eq!((chip.kind(), chip.generation()), (SaveKind::Medium, 1));
        assert_eq!(send(&mut chip, &[0x20], &[0; 3]), [1, 2, 3]);
    }

    #[test]
    fn a_program_of_one_place_shows_the_kind_by_its_length() {
        for (length, width, kind) in [
            (16, 1, SaveKind::Small),
            (32, 2, SaveKind::Medium),
            (128, 2, SaveKind::Medium),
            (256, 3, SaveKind::Large),
        ] {
            let mut chip = Chip::save();
            let mut bytes = vec![2; 1 + width];
            bytes[1..].fill(0);
            bytes.extend(vec![7; length]);
            send(&mut chip, &[6], &[]);
            send(&mut chip, &bytes, &[]);
            assert_eq!(chip.kind(), kind);
            assert_eq!(chip.data[..length + 1], [&vec![7; length][..], &[0xFF]].concat());
        }
    }

    #[test]
    fn writes_need_leave() {
        let mut chip = Chip::save();
        send(&mut chip, &[2, 0, 0], &[1]);
        assert_eq!(chip.kind(), SaveKind::None);
        assert_eq!(send(&mut chip, &[5], &[0]), [0]);
        send(&mut chip, &[6], &[]);
        assert_eq!(send(&mut chip, &[5], &[0]), [2]);
        send(&mut chip, &[2, 0, 0], &[1]);
        assert_eq!(send(&mut chip, &[5], &[0]), [0]);
        send(&mut chip, &[2, 0, 0], &[2]);
        assert_eq!(send(&mut chip, &[3, 0, 0], &[0]), [1]);
        write(&mut chip, &[1], &[0xFF]);
        assert_eq!(send(&mut chip, &[5], &[0]), [0x8C]);
        // Writing the same again changes nothing.
        write(&mut chip, &[2, 0, 0], &[1]);
        assert_eq!(chip.generation(), 1);
    }

    #[test]
    fn the_small_one() {
        let mut chip = Chip::save();
        write(&mut chip, &[2, 0x0E], &[1, 2, 3]);
        write(&mut chip, &[0x0A, 0xFF], &[4]);
        assert_eq!((chip.data[0xE], chip.data[0xF], chip.data[0]), (1, 2, 3));
        assert_eq!(send(&mut chip, &[0x0B, 0xFF], &[0; 2]), [4, 3]);
        assert_eq!(send(&mut chip, &[5], &[0]), [0xF0]);
        assert_eq!(send(&mut chip, &[0x9F], &[0; 3]), [0xFF; 3]);
    }

    #[test]
    fn flash_erases_and_programs() {
        let mut chip = Chip::save();
        write(&mut chip, &[0x0A, 0, 0, 0xFE], &[0xF0, 0xF1, 0xF2]);
        assert_eq!((chip.data[0xFE], chip.data[0xFF], chip.data[0]), (0xF0, 0xF1, 0xF2));
        write(&mut chip, &[2, 0, 0, 0], &[0x0F, 0x55]);
        assert_eq!(chip.data[..2], [0x02, 0x55]);
        write(&mut chip, &[0x0A, 0, 1, 0], &[1]);
        write(&mut chip, &[0xDB, 0, 0, 0x80], &[]);
        assert_eq!((chip.data[0], chip.data[0x100]), (0xFF, 1));
        write(&mut chip, &[0xD8, 0, 0x80, 0], &[]);
        assert_eq!(chip.data[0x100], 0xFF);
        assert_eq!(send(&mut chip, &[0x9F], &[0; 4]), [0x20, 0x40, 0x12, 0xFF]);
        write(&mut chip, &[0x0A, 0, 0, 0], &[8]);
        assert_eq!(send(&mut chip, &[0x0B, 0, 0, 0, 0], &[0; 2]), [8, 0xFF]);
        assert_eq!(send(&mut chip, &[0x0B, 0, 0, 0], &[0; 2]), [0, 8]);
    }

    #[test]
    fn a_file_larger_than_the_chip() {
        // As a flash card leaves it, which knows no better.
        let mut file = vec![0; 0x8_0000];
        file[..2].copy_from_slice(&[5, 6]);
        let mut chip = Chip::save();
        chip.load(&file).unwrap();
        assert_eq!(send(&mut chip, &[3, 0, 0], &[0; 2]), [5, 6]);
        assert_eq!(send(&mut chip, &[3, 1], &[0; 2]), [6, 0]);
        write(&mut chip, &[2, 0, 1], &[7]);
        assert_eq!((chip.kind(), chip.data.len()), (SaveKind::Medium, 0x1_0000));
        assert_eq!(chip.data[..3], [5, 7, 0]);
        // Even if there is more past its end: what is read there is what is written.
        file[0x7_0000] = 1;
        chip.load(&file).unwrap();
        write(&mut chip, &[2, 0, 1], &[7]);
        assert_eq!(send(&mut chip, &[3, 0, 0], &[0; 3]), [5, 7, 0]);
        // The same for 128 KB, whose addresses are as long as flash's.
        for fill in [0xFF, 0] {
            let mut file = vec![fill; 0x8_0000];
            file[..4].copy_from_slice(&[0x11, 0x22, 0x33, 0x44]);
            chip.load(&file).unwrap();
            write(&mut chip, &[2, 0, 0, 0], &[0xEE, 0xDD]);
            assert_eq!((chip.kind(), chip.data.len()), (SaveKind::Large, 0x2_0000));
            assert_eq!(chip.data[..4], [0xEE, 0xDD, 0x33, 0x44]);
        }
        // The chip's bytes again and again.
        let file: Vec<u8> = (0..0x8_0000).map(|n| (n % 0x2_0000 * 7 >> 5) as u8).collect();
        chip.load(&file).unwrap();
        write(&mut chip, &[2, 0, 0, 0], &[0xEE]);
        assert_eq!(chip.kind(), SaveKind::Large);
        // But flash stays so with something past 128 KB.
        let mut file = file;
        file[0x7_0000] ^= 1;
        chip.load(&file).unwrap();
        write(&mut chip, &[2, 0, 0, 0], &[0xFF]);
        assert_eq!((chip.kind(), chip.data.len()), (SaveKind::Flash, 0x8_0000));
    }

    #[test]
    fn reads_find_a_save_in_a_file_too_large() {
        let bytes = |n: usize| (n * 7 >> 3) as u8;
        for (chip_size, at) in [(0x200, &[0x10][..]), (0x2000, &[0, 0x10]), (0x1_0000, &[0, 0x10])] {
            for size in SIZES.into_iter().filter(|&size| size > chip_size) {
                for mirrored in [false, true] {
                    let file: Vec<u8> = (0..size)
                        .map(|n| if mirrored || n < chip_size { bytes(n % chip_size) } else { 0xFF })
                        .collect();
                    let mut chip = Chip::save();
                    chip.load(&file).unwrap();
                    let wanted: Vec<u8> = (0x10..0x18).map(bytes).collect();
                    let read = |chip: &mut Chip| send(chip, &[&[3], at].concat(), &[0; 8]);
                    assert_eq!(read(&mut chip), wanted, "{chip_size:X} in {size:X}");
                    write(&mut chip, &[&[2], at].concat(), &[0xAA]);
                    assert_eq!(read(&mut chip)[..2], [0xAA, wanted[1]]);
                }
            }
        }
    }

    #[test]
    fn a_right_file_is_not_given_up_for_a_program_of_its_own_way() {
        for (size, address, kind) in [
            (0x200, 1, SaveKind::Small),
            (0x2000, 2, SaveKind::Medium),
            (0x1_0000, 2, SaveKind::Medium),
        ] {
            // Everything from one place but the last byte, and four before it.
            let mut bytes = vec![2; 1 + address];
            bytes[1..].fill(0);
            bytes.resize(4, 5);
            let file: Vec<u8> = (0..size).map(|n| (n * 7 >> 3) as u8).collect();
            let mut chip = Chip::save();
            chip.load(&file).unwrap();
            write(&mut chip, &bytes, &[6]);
            assert_eq!((chip.kind(), chip.data.len()), (kind, size));
            assert_eq!(chip.data[4 - 1 - address], 6);
        }
    }

    #[test]
    fn a_file_shorter_than_the_chip() {
        for size in [0x200, 0x2000, 0x8000, 0x1_0000, 0x2_0000] {
            for (command, erased) in [(0xD8, 0x1_0000), (0xDB, 0x100)] {
                let mut chip = Chip::save();
                chip.load(&vec![7; size]).unwrap();
                write(&mut chip, &[command, 1, 0xFF, 0], &[]);
                assert_eq!(chip.kind(), SaveKind::Flash);
                assert!(chip.data[..size.min(0x1_0000)].iter().all(|&byte| byte == 7));
                let from = 0x1_FF00 & !(erased - 1);
                assert!(chip.data[from..from + erased].iter().all(|&byte| byte == 0xFF));
            }
            if size == 0x200 {
                continue;
            }
            let mut chip = Chip::save();
            chip.load(&vec![7; size]).unwrap();
            write(&mut chip, &[0x0A, 0, 1, 0], &[1, 2]);
            assert_eq!(chip.kind(), SaveKind::Flash);
            assert_eq!(chip.data[0x100..0x102], [1, 2]);
            assert_eq!(chip.data[0xFF], 7);
        }
    }

    #[test]
    fn a_game_may_try_a_larger_chip_first() {
        let mut chip = Chip::save();
        write(&mut chip, &[2, 0, 0], &[1, 2]);
        // Left there, and started again with what was saved.
        let left = chip.data.clone();
        for again in [false, true] {
            if again {
                chip.load(&left).unwrap();
            }
            write(&mut chip, &[2, 0], &[3]);
            assert_eq!((chip.kind(), chip.data.len()), (SaveKind::Small, 0x200));
            assert_eq!(chip.data[..2], [3, 2]);
        }
        // But a save that uses the larger chip is not cut short.
        let mut file = vec![1; 0x2000];
        file[0x1000] = 2;
        chip.load(&file).unwrap();
        write(&mut chip, &[2, 0], &[3]);
        assert_eq!((chip.kind(), chip.data.len()), (SaveKind::Medium, 0x2000));
    }

    #[test]
    fn a_chip_asked_for_its_id_stays_what_it_said() {
        let mut chip = Chip::save();
        let said = send(&mut chip, &[0x9F], &[0; 3]);
        assert_eq!(said, [0x20, 0x40, 0x13]);
        write(&mut chip, &[2, 0, 0, 0], &[1]);
        assert_eq!(send(&mut chip, &[0x9F], &[0; 3]), said);
        let file = chip.data.clone();
        chip.load(&file).unwrap();
        assert_eq!(send(&mut chip, &[0x9F], &[0; 3]), said);
        // Even if it programs before it has erased anything.
        write(&mut chip, &[2, 0, 0, 0], &[0]);
        assert_eq!(send(&mut chip, &[0x9F], &[0; 3]), said);
        chip.load(&vec![0xFF; 0x4_0000]).unwrap();
        let said = send(&mut chip, &[0x9F], &[0; 3]);
        write(&mut chip, &[0x0A, 0, 0, 0], &[0]);
        assert_eq!(send(&mut chip, &[0x9F], &[0; 3]), said);
    }

    #[test]
    fn files() {
        let mut chip = Chip::save();
        assert_eq!(chip.load(&[]), Err(SaveError));
        assert_eq!(chip.load(&vec![0; 0x80_0200]), Err(SaveError));
        chip.load(&[1; 0x1800]).unwrap();
        assert_eq!((chip.kind(), chip.data.len()), (SaveKind::Medium, 0x2000));
        assert_eq!(chip.data[0x1800], 0xFF);
        // An 8 KB file of a chip that turns out larger.
        write(&mut chip, &[2, 0x70, 0], &[3]);
        assert_eq!(chip.data.len(), 0x8000);
        assert_eq!(chip.data[0], 1);
    }
}
