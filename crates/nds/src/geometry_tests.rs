//! The 3D engines against what GBATEK's rules give, worked out by hand.

use intact_state::Snapshot;

use crate::picture_tests::{Screen, captured};
use crate::reuse_tests::Random;
use crate::system::Keys;
use crate::{HEIGHT, WIDTH};

const IO: u32 = 0x0400_0000;
const DISP3DCNT: u32 = IO + 0x60;
const GXSTAT: u32 = IO + 0x600;
const BANK_B: u32 = 0x0682_0000;
const BANK_E: u32 = 0x0688_0000;

const RED: u32 = 0x001F;
const GREEN: u32 = 0x03E0;
const BLUE: u32 = 0x7C00;
const WHITE: u32 = 0x7FFF;
// The same as the screens show them.
const R: u32 = 0x00_00_3F;
const G: u32 = 0x00_3F_00;
const B: u32 = 0x3F_00_00;
const K: u32 = 0;

/// Attributes: both sides shown, solid.
const SOLID: u32 = 0xC0 | 31 << 16;
/// A depth of 1.0, the view reaching from -1.0 to that.
const ONE: i32 = 0x1000;

fn id(id: u32) -> u32 {
    id << 24
}

fn alpha(alpha: u32) -> u32 {
    0xC0 | alpha << 16
}

fn pair(a: i32, b: i32) -> u32 {
    a as u32 & 0xFFFF | (b as u32) << 16
}

fn rgb(red: u32, green: u32, blue: u32) -> u32 {
    red | green << 8 | blue << 16
}

impl Screen {
    /// The 3D engine's picture alone on engine A's screen, over an opaque black rear plane,
    /// corners being given in pixels: see `corner`.
    fn deep() -> Self {
        let mut s = Self::new();
        s.word(IO + 0x304, 0x820F);
        s.word(IO, 1 << 16 | 1 << 8 | 1 << 3);
        s.word(IO + 0x350, 31 << 16);
        s.word(IO + 0x354, 0x7FFF);
        s.gx(0x60, &[255 << 16 | 191 << 24]);
        s.gx(0x10, &[0]);
        // 64 to a pixel; 192 of them down are 2.0, and the 30 keep the sums off the edges.
        let (across, down) = (0x800, -2731_i32 as u32);
        let to = [across, 0, 0, 0, 0, down, 0, 0, 0, 0, 0x1000, 0];
        s.gx(0x16, &[&to[..], &[-ONE as u32, 0x1000 - 30, 0, 0x1000]].concat());
        s.gx(0x10, &[2]);
        s.gx(0x15, &[]);
        s
    }

    /// A command, given the time it takes.
    fn gx(&mut self, command: u32, parameters: &[u32]) {
        for &value in if parameters.is_empty() { &[0] } else { parameters } {
            self.word(IO + 0x400 + command * 4, value);
        }
        while command != 0x50 && self.status() & 1 << 27 != 0 {
            self.0.turn(crate::system::NEVER);
        }
    }

    fn status(&mut self) -> u32 {
        self.0.system.read9(GXSTAT)
    }

    fn corner(&mut self, x: i32, y: i32, z: i32) {
        self.gx(0x23, &[pair(x * 64, y * 64), z as u32 & 0xFFFF]);
    }

    /// A rectangle to but without its right and lower ends.
    fn rect(&mut self, attributes: u32, color: u32, [x, y, right, bottom]: [i32; 4], z: i32) {
        self.gx(0x29, &[attributes]);
        self.gx(0x20, &[color]);
        self.gx(0x40, &[1]);
        for [x, y] in [[x, y], [x, bottom], [right, bottom], [right, y]] {
            self.corner(x, y, z);
        }
    }

    /// Shows what was drawn, `mode` holding for what comes after.
    fn show(&mut self, mode: u32) {
        self.gx(0x50, &[mode]);
        self.draw();
    }

    /// A line of the 3D engine's own picture for the next frame, alpha above the colours.
    fn drawn(&mut self, line: usize) -> [u32; WIDTH] {
        self.to_line(220);
        *self.0.system.raster.polygons().line(line).unwrap()
    }

    /// Sets the mode for the polygons to come.
    fn mode(&mut self, mode: u32) {
        self.show(mode);
        while self.status() & 1 << 27 != 0 {
            self.0.turn(crate::system::NEVER);
        }
    }

    /// Puts texture memory in bank B and palettes in bank E.
    fn textures(&mut self, texels: &[u16], palette: &[u16]) {
        self.bank(1, 0x80);
        self.bank(4, 0x80);
        self.halves(BANK_B, texels);
        self.halves(BANK_E, palette);
        self.bank(1, 0x83);
        self.bank(4, 0x83);
        self.word(DISP3DCNT, 1);
    }

    /// As `rect`, white, with places in the texture at the ends, in texels.
    fn textured(&mut self, attributes: u32, color: u32, at: [i32; 4], [s, t, s2, t2]: [i32; 4]) {
        let [x, y, right, bottom] = at;
        self.gx(0x29, &[attributes]);
        self.gx(0x20, &[color]);
        self.gx(0x40, &[1]);
        for [x, y, s, t] in
            [[x, y, s, t], [x, bottom, s, t2], [right, bottom, s2, t2], [right, y, s2, t]]
        {
            self.gx(0x22, &[pair(s * 16, t * 16)]);
            self.corner(x, y, 0);
        }
    }
}

#[test]
fn matrices() {
    let mut s = Screen::deep();
    let clip = |s: &mut Screen| -> [u32; 16] {
        std::array::from_fn(|n| s.0.system.read9(IO + 0x640 + n as u32 * 4))
    };
    s.gx(0x10, &[0]);
    s.gx(0x15, &[]);
    s.gx(0x10, &[2]);
    // Moved by (1, 2, 3), then scaled by 2 across: the later one is done to a corner first.
    s.gx(0x1C, &[0x1000, 0x2000, 0x3000]);
    s.gx(0x1B, &[0x2000, 0x1000, 0x1000]);
    let moved = |scale: u32| {
        let mut m = [0; 16];
        (m[0], m[5], m[10], m[15]) = (scale, 0x1000, 0x1000, 0x1000);
        (m[12], m[13], m[14]) = (0x1000, 0x2000, 0x3000);
        m
    };
    assert_eq!(clip(&mut s), moved(0x2000));
    // Scaling leaves the directions as they are.
    let direction = |s: &mut Screen| s.0.system.read9::<u32>(IO + 0x680);
    assert_eq!(direction(&mut s), 0x1000);
    // POS_TEST: (1, 1, 1) to (3, 3, 4).
    s.gx(0x71, &[0x1000_1000, 0x1000]);
    let result: [u32; 4] = std::array::from_fn(|n| s.0.system.read9(IO + 0x620 + n as u32 * 4));
    assert_eq!(result, [0x3000, 0x3000, 0x4000, 0x1000]);
    // The stack.
    s.gx(0x11, &[]);
    assert_eq!(s.status() >> 8 & 31, 1);
    s.gx(0x15, &[]);
    s.gx(0x11, &[]);
    s.gx(0x12, &[2]);
    assert_eq!(clip(&mut s), moved(0x2000));
    assert_eq!(s.status() >> 8 & 31, 0);
    s.gx(0x13, &[5]);
    s.gx(0x15, &[]);
    s.gx(0x14, &[5]);
    assert_eq!(clip(&mut s), moved(0x2000));
    // One too few in it.
    assert_eq!(s.status() & 1 << 15, 0);
    s.gx(0x12, &[1]);
    assert_eq!(s.status() & 1 << 15, 1 << 15);
    s.word(GXSTAT, 1 << 15);
    assert_eq!(s.status() & 1 << 15, 0);
    // The projection comes after.
    s.gx(0x15, &[]);
    s.gx(0x1C, &[0x1000, 0, 0]);
    s.gx(0x10, &[0]);
    s.gx(0x1B, &[0x3000, 0x1000, 0x1000]);
    assert_eq!(clip(&mut s)[12], 0x3000);
    // VEC_TEST: a direction turned by a quarter, x to y.
    s.gx(0x10, &[2]);
    s.gx(0x1A, &[0, 0x1000, 0, -ONE as u32, 0, 0, 0, 0, 0x1000]);
    s.gx(0x72, &[0x100]); // 0.5
    let result: [u16; 3] = std::array::from_fn(|n| s.0.system.read9(IO + 0x630 + n as u32 * 2));
    assert_eq!(result, [0, 0x800, 0]);
}

#[test]
fn boxes() {
    let mut s = Screen::deep();
    let mut hit = |[x, y, z]: [i32; 3], [width, height, depth]: [i32; 3]| {
        s.gx(0x70, &[pair(x * 64, y * 64), pair(z, width * 64), pair(height * 64, depth)]);
        s.status() & 2 != 0
    };
    assert!(hit([10, 10, 0], [10, 10, 100]));
    assert!(!hit([-20, 10, 0], [10, 10, 100]));
    assert!(hit([-20, 10, 0], [40, 10, 100]));
    assert!(!hit([10, 200, 0], [10, 10, 100]));
    assert!(!hit([10, 10, 0x1100], [10, 10, 100]));
    // The view within the box, no face of which is in view: that is a miss.
    assert!(!hit([-20, -20, -0x1100], [300, 240, 0x2200]));
}

#[test]
fn the_fifo() {
    let mut s = Screen::deep();
    assert_eq!(s.status() >> 25 & 7, 0b011); // idle, empty
    // Three packed commands: a push, a colour, a matrix popped; and one without parameters
    // that ends the word.
    s.word(IO + 0x400, 0x12_20_11);
    s.word(IO + 0x400, RED);
    s.word(IO + 0x400, 1);
    while s.status() & 1 << 27 != 0 {
        s.0.turn(crate::system::NEVER);
    }
    assert_eq!(s.status() >> 8 & 31, 0);
    // A swap holds back all after it; the first four are in the pipe.
    s.gx(0x50, &[0]);
    for _ in 0..4 + 100 {
        s.word(IO + 0x480, RED);
    }
    assert_eq!(s.status() >> 16 & 0x1FF, 100);
    assert_eq!(s.status() >> 25 & 7, 0b101);
    // The interrupt for less than half full is on, and goes on however often it is cleared.
    let requested = |s: &mut Screen| s.0.system.read9::<u32>(IO + 0x214) >> 21 & 1;
    assert_eq!(requested(&mut s), 0);
    s.word(GXSTAT, 1 << 30);
    assert_eq!(requested(&mut s), 1);
    s.word(IO + 0x214, 1 << 21);
    assert_eq!(requested(&mut s), 1);
    for _ in 0..28 {
        s.word(IO + 0x480, RED);
    }
    assert_eq!(s.status() >> 25 & 1, 0);
    s.word(IO + 0x214, 1 << 21);
    assert_eq!(requested(&mut s), 0);
    // In the V-blank it is emptied, which the interrupt tells.
    s.to_line(193);
    assert_eq!(requested(&mut s), 1);
    assert_eq!(s.status() >> 25 & 7, 0b011);
}

#[test]
fn the_interrupt_for_an_empty_fifo() {
    let mut s = Screen::deep();
    s.gx(0x50, &[0]);
    for _ in 0..4 + 200 {
        s.word(IO + 0x480, RED);
    }
    s.word(GXSTAT, 2 << 30);
    // It is only asked for once the FIFO is empty, however much is written meanwhile.
    s.to_line(191);
    s.word(IO + 0x480, RED);
    let requested = |s: &mut Screen| s.0.system.read9::<u32>(IO + 0x214) >> 21 & 1;
    assert_eq!(requested(&mut s), 0);
    s.to_line(193);
    assert_eq!(s.status() >> 26 & 1, 1);
    assert_eq!(requested(&mut s), 1);
    // And again after more, by a write with nothing to wait for before it.
    s.word(GXSTAT, 0);
    s.word(IO + 0x214, 1 << 21);
    assert_eq!(requested(&mut s), 0);
    s.gx(0x50, &[0]);
    s.word(GXSTAT, 2 << 30);
    s.word(IO + 0x214, 1 << 21);
    for _ in 0..4 + 200 {
        s.word(IO + 0x480, RED);
    }
    s.word(IO + 0x214, 1 << 21);
    assert_eq!(requested(&mut s), 0);
    s.to_line(191);
    s.to_line(193);
    assert_eq!(requested(&mut s), 1);
}

#[test]
fn commands_with_too_few_parameters() {
    let mut s = Screen::deep();
    // Two of a translation's three, the test's own word being taken for the third; then the
    // one of a box's three, and two colours.
    s.word(IO + 0x470, 0);
    s.word(IO + 0x470, 0);
    s.gx(0x72, &[0]);
    assert_eq!(s.status() & 1, 0);
    s.word(IO + 0x5C0, 0);
    s.word(IO + 0x480, 0);
    s.gx(0x20, &[0]);
    assert_eq!(s.status() & 1, 0);
}

#[test]
fn a_full_fifo_holds_the_cpu() {
    let mut s = Screen::deep();
    s.gx(0x50, &[0]);
    for _ in 0..4 + 256 {
        s.word(IO + 0x480, RED);
    }
    assert_eq!(s.status() >> 16 & 0x1FF, 256);
    assert_eq!(s.status() >> 24 & 1, 1);
    assert!(!s.0.system.geometry.stalled);
    s.word(IO + 0x480, RED);
    assert!(s.0.system.geometry.stalled);
    s.to_line(191);
    assert!(s.0.system.geometry.stalled);
    s.to_line(193);
    assert!(!s.0.system.geometry.stalled);
}

/// Lists brought by DMA in rows of words against the same word by word.
#[test]
fn dma_feeds_as_word_by_word() {
    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    let mut both = [Screen::deep(), Screen::deep()];
    let (mut running, mut stalled) = (0, 0);
    for round in 0..150 {
        let mut words = Vec::new();
        for _ in 0..1 + random.below(150) {
            // Quick ones and slow ones, up to one that waits for the next frame.
            let (command, count) = match random.below(40) {
                0..12 => (0x20, 1),
                12..20 => (0x21, 1),
                20..26 => (0x40, 1),
                26..32 => (0x23, 2),
                32..35 => (0x19, 12),
                35..39 => (0x15, 0),
                _ => (0x50, 1),
            };
            words.push(command);
            words.extend((0..count).map(|_| random.below(!0) & 0x0FFF_1FFF));
        }
        let from = [0x0210_0000, 0x023F_FF00, 0x02FF_FF80][random.below(3) as usize];
        let channel = IO + 0xB0 + random.below(4) * 12;
        let (irq, repeat) = (random.below(3) << 30, random.below(4) / 3 << 25);
        let begins = [0, 1, 7, 100, 20_000][random.below(5) as usize];
        let ends = [crate::system::NEVER, 500, 40][random.below(3) as usize];
        for s in &mut both {
            for (n, &word) in words.iter().enumerate() {
                s.word(0x0200_0000 | (from + n as u32 * 4) & 0x3F_FFFF, word);
            }
            s.word(IO + 0x214, !0);
            s.word(GXSTAT, irq | 1 << 15);
            s.word(channel, from);
            s.word(channel + 4, IO + 0x400);
            s.word(channel + 8, words.len() as u32 | 1 << 31 | 1 << 30 | 7 << 27 | 1 << 26 | 2 << 21 | repeat);
        }
        for turn in 0..400 {
            if turn == begins {
                // Another transfer cuts in, where it is of a lower channel.
                both.iter_mut().for_each(|s| s.word(IO + 0xB8, 0x8440_0040));
            }
            let seen = [false, true].map(|slowly| {
                let nds = &mut both[slowly as usize].0;
                crate::dma::ONE_BY_ONE.set(slowly);
                let now = nds.system.now[0].min(nds.system.now[1]);
                nds.turn(now.saturating_add(ends));
                crate::dma::ONE_BY_ONE.set(false);
                let system = &nds.system;
                (system.now, system.dma_running, system.next_event, system.geometry.stalled)
            });
            assert_eq!(seen[0], seen[1], "{round} {turn}");
            running += (seen[0].1[0] != 0) as u32;
            stalled += seen[0].3 as u32;
        }
        let states = both.each_mut().map(|s| {
            s.0.system.finish_painting();
            let mut state = Vec::new();
            s.0.save_snapshot(&mut state);
            state
        });
        assert!(states[0] == states[1], "{round}");
    }
    assert!(running > 200 && stalled > 50, "{running} {stalled}");
}

#[test]
fn dma_feeds_the_fifo() {
    let mut s = Screen::deep();
    // A rectangle, 300 colours first, by packed commands: a word each and one for four.
    let mut words = Vec::new();
    for _ in 0..75 {
        words.push(0x2020_2020);
        words.extend([BLUE; 4]);
    }
    words.extend([0x2020_4029, SOLID, 1, BLUE, RED]);
    for [x, y] in [[10, 10], [10, 20], [20, 20], [20, 10]] {
        words.extend([0x23, pair(x * 64, y * 64), 0]);
    }
    words.extend([0x50, 0]);
    let from = 0x0210_0000;
    for (n, &word) in words.iter().enumerate() {
        s.word(from + n as u32 * 4, word);
    }
    s.word(IO + 0xB0, from);
    s.word(IO + 0xB4, IO + 0x400);
    // Words, to a fixed place, when the FIFO is less than half full, with the interrupt.
    s.word(IO + 0xB8, words.len() as u32 | 1 << 31 | 1 << 30 | 7 << 27 | 1 << 26 | 2 << 21);
    s.draw();
    s.draw();
    assert_eq!(s.0.system.read9::<u32>(IO + 0xB8) >> 31, 0);
    assert_eq!(s.0.system.read9::<u32>(IO + 0x214) >> 8 & 1, 1);
    assert_eq!(s.row(9, 10), [K, R, R]);
    assert_eq!(s.row(19, 19), [R, K]);
}

#[test]
fn where_polygons_go() {
    let mut s = Screen::deep();
    s.rect(SOLID, RED, [10, 20, 13, 22], 0);
    // Past the screen's ends.
    s.rect(SOLID, GREEN, [250, 180, 300, 192], 0);
    // Seen from the other side.
    s.rect(SOLID & !0x40, BLUE, [30, 20, 33, 22], 0);
    s.rect(SOLID & !0x80, BLUE, [40, 20, 43, 22], 0);
    // A triangle strip: 0 1 2, then 2 1 3.
    s.gx(0x29, &[SOLID & !0x40]);
    s.gx(0x20, &[WHITE]);
    s.gx(0x40, &[2]);
    for [x, y] in [[50, 20], [50, 24], [54, 20], [54, 24]] {
        s.corner(x, y, 0);
    }
    let counts: u32 = s.0.system.read9(IO + 0x604);
    s.show(0);
    assert_eq!(s.row(9, 20), [K, R, R, R, K]);
    assert_eq!(s.column(10, 19), [K, R, R, K]);
    assert_eq!(s.row(249, 180), [K, G, G, G, G, G, G]);
    assert_eq!(s.column(255, 179), [K, G, G]);
    assert_eq!(s.at(255, HEIGHT - 1), G);
    // Its corners go anticlockwise: the front.
    assert_eq!(s.row(29, 20), [K, B, B, B, K]);
    assert_eq!(s.row(39, 20), [K; 5]);
    for y in 20..24 {
        assert_eq!(s.row(49, y), [K, R | G | B, R | G | B, R | G | B, R | G | B, K], "{y}");
    }
    // Three rectangles and two triangles, which have two corners in common.
    assert_eq!(counts, 5 | 16 << 16);
    // Without a new swap the same is shown again.
    s.draw();
    assert_eq!(s.at(10, 20), R);
    // Without power there is nothing.
    s.word(IO + 0x304, 0x820F & !4);
    s.draw();
    assert_eq!(s.at(10, 20), K);
}

#[test]
fn colours_go_over() {
    let mut s = Screen::deep();
    s.gx(0x29, &[SOLID]);
    s.gx(0x40, &[1]);
    for ([x, y], color) in [([0, 0], 0), ([0, 4], 0), ([63, 4], WHITE), ([63, 0], WHITE)] {
        s.gx(0x20, &[color]);
        s.corner(x, y, 0);
    }
    s.show(0);
    // 63 pixels from 0 to 63.
    for x in 0..63 {
        assert_eq!(s.at(x, 1), x as u32 * 0x01_01_01, "{x}");
    }
}

#[test]
fn perspective() {
    let mut s = Screen::deep();
    // Eight texels, each its number in red.
    s.textures(&std::array::from_fn::<u16, 64, _>(|n| 0x8000 | n as u16 % 8), &[]);
    s.gx(0x10, &[0]);
    // w = 1 + z, and z stays in view.
    s.gx(0x16, &[0x1000, 0, 0, 0, 0, 0x1000, 0, 0, 0, 0, 0, 0x1000, 0, 0, 0, 0x1000]);
    s.gx(0x10, &[2]);
    s.gx(0x2A, &[7 << 26]);
    s.gx(0x29, &[SOLID]);
    s.gx(0x20, &[WHITE]);
    s.gx(0x40, &[1]);
    // Thrice as far at the right.
    for (left, y) in [(true, 1), (true, -1), (false, -1), (false, 1)] {
        s.gx(0x22, &[if left { 0 } else { 8 * 16 }]);
        let (x, y, z) = if left { (-ONE, y * ONE, 0) } else { (3 * ONE, y * 3 * ONE, 2 * ONE) };
        s.gx(0x23, &[pair(x, y), z as u32]);
    }
    s.show(0);
    // Texel n begins at 3u / (2u + 1) of the way, u being n / 8.
    let shown: [u32; WIDTH] = s.row(0, 100);
    for (x, &shown) in shown.iter().enumerate() {
        let part = (x as f64 + 0.5) / 256.0;
        let texel = (part / (3.0 - 2.0 * part) * 8.0) as u32;
        assert_eq!(shown, if texel == 0 { 0 } else { texel * 2 + 1 }, "{x}");
    }
    assert_eq!([76, 77, 191, 192].map(|x| shown[x]), [0, 3, 7, 9]);
}

#[test]
fn perspective_far_away() {
    // The same on the screen, whatever w is.
    let shown = |scale: i32| -> [u32; WIDTH] {
        let mut s = Screen::deep();
        s.textures(&std::array::from_fn::<u16, 64, _>(|n| 0x8000 | n as u16 % 8), &[]);
        s.gx(0x10, &[0]);
        let by = (scale * ONE) as u32;
        s.gx(0x16, &[by, 0, 0, 0, 0, by, 0, 0, 0, 0, 0, by, 0, 0, 0, by]);
        s.gx(0x10, &[2]);
        s.gx(0x2A, &[7 << 26]);
        s.gx(0x29, &[SOLID]);
        s.gx(0x20, &[WHITE]);
        s.gx(0x40, &[1]);
        for (left, y) in [(true, 1), (true, -1), (false, -1), (false, 1)] {
            s.gx(0x22, &[if left { 0 } else { 8 * 16 }]);
            let (x, y, z) =
                if left { (-ONE, y * ONE, 0) } else { (3 * ONE, y * 3 * ONE, 2 * ONE) };
            s.gx(0x23, &[pair(x, y), z as u32]);
        }
        s.show(0);
        s.row(0, 100)
    };
    assert!(shown(1) == shown(3000));
}

#[test]
fn small_triangles() {
    let mut s = Screen::deep();
    s.gx(0x29, &[SOLID]);
    s.gx(0x20, &[RED]);
    s.gx(0x40, &[0]);
    let corners = [[0, 0], [1, 0], [0, 1], [1, 1]];
    for out in 0..4 {
        for (n, [x, y]) in corners.into_iter().enumerate() {
            if n != out {
                s.corner(10 * out as i32 + 10 + x, 10 + y, 0);
            }
        }
    }
    s.show(0);
    for out in 0..4 {
        assert_eq!(s.row(10 * out + 9, 10), [K, R, K], "{out}");
        assert_eq!(s.column(10 * out + 10, 9), [K, R, K], "{out}");
    }
}

#[test]
fn depths() {
    for by_w in [0, 2] {
        let mut s = Screen::deep();
        s.mode(by_w);
        s.rect(SOLID, RED, [0, 0, 8, 8], 0x100);
        // As deep: not drawn, unless that is asked for; nor is what lies further.
        s.rect(SOLID, GREEN, [0, 0, 2, 9], 0x100);
        s.rect(SOLID | 1 << 14, BLUE, [2, 0, 4, 9], 0x100);
        s.rect(SOLID, GREEN, [4, 0, 6, 9], 0x101);
        s.show(by_w);
        let [front, behind] = [R, G];
        assert_eq!(s.row(0, 7), [front, front, B, B, front, front, front, front]);
        // w is 1.0 all over, which the rear plane is behind.
        assert_eq!(s.row(0, 8), [behind, behind, K, K, behind, behind, K, K]);
    }
    // Before what is there.
    let mut s = Screen::deep();
    s.rect(SOLID, RED, [0, 0, 8, 8], 0x100);
    s.rect(SOLID, GREEN, [0, 0, 2, 9], 0xFF);
    s.show(0);
    assert_eq!(s.row(0, 7), [G, G, R]);
}

#[test]
fn clipping() {
    let mut s = Screen::deep();
    // From before the near plane to within: seen from the middle on.
    let slope = |s: &mut Screen, attributes: u32, [left, right]: [i32; 2], y: i32| {
        s.gx(0x29, &[attributes]);
        s.gx(0x20, &[WHITE]);
        s.gx(0x40, &[1]);
        for (x, y, z) in [(0, y, left), (0, y + 4, left), (64, y + 4, right), (64, y, right)] {
            s.corner(x, y, z);
        }
    };
    slope(&mut s, SOLID, [-2 * ONE, 0], 0);
    // Through the far plane: only where that is asked for.
    slope(&mut s, SOLID, [0, 2 * ONE], 8);
    slope(&mut s, SOLID | 1 << 12, [0, 2 * ONE], 16);
    s.show(0);
    let seen = |s: &Screen, y| (0..WIDTH).filter(|&x| s.at(x, y) != K).collect::<Vec<_>>();
    assert_eq!(seen(&s, 1), (32..64).collect::<Vec<_>>());
    assert_eq!(seen(&s, 9), []);
    assert_eq!(seen(&s, 17), (0..32).collect::<Vec<_>>());
}

#[test]
fn textures() {
    let mut s = Screen::deep();
    // Red across and green down.
    let texel = |s: u16, t: u16| 0x8000 | s | t << 5;
    s.textures(&std::array::from_fn::<u16, 64, _>(|n| texel(n as u16 % 8, n as u16 / 8)), &[]);
    let shown = |s: u32, t: u32| {
        let wide = |value: u32| if value == 0 { 0 } else { value * 2 + 1 };
        rgb(wide(s), wide(t), 0)
    };
    s.gx(0x2A, &[7 << 26]);
    s.textured(SOLID, WHITE, [8, 8, 16, 16], [0, 0, 8, 8]);
    s.textured(SOLID, WHITE, [24, 8, 32, 16], [8, 8, 0, 0]);
    // Without a flag the ends go on; then repeated, and flipped each other time.
    s.textured(SOLID, WHITE, [0, 32, 24, 40], [-8, 0, 16, 8]);
    s.gx(0x2A, &[7 << 26 | 1 << 16]);
    s.textured(SOLID, WHITE, [0, 48, 24, 56], [-8, 0, 16, 8]);
    s.gx(0x2A, &[7 << 26 | 5 << 16]);
    s.textured(SOLID, WHITE, [0, 64, 24, 72], [-8, 0, 16, 8]);
    // Thrice as large.
    s.textured(SOLID, WHITE, [40, 8, 64, 32], [0, 0, 8, 8]);
    s.show(0);
    for y in 0..8 {
        for x in 0..8 {
            let at = |left: usize, top: usize| s.at(left + x as usize, top + y as usize);
            assert_eq!(at(8, 8), shown(x, y));
            assert_eq!(at(24, 8), shown(7 - x, 7 - y));
            assert_eq!([at(0, 32), at(8, 32), at(16, 32)], [0, x, 7].map(|x| shown(x, y)));
            assert_eq!([at(0, 48), at(8, 48), at(16, 48)], [x; 3].map(|x| shown(x, y)));
            let flipped = [7 - x, x, 7 - x].map(|x| shown(x, y));
            assert_eq!([at(0, 64), at(8, 64), at(16, 64)], flipped);
            assert_eq!(s.at(41 + x as usize * 3, 9 + y as usize * 3), shown(x, y));
        }
    }
    // With textures off the colour alone is left.
    s.word(DISP3DCNT, 0);
    s.draw();
    assert_eq!(s.at(8, 8), R | G | B);
}

#[test]
fn textures_placed_by_the_matrix() {
    let mut s = Screen::deep();
    s.textures(&std::array::from_fn::<u16, 64, _>(|n| 0x8000 | n as u16 % 8), &[]);
    let scale = |s: &mut Screen, by: u32| {
        s.gx(0x10, &[3]);
        s.gx(0x15, &[]);
        s.gx(0x1B, &[by; 3]);
        s.gx(0x10, &[2]);
    };
    let of = |texel: u32| if texel == 0 { 0 } else { texel * 2 + 1 };
    // By their own place, twice as large.
    s.gx(0x2A, &[7 << 26 | 1 << 30]);
    scale(&mut s, 0x2000);
    s.textured(SOLID, WHITE, [0, 0, 8, 8], [0, 0, 4, 4]);
    // By the corners': a texel to a pixel.
    s.gx(0x2A, &[7 << 26 | 3 << 30]);
    scale(&mut s, 1 << 22);
    s.textured(SOLID, WHITE, [0, 8, 8, 16], [0; 4]);
    // By a normal: 0.5 of the texture, and 2 from there.
    s.gx(0x2A, &[7 << 26 | 2 << 30]);
    scale(&mut s, 8 << 16);
    s.gx(0x31, &[WHITE << 16]);
    s.gx(0x29, &[SOLID]);
    s.gx(0x40, &[1]);
    s.gx(0x22, &[pair(2 * 16 + 8, 0)]);
    s.gx(0x21, &[0x100]);
    for [x, y] in [[0, 16], [0, 24], [8, 24], [8, 16]] {
        s.corner(x, y, 0);
    }
    s.show(0);
    assert_eq!(s.row(0, 0), [0, 1, 2, 3, 4, 5, 6, 7].map(of));
    assert_eq!(s.row(0, 8), [0, 1, 2, 3, 4, 5, 6, 7].map(of));
    assert_eq!(s.row(0, 16), [of(6); 8]);
}

#[test]
fn texture_formats() {
    // Per format, the first eight texels' memory, and colours with alpha, `None` for clear.
    let palette: [u16; 16] = std::array::from_fn(|n| n as u16 + 1);
    let shows = |format: u32, texels: &[u16], base: u32| -> [u32; 8] {
        let mut s = Screen::deep();
        s.word(IO + 0x350, 0); // a clear rear plane
        s.textures(texels, &palette);
        s.word(DISP3DCNT, 1);
        s.gx(0x2A, &[format << 26 | 1 << 29]);
        s.gx(0x2B, &[base]);
        s.textured(SOLID, WHITE, [0, 0, 8, 8], [0, 0, 8, 8]);
        s.show(0);
        let line = s.drawn(0);
        std::array::from_fn(|x| line[x])
    };
    // Entry n is a red of n + 1, 2n + 3 of 63.
    let of = |n: u32, alpha: u32| alpha << 24 | (n * 2 + 3);
    // 3 bits of alpha, 5 of colour.
    let texels = [0xE1 | 0x22 << 8, 0x83 | 0x04 << 8, 0, 0];
    assert_eq!(shows(1, &texels, 0)[..4], [of(1, 31), of(2, 4), of(3, 18), 0]);
    // Colour 0 clear, from entry 4: base 1 is 8 bytes on here.
    assert_eq!(shows(2, &[0b11_10_01_00], 1)[..4], [0, of(5, 31), of(6, 31), of(7, 31)]);
    assert_eq!(shows(3, &[0x3210], 0)[..4], [0, of(1, 31), of(2, 31), of(3, 31)]);
    assert_eq!(shows(3, &[0x3210], 1)[1], of(9, 31)); // 16 bytes on
    assert_eq!(shows(4, &[0x0100, 0x0F02], 0)[..4], [0, of(1, 31), of(2, 31), of(15, 31)]);
    // 5 bits of alpha, 3 of colour.
    let texels = [0xF9 | 0x0A << 8, 0x03, 0, 0];
    assert_eq!(shows(6, &texels, 0)[..3], [of(1, 31), of(2, 1), 0]);
    assert_eq!(shows(7, &[0x801F, 0x001F], 0)[..2], [R | 31 << 24, 0]);
}

#[test]
fn compressed_textures() {
    let mut s = Screen::deep();
    s.word(IO + 0x350, 0);
    // Four blocks side by side, texels 0 to 3 in each row; their palettes in slot 1, which is
    // bank B's here, and the texels in slot 0, bank A's.
    s.bank(0, 0x80);
    s.halves(0x0680_0000, &[0xE4E4; 8]);
    s.bank(1, 0x80);
    // Palette 2 (4 colours on) in each of the four modes.
    s.halves(BANK_B, &[2, 2 | 1 << 14, 2 | 2 << 14, 2 | 3 << 14]);
    s.bank(4, 0x80);
    // Reds of 8 and 24 (17 and 49 of 63), 4 and 12.
    s.halves(BANK_E, &[0, 0, 0, 0, 8, 24, 4, 12]);
    s.bank(4, 0x83);
    s.bank(0, 0x83);
    s.bank(1, 0x83 | 1 << 3);
    s.word(DISP3DCNT, 1);
    s.gx(0x2A, &[5 << 26 | 1 << 20]);
    s.textured(SOLID, WHITE, [0, 0, 16, 8], [0, 0, 16, 8]);
    s.show(0);
    let line = s.drawn(1);
    let blocks: [[u32; 4]; 4] =
        std::array::from_fn(|n| std::array::from_fn(|x| line[n * 4 + x]));
    let of = |red: u32| red | 31 << 24;
    let [a, b] = [of(17), of(49)];
    assert_eq!(blocks[0], [a, b, of(9), 0]);
    assert_eq!(blocks[1], [a, b, of(33), 0]);
    assert_eq!(blocks[2], [a, b, of(9), of(25)]);
    // (17 x 5 + 49 x 3) / 8 and (17 x 3 + 49 x 5) / 8
    assert_eq!(blocks[3], [a, b, of(29), of(37)]);
}

#[test]
fn how_textures_and_colours_go_together() {
    let grey = 16 | 16 << 5 | 16 << 10; // 33 of 63 each
    let shows = |mode: u32, control: u32, texel: u16| {
        let mut s = Screen::deep();
        // Alpha of 3 and entry 1 of a palette.
        s.textures(&[0x6161; 32], &[0, texel]);
        s.word(DISP3DCNT, 1 | control);
        for n in 0..16 {
            // The toon table: green of the number.
            s.word(IO + 0x380 + n * 4, (n * 2) << 5 | (n * 2 + 1) << 21);
        }
        s.gx(0x2A, &[1 << 26]);
        s.textured(alpha(20) | mode << 4, grey, [0, 0, 8, 8], [0, 0, 8, 8]);
        s.word(IO + 0x350, 0);
        s.show(0);
        s.drawn(0)[0]
    };
    // The texel's alpha is 3 x 4 + 1 = 13.
    let red = RED as u16;
    // (13 + 1) x (20 + 1) - 1 = 293, / 32 = 9; (63 + 1) x (33 + 1) - 1, / 64 = 33.
    assert_eq!(shows(0, 0, red), 33 | 9 << 24);
    // Decal: that is 27 of 63. (63 x 27 + 33 x 36) / 64 = 45; 33 x 36 / 64 = 18; the
    // polygon's alpha.
    assert_eq!(shows(1, 0, red), rgb(45, 18, 18) | 20 << 24);
    // Toon: entry 16 of the table, 33 of green, times the texel.
    assert_eq!(shows(2, 0, WHITE as u16), rgb(0, 33, 0) | 9 << 24);
    assert_eq!(shows(2, 0, red), rgb(0, 0, 0) | 9 << 24);
    // Highlight: the entry once more on top.
    assert_eq!(shows(2, 2, WHITE as u16), rgb(0, 63, 0) | 9 << 24);
    assert_eq!(shows(2, 2, red), rgb(0, 33, 0) | 9 << 24);
}

#[test]
fn light() {
    let mut s = Screen::deep();
    // A light along the line of sight, white, on a surface that faces the camera.
    let straight = 0x200 << 20; // z = -1.0
    s.gx(0x32, &[straight]);
    s.gx(0x33, &[WHITE]);
    let mut shows = |material: [u32; 2], normal: u32, attributes: u32| {
        s.gx(0x30, &[material[0]]);
        s.gx(0x31, &[material[1]]);
        s.rect(attributes, 0, [0, 0, 8, 8], 0);
        // Lit from the first corner on: the colour is that of the normal.
        s.gx(0x21, &[normal]);
        for [x, y] in [[0, 16], [0, 24], [8, 24], [8, 16]] {
            s.corner(x, y, 0);
        }
        s.show(0);
        let shown = s.at(2, 18);
        while s.status() & 1 << 27 != 0 {
            s.0.turn(crate::system::NEVER);
        }
        shown
    };
    let (facing, across) = (0x1FF << 20, 0x1FF); // almost 1.0 in z, in x
    let lit = SOLID | 1;
    // Emission alone, with the light off.
    assert_eq!(shows([WHITE, GREEN << 16], facing, SOLID), G);
    // Diffuse of 16: a little below it, for the normal's length.
    assert_eq!(shows([16, 0], facing, lit), 31);
    assert_eq!(shows([16, 0], across, lit), 0);
    // The light's back is dark but for the ambient part.
    assert_eq!(shows([16 | (8 << 5) << 16, 0], 0x200 << 20, lit), rgb(0, 15, 0));
    // MaterialColor0's bit 15 sets the colour itself.
    s.gx(0x30, &[BLUE | 1 << 15]);
    s.gx(0x40, &[1]);
    for [x, y] in [[0, 0], [0, 8], [8, 8], [8, 0]] {
        s.corner(x, y, 0);
    }
    s.show(0);
    assert_eq!(s.at(1, 1), B);
}

#[test]
fn translucent_polygons() {
    let mut s = Screen::deep();
    s.word(DISP3DCNT, 1 << 3);
    // Drawn after the solid one though given before it.
    s.rect(alpha(15) | id(1), RED, [0, 0, 8, 8], 0);
    s.rect(SOLID, BLUE, [0, 0, 8, 8], 0x100);
    // Its own number is not drawn over; another is.
    s.rect(alpha(15) | id(1), GREEN, [0, 0, 2, 9], -0x100);
    s.rect(alpha(15) | id(2), GREEN, [4, 0, 6, 9], -0x100);
    s.show(0);
    // 16 of 32 and the other 16.
    let once = rgb(31, 0, 31);
    assert_eq!(s.row(0, 0), [once, once, once, once, rgb(15, 31, 15), rgb(15, 31, 15), once, once]);
    // Without blending the colour alone goes there.
    s.word(DISP3DCNT, 0);
    s.draw();
    assert_eq!(s.at(3, 0), R);
    // And below the alpha that is asked for, nothing.
    s.word(DISP3DCNT, 1 << 2 | 1 << 3);
    s.word(IO + 0x340, 15);
    s.draw();
    assert_eq!(s.at(3, 0), B);
    s.word(IO + 0x340, 14);
    s.draw();
    assert_eq!(s.at(3, 0), once);
}

#[test]
fn the_order_of_translucent_polygons() {
    for (mode, first_kept) in [(0, false), (1, true)] {
        let mut s = Screen::deep();
        s.word(DISP3DCNT, 1 << 3);
        s.mode(mode);
        // The first ends further down, so it is sorted behind the second. Both leave their
        // depth, so that the later one is not seen.
        s.rect(alpha(30) | 1 << 11 | id(1), RED, [0, 0, 8, 16], 0);
        s.rect(alpha(30) | 1 << 11 | id(2), GREEN, [0, 0, 8, 8], 0);
        s.show(mode);
        assert_eq!(s.at(0, 0) == R - 2, first_kept, "{:X}", s.at(0, 0));
        assert_eq!(s.at(0, 0) == (G - 0x200), !first_kept);
    }
}

#[test]
fn wires_lines_and_dots() {
    let mut s = Screen::deep();
    s.rect(0xC0, RED, [10, 10, 14, 14], 0);
    // A line, both ways, and a dot.
    s.rect(SOLID, GREEN, [20, 10, 24, 10], 0);
    s.rect(SOLID, GREEN, [30, 10, 30, 14], 0);
    s.rect(SOLID, BLUE, [40, 10, 40, 10], 0);
    s.show(0);
    assert_eq!(s.row(9, 10), [K, R, R, R, R, K]);
    assert_eq!(s.row(9, 11), [K, R, K, K, R, K]);
    assert_eq!(s.row(9, 13), [K, R, R, R, R, K]);
    assert_eq!(s.column(20, 9), [K, G, K]);
    assert_eq!(s.row(19, 10), [K, G, G, G, G, K]);
    assert_eq!(s.column(30, 9), [K, G, G, G, G, K]);
    assert_eq!(s.row(29, 10), [K, G, K]);
    assert_eq!(s.row(39, 10), [K, B, K]);
    // Dots further than 0.875 are hidden, unless they are not to be.
    s.half(IO + 0x610, 7);
    s.rect(SOLID, BLUE, [40, 10, 40, 10], 0);
    s.rect(SOLID | 1 << 13, BLUE, [44, 10, 44, 10], 0);
    s.show(0);
    assert_eq!(s.row(40, 10), [K, K, K, K, B]);
}

#[test]
fn shadows() {
    let mut s = Screen::deep();
    s.word(DISP3DCNT, 1 << 3);
    s.mode(1);
    s.rect(SOLID | id(1), RED, [0, 0, 8, 8], 0x400);
    s.rect(SOLID | id(2), GREEN, [8, 0, 16, 8], 0x400);
    // The volume's far side is before the floor in its left half only: no shadow there.
    let shadow = 3 << 4;
    s.rect(alpha(15) | shadow, 0, [0, 0, 4, 8], 0x200);
    s.rect(alpha(15) | shadow, 0, [4, 0, 16, 8], 0x600);
    // Nor on what has the shadow's number.
    s.rect(alpha(15) | shadow | id(2), 0, [2, 0, 16, 8], 0);
    s.show(1);
    assert_eq!(s.row(0, 0), [R, R, R, R, 31, 31, 31, 31, G, G]);
}

#[test]
fn shadows_of_both_sides() {
    // GBATEK's way: the far side for the mask, then both sides for the shadow, in either order.
    for sides in [[0x200, 0x600], [0x600, 0x200]] {
        let mut s = Screen::deep();
        s.word(DISP3DCNT, 1 << 3);
        s.mode(1);
        // A floor within the volume, one past it, and one before it.
        s.rect(SOLID | id(1), RED, [0, 0, 8, 8], 0x400);
        s.rect(SOLID | id(1), RED, [8, 0, 16, 8], 0x800);
        s.rect(SOLID | id(1), RED, [16, 0, 24, 8], 0x100);
        let shadow = 3 << 4 | alpha(15);
        for _ in 0..2 {
            // Twice: the number keeps it from getting darker, and the marks are made anew.
            s.rect(shadow, 0, [0, 0, 24, 8], 0x600);
            for z in sides {
                s.rect(shadow | id(2), 0, [0, 0, 24, 8], z);
            }
        }
        s.show(1);
        assert_eq!([s.at(4, 4), s.at(12, 4), s.at(20, 4)], [31, R, R], "{sides:X?}");
    }
}

#[test]
fn masks_of_two_volumes_at_once() {
    let mut s = Screen::deep();
    s.word(DISP3DCNT, 1 << 3);
    s.mode(1);
    // A floor past both: no shadow.
    s.rect(SOLID | id(1), RED, [0, 0, 28, 8], 0x800);
    let shadow = 3 << 4 | alpha(15);
    s.rect(shadow, 0, [0, 0, 8, 8], 0x400);
    s.rect(shadow, 0, [20, 0, 28, 8], 0x400);
    s.rect(shadow | id(2), 0, [0, 0, 8, 8], 0x200);
    s.rect(shadow | id(3), 0, [20, 0, 28, 8], 0x200);
    s.show(1);
    assert_eq!([s.at(4, 4), s.at(24, 4)], [R, R]);
}

#[test]
fn what_is_level_stays_level() {
    for z in [0, 0x100, 0x333, 0x7FF, 0xC01, -0x801] {
        let mut s = Screen::deep();
        // The second is as deep all over, and so nowhere before the first.
        s.rect(SOLID, RED, [0, 0, 256, 190], z);
        s.rect(SOLID, GREEN, [3, 0, 200, 191], z);
        s.show(0);
        assert!((0..190).all(|y| (0..WIDTH).all(|x| s.at(x, y) == R)), "{z:X}");
    }
    // As with the place in a texture.
    let mut s = Screen::deep();
    s.textures(&std::array::from_fn::<u16, 64, _>(|n| 0x8000 | n as u16 % 8), &[]);
    s.gx(0x2A, &[7 << 26]);
    s.textured(SOLID, WHITE, [0, 0, 200, 100], [5, 0, 5, 8]);
    s.show(0);
    assert!((0..100).all(|y| (0..200).all(|x| s.at(x, y) == 11)));
}

#[test]
fn one_texel_stays_one_in_perspective() {
    let mut s = Screen::deep();
    s.textures(&std::array::from_fn::<u16, 64, _>(|n| 0x8000 | n as u16 % 8), &[]);
    s.gx(0x2A, &[7 << 26]);
    s.gx(0x29, &[SOLID]);
    s.gx(0x20, &[WHITE]);
    s.gx(0x40, &[1]);
    s.gx(0x22, &[pair(5 * 16, 3 * 16)]);
    s.gx(0x10, &[0]);
    for (x, y, w) in [(-1, 1, ONE), (-1, -1, ONE), (1, -1, 3 * ONE), (1, 1, 3 * ONE)] {
        let mut matrix = [0; 16];
        for (to, value) in matrix[12..].iter_mut().zip([x * w, y * w, 0, w]) {
            *to = value as u32;
        }
        s.gx(0x16, &matrix);
        s.corner(0, 0, 0);
    }
    s.show(0);
    assert!((0..HEIGHT).all(|y| (0..WIDTH).all(|x| s.at(x, y) == 11)));
}

#[test]
fn three_texels_over_the_whole_screen() {
    let mut s = Screen::deep();
    s.textures(&std::array::from_fn::<u16, 64, _>(|n| 0x8000 | n as u16 % 8), &[]);
    s.gx(0x2A, &[7 << 26]);
    s.textured(SOLID, WHITE, [0, 0, 256, 192], [0, 0, 3, 0]);
    s.show(0);
    // The middle of pixel 170 is 170.5 x 3 / 256 = 1.998 along.
    assert_eq!([84, 85, 170, 171].map(|x| s.at(x, 0)), [0, 3, 3, 5]);
}

#[test]
fn decals_without_a_texture() {
    let mut s = Screen::deep();
    for textures in [0, 1] {
        s.word(DISP3DCNT, textures);
        s.rect(SOLID | 1 << 4, RED, [0, 0, 8, 8], 0);
        s.mode(0);
        assert_eq!(s.at(4, 4), R);
    }
}

#[test]
fn a_shadow_whose_mask_is_out_of_view() {
    let mut s = Screen::deep();
    s.word(DISP3DCNT, 1 << 3);
    s.mode(1);
    s.rect(SOLID | id(1), RED, [0, 0, 8, 8], 0x800);
    let shadow = 3 << 4 | alpha(15);
    s.rect(shadow, 0, [0, 0, 8, 8], 0x400);
    s.rect(shadow | id(2), 0, [0, 0, 8, 8], 0x200);
    // Past the far plane; the marks of the one before are not taken for its.
    s.rect(shadow, 0, [0, 0, 8, 8], 0x1100);
    s.rect(shadow | id(3), 0, [0, 0, 8, 8], 0x100);
    s.show(1);
    assert_eq!(s.at(4, 4), 31);
}

#[test]
fn the_depth_for_dots_holds_from_when_it_is_written() {
    let mut s = Screen::deep();
    s.gx(0x50, &[0]);
    s.gx(0x29, &[SOLID]);
    s.word(IO + 0x480, RED);
    s.word(IO + 0x500, 0);
    for _ in 0..3 {
        s.word(IO + 0x48C, pair(44 * 64, 10 * 64));
        s.word(IO + 0x48C, 0);
    }
    s.to_line(200);
    s.half(IO + 0x610, 0);
    s.show(0);
    assert_eq!(s.at(44, 10), R);
}

#[test]
fn w_very_far_apart() {
    // One colour all over: the same however far away the right side is.
    let shown = |far: i32| {
        let mut s = Screen::deep();
        s.word(DISP3DCNT, 1 << 4);
        s.gx(0x29, &[SOLID]);
        s.gx(0x20, &[WHITE]);
        s.gx(0x40, &[1]);
        s.gx(0x10, &[0]);
        for (x, y, w) in [(-2, 2, 1), (-2, -2, 1), (0, -2, far), (1, 2, far)] {
            let mut matrix = [0; 16];
            for (to, value) in matrix[12..].iter_mut().zip([x * w / 2, y * w / 2, 0, w]) {
                *to = value as u32;
            }
            s.gx(0x16, &matrix);
            s.corner(0, 0, 0);
        }
        s.show(0);
        s.0.system.lcd.picture().to_vec()
    };
    assert!(shown(0x1000) == shown(0x400_0000));
}

#[test]
fn behind_smooth_edges() {
    // What shows of things behind a pixel that is covered by half: all as beside it.
    let slope = |s: &mut Screen, attributes: u32| {
        s.gx(0x29, &[attributes]);
        s.gx(0x20, &[WHITE]);
        s.gx(0x40, &[0]);
        for [x, y] in [[0, 0], [0, 64], [64, 64]] {
            s.corner(x, y, 0);
        }
    };
    let half = |front: u32, behind: u32| {
        [0, 8, 16].iter().fold(0, |all, &at| {
            all | (((front >> at & 63) * 17 + (behind >> at & 63) * 15) >> 5) << at
        })
    };
    let check = |s: &Screen| {
        let [inside, edge, outside] = s.row(19, 20);
        assert_eq!(edge, half(inside, outside), "{inside:X} {edge:X} {outside:X}");
        assert_ne!(inside, outside);
    };
    let deep = |control: u32| {
        let mut s = Screen::deep();
        s.word(DISP3DCNT, 1 << 4 | control);
        s
    };
    // Fog on one of them only.
    for (front, rear) in [(0, 1 << 15), (1 << 15, 0)] {
        let mut s = deep(1 << 7);
        s.word(IO + 0x350, 31 << 16 | rear);
        s.word(IO + 0x358, BLUE | 31 << 16);
        (0x360..0x380).step_by(4).for_each(|at| s.word(IO + at, 0x4040_4040));
        slope(&mut s, SOLID | front);
        s.show(0);
        check(&s);
    }
    // One translucent polygon twice, by its number.
    let mut s = deep(1 << 3);
    s.mode(1);
    slope(&mut s, SOLID | id(1));
    s.rect(alpha(15) | id(2), RED, [0, 0, 64, 64], 0x100);
    s.rect(alpha(15) | id(2), RED, [0, 0, 64, 64], 0x80);
    s.show(1);
    check(&s);
    // A shadow, behind something before its volume: the floor past that is lit, and the one in
    // it is not.
    for floor in [0x800, 0x300] {
        let mut s = deep(1 << 3);
        s.mode(1);
        slope(&mut s, SOLID | id(1));
        s.rect(SOLID | id(2), RED, [0, 0, 64, 64], floor);
        let shadow = 3 << 4 | alpha(30);
        s.rect(shadow, 0, [0, 0, 64, 64], 0x400);
        s.rect(shadow | id(3), 0, [0, 0, 64, 64], 0x200);
        s.show(1);
        check(&s);
        assert_eq!(s.at(40, 20) == R, floor == 0x800);
    }
    // One that leaves its depth, which hides another.
    let mut s = deep(1 << 3);
    s.mode(1);
    slope(&mut s, SOLID | id(1));
    s.rect(alpha(15) | id(2) | 1 << 11, RED, [0, 0, 64, 64], -0x200);
    s.rect(alpha(15) | id(3), GREEN, [0, 0, 64, 64], -0x100);
    s.show(1);
    check(&s);
}

#[test]
fn fog() {
    let mut s = Screen::deep();
    // From 37FFh on in steps of 400h: the middle, 3FFFh and a half, is just past the second.
    s.word(DISP3DCNT, 1 << 7);
    s.word(IO + 0x358, BLUE | 31 << 16);
    s.word(IO + 0x35C, 0x37FF);
    s.word(IO + 0x360, 10 | 40 << 8 | 48 << 16);
    (0x364..0x380).step_by(4).for_each(|at| s.word(IO + at, 0x7F7F_7F7F));
    s.rect(SOLID | 1 << 15, RED, [0, 0, 8, 8], 0);
    s.rect(SOLID, RED, [8, 0, 16, 8], 0);
    s.rect(SOLID | 1 << 15, RED, [16, 0, 24, 8], -ONE);
    s.show(0);
    // 40 of 128 of the fog.
    assert_eq!(s.at(0, 0), rgb(63 * 88 / 128, 0, 63 * 40 / 128));
    assert_eq!(s.at(8, 0), R);
    // Before it begins the table's first entry holds.
    assert_eq!(s.at(16, 0), rgb(63 * 118 / 128, 0, 63 * 10 / 128));
    // The rear plane's flag: all fog.
    assert_eq!(s.at(100, 100), K);
    s.word(IO + 0x350, 31 << 16 | 1 << 15);
    s.draw();
    assert_eq!(s.at(100, 100), B);
    // Alpha alone.
    s.word(DISP3DCNT, 1 << 7 | 1 << 6);
    s.word(IO + 0x358, BLUE);
    s.draw();
    let line = s.drawn(0);
    assert_eq!(line[0], R | 21 << 24); // 31 x 88 / 128
    assert_eq!(line[16], R | 31 << 24);
}

#[test]
fn edges() {
    let mut s = Screen::deep();
    s.word(DISP3DCNT, 1 << 5);
    s.word(IO + 0x330, GREEN << 16); // for numbers 8 to 15
    s.rect(SOLID | id(8), RED, [4, 4, 8, 8], 0);
    s.rect(SOLID | id(8), RED, [8, 4, 12, 8], 0);
    s.rect(SOLID | id(1), BLUE, [12, 4, 16, 8], -0x100);
    s.show(0);
    // Not between those of a number, nor where the other one is nearer; there it has its own.
    assert_eq!(s.row(3, 4), [K, G, G, G, G, G, G, G, G, K, K]);
    assert_eq!(s.row(3, 5), [K, G, R, R, R, R, R, R, R, K, B, B, K, K]);
    assert_eq!(s.row(4, 7), [G; 8]);
}

#[test]
fn smooth_edges() {
    let mut s = Screen::deep();
    s.word(DISP3DCNT, 1 << 4);
    s.gx(0x29, &[SOLID]);
    s.gx(0x20, &[RED]);
    s.gx(0x40, &[0]);
    for [x, y] in [[0, 0], [0, 64], [64, 64]] {
        s.corner(x, y, 0);
    }
    s.rect(SOLID, GREEN, [100, 0, 108, 8], 0);
    // A dot, which it hides.
    s.rect(SOLID, GREEN, [120, 0, 120, 0], 0);
    s.show(0);
    // Half of the pixels on the slope are covered: 17 of 32 of red.
    for y in 1..64 {
        let shown = s.row(y - 1, y);
        assert_eq!(shown, [R, 63 * 17 / 32, K], "{y}");
    }
    // Upright sides are as they were.
    assert_eq!(s.row(99, 0), [K, G, G]);
    assert_eq!(s.row(106, 3), [G, G, K]);
    assert_eq!(s.at(120, 0), K);
    // Over something else, that shows through.
    s.word(IO + 0x350, 31 << 16 | BLUE);
    s.draw();
    assert_eq!(s.at(20, 20), rgb(63 * 17 / 32, 0, 63 * 15 / 32));
}

#[test]
fn smooth_edges_that_are_marked() {
    let scene = |s: &mut Screen| {
        s.word(IO + 0x350, 31 << 16 | BLUE);
        s.word(IO + 0x330, GREEN << 16);
        s.rect(SOLID | id(8), RED, [4, 4, 12, 12], 0);
        s.show(0);
        let row: [u32; 10] = s.row(3, 6);
        // The marked sides are let through by half, 17 of 32, whatever they were before.
        let edge = rgb(0, 63 * 17 / 32, 63 * 15 / 32);
        assert_eq!(row, [B, edge, R, R, R, R, R, R, edge, B]);
        assert_eq!(s.at(6, 4), edge);
    };
    let mut s = Screen::deep();
    s.word(DISP3DCNT, 1 << 4 | 1 << 5);
    scene(&mut s);
    // After other things in the same place.
    let mut s = Screen::deep();
    s.word(DISP3DCNT, 1 << 4 | 1 << 5);
    s.rect(SOLID | id(20), WHITE, [0, 0, 5, 20], 0);
    s.rect(SOLID | id(30), GREEN, [2, 0, 20, 20], -0x100);
    s.mode(0);
    scene(&mut s);
}

#[test]
fn the_rear_plane() {
    let mut s = Screen::deep();
    s.word(IO + 0x350, GREEN | 31 << 16);
    s.show(0);
    assert_eq!(s.at(5, 5), G);
    // A picture in slots 2 and 3, moved by 1 and 2: colours, and depths.
    s.bank(1, 0x80);
    s.half(BANK_B + (2 * 256 + 1) * 2, 0x8000 | BLUE as u16);
    s.half(BANK_B + (2 * 256 + 2) * 2, 0x8000 | RED as u16);
    s.half(BANK_B + (2 * 256 + 3) * 2, RED as u16);
    s.bank(3, 0x80);
    s.half(0x0686_0000 + (2 * 256 + 1) * 2, 0x7FFF);
    s.half(0x0686_0000 + (2 * 256 + 2) * 2, 0x1000);
    s.bank(1, 0x83 | 2 << 3);
    s.bank(3, 0x83 | 3 << 3);
    s.word(DISP3DCNT, 1 << 14);
    s.word(IO + 0x354, 1 << 16 | 2 << 24 | 0x7FFF);
    s.gx(0x15, &[]);
    s.show(0);
    let line = s.drawn(0);
    assert_eq!(line[..3], [B | 31 << 24, R | 31 << 24, R]);
    // Its depths hold the polygons back.
    while s.status() & 1 << 27 != 0 {
        s.0.turn(crate::system::NEVER);
    }
    s.rect(SOLID, GREEN, [0, 0, 2, 1], 0);
    s.show(0);
    assert_eq!(s.row(0, 0), [G, R]);
}

#[test]
fn with_the_2d_layers() {
    let mut s = Screen::deep();
    s.word(IO + 0x350, 0); // a clear rear plane
    s.half(0x0500_0000, BLUE as u16); // the backdrop
    s.rect(SOLID, RED, [0, 0, 8, 8], 0);
    s.rect(alpha(15), RED, [8, 0, 16, 8], 0);
    s.word(DISP3DCNT, 1 << 3);
    s.show(0);
    assert_eq!(s.row(7, 0), [R, R]);
    assert_eq!(s.at(16, 0), B);
    // With the backdrop as the second to blend, its alpha counts.
    s.word(IO + 0x50, 1 << 13);
    s.draw();
    assert_eq!(s.row(7, 0), [R, rgb(31, 0, 31)]);
    // So it does with an effect on; that has no hold on what is solid.
    s.word(IO + 0x50, 1 | 1 << 6 | 1 << 13 | 8 << 16 | 8 << 24);
    s.draw();
    assert_eq!(s.row(7, 0), [R, rgb(31, 0, 31)]);
    // Brighter.
    s.word(IO + 0x50, 1 | 2 << 6);
    s.word(IO + 0x54, 16);
    s.draw();
    assert_eq!(s.at(0, 0), R | G | B);
    // Moved to the left by 4, and out of sight to the right.
    s.word(IO + 0x50, 0);
    s.word(IO + 0x10, 4);
    s.draw();
    assert_eq!(s.row(3, 0), [R, R]);
    assert_eq!(s.at(12, 0), B);
    s.word(IO + 0x10, 0x1FC);
    s.draw();
    assert_eq!(s.row(3, 0), [B, R]);
    // Behind a window.
    s.word(IO + 0x10, 0);
    s.word(IO, 1 << 16 | 1 << 13 | 1 << 8 | 1 << 3);
    s.word(IO + 0x40, 4);
    s.word(IO + 0x44, 192);
    s.word(IO + 0x48, 1);
    s.draw();
    assert_eq!(s.row(3, 0), [R, B]);
}

#[test]
fn captured_alone() {
    let mut s = Screen::deep();
    s.bank(3, 0x80);
    s.word(IO + 0x350, 0);
    s.half(0x0500_0000, BLUE as u16);
    s.rect(SOLID, RED, [0, 0, 8, 8], 0);
    s.show(0);
    // The 3D picture, all of it, to bank D.
    s.word(IO + 0x64, 1 << 31 | 3 << 20 | 3 << 16 | 1 << 24);
    s.draw();
    assert_eq!(captured(&mut s, 0x0686_0000), 0x801F);
    assert_eq!(captured(&mut s, 0x0686_0000 + 8 * 2), 0);
    // And with the layers.
    s.word(IO + 0x64, 1 << 31 | 3 << 20 | 3 << 16);
    s.draw();
    assert_eq!(captured(&mut s, 0x0686_0000 + 8 * 2), 0x8000 | BLUE as u16);
}

/// With nobody watching, the picture is drawn once a capture takes it, but from what there was
/// when the console began on it.
#[test]
fn captured_unwatched() {
    let shot = |watched: bool| {
        let mut s = Screen::deep();
        s.0.set_watched(watched);
        s.bank(3, 0x80);
        s.rect(SOLID, RED, [0, 0, 8, 8], 0);
        s.show(0);
        s.to_line(230);
        // The clear colour, too late for this picture.
        s.word(IO + 0x350, 31 << 16 | BLUE);
        s.word(IO + 0x64, 1 << 31 | 3 << 20 | 3 << 16 | 1 << 24);
        s.draw();
        let all: Vec<u16> = (0..32).map(|x| captured(&mut s, 0x0686_0000 + x * 2)).collect();
        (all, s.0.check_hash())
    };
    let unwatched = shot(false);
    assert_eq!(unwatched.0[..8], [0x801F; 8]);
    assert_eq!(unwatched.0[8..], [0x8000; 24]);
    assert_eq!(unwatched, shot(true));
}

/// A picture that would come out as the last one is not drawn again, and one that would not is.
#[test]
fn kept_pictures_are_as_drawn_anew() {
    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    let mut both = [Screen::deep(), Screen::deep()];
    for s in &mut both {
        s.textures(&[0x3210; 64], &[0, 0x1F, 0x3E0, 0x7C00]);
    }
    let mut different = 0;
    let mut last = Vec::new();
    for step in 0..400 {
        let act = random.below(8);
        let [a, b, c] = [2, 3, 4].map(|end| random.below(end));
        for (n, s) in both.iter_mut().enumerate() {
            match act {
                0 => s.textures(&[[0x3210, 0x0123][a as usize]; 64], &[0, 0x1F, 0x3E0 >> b, 0x7C00]),
                1 | 2 => {
                    s.gx(0x2A, &[3 << 26 | 3 << 16]);
                    s.gx(0x2B, &[0]);
                    let end = 8 << b;
                    s.textured(SOLID, WHITE, [0, 0, end, end], [0, 0, 8, 8 + a as i32 * 8]);
                    s.gx(0x50, &[0]);
                }
                3 => s.gx(0x50, &[c]),
                4 => s.word(IO + 0x350, 31 << 16 | c),
                5 => s.word(DISP3DCNT, a),
                // One the other way about in the middle of the frame, too late or not.
                6 => {
                    s.to_line([200, 230, 100][b as usize]);
                    s.word(IO + 0x350, 31 << 16 | c << 5);
                }
                _ => s.0.set_watched(a == 0 || b == 0),
            }
            if n == 1 {
                s.0.system.raster.easel.from = None;
            }
            s.to_line(150);
            if n == 1 {
                s.0.system.raster.easel.from = None;
            }
            s.to_line(220);
        }
        let [kept, anew] = both.each_ref().map(|s| &s.0.system.raster.picture);
        assert!(kept == anew, "{step}");
        different += (*kept != last) as u32;
        last.clone_from(kept);
    }
    let [kept, anew] = both.each_ref().map(|s| s.0.system.raster.easel.number);
    assert!(different > 100 && kept < anew * 3 / 4, "{different} {kept} {anew}");
}

/// The painter's thread draws what the console would itself, whatever is written when.
#[test]
fn draws_on_another_thread_as_on_its_own() {
    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    let mut both = [Screen::deep(), Screen::deep()];
    for s in &mut both {
        s.textures(&[0x3210; 64], &[0, 0x1F, 0x3E0, 0x7C00]);
        // Both screens are for the 2D engines, B's a backdrop and noise.
        s.word(IO + 0x1000, 1 << 16 | 1 << 8);
    }
    both[1].0.system.painter.alone = true;
    let mut painted = 0;
    let mut seen = Vec::new();
    let mut different = 0;
    let mut last = Vec::new();
    for frame in 0..150 {
        let mut acts: Vec<_> = (0..random.below(5))
            .map(|_| (random.below(262) as u16, random.below(10), [2, 3, 4].map(|end| random.below(end))))
            .collect();
        acts.sort();
        let watched = random.below(8) != 0;
        for s in &mut both {
            s.0.set_watched(watched);
            s.0.begin_frame(Keys::default(), None);
            for &(line, act, [a, b, c]) in &acts {
                while s.0.system.lcd.line != line && !s.0.frame_over() {
                    s.0.turn(crate::system::NEVER);
                }
                match act {
                    0 => s.textures(&[[0x3210, 0x0123][a as usize]; 64], &[0, 0x1F, 0x3E0 >> b, 0x7C00]),
                    1..4 => {
                        s.gx(0x2A, &[3 << 26 | 3 << 16]);
                        s.gx(0x2B, &[0]);
                        let end = 8 << b;
                        s.textured(SOLID, WHITE, [0, 0, end, end], [0, 0, 8, 8 + a as i32 * 8]);
                        s.gx(0x50, &[0]);
                    }
                    4 => s.word(IO + 0x350, 31 << 16 | c),
                    5 => s.halves(0x0500_0000 + a * 0x400, &[(line * 7 + c as u16) & 0x7FFF]),
                    6 => s.word(IO + 0x10 + a * 0x1000, b),
                    // A capture, for which the console has to draw itself.
                    7 => s.word(IO + 0x64, 1 << 31 | c << 16 | 3 << 20),
                    8 => s.word(IO + a * 0x1000 + 0x6C, [0, 0x4004, 0x8008][b as usize]),
                    _ => s.word(IO + 0x240, [0x80, 0x83][a as usize] as u32 * 0x0001 | 0x8383_0000),
                }
            }
            while !s.0.frame_over() {
                painted += s.0.system.painter.running as u32;
                s.0.turn(crate::system::NEVER);
            }
            s.0.end_frame();
        }
        let [apart, alone] = &both;
        assert!(apart.0.system.lcd.picture() == alone.0.system.lcd.picture(), "{frame}");
        assert!(apart.0.system.raster.picture == alone.0.system.raster.picture, "{frame}");
        different += (last != apart.0.system.lcd.picture()) as u32;
        last = apart.0.system.lcd.picture().to_vec();
        if frame % 40 == 20 {
            // Going back leaves the thread nothing of what came after.
            for s in &mut both {
                let copy = s.0.clone();
                s.0.play(Keys::default(), None);
                s.0.clone_from(&copy);
            }
        }
        seen.push(both.each_mut().map(|s| s.0.check_hash()));
    }
    assert!(seen.iter().all(|[apart, alone]| apart == alone));
    assert!(different > 50, "{different}");
    let alone = std::thread::available_parallelism().map_or(1, usize::from) < 2;
    assert!(alone || painted > 1000, "{painted}");
}

/// The painter's thread draws lines that come twice as the console does, the program having set the
/// line back.
#[test]
fn draws_lines_again_on_another_thread() {
    let mut both = [Screen::deep(), Screen::deep()];
    both[1].0.system.painter.alone = true;
    for s in &mut both {
        s.textures(&[0x3210; 64], &[0, 0x1F, 0x3E0, 0x7C00]);
        s.word(IO + 0x1000, 1 << 16);
        s.half(0x0500_0400, 0x1F);
        s.gx(0x2A, &[3 << 26 | 3 << 16]);
        s.gx(0x2B, &[0]);
        s.textured(SOLID, WHITE, [0, 0, 64, 64], [0, 0, 8, 8]);
        s.gx(0x50, &[0]);
        s.0.play(Keys::default(), None);
    }
    let to = |s: &mut Screen, line: u16| {
        while s.0.system.lcd.line != line {
            s.0.turn(crate::system::NEVER);
        }
    };
    let mut last = Vec::new();
    for frame in 0..6u32 {
        for s in &mut both {
            s.0.begin_frame(Keys::default(), None);
            to(s, 60);
            // Engine B's screen darker, and in odd frames the other one, from line 55 on again.
            s.halves(IO + 6, &[55]);
            s.halves(IO + 0x106C, &[0x8002 + frame as u16]);
            s.word(IO + 0x304, 0x20F | (frame % 2 ^ 1) << 15);
            to(s, 55);
            while !s.0.frame_over() {
                s.0.turn(crate::system::NEVER);
            }
            s.0.end_frame();
        }
        let [apart, alone] = both.each_ref().map(|s| s.0.system.lcd.picture());
        assert!(apart == alone, "{frame}");
        assert!(last != apart, "{frame}");
        last = apart.to_vec();
    }
    // The same for the lines from which on the 3D picture is drawn, with other textures.
    for frame in 0..6u16 {
        for s in &mut both {
            s.0.begin_frame(Keys::default(), None);
            to(s, 220);
            s.textures(&[0x3210; 64], &[0, 0x1F - frame, 0x3E0, 0x7C00]);
            s.halves(IO + 6, &[193]);
            to(s, 191);
            s.0.system.finish_painting();
        }
        let [apart, alone] = both.each_ref().map(|s| &s.0.system.raster.picture);
        assert!(!apart.is_empty() && apart == alone, "{frame}");
        assert!(last != *apart, "{frame}");
        last = apart.clone();
        for s in &mut both {
            while !s.0.frame_over() {
                s.0.turn(crate::system::NEVER);
            }
            s.0.end_frame();
        }
    }
}

/// Two ways on from one copy count their changes alike, and are not to be taken for each other.
#[test]
fn no_picture_is_kept_over_going_back() {
    let mut s = Screen::deep();
    s.textures(&[0x1111; 64], &[0, 0]);
    s.gx(0x2A, &[3 << 26]);
    s.gx(0x2B, &[0]);
    s.textured(SOLID, WHITE, [0, 0, 8, 8], [0, 0, 8, 8]);
    s.show(0);
    let copy = s.0.clone();
    for (color, shown) in [(RED, R), (GREEN, G), (BLUE, B)] {
        s.0.clone_from(&copy);
        s.textures(&[0x1111; 64], &[0, color as u16]);
        s.draw();
        assert_eq!(s.at(4, 4), shown);
    }
}

#[test]
fn too_many_polygons() {
    let mut s = Screen::deep();
    for n in 0..1537 {
        s.rect(SOLID, RED, [n % 8, 0, 8, 8], 0);
    }
    // There is room for 6144 corners.
    assert_eq!(s.0.system.read9::<u32>(IO + 0x604), 1536 | 6144 << 16);
    assert_eq!(s.0.system.read9::<u32>(DISP3DCNT) >> 13 & 1, 1);
    s.word(DISP3DCNT, 1 << 13);
    assert_eq!(s.0.system.read9::<u32>(DISP3DCNT), 0);
}

/// The painter's thread, which runs the commands then, doesn't have to be asked before there may be
/// too many, and is where there are.
#[test]
fn too_many_polygons_on_another_thread() {
    let mut both = [Screen::deep(), Screen::deep()];
    both[1].0.system.painter.alone = true;
    for s in &mut both {
        s.show(0);
        while s.0.system.lcd.line != 10 {
            s.0.turn(crate::system::NEVER);
        }
    }
    let alone = std::thread::available_parallelism().map_or(1, usize::from) < 2;
    assert_eq!(both[0].0.system.geometry.shapes.is_none(), !alone);
    for n in 0..2400 {
        let [apart, by_itself] = both.each_mut().map(|s| {
            s.gx(0x29, &[SOLID]);
            // Triangles too, and corners that make none.
            s.gx(0x40, &[[1, 0, 3][n as usize % 3]]);
            for corner in 0..[4, 3, 5][n as usize % 3] {
                s.corner(n % 8 + (corner & 1) * 8, (corner >> 1) * 8, 0);
            }
            s.0.system.read9::<u32>(DISP3DCNT) >> 13 & 1
        });
        assert_eq!(apart, by_itself, "{n}");
    }
    let counts = both.each_mut().map(|s| s.0.system.read9::<u32>(IO + 0x604));
    assert_eq!(counts[0], counts[1]);
    assert_eq!(both[0].0.system.read9::<u32>(DISP3DCNT) >> 13 & 1, 1);
    for s in &mut both {
        s.word(DISP3DCNT, 1 << 13);
        assert_eq!(s.0.system.read9::<u32>(DISP3DCNT) >> 13 & 1, 0);
        s.show(0);
    }
    assert_eq!(both[0].0.check_hash(), both[1].0.check_hash());
    assert!(both[0].0.system.raster.picture == both[1].0.system.raster.picture);
}

#[test]
fn states_in_the_middle_of_things() {
    let build = || {
        let mut s = Screen::deep();
        s.rect(SOLID, RED, [10, 20, 13, 22], 0);
        s.show(0);
        s.rect(SOLID, GREEN, [20, 20, 23, 22], 0);
        s.gx(0x50, &[0]);
        // Waits behind the swap.
        s.word(IO + 0x480, BLUE);
        s
    };
    let mut s = build();
    s.to_line(100);
    let state = |s: &Screen| {
        let mut out = Vec::new();
        s.0.save_state(&mut out);
        out
    };
    let before = state(&s);
    let mut other = Screen::new();
    other.0.load_state(&before).unwrap();
    for s in [&mut s, &mut other] {
        // The rest of the frame shows what was drawn before, the next one the new.
        s.0.play(Keys::default(), None);
        s.0.play(Keys::default(), None);
        assert_eq!([s.at(10, 20), s.at(20, 20)], [K, G]);
    }
    assert!(state(&s) == state(&other));
}

/// Programs may write these for as long as they like, with nothing to the FIFO in between.
#[test]
fn registers_written_often() {
    for (port, value) in [(0x600, 1 << 15), (0x610, 0x1234)] {
        let mut s = Screen::new();
        s.word(IO + 0x304, 0x820F);
        for _ in 0..5000 {
            s.word(IO + port, value);
        }
        s.0.play(Keys::default(), None);
    }
}

/// Words from an address between two are those below, also at the end of main memory.
#[test]
fn dma_from_between_words() {
    for from in [0x0210_0002_u32, 0x023F_FFFA] {
        let [fed, between] = [0, 2].map(|by| {
            let mut s = Screen::new();
            s.word(IO + 0x304, 0x820F);
            // Four colours at a time.
            for n in 0..20 {
                let word = if n % 5 == 0 { 0x2020_2020 } else { n * 0x0123_0457 };
                s.word((from & !3) + n * 4 & 0x023F_FFFF, word);
            }
            s.word(IO + 0xB0, (from & !3) + by);
            s.word(IO + 0xB4, IO + 0x400);
            // On for halfwords, by which the address stays as it is, then for words.
            let control = 20 | 1 << 31 | 7 << 27 | 2 << 21;
            s.word(IO + 0xB8, control);
            s.word(IO + 0xB8, control | 1 << 26);
            (0..50).for_each(|_| s.0.turn(crate::system::NEVER));
            assert_eq!(s.0.system.read9::<u32>(IO + 0xB8) >> 31, 0);
            s.0.system.finish_painting();
            let mut state = Vec::new();
            s.0.system.geometry.save_to(&mut state);
            state
        });
        assert!(fed == between, "{from:x}");
    }
}

/// A game that asks what the shapes have in each V-blank doesn't wait for the painter's thread there.
#[test]
fn asking_keeps_the_shapes() {
    let mut s = Screen::deep();
    let mut lent = |asks: Option<u16>| {
        s.0.begin_frame(Keys::default(), None);
        while !s.0.system.painter.running {
            s.0.turn(crate::system::NEVER);
        }
        let lent = s.0.system.geometry.shapes.is_none();
        if let Some(line) = asks {
            while s.0.system.lcd.line != line {
                s.0.turn(crate::system::NEVER);
            }
            s.0.system.read9::<u32>(IO + 0x640);
        }
        while !s.0.frame_over() {
            s.0.turn(crate::system::NEVER);
        }
        s.0.end_frame();
        lent
    };
    if std::thread::available_parallelism().map_or(1, usize::from) < 2 {
        return;
    }
    assert!(lent(None) && lent(Some(100)) && lent(Some(200)));
    assert!(!lent(Some(200)) && !lent(None));
    assert!((0..100).any(|_| lent(None)));
}
