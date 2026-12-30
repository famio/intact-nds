//! Pictures drawn by the 2D engines against what GBATEK's rules give, worked out by hand.

use crate::firmware::Settings;
use crate::nds::Dumps;
use crate::system::Keys;
use crate::{HEIGHT, Nds, WIDTH};

const A: u32 = 0x0400_0000;
const B: u32 = 0x0400_1000;
const PALETTE: u32 = 0x0500_0000;
const OAM: u32 = 0x0700_0000;
const BG: u32 = 0x0600_0000;
const BG_B: u32 = 0x0620_0000;
const OBJ: u32 = 0x0640_0000;
const OBJ_B: u32 = 0x0660_0000;
// Banks in LCDC mode.
const BANK_A: u32 = 0x0680_0000;
const BANK_B: u32 = 0x0682_0000;
const BANK_D: u32 = 0x0686_0000;
const BANK_E: u32 = 0x0688_0000;
const BANK_F: u32 = 0x0689_0000;

/// DISPCNT: the layers on.
const SHOWN: u32 = 1 << 16;
const BG0: u32 = 1 << 8;
const BG1: u32 = 1 << 9;
const BG2: u32 = 1 << 10;
const BG3: u32 = 1 << 11;
const OBJS: u32 = 1 << 12;

// 15-bit colours, and the same as the screens show them.
const RED: u16 = 0x001F;
const GREEN: u16 = 0x03E0;
const BLUE: u16 = 0x7C00;
const GREY: u16 = 0x4210; // 16 of 31 each
const R: u32 = 0x00_00_3F;
const G: u32 = 0x00_3F_00;
const B_: u32 = 0x3F_00_00;
const GR: u32 = 0x21_21_21;
const K: u32 = 0;
const W: u32 = 0x3F_3F_3F;

pub(crate) struct Screen(pub Nds);

impl Screen {
    /// With engine A's screen above, bank A its backgrounds', B its objects', C and D engine
    /// B's, and every object hidden.
    pub(crate) fn new() -> Self {
        let mut rom = vec![0; 0x1000];
        for cpu in 0..2 {
            let at = 0x20 + cpu * 0x10;
            rom[at + 1] = 2; // from 0200h
            let to = [0x0200_0000_u32, 0x0238_0000][cpu].to_le_bytes();
            rom[at + 4..at + 8].copy_from_slice(&to);
            rom[at + 8..at + 12].copy_from_slice(&to);
            rom[at + 12] = 4;
        }
        rom[0x200..0x204].copy_from_slice(&0xEAFF_FFFE_u32.to_le_bytes());
        let nds = Nds::new(rom, &Settings::default(), Dumps::default(), 48_000).unwrap();
        let mut screen = Self(nds);
        for (bank, control) in [0x81, 0x82, 0x84, 0x84].into_iter().enumerate() {
            screen.bank(bank as u32, control);
        }
        for n in 0..256 {
            screen.half(OAM + n * 8, 0x200);
        }
        for n in 0..4 {
            // The affine backgrounds are neither turned nor scaled.
            let base = [A, B][n as usize / 2] + 0x20 + n % 2 * 0x10;
            screen.half(base, 0x100);
            screen.half(base + 6, 0x100);
        }
        screen
    }

    pub(crate) fn half(&mut self, at: u32, value: u16) {
        self.0.system.write9(at, value);
    }

    pub(crate) fn word(&mut self, at: u32, value: u32) {
        self.0.system.write9(at, value);
    }

    pub(crate) fn bank(&mut self, bank: u32, control: u8) {
        // H and I are past WRAMCNT.
        self.0.system.write9(A + 0x240 + bank + (bank > 6) as u32, control);
    }

    pub(crate) fn halves(&mut self, at: u32, values: &[u16]) {
        for (n, &value) in values.iter().enumerate() {
            self.half(at + n as u32 * 2, value);
        }
    }

    /// A 16-colour tile whose rows are all 1 2 3 4 5 6 7 8, but the first all `corner`.
    fn tile16(&mut self, at: u32, corner: u32) {
        self.word(at, corner * 0x1111_1111);
        for row in 1..8 {
            self.word(at + row * 4, 0x8765_4321);
        }
    }

    /// Fills a tile with one colour number.
    fn flat16(&mut self, at: u32, index: u32) {
        (0..8).for_each(|row| self.word(at + row * 4, index * 0x1111_1111));
    }

    fn flat256(&mut self, at: u32, index: u32) {
        (0..16).for_each(|n| self.word(at + n * 4, index * 0x0101_0101));
    }

    fn object(&mut self, n: u32, attributes: [u16; 3]) {
        self.halves(OAM + n * 8, &attributes);
    }

    /// Two frames: what is set now holds for all of the second.
    pub(crate) fn draw(&mut self) {
        for _ in 0..2 {
            self.0.play(Keys::default(), None);
        }
    }

    /// To the middle of a line's drawing.
    pub(crate) fn to_line(&mut self, line: u16) {
        while self.0.system.lcd.line != line {
            self.0.turn(crate::system::NEVER);
        }
        let middle = self.0.system.lcd.since + 1500;
        while self.0.system.now[0] < middle {
            self.0.turn(crate::system::NEVER);
        }
        assert_eq!(self.0.system.lcd.line, line);
        self.0.system.finish_painting();
    }

    pub(crate) fn at(&self, x: usize, y: usize) -> u32 {
        self.0.system.lcd.picture()[y * WIDTH + x]
    }

    pub(crate) fn row<const N: usize>(&self, x: usize, y: usize) -> [u32; N] {
        std::array::from_fn(|n| self.at(x + n, y))
    }

    pub(crate) fn column<const N: usize>(&self, x: usize, y: usize) -> [u32; N] {
        std::array::from_fn(|n| self.at(x, y + n))
    }

    /// The columns where a row's colour changes.
    fn edges(&self, y: usize) -> Vec<usize> {
        (1..WIDTH).filter(|&x| self.at(x, y) != self.at(x - 1, y)).collect()
    }
}

/// Reds from 1 on, as `tile16`'s colours, and how they show: twice plus one.
const STEPS: [u16; 9] = [0, 1, 2, 3, 4, 5, 6, 7, 8];

#[test]
fn text_background() {
    let mut s = Screen::new();
    s.halves(PALETTE, &STEPS);
    s.half(PALETTE + 0x20 + 2, GREEN); // palette 1, colour 1
    // Tiles at 64K + 16K, maps at 128K + 2K: DISPCNT's steps and BG0CNT's.
    let (tiles, map) = (BG + 0x1_4000, BG + 0x1_0000 + 0x800);
    s.tile16(tiles + 32, 1);
    s.half(map, 1);
    s.half(map + 2, 1 | 1 << 10); // flipped across
    s.half(map + 4, 1 | 1 << 11); // and down
    s.half(map + 6, 1 | 1 << 12); // palette 1
    s.half(A + 8, 1 << 2 | 1 << 8);
    s.word(A, SHOWN | BG0 | 1 << 24 | 1 << 27);
    s.draw();
    assert_eq!(s.row(0, 0), [3; 16]);
    assert_eq!(s.row(0, 1), [3, 5, 7, 9, 11, 13, 15, 17, 17, 15, 13, 11, 9, 7, 5, 3]);
    assert_eq!(s.row(16, 0), [3, 5, 7, 9, 11, 13, 15, 17]);
    assert_eq!(s.row(16, 7), [3; 8]);
    assert_eq!(s.row(24, 0), [G; 8]);
    // Tile 0 is empty.
    assert_eq!(s.row(32, 0), [K; 224]);
    // Scrolled by 3 and 1, and over the edge at 256.
    s.word(A + 0x10, 3 | 1 << 16);
    s.draw();
    assert_eq!(s.row(0, 0), [9, 11, 13, 15, 17, 17, 15, 13]);
    s.word(A + 0x10, 0xFE | 1 << 16);
    s.draw();
    assert_eq!(s.row(0, 0), [K, K, 3, 5]);
}

#[test]
fn text_background_of_four_maps() {
    let mut s = Screen::new();
    s.halves(PALETTE, &[0, RED, GREEN, BLUE, GREY]);
    for n in 0..4 {
        s.flat16(BG + 0x4000 + (n + 1) * 32, n + 1);
        // Each map's first tile.
        s.half(BG + n * 0x800, n as u16 + 1);
    }
    s.half(A + 8, 1 << 2 | 3 << 14);
    s.word(A, SHOWN | BG0);
    for (offset, color) in [(0, R), (0x100, G), (0x100 << 16, B_), (0x0100_0100, GR)] {
        s.word(A + 0x10, offset);
        s.draw();
        assert_eq!((s.at(7, 7), s.at(8, 8)), (color, K), "{offset:X}");
    }
    // Two maps down the page: the second is the third above.
    s.half(A + 8, 1 << 2 | 2 << 14);
    s.word(A + 0x10, 0x0100_0100);
    s.draw();
    assert_eq!(s.at(0, 0), G);
}

#[test]
fn text_background_with_extended_palettes() {
    let mut s = Screen::new();
    s.bank(4, 0x80);
    for slot in 0..4 {
        // Slot `slot`, palette 5, colour 2.
        s.half(BANK_E + slot * 0x2000 + 5 * 0x200 + 4, [RED, GREEN, BLUE, GREY][slot as usize]);
    }
    s.bank(4, 0x84);
    s.half(PALETTE + 4, 0x7FFF);
    s.flat256(BG + 0x4000 + 64, 2);
    s.half(BG, 5 << 12 | 1);
    let control = 1 << 2 | 1 << 7;
    for bg in 0..4_u32 {
        let shown = SHOWN | BG0 << bg;
        s.half(A + 8 + bg * 2, control);
        s.word(A, shown | 1 << 30);
        s.draw();
        assert_eq!(s.at(0, 0), [R, G, B_, GR][bg as usize]);
        // For backgrounds 0 and 1 bit 13 picks the slot two on.
        if bg < 2 {
            s.half(A + 8 + bg * 2, control | 1 << 13);
            s.draw();
            assert_eq!(s.at(0, 0), [B_, GR][bg as usize]);
        }
        s.word(A, shown);
        s.draw();
        assert_eq!(s.at(0, 0), W);
    }
    // Engine B's come from bank H.
    s.bank(7, 0x80);
    s.half(0x0689_8000 + 5 * 0x200 + 4, BLUE);
    s.bank(7, 0x82);
    s.flat256(BG_B + 0x4000 + 64, 2);
    s.half(BG_B, 5 << 12 | 1);
    s.half(B + 8, control);
    s.word(B, SHOWN | BG0 | 1 << 30);
    s.draw();
    assert_eq!(s.at(0, HEIGHT), B_);
}

#[test]
fn affine_background() {
    let mut s = Screen::new();
    s.halves(PALETTE, &[0, RED, GREEN]);
    s.flat256(BG + 0x4000 + 64, 1);
    s.flat256(BG + 0x4000 + 128, 2);
    // 16 x 16 tiles: the first of the first row red, the last green; the second row's first
    // green.
    s.half(BG, 1);
    s.half(BG + 14, 2 << 8);
    s.half(BG + 16, 2);
    s.half(A + 0xC, 1 << 2);
    s.word(A, SHOWN | BG2 | 2);
    s.draw();
    assert_eq!(s.edges(0), [8, 120, 128]);
    assert_eq!((s.at(0, 0), s.at(127, 0), s.at(0, 8), s.at(0, 16)), (R, G, G, K));
    // Round and round.
    s.half(A + 0xC, 1 << 2 | 1 << 13);
    s.draw();
    assert_eq!(s.edges(0), [8, 120, 128, 136, 248]);
    assert_eq!((s.at(128, 0), s.at(0, 128)), (R, R));
    // From -4, -2 on, at half steps across: eight clear pixels, then sixteen red.
    s.half(A + 0xC, 1 << 2);
    s.word(A + 0x28, -0x400_i32 as u32);
    s.word(A + 0x2C, -0x200_i32 as u32);
    s.half(A + 0x20, 0x80);
    s.draw();
    assert_eq!(s.edges(2), [8, 24, 248]);
    assert_eq!((s.at(8, 1), s.at(8, 2)), (K, R));
    // A quarter turn: going right goes down the picture, and going down goes left from 7.
    s.word(A + 0x20, 0xFF00 << 16);
    s.word(A + 0x24, 0x100);
    s.word(A + 0x28, 0x700);
    s.word(A + 0x2C, 0);
    s.draw();
    assert_eq!(s.row(6, 0), [R, R, G, G]);
    assert_eq!(s.column(0, 6), [R, R, K, K]);
}

#[test]
fn reference_points_count_from_the_next_line() {
    let mut s = Screen::new();
    // A direct colour bitmap whose rows are 0, 1, 2... of green.
    for y in 0..32 {
        s.half(BG + y * 256, (y as u16) << 5 | 0x8000);
    }
    s.half(A + 0xC, 1 << 7 | 1 << 2);
    s.word(A, SHOWN | BG2 | 5);
    s.0.play(Keys::default(), None);
    s.to_line(10);
    s.word(A + 0x2C, 2 << 8);
    s.0.play(Keys::default(), None);
    // Line 11 has the row written, not the one after it.
    assert_eq!(s.column(0, 9), [19, 21, 5, 7].map(|green| green << 8));
    // The next frame starts from it.
    s.0.play(Keys::default(), None);
    assert_eq!(s.at(0, 0), 5 << 8);
}

/// A game that sets the line back has frames that end before the V-blank.
#[test]
fn a_state_from_within_a_picture_is_the_same_unwatched() {
    let states = [true, false].map(|watched| {
        let mut s = Screen::new();
        s.half(A + 0x304, 0x820F);
        s.word(A + 0x350, 0x1F_001F);
        s.0.set_watched(watched);
        s.0.play(Keys::default(), None);
        s.0.begin_frame(Keys::default(), None);
        s.to_line(210);
        s.half(A + 6, 204);
        while !s.0.frame_over() {
            s.0.turn(crate::system::NEVER);
        }
        s.0.end_frame();
        assert!((100..HEIGHT as u16).contains(&s.0.system.lcd.line));
        assert!(!s.0.system.raster.picture.is_empty());
        let mut state = Vec::new();
        s.0.save_state(&mut state);
        state
    });
    assert!(states[0] == states[1]);
}

#[test]
fn a_mosaic_goes_on_over_lines_not_drawn() {
    let mut s = Screen::new();
    for y in 0..32 {
        s.half(BG + y * 256, (y as u16 + 1) << 5 | 0x8000);
    }
    s.half(A + 0xC, 1 << 7 | 1 << 2 | 1 << 6);
    s.half(A + 0x4C, 7 << 4);
    s.word(A, SHOWN | BG2 | 5 | 1 << 7);
    s.0.play(Keys::default(), None);
    s.to_line(10);
    s.word(A, SHOWN | BG2 | 5);
    s.0.play(Keys::default(), None);
    assert_eq!((s.at(0, 9), s.at(0, 12), s.at(0, 16)), (W, 19 << 8, 35 << 8));
}

#[test]
fn extended_backgrounds() {
    let mut s = Screen::new();
    s.halves(PALETTE, &[0, RED, GREEN, BLUE]);
    s.bank(4, 0x80);
    s.half(BANK_E + 3 * 0x2000 + 2 * 0x200 + 2, GREY);
    s.bank(4, 0x84);
    // Halfword maps: a tile red but for its first pixel, green.
    s.flat256(BG + 0x4000 + 64, 1);
    s.half(BG + 0x4000 + 64, 0x0102);
    s.halves(BG, &[1, 1 | 1 << 10, 1 | 1 << 11, 1 | 2 << 12]);
    s.half(A + 0xE, 1 << 2);
    s.word(A, SHOWN | BG3 | 3);
    s.draw();
    assert_eq!((s.at(0, 0), s.at(1, 0), s.at(15, 0), s.at(8, 0)), (G, R, G, R));
    assert_eq!((s.at(16, 0), s.at(16, 7), s.at(24, 1)), (R, G, R));
    s.word(A, SHOWN | BG3 | 3 | 1 << 30);
    s.draw();
    // Only palette 2 has a colour 1; the others are black, not clear.
    assert_eq!((s.at(1, 0), s.at(24, 1)), (K, GR));

    // 256 colours, 512 x 256, from 16K on; DISPCNT's 64K do not count.
    s.half(BG + 0x4000, 0x0201);
    s.half(BG + 0x4000 + 512 + 254, 0x0300);
    s.half(A + 0xE, 1 << 7 | 1 << 8 | 2 << 14);
    s.word(A, SHOWN | BG3 | 3 | 1 << 27);
    s.draw();
    assert_eq!((s.row(0, 0), s.at(255, 1)), ([R, G], B_));

    // Direct colours, 128 x 128: only those with bit 15.
    s.halves(BG + 0x4000, &[RED | 0x8000, GREEN, BLUE | 0x8000]);
    s.half(BG + 0x4000 + 256, GREEN | 0x8000);
    s.half(A + 0xE, 1 << 7 | 1 << 2 | 1 << 8);
    s.draw();
    assert_eq!((s.row(0, 0), s.at(0, 1)), ([R, K, B_], G));
    // The next rows are 128 pixels on.
    assert_eq!(s.at(128, 0), K);
}

#[test]
fn large_background() {
    let mut s = Screen::new();
    // All of engine A's 512K.
    for bank in 0..4 {
        s.bank(bank, 0x81 | (bank as u8) << 3);
    }
    s.halves(PALETTE, &[0, RED, GREEN]);
    s.half(BG + 1000 * 512 + 300, 1);
    s.half(BG + 300 * 1024 + 1000, 2);
    s.word(A, SHOWN | BG2 | 6);
    s.half(A + 0xC, 0x1F << 8);
    s.word(A + 0x28, 300 << 8);
    s.word(A + 0x2C, 1000 << 8);
    s.draw();
    assert_eq!((s.at(0, 0), s.at(1, 0)), (R, K));
    s.half(A + 0xC, 1 << 14);
    s.word(A + 0x28, 1000 << 8);
    s.word(A + 0x2C, 300 << 8);
    s.draw();
    assert_eq!((s.at(0, 0), s.at(1, 0)), (G, K));
    // Engine B has none.
    s.bank(2, 0x84);
    s.half(PALETTE + 0x402, RED);
    s.half(BG_B, 0x0101);
    s.word(B, SHOWN | BG2 | 6);
    s.draw();
    assert_eq!(s.at(0, HEIGHT), K);
}

#[test]
fn engine_b_from_the_small_banks() {
    let mut s = Screen::new();
    s.bank(2, 0);
    s.bank(7, 0x81);
    s.bank(8, 0x81);
    s.half(PALETTE + 0x402, RED);
    // Bank I is at 32K, after H.
    s.flat16(BG_B + 0x8000 + 32, 1);
    s.half(BG_B, 1);
    s.half(B + 8, 2 << 2);
    s.word(B, SHOWN | BG0);
    s.draw();
    assert_eq!((s.at(0, HEIGHT), s.at(8, HEIGHT)), (R, K));
    s.bank(8, 0x80);
    assert_eq!(s.0.system.read9::<u32>(0x068A_0000 + 32), 0x1111_1111);
}

#[test]
fn an_engine_without_power_is_black() {
    let mut s = Screen::new();
    s.half(PALETTE, RED);
    s.half(PALETTE + 0x400, GREEN);
    s.word(A, SHOWN);
    s.word(B, SHOWN);
    s.half(A + 0x304, 0x8201);
    s.draw();
    assert_eq!((s.at(0, 0), s.at(0, HEIGHT)), (K, G));
}

/// Backgrounds 0 to 3 each all one colour, and the backdrop black.
fn flat_backgrounds() -> Screen {
    let mut s = Screen::new();
    s.halves(PALETTE, &[0, RED, GREEN, BLUE, GREY]);
    for n in 0..4 {
        s.flat16(BG + 0x4000 + n * 32, n + 1);
        for at in 0..32 * 32 {
            s.half(BG + n * 0x800 + at * 2, n as u16);
        }
        s.half(A + 8 + n * 2, 1 << 2 | (n as u16) << 8);
    }
    s
}

#[test]
fn the_order_of_layers() {
    let mut s = flat_backgrounds();
    let all = SHOWN | BG0 | BG1 | BG2 | BG3;
    let priorities = |s: &mut Screen, order: [u16; 4]| {
        for (n, priority) in order.into_iter().enumerate() {
            s.half(A + 8 + n as u32 * 2, 1 << 2 | (n as u16) << 8 | priority);
        }
        s.draw();
        s.at(0, 0)
    };
    s.word(A, all);
    assert_eq!(priorities(&mut s, [0, 0, 0, 0]), R);
    assert_eq!(priorities(&mut s, [1, 0, 0, 0]), G);
    assert_eq!(priorities(&mut s, [3, 3, 2, 2]), B_);
    assert_eq!(priorities(&mut s, [3, 2, 1, 0]), GR);
    // An object goes before a background of its priority, and not before a better one.
    s.half(PALETTE + 0x202, 0x7FFF);
    s.flat16(OBJ, 1);
    s.object(0, [0, 0, 2 << 10]);
    s.word(A, all | OBJS);
    assert_eq!(priorities(&mut s, [3, 3, 2, 2]), W);
    assert_eq!(priorities(&mut s, [3, 1, 2, 2]), G);
    // Of objects the lower priority shows first, whatever their numbers; then the number.
    s.half(PALETTE + 0x222, RED);
    s.object(1, [0, 0, 1 << 10 | 1 << 12]);
    assert_eq!(priorities(&mut s, [3, 3, 3, 3]), R);
    s.object(1, [0, 0, 2 << 10 | 1 << 12]);
    assert_eq!(priorities(&mut s, [3, 3, 3, 3]), W);
}

#[test]
fn objects_of_tiles() {
    let mut s = Screen::new();
    s.halves(PALETTE + 0x200, &STEPS);
    s.word(A, SHOWN | OBJS | 1 << 4);
    // 16 x 8, at 10, 20: two tiles one after the other.
    s.tile16(OBJ + 4 * 32, 1);
    s.flat16(OBJ + 5 * 32, 2);
    s.object(0, [20 | 1 << 14, 10, 4]);
    s.draw();
    assert_eq!((s.at(9, 20), s.at(26, 20), s.at(10, 19), s.at(10, 28)), (K, K, K, K));
    assert_eq!(s.row(10, 21), [3, 5, 7, 9, 11, 13, 15, 17, 5, 5, 5, 5, 5, 5, 5, 5]);
    // Both flips.
    s.object(0, [20 | 1 << 14, 10 | 3 << 12, 4]);
    s.draw();
    assert_eq!(s.row(10, 20), [5, 5, 5, 5, 5, 5, 5, 5, 17, 15, 13, 11, 9, 7, 5, 3]);
    assert_eq!(s.row(18, 27), [3; 8]);
    // Off the left by 8, and off the right.
    s.object(0, [20 | 1 << 14, 0x1F8, 4]);
    s.object(1, [20 | 1 << 14, 250, 4]);
    s.draw();
    assert_eq!((s.row(0, 21), s.at(8, 21)), ([5; 8], K));
    assert_eq!(s.row(250, 21), [3, 5, 7, 9, 11, 13]);
    // The step of the numbers: 4 is at 4 x 256.
    s.tile16(OBJ + 4 * 256, 3);
    s.object(0, [20, 10, 4]);
    s.object(1, [0x200, 0, 0]);
    s.word(A, SHOWN | OBJS | 1 << 4 | 3 << 20);
    s.draw();
    assert_eq!(s.at(10, 20), 7);
    // In two dimensions the row below is 32 tiles on.
    s.flat16(OBJ + (4 + 32) * 32, 6);
    s.object(0, [20 | 2 << 14, 10, 4]);
    s.word(A, SHOWN | OBJS);
    s.draw();
    assert_eq!((s.at(10, 20), s.at(10, 28)), (3, 13));
    // Of 256 colours, whose odd numbers are the even ones before.
    s.flat256(OBJ + 6 * 32, 8);
    s.object(0, [20 | 1 << 13, 10, 7]);
    s.draw();
    assert_eq!((s.at(10, 20), s.at(17, 27)), (17, 17));
}

#[test]
fn a_tall_object_shows_at_both_ends() {
    let mut s = Screen::new();
    s.half(PALETTE + 0x202, RED);
    (0..64).for_each(|n| s.flat16(OBJ + n * 32, 1));
    // 64 x 64 at twice the size, in twice the area: from line 160 to 287, which is 31.
    s.object(0, [160 | 3 << 8, 3 << 14, 0]);
    s.half(OAM + 6, 0x80);
    s.half(OAM + 30, 0x80);
    s.word(A, SHOWN | OBJS | 1 << 4);
    s.draw();
    assert_eq!(s.column(64, 30), [R, R, K, K]);
    assert_eq!(s.column(64, 158), [K, K, R, R]);
    assert_eq!(s.at(64, 191), R);
}

#[test]
fn turned_objects() {
    let mut s = Screen::new();
    s.halves(PALETTE + 0x200, &STEPS);
    s.tile16(OBJ, 1);
    s.word(A, SHOWN | OBJS | 1 << 4);
    // Parameters 3, a quarter turn: x = -(y - 4) + 4, which for row 0 is 8, off the picture.
    for (at, value) in [(6, 0), (14, 0xFF00), (22, 0x100), (30, 0)] {
        s.half(OAM + 3 * 32 + at, value);
    }
    s.object(0, [1 << 8, 3 << 9, 0]);
    s.draw();
    assert_eq!(s.column(1, 0), [K, 17, 15, 13, 11, 9, 7, 5]);
    assert_eq!(s.at(0, 1), 3);
    // In twice the area the picture is in its middle.
    s.object(0, [3 << 8, 3 << 9, 0]);
    s.draw();
    assert_eq!(s.column(5, 4), [K, 17, 15, 13, 11, 9, 7, 5, 3, K]);
    assert_eq!((s.at(3, 5), s.at(4, 5), s.at(11, 5), s.at(12, 5)), (K, 3, 17, K));
}

#[test]
fn objects_of_colours() {
    let mut s = Screen::new();
    let [red, green, blue] = [RED, GREEN, BLUE].map(|color| color | 0x8000);
    // Alpha 15 of 15; one dimension, 128 bytes a step.
    s.halves(OBJ + 3 * 128, &[red, GREEN, blue]);
    s.half(OBJ + 3 * 128 + 16, green);
    s.object(0, [3 << 10, 0, 3 | 15 << 12]);
    s.word(A, SHOWN | OBJS | 1 << 6);
    s.draw();
    assert_eq!((s.row(0, 0), s.at(0, 1)), ([R, K, B_, K], G));
    // 256 bytes a step.
    s.half(OBJ + 3 * 256, blue);
    s.word(A, SHOWN | OBJS | 1 << 6 | 1 << 22);
    s.draw();
    assert_eq!(s.at(0, 0), B_);
    // In two dimensions, 128 dots wide: number 35 is 3 across and 2 rows of 8 down, at
    // 3 x 16 + 2 x 8 x 256 bytes. 256 dots wide: 3 across and 1 down, at 3 x 16 + 8 x 512.
    s.half(OBJ + 0x1030, red);
    s.half(OBJ + 0x1130, green);
    s.half(OBJ + 0x1230, blue);
    s.object(0, [3 << 10, 0, 35 | 15 << 12]);
    s.word(A, SHOWN | OBJS);
    s.draw();
    assert_eq!(s.column(0, 0), [R, G, B_]);
    s.word(A, SHOWN | OBJS | 1 << 5);
    s.draw();
    assert_eq!(s.column(0, 0), [R, B_]);
    // Without any alpha it does not show.
    s.object(0, [3 << 10, 0, 35]);
    s.draw();
    assert_eq!(s.column(0, 0), [K, K]);
}

#[test]
fn objects_with_extended_palettes() {
    let mut s = Screen::new();
    s.bank(5, 0x80);
    s.half(BANK_F + 7 * 0x200 + 2, GREEN);
    s.bank(5, 0x85);
    s.half(PALETTE + 0x202, RED);
    s.half(PALETTE + 0x200 + 7 * 32 + 2, BLUE);
    s.flat256(OBJ, 1);
    s.flat16(OBJ + 64, 1);
    s.object(0, [1 << 13, 0, 7 << 12]);
    s.object(1, [0, 8, 2 | 7 << 12]);
    s.word(A, SHOWN | OBJS | 1 << 4 | 1 << 31);
    s.draw();
    assert_eq!((s.at(0, 0), s.at(8, 0)), (G, B_));
    s.word(A, SHOWN | OBJS | 1 << 4);
    s.draw();
    assert_eq!((s.at(0, 0), s.at(8, 0)), (R, B_));
    // Engine B's come from bank I.
    s.bank(8, 0x80);
    s.half(0x068A_0000 + 7 * 0x200 + 2, GREY);
    s.bank(8, 0x83);
    s.flat256(OBJ_B, 1);
    s.object(128, [1 << 13, 0, 7 << 12]);
    s.word(B, SHOWN | OBJS | 1 << 4 | 1 << 31);
    s.draw();
    assert_eq!(s.at(0, HEIGHT), GR);
}

#[test]
fn windows() {
    let mut s = flat_backgrounds();
    // Window 0 shows background 0, window 1 background 1, the object window 2 and outside 3.
    s.word(A + 0x48, 0x0408_0201);
    s.half(A + 0x40, 10 << 8 | 20);
    s.half(A + 0x44, 30 << 8 | 40);
    s.half(A + 0x42, 15 << 8 | 30);
    s.half(A + 0x46, 35 << 8 | 45);
    s.half(PALETTE + 0x202, RED);
    s.flat16(OBJ, 1);
    s.object(0, [38 | 2 << 10, 26, 0]);
    s.word(A, SHOWN | BG0 | BG1 | BG2 | BG3 | OBJS | 7 << 13);
    s.draw();
    assert_eq!((s.at(0, 29), s.edges(29)), (GR, vec![]));
    assert_eq!(s.edges(30), [10, 20]);
    assert_eq!((s.at(10, 30), s.at(20, 30)), (R, GR));
    // Window 0 over window 1 over the object window, to 34.
    assert_eq!(s.edges(39), [10, 20, 30, 34]);
    assert_eq!((s.at(19, 39), s.at(29, 39), s.at(33, 39)), (R, G, B_));
    assert_eq!(s.edges(40), [15, 30, 34]);
    assert_eq!(s.edges(45), [26, 34]);
    // Clear pixels are not in the object window, and its mosaic holds within the object by the
    // screen's threes: from 27, 30 and 33 on, but the first only from 28.
    s.word(OBJ, 0x1111_1110);
    s.word(OBJ + 4, 0x1111_1011);
    s.object(0, [100 | 2 << 10 | 1 << 12, 28, 0]);
    s.half(A + 0x4C, 2 << 8);
    s.draw();
    assert_eq!((s.at(28, 100), s.edges(100)), (GR, vec![30, 36]));
    // The third pixel, clear, begins the block of 30.
    assert_eq!(s.edges(101), [28, 30, 33, 36]);
    s.object(0, [100 | 2 << 10, 28, 0]);
    s.draw();
    assert_eq!(s.edges(101), [28, 30, 31, 36]);
    // To the right edge, which is 0; from 0 to 0 is nothing at all.
    s.word(A, SHOWN | BG0 | BG3 | 1 << 13);
    s.half(A + 0x40, 10 << 8);
    s.draw();
    assert_eq!((s.edges(30), s.at(255, 30)), (vec![10], R));
    s.half(A + 0x40, 0);
    s.draw();
    assert_eq!((s.edges(30), s.at(0, 30)), (vec![], GR));
    // Lines 256 to 262 open what begins at 0 to 6 before the frame does.
    s.half(A + 0x40, 10);
    s.half(A + 0x44, 6 << 8 | 40);
    s.draw();
    assert_eq!((s.at(0, 0), s.at(0, 39), s.at(0, 40)), (R, R, GR));
    s.half(A + 0x44, 7 << 8 | 40);
    s.draw();
    assert_eq!((s.at(0, 6), s.at(0, 7)), (GR, R));
}

#[test]
fn effects() {
    let mut s = flat_backgrounds();
    s.word(A, SHOWN | BG0 | BG1);
    // Red over green, each 63: 10/16 and 5/16 of it are 39.4 and 19.7.
    s.word(A + 0x50, 1 | 1 << 6 | 2 << 8 | 0x050A << 16);
    s.draw();
    assert_eq!(s.at(0, 0), 39 | 19 << 8);
    // Factors past 16 are 16. Grey, 33, with itself: 66 goes no further than 63.
    s.half(PALETTE + 2, GREY);
    s.half(PALETTE + 4, GREY);
    s.half(A + 0x52, 0x1F1F);
    s.draw();
    assert_eq!(s.at(0, 0), W);
    // The next layer is not a second target: nothing.
    s.half(A + 0x50, 1 | 1 << 6 | 4 << 8);
    s.draw();
    assert_eq!(s.at(0, 0), GR);
    // Up: 33 + 30 x 4/16 = 40. Down: 33 - 33 x 4/16 = 25.
    s.half(A + 0x54, 4);
    s.half(A + 0x50, 1 | 2 << 6);
    s.draw();
    assert_eq!(s.at(0, 0), 0x28_28_28);
    s.half(A + 0x50, 1 | 3 << 6);
    s.draw();
    assert_eq!(s.at(0, 0), 0x19_19_19);
    // A window without effects.
    s.half(A + 0x40, 10);
    s.half(A + 0x44, 192);
    s.word(A + 0x48, 0x003F_001F);
    s.word(A, SHOWN | BG0 | BG1 | 1 << 13);
    s.draw();
    assert_eq!((s.at(9, 0), s.at(10, 0)), (GR, 0x19_19_19));
    // The backdrop is a first and a second target of its own.
    s.half(PALETTE, BLUE);
    s.word(A + 0x50, 1 | 1 << 6 | 0x2000 | 0x0808 << 16);
    s.word(A, SHOWN | BG0);
    s.draw();
    assert_eq!(s.at(0, 0), 16 | 16 << 8 | 48 << 16);
}

#[test]
fn objects_that_blend() {
    let mut s = flat_backgrounds();
    s.half(PALETTE + 0x202, BLUE);
    s.flat16(OBJ, 1);
    s.object(0, [1 << 10, 0, 0]);
    s.word(A, SHOWN | BG0 | OBJS | 1 << 4 | 1 << 6);
    // A half-clear one blends whatever BLDCNT's effect and first targets, here with red.
    s.word(A + 0x50, 1 << 8 | 0x0808 << 16);
    s.draw();
    assert_eq!((s.at(0, 0), s.at(8, 0)), (31 | 31 << 16, R));
    // And takes the brightness only where what is under it is no second target.
    s.half(A + 0x54, 16);
    s.half(A + 0x50, 1 << 4 | 2 << 6 | 1 << 8);
    s.draw();
    assert_eq!(s.at(0, 0), 31 | 31 << 16);
    s.half(A + 0x50, 1 << 4 | 2 << 6);
    s.draw();
    assert_eq!(s.at(0, 0), W);
    // A bitmap's alpha of 3 is 4/16 of it and 12/16 of the red.
    s.half(OBJ, BLUE | 0x8000);
    s.object(0, [3 << 10, 0, 3 << 12]);
    s.half(A + 0x50, 1 << 8);
    s.draw();
    assert_eq!(s.at(0, 0), 47 | 15 << 16);
}

#[test]
fn mosaics() {
    let mut s = Screen::new();
    s.halves(PALETTE, &STEPS);
    s.halves(PALETTE + 0x200, &STEPS);
    // A tile whose pixels are 1 to 8 across, and on row 4 the other way round.
    s.tile16(BG + 0x4000, 0);
    s.word(BG + 0x4000 + 16, 0x1234_5678);
    s.half(A + 8, 1 << 2 | 1 << 6);
    s.half(A + 0x4C, 3 << 4 | 2);
    s.word(A, SHOWN | BG0);
    s.draw();
    // Threes across, fours down.
    assert_eq!(s.row(0, 4), [17, 17, 17, 11, 11, 11, 5, 5, 5, 15, 15, 15]);
    assert_eq!((s.row(0, 7), s.row(0, 3)), ([17, 17, 17, 11], [K; 4]));
    // The same for an affine one, by its reference point.
    for (n, color) in [1, 2, 3, 4, 5, 6, 7, 8].into_iter().enumerate() {
        for x in 0..4 {
            s.half(BG + 0x8000 + n as u32 * 128 + x * 2, color * 0x101);
        }
    }
    s.half(A + 0xC, 1 << 7 | 1 << 6 | 2 << 8);
    s.word(A, SHOWN | BG2 | 5);
    s.draw();
    assert_eq!(s.column(0, 0), [3, 3, 3, 3, 11, 11, 11, 11]);
    // An object at 1, 1: blocks go by the screen, so its first is a pixel short each way.
    s.tile16(OBJ, 8);
    s.object(0, [1 | 1 << 12, 1, 0]);
    s.half(A + 0x4C, 0x1200);
    s.word(A, SHOWN | OBJS);
    s.draw();
    assert_eq!(s.row(0, 2), [K, 3, 3, 7, 7, 7, 13, 13, 13, K]);
    assert_eq!(s.row(0, 1), [K, 17, 17, 17, 17, 17, 17, 17, 17, K]);
    // An object of a better priority breaks the block of one before it; one behind does not.
    s.half(PALETTE + 0x222, GREEN);
    s.flat16(OBJ + 32, 1);
    s.object(0, [1 << 12, 0, 1 << 10]);
    s.object(1, [1 << 12, 8, 1 | 1 << 12]);
    s.draw();
    assert_eq!(s.row(6, 3), [15, 15, G, G]);
    s.object(1, [1 << 12, 8, 1 | 1 << 12 | 2 << 10]);
    s.draw();
    assert_eq!(s.row(6, 3), [15, 15, 15, G]);
    // So does a clear pixel, though a worse object's is there already.
    s.flat16(OBJ + 64, 0);
    s.object(1, [1 << 12, 8, 2 | 2 << 10]);
    s.object(2, [1 << 12, 8, 2]);
    s.draw();
    assert_eq!(s.row(6, 3), [15, 15, K, K]);
}

#[test]
fn brightness_at_the_end() {
    let mut s = Screen::new();
    s.half(PALETTE, GREY);
    s.word(A, SHOWN);
    s.word(B, SHOWN);
    // 33 + 30 x 5/16 = 42.4; 33 - 33 x 5/16 = 22.7, which goes to 33 - 10.
    for (value, color) in [(0x4005, 42), (0x8005, 23), (0x401F, 63), (0x8010, 0), (0xC010, 33)] {
        s.half(A + 0x6C, value);
        s.draw();
        assert_eq!(s.at(0, 0), color * 0x01_01_01, "{value:X}");
        assert_eq!(s.at(0, HEIGHT), K);
    }
}

#[test]
fn what_the_screens_show() {
    let mut s = Screen::new();
    s.half(PALETTE, RED);
    s.half(PALETTE + 0x400, GREEN);
    s.word(B, SHOWN);
    // Off is white, and so is forced blank.
    s.draw();
    assert_eq!((s.at(0, 0), s.at(0, HEIGHT)), (W, G));
    s.word(A, SHOWN | 1 << 7);
    s.draw();
    assert_eq!(s.at(0, 0), W);
    // The screens the other way round.
    s.word(A, SHOWN);
    s.half(A + 0x304, 0x020F);
    s.draw();
    assert_eq!((s.at(0, 0), s.at(0, HEIGHT)), (G, R));
    // Bank D as it is, bit 15 or no.
    s.half(A + 0x304, 0x820F);
    s.bank(3, 0x80);
    s.half(BANK_D + (191 * 256 + 255) * 2, BLUE);
    s.word(A, 2 << 16 | 3 << 18);
    s.draw();
    assert_eq!((s.at(255, 191), s.at(254, 191)), (B_, K));
}

/// Main memory's picture: red goes up along the line, green down the page.
fn main_memory(s: &mut Screen) {
    main_memory_by(s, 0, 4);
}

/// The same through another channel or so many words at a time.
fn main_memory_by(s: &mut Screen, channel: u32, words: u32) {
    for at in 0..WIDTH * HEIGHT {
        let color = (at % 256 / 8) as u16 | ((at / 256 / 8) as u16) << 5;
        s.half(0x0210_0000 + at as u32 * 2, color | 0x8000);
    }
    let registers = A + 0xB0 + channel * 12;
    s.word(registers, 0x0210_0000);
    s.word(registers + 4, A + 0x68);
    // To one address, 32 bits, again and again, so much each time the FIFO asks.
    s.word(registers + 8, 1 << 31 | 4 << 27 | 1 << 26 | 1 << 25 | 2 << 21 | words);
}

/// A pixel of it on the screen.
fn from_main_memory(x: usize, y: usize) -> u32 {
    let shown = |n: usize| if n / 8 == 0 { 0 } else { n as u32 / 8 * 2 + 1 };
    shown(x) | shown(y) << 8
}

#[test]
fn main_memory_shown() {
    let mut s = Screen::new();
    s.word(A, 3 << 16);
    s.0.play(Keys::default(), None);
    main_memory(&mut s);
    s.0.play(Keys::default(), None);
    for (x, y) in [(0, 0), (255, 0), (8, 8), (100, 100), (255, 191)] {
        assert_eq!(s.at(x, y), from_main_memory(x, y), "{x} {y}");
    }
}

#[test]
fn main_memory_shown_from_the_next_frame() {
    let mut s = Screen::new();
    s.word(A, 3 << 16);
    s.0.play(Keys::default(), None);
    s.to_line(50);
    main_memory(&mut s);
    s.0.play(Keys::default(), None);
    assert_eq!((s.at(255, 100), s.at(255, 191)), (K, K));
    s.0.play(Keys::default(), None);
    assert_eq!((s.at(0, 0), s.at(100, 100)), (K, from_main_memory(100, 100)));
}

/// Copies so many words from main memory to VRAM at once, on the best channel.
fn copy(s: &mut Screen, words: u32) {
    s.word(A + 0xB0, 0x0220_0000);
    s.word(A + 0xB4, OBJ);
    s.word(A + 0xB8, 1 << 31 | 1 << 26 | words);
}

/// The lines, of those from `from` on, that show main memory's picture whole.
fn whole_lines(s: &Screen, from: usize) -> usize {
    (from..HEIGHT)
        .filter(|&y| (0..WIDTH).all(|x| s.at(x, y) == from_main_memory(x, y)))
        .count()
}

#[test]
fn main_memory_goes_on_after_other_dma() {
    // From the middle of line 56, whose green is not 55's: the words that come late are lost.
    // A word takes 4 cycles of a line's 2130, so 16 are done in no time, 400 end in line 57
    // and 4096 in line 64; then what the display asked for meanwhile comes, quickly.
    for (words, whole) in [(16, 56), (400, 57), (4096, 69)] {
        let mut s = Screen::new();
        s.word(A, 3 << 16);
        s.0.play(Keys::default(), None);
        main_memory_by(&mut s, 3, 4);
        s.to_line(56);
        copy(&mut s, words);
        s.0.play(Keys::default(), None);
        assert_eq!(whole_lines(&s, whole), HEIGHT - whole, "{words}");
        assert_eq!(whole_lines(&s, 0) == HEIGHT, words == 16, "{words}");
    }
}

#[test]
fn main_memory_started_again() {
    let mut s = Screen::new();
    s.word(A, 3 << 16);
    s.0.play(Keys::default(), None);
    main_memory_by(&mut s, 3, 4);
    s.to_line(49);
    copy(&mut s, 1000);
    // Off with words still owed, and on again for line 60, once 59's have all come.
    s.to_line(51);
    s.half(A + 0xDE, 0);
    s.to_line(59);
    while s.0.system.now[0] < s.0.system.lcd.since + 3300 {
        s.0.turn(crate::system::NEVER);
    }
    s.word(A + 0xD4, 0x0210_0000 + 60 * 512);
    s.word(A + 0xDC, 1 << 31 | 4 << 27 | 1 << 26 | 1 << 25 | 2 << 21 | 4);
    s.0.play(Keys::default(), None);
    assert_eq!(whole_lines(&s, 60), HEIGHT - 60);
}

#[test]
fn main_memory_goes_on_into_the_next_frame() {
    let mut s = Screen::new();
    s.word(A, 3 << 16);
    s.0.play(Keys::default(), None);
    main_memory_by(&mut s, 3, 4);
    // The second frame's picture is after the first's, and the copy is still at it by then.
    for at in 0..WIDTH * HEIGHT / 2 {
        let two = s.0.system.read9::<u32>(0x0210_0000 + at as u32 * 4);
        s.word(0x0210_0000 + (at + WIDTH * HEIGHT / 2) as u32 * 4, two);
    }
    s.to_line(180);
    copy(&mut s, 0x1_0000);
    s.0.play(Keys::default(), None);
    s.0.play(Keys::default(), None);
    assert_eq!(whole_lines(&s, 100), HEIGHT - 100);
}

#[test]
fn main_memory_two_words_at_a_time() {
    let mut s = Screen::new();
    s.word(A, 3 << 16);
    s.0.play(Keys::default(), None);
    main_memory_by(&mut s, 0, 2);
    s.0.play(Keys::default(), None);
    // Half of each line, so line 100 has 50 of the picture's.
    assert_eq!(s.row(0, 100), std::array::from_fn::<_, 128, _>(|x| from_main_memory(x, 50)));
}

#[test]
fn too_many_words_at_a_time_leave_the_cpu_running() {
    for words in [32, 128, 0] {
        let mut s = Screen::new();
        s.word(A, 3 << 16);
        // SUBS r0, r0, #1 and back to it.
        s.word(0x0200_0000, 0xE250_0001);
        s.word(0x0200_0004, 0xEAFF_FFFD);
        main_memory_by(&mut s, 3, words);
        for _ in 0..3 {
            s.0.play(Keys::default(), None);
        }
        let before = s.0.arm9.r[0];
        s.0.play(Keys::default(), None);
        // All of the 200000h words that 0 stands for take longer than a frame.
        assert_eq!(s.0.arm9.r[0] != before, words != 0, "{words}");
    }
}

pub(crate) fn captured(s: &mut Screen, at: u32) -> u16 {
    s.0.system.read9(at)
}

#[test]
fn captures() {
    let mut s = Screen::new();
    s.half(PALETTE, GREY);
    s.word(A, SHOWN | 1 << 18); // source B is bank B
    s.bank(1, 0x80);
    s.bank(3, 0x80);
    s.half(BANK_B, RED | 0x8000);
    s.half(BANK_B + 2, RED);
    s.half(BANK_B + 0x8000, GREEN | 0x8000);
    s.half(BANK_D + 256, 0x1234);
    let to_d = 1 << 31 | 3 << 16;
    // Source A, 128 x 128; busy until line 192.
    s.0.play(Keys::default(), None);
    s.word(A + 0x64, to_d);
    s.to_line(191);
    assert_eq!(s.0.system.read9::<u32>(A + 0x64), to_d);
    s.0.play(Keys::default(), None);
    assert_eq!(s.0.system.read9::<u32>(A + 0x64), 3 << 16);
    assert_eq!(captured(&mut s, BANK_D), GREY | 0x8000);
    // Row 1 follows on row 0's 128 pixels, and the last is row 127.
    assert_eq!(captured(&mut s, BANK_D + 256), GREY | 0x8000);
    assert_eq!(captured(&mut s, BANK_D + 0x7FFE), GREY | 0x8000);
    assert_eq!(captured(&mut s, BANK_D + 0x8000), 0);
    // Source B, 256 x 192, bits and all, from 32K on to 96K on: it goes round past the end.
    s.word(A + 0x64, to_d | 3 << 18 | 3 << 20 | 1 << 29 | 1 << 26);
    s.draw();
    assert_eq!(captured(&mut s, BANK_D + 0x1_8000), GREEN | 0x8000);
    assert_eq!(captured(&mut s, BANK_D), 0);
    // Both, 8/16 of A and 12/16 of B: 16 x 8/16 + 31 x 12/16 = 31.25, over the top, and where
    // B is clear only A.
    s.word(A + 0x64, to_d | 3 << 20 | 2 << 29 | 12 << 8 | 8);
    s.draw();
    assert_eq!(captured(&mut s, BANK_D), 31 | 8 << 5 | 8 << 10 | 0x8000);
    assert_eq!(captured(&mut s, BANK_D + 2), 8 | 8 << 5 | 8 << 10 | 0x8000);
    // While the bank is on display too, source B takes no offset.
    s.word(A, 2 << 16 | 1 << 18);
    s.word(A + 0x64, to_d | 3 << 20 | 1 << 29 | 1 << 26);
    s.draw();
    assert_eq!(captured(&mut s, BANK_D), RED | 0x8000);
    s.word(A, SHOWN | 1 << 18);
    // Set within a frame, it starts with the next.
    s.to_line(50);
    s.word(A + 0x64, to_d | 3 << 20);
    s.0.play(Keys::default(), None);
    assert_eq!(captured(&mut s, BANK_D + 100 * 512), 0);
    s.0.play(Keys::default(), None);
    assert_eq!(captured(&mut s, BANK_D + 100 * 512), GREY | 0x8000);
    // Nothing goes to a bank that is not in LCDC mode.
    s.half(PALETTE, BLUE);
    s.bank(3, 0x84);
    s.word(A + 0x64, to_d | 3 << 20);
    s.draw();
    s.bank(3, 0x80);
    assert_eq!(captured(&mut s, BANK_D + 2), GREY | 0x8000);
}

#[test]
fn captures_main_memory() {
    let mut s = Screen::new();
    s.half(PALETTE, BLUE);
    s.word(A, SHOWN);
    s.bank(0, 0x80);
    s.0.play(Keys::default(), None);
    main_memory(&mut s);
    s.word(A + 0x64, 1 << 31 | 1 << 29 | 1 << 25 | 3 << 20);
    s.0.play(Keys::default(), None);
    assert_eq!(captured(&mut s, BANK_A + (100 * 256 + 80) * 2), 10 | 12 << 5 | 0x8000);
    // The screen shows the layers meanwhile.
    assert_eq!(s.at(80, 100), B_);
}

#[test]
fn registers_read_back() {
    let mut s = Screen::new();
    for (base, engine) in [(A, 0), (B, 1)] {
        for at in (0..0x70).step_by(4).filter(|at| ![4, 0x68].contains(at)) {
            s.word(base + at, !0);
            let read = s.0.system.read9::<u32>(base + at);
            let known = match at {
                0 => [!0, 0xC0B1_FFF7][engine],
                8 | 0xC => !0,
                0x48 => 0x3F3F_3F3F,
                0x50 => 0x1F1F_3FFF,
                0x64 => [0xEF3F_1F1F, 0][engine],
                0x6C => 0xC01F,
                0x60 => [0x4FFF, 0][engine],
                _ => 0,
            };
            assert_eq!(read, known, "{:X}", base + at);
        }
    }
}
