//! The nine VRAM banks and where VRAMCNT puts them.

use intact_state::snapshot;

use crate::mem::Unit;

/// Bytes a page of the maps covers: the smallest bank's size.
const PAGE: usize = 0x4000;
pub const SIZE: usize = 0xA4000;

/// Bytes that are told of together when they change.
const PIECE: usize = 0x400;
const PIECES: usize = SIZE / PIECE;

/// Who draws from a bank, a bit each.
mod user {
    pub const A: u8 = 1;
    pub const B: u8 = 2;
    pub const TEXTURES: u8 = 4;
}

/// Those that see `bank` where `control` puts it; see `Vram::place`.
fn users(bank: usize, control: u8) -> u8 {
    if control & 0x80 == 0 {
        return 0;
    }
    match (bank, control & 7) {
        (0..=6, 1) | (0 | 1 | 4..=6, 2) | (4..=6, 4) | (5 | 6, 5) => user::A,
        (7 | 8, 1 | 2) | (8, 3) | (2 | 3, 4) => user::B,
        (0..=6, 3) => user::TEXTURES,
        _ => 0,
    }
}

/// Where each bank is in `memory`, in the order and at the places LCDC mode shows them, and its
/// size.
const BANKS: [(usize, usize); 9] = [
    (0x00000, 0x20000),
    (0x20000, 0x20000),
    (0x40000, 0x20000),
    (0x60000, 0x20000),
    (0x80000, 0x10000),
    (0x90000, 0x4000),
    (0x94000, 0x4000),
    (0x98000, 0x8000),
    (0xA0000, 0x4000),
];

/// A page of a map: the pages of `memory` there. Several banks can be at one place, where reads
/// give all of theirs ORed and writes go to each.
#[derive(Clone, Copy, Debug, Default)]
struct Page {
    count: u8,
    banks: [u8; 9],
}

impl Page {
    /// What the banks here give together, 0 with none.
    fn all<T: Unit>(&self, memory: &[u8], within: usize) -> T {
        let mut value = 0;
        for &bank in &self.banks[..self.count as usize] {
            value |= T::get(memory, bank as usize * PAGE | within).word();
        }
        T::from_word(value)
    }
}

/// One of the places banks can be put, `N` pages long, `N` being a power of two.
#[derive(Clone, Debug)]
pub struct Map<const N: usize>([Page; N]);

impl<const N: usize> Map<N> {
    fn new() -> Self {
        Self([Page::default(); N])
    }

    fn clear(&mut self) {
        self.0 = [Page::default(); N];
    }

    fn put(&mut self, bank: usize, at: usize) {
        self.put_start(bank, at, BANKS[bank].1);
    }

    /// Puts the first `size` bytes of a bank at `at`.
    fn put_start(&mut self, bank: usize, at: usize, size: usize) {
        let from = BANKS[bank].0;
        for n in 0..size / PAGE {
            let page = &mut self.0[(at / PAGE + n) % N];
            page.banks[page.count as usize] = (from / PAGE + n) as u8;
            page.count += 1;
        }
    }

    #[inline(always)]
    fn read<T: Unit>(&self, memory: &[u8], addr: u32) -> T {
        let page = &self.0[addr as usize / PAGE % N];
        let within = addr as usize % PAGE;
        if page.count == 1 {
            return T::get(memory, page.banks[0] as usize * PAGE | within);
        }
        page.all(memory, within)
    }

    /// Tells whether anything there is another value now.
    #[inline(always)]
    fn write<T: Unit>(&self, memory: &mut [u8], touched: &mut Touched, addr: u32, value: T) -> bool {
        let page = &self.0[addr as usize / PAGE % N];
        let mut changed = false;
        for &bank in &page.banks[..page.count as usize] {
            let at = bank as usize * PAGE | addr as usize % PAGE;
            if value.replace(memory, at) {
                touched.touch(at);
                changed = true;
            }
        }
        changed
    }
}

/// What a 2D engine sees of one of its memories.
#[derive(Clone, Copy)]
pub struct View<'a> {
    memory: &'a [u8],
    pages: &'a [Page],
}

impl<'a> View<'a> {
    /// The bytes from `addr` on, as far as they are of one bank after the other in `memory`, but
    /// not past the end.
    pub fn piece(&self, addr: usize) -> &'a [u8] {
        let first = addr / PAGE & (self.pages.len() - 1);
        let from = self.pages[first].banks[0] as usize;
        let in_a_row = |&(n, page): &(usize, &Page)| {
            page.count == 1 && page.banks[0] as usize == from + n
        };
        let count = self.pages[first..].iter().enumerate().take_while(in_a_row).count();
        if count == 0 { &[] } else { &self.memory[from * PAGE + addr % PAGE..(from + count) * PAGE] }
    }

    /// Where in `Vram::memory` the byte at `addr` is, if one bank alone is there.
    pub fn place(&self, addr: usize) -> Option<usize> {
        let page = &self.pages[addr / PAGE & (self.pages.len() - 1)];
        (page.count == 1).then(|| page.banks[0] as usize * PAGE | addr % PAGE)
    }

    /// Adds everything in it to `out`.
    pub fn all(&self, out: &mut Vec<u8>) {
        for (n, page) in self.pages.iter().enumerate() {
            match page.count {
                0 => out.resize(out.len() + PAGE, 0),
                1 => out.extend(&self.piece(n * PAGE)[..PAGE]),
                _ => out.extend((0..PAGE).map(|at| self.read::<u8>(n * PAGE + at))),
            }
        }
    }

    /// The value at `addr`, which goes round past the end.
    #[inline(always)]
    pub fn read<T: Unit>(&self, addr: usize) -> T {
        let page = &self.pages[addr / PAGE & (self.pages.len() - 1)];
        let within = addr % PAGE;
        if page.count == 1 {
            return T::get(self.memory, page.banks[0] as usize * PAGE | within);
        }
        page.all(self.memory, within)
    }
}

/// The memories of a 2D engine.
#[derive(Clone, Copy)]
pub struct Views<'a> {
    pub bg: View<'a>,
    pub obj: View<'a>,
    pub bg_palette: View<'a>,
    pub obj_palette: View<'a>,
}

/// How often what is drawn from has changed. Memory only changes for the 3D engine when a bank
/// comes or goes, as nothing can write to those it has.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Changes {
    /// What each 2D engine sees: banks, and the palettes and objects besides, which are not here.
    pub engines: [u64; 2],
    pub textures: u64,
}

/// The pieces of memory that have changed since a painter's copy was last told, a bit each.
#[derive(Clone, Debug)]
struct Touched([u64; PIECES.div_ceil(64)]);

impl Touched {
    /// Every piece: a copy made anew has nothing.
    fn all() -> Self {
        Self([!0; PIECES.div_ceil(64)])
    }

    #[inline(always)]
    fn touch(&mut self, at: usize) {
        self.0[at / PIECE / 64] |= 1 << (at / PIECE % 64);
    }
}

/// What makes a copy as this memory is.
pub struct Update {
    control: [u8; 9],
    changes: Changes,
    pieces: Vec<u16>,
    bytes: Vec<u8>,
}

/// What a copy was told of last, besides the bytes.
pub type Told = ([u8; 9], Changes);

#[derive(Debug)]
pub struct Vram {
    pub memory: Vec<u8>,
    /// VRAMCNT of each bank.
    control: [u8; 9],
    bg_a: Map<32>,
    obj_a: Map<16>,
    bg_b: Map<8>,
    obj_b: Map<8>,
    /// LCDC mode, 1 MB with the banks at its start.
    lcdc: Map<64>,
    arm7: Map<16>,
    /// The extended palettes, which the CPUs do not see: the backgrounds' four slots of 8 KB,
    /// and the objects' one at the start of its page.
    bg_palette: [Map<2>; 2],
    obj_palette: [Map<1>; 2],
    /// The 3D engine's four slots of 128 KB, and its palettes' six of 16.
    texture: Map<32>,
    texture_palette: Map<8>,
    pub changes: Changes,
    touched: Touched,
}
snapshot!(Vram {
    memory: Vec<u8>,
    control: [u8; 9],
} skip { bg_a, obj_a, bg_b, obj_b, lcdc, arm7, bg_palette, obj_palette, texture, texture_palette,
    changes, touched });

impl Clone for Vram {
    fn clone(&self) -> Self {
        let mut new = Self::new();
        new.clone_from(self);
        new
    }

    fn clone_from(&mut self, other: &Self) {
        self.memory.copy_from_slice(&other.memory);
        self.control = other.control;
        self.changes = other.changes.clone();
        self.place_all();
        self.touched = Touched::all();
    }
}

impl Vram {
    pub fn new() -> Self {
        Self {
            memory: vec![0; SIZE],
            control: [0; 9],
            bg_a: Map::new(),
            obj_a: Map::new(),
            bg_b: Map::new(),
            obj_b: Map::new(),
            lcdc: Map::new(),
            arm7: Map::new(),
            bg_palette: [Map::new(), Map::new()],
            obj_palette: [Map::new(), Map::new()],
            texture: Map::new(),
            texture_palette: Map::new(),
            changes: Changes::default(),
            touched: Touched::all(),
        }
    }

    /// What has changed since `told`, `None` for nothing.
    pub fn take_update(&mut self, told: &mut Option<Told>, used: &mut Vec<Update>) -> Option<Update> {
        let now = (self.control, self.changes.clone());
        if self.touched.0 == [0; PIECES.div_ceil(64)] && told.as_ref() == Some(&now) {
            return None;
        }
        if told.is_none() {
            // Nobody knows what the copy has.
            self.touched = Touched::all();
        }
        *told = Some(now);
        let (mut pieces, mut bytes) = used.pop().map_or_else(Default::default, |used| (used.pieces, used.bytes));
        pieces.clear();
        bytes.clear();
        for (n, bits) in self.touched.0.iter_mut().enumerate() {
            while *bits != 0 {
                let piece = n * 64 + bits.trailing_zeros() as usize;
                *bits &= *bits - 1;
                if piece < PIECES {
                    pieces.push(piece as u16);
                    bytes.extend_from_slice(&self.memory[piece * PIECE..][..PIECE]);
                }
            }
        }
        Some(Update { control: self.control, changes: self.changes.clone(), pieces, bytes })
    }

    /// Follows the memory that `update` is of.
    pub fn update(&mut self, update: &Update) {
        for (&piece, bytes) in update.pieces.iter().zip(update.bytes.as_chunks::<PIECE>().0) {
            self.memory[piece as usize * PIECE..][..PIECE].copy_from_slice(bytes);
        }
        self.changes = update.changes.clone();
        if self.control != update.control {
            self.control = update.control;
            self.place_all();
        }
    }

    pub fn views(&self, engine: usize) -> Views<'_> {
        let view = |pages| View { memory: &self.memory, pages };
        let (bg, obj) = if engine == 0 {
            (&self.bg_a.0[..], &self.obj_a.0[..])
        } else {
            (&self.bg_b.0[..], &self.obj_b.0[..])
        };
        Views {
            bg: view(bg),
            obj: view(obj),
            bg_palette: view(&self.bg_palette[engine].0),
            obj_palette: view(&self.obj_palette[engine].0),
        }
    }

    /// The textures, and their palettes.
    pub fn textures(&self) -> (View<'_>, View<'_>) {
        let view = |pages| View { memory: &self.memory, pages };
        (view(&self.texture.0), view(&self.texture_palette.0))
    }

    /// VRAMSTAT: whether banks C and D are the ARM7's.
    pub fn arm7_status(&self) -> u32 {
        let given = |bank: usize| (self.control[bank] & 0x87 == 0x82) as u32;
        given(2) | given(3) << 1
    }

    /// Word `n` of VRAMCNT, with nothing for WRAMCNT in the second. GBATEK has the registers as
    /// write only, but devkitPro's library finds the banks for its textures by reading them.
    pub fn controls(&self, n: usize) -> u32 {
        let of = |banks: &[u8]| banks.iter().rev().fold(0, |all, &bank| all << 8 | bank as u32);
        of([&self.control[..4], &self.control[4..7], &self.control[7..]][n])
    }

    pub fn control(&mut self, bank: usize, value: u8) {
        let writable = match bank {
            0 | 1 => 0x9B,
            4 => 0x87,
            7 | 8 => 0x83,
            _ => 0x9F,
        };
        let (old, new) = (self.control[bank], value & writable);
        if old == new {
            return;
        }
        self.control[bank] = new;
        self.place_all();
        let users = users(bank, old) | users(bank, new);
        self.changes.engines[0] += (users & user::A != 0) as u64;
        self.changes.engines[1] += (users & user::B != 0) as u64;
        self.changes.textures += (users & user::TEXTURES != 0) as u64;
    }

    /// Works out what is where from the registers.
    pub(crate) fn place_all(&mut self) {
        self.bg_a.clear();
        self.obj_a.clear();
        self.bg_b.clear();
        self.obj_b.clear();
        self.lcdc.clear();
        self.arm7.clear();
        self.bg_palette.iter_mut().for_each(Map::clear);
        self.obj_palette.iter_mut().for_each(Map::clear);
        self.texture.clear();
        self.texture_palette.clear();
        for bank in 0..9 {
            self.place(bank);
        }
    }

    fn place(&mut self, bank: usize) {
        let control = self.control[bank];
        if control & 0x80 == 0 {
            return;
        }
        let ofs = (control >> 3 & 3) as usize;
        // Where banks F and G go in engine A's memories.
        let small = 0x4000 * (ofs & 1) + 0x10000 * (ofs >> 1);
        match (bank, control & 7) {
            (_, 0) => self.lcdc.put(bank, BANKS[bank].0),
            (0..=3, 1) => self.bg_a.put(bank, 0x20000 * ofs),
            (4, 1) => self.bg_a.put(bank, 0),
            (5 | 6, 1) => self.bg_a.put(bank, small),
            (7, 1) => self.bg_b.put(bank, 0),
            (8, 1) => self.bg_b.put(bank, 0x8000),
            (0 | 1, 2) => self.obj_a.put(bank, 0x20000 * (ofs & 1)),
            (2 | 3, 2) => self.arm7.put(bank, 0x20000 * (ofs & 1)),
            (4, 2) => self.obj_a.put(bank, 0),
            (5 | 6, 2) => self.obj_a.put(bank, small),
            (8, 2) => self.obj_b.put(bank, 0),
            (2, 4) => self.bg_b.put(bank, 0),
            (3, 4) => self.obj_b.put(bank, 0),
            (4, 4) => self.bg_palette[0].put_start(bank, 0, 0x8000),
            (5 | 6, 4) => self.bg_palette[0].put(bank, 0x4000 * (ofs & 1)),
            (7, 2) => self.bg_palette[1].put(bank, 0),
            (5 | 6, 5) => self.obj_palette[0].put(bank, 0),
            (8, 3) => self.obj_palette[1].put(bank, 0),
            (0..=3, 3) => self.texture.put(bank, 0x20000 * ofs),
            (4, 3) => self.texture_palette.put(bank, 0),
            (5 | 6, 3) => self.texture_palette.put(bank, small),
            _ => {}
        }
    }

    #[inline(always)]
    pub fn read9<T: Unit>(&self, addr: u32) -> T {
        let memory = &self.memory[..];
        match addr >> 21 & 7 {
            0 => self.bg_a.read(memory, addr),
            1 => self.bg_b.read(memory, addr),
            2 => self.obj_a.read(memory, addr),
            3 => self.obj_b.read(memory, addr),
            _ => self.lcdc.read(memory, addr),
        }
    }

    /// The bus only brings halfwords and words here.
    #[inline(always)]
    pub fn write9<T: Unit>(&mut self, addr: u32, value: T) {
        let (memory, touched) = (&mut self.memory[..], &mut self.touched);
        let changed = match addr >> 21 & 7 {
            0 => self.bg_a.write(memory, touched, addr, value),
            1 => self.bg_b.write(memory, touched, addr, value),
            2 => self.obj_a.write(memory, touched, addr, value),
            3 => self.obj_b.write(memory, touched, addr, value),
            _ => {
                self.lcdc.write(memory, touched, addr, value);
                return;
            }
        };
        self.changes.engines[addr as usize >> 21 & 1] += changed as u64;
    }

    pub fn read7<T: Unit>(&self, addr: u32) -> T {
        self.arm7.read(&self.memory, addr)
    }

    pub fn write7<T: Unit>(&mut self, addr: u32, value: T) {
        self.arm7.write(&mut self.memory, &mut self.touched, addr, value);
    }

    /// Bank A to D's bytes, for its display as it is and for the capture, while it is in LCDC
    /// mode.
    pub fn whole_bank(&self, bank: usize) -> Option<&[u8]> {
        self.bank_range(bank).map(|range| &self.memory[range])
    }

    /// The same to write to, within the `size` bytes from `at`, which goes round past the end.
    pub fn whole_bank_mut(&mut self, bank: usize, at: usize, size: usize) -> Option<&mut [u8]> {
        let range = self.bank_range(bank)?;
        for at in (at..at + size).step_by(PIECE.min(size)) {
            self.touched.touch(range.start + at % range.len());
        }
        Some(&mut self.memory[range])
    }

    fn bank_range(&self, bank: usize) -> Option<std::ops::Range<usize>> {
        let (from, size) = BANKS[bank];
        (self.control[bank] & 0x87 == 0x80).then(|| from..from + size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn users_are_those_that_see_a_bank() {
        for bank in 0..9 {
            for control in 0..=255 {
                let mut vram = Vram::new();
                vram.control[bank] = control;
                vram.place_all();
                let sees = |view: View| view.pages.iter().any(|page| page.count != 0);
                let engine = |n| {
                    let views = vram.views(n);
                    [views.bg, views.obj, views.bg_palette, views.obj_palette].into_iter().any(sees)
                };
                let (textures, palettes) = vram.textures();
                let expected = engine(0) as u8 * user::A
                    | engine(1) as u8 * user::B
                    | (sees(textures) || sees(palettes)) as u8 * user::TEXTURES;
                assert_eq!(users(bank, control), expected, "bank {bank}, {control:02X}");
            }
        }
    }

    #[test]
    fn pieces_hold_what_reads_give() {
        let mut vram = Vram::new();
        for (at, byte) in vram.memory.iter_mut().enumerate() {
            *byte = (at / 7 ^ at >> 14) as u8;
        }
        // Banks A and B in a row, D where C is, then a slot with nothing.
        for (bank, slot) in [(0, 0), (1, 1), (2, 2), (3, 2)] {
            vram.control(bank, 0x83 | slot << 3);
        }
        let (view, _) = vram.textures();
        for (at, length) in [(0, 0x4_0000), (0x1_2348, 0x2_DCB8), (0x4_0000, 0), (0x7_0000, 0)] {
            let piece = view.piece(at);
            assert_eq!(piece.len(), length);
            for (n, &byte) in piece.iter().enumerate() {
                assert_eq!(byte, view.read::<u8>(at + n));
            }
        }
    }
}
