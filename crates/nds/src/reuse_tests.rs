//! Lines kept from before against the same drawn anew, over writes at random. The 3D engine's
//! pictures are in `geometry_tests`.

use crate::fine::last;
use crate::lcd::Kept;
use crate::picture_tests::Screen;
use crate::{HEIGHT, Nds, WIDTH};

const IO: u32 = 0x0400_0000;

pub(crate) struct Random(pub u64);

impl Random {
    /// Below `end`.
    pub(crate) fn below(&mut self, end: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 32) * end as u64 >> 32) as u32
    }

    pub(crate) fn of<const N: usize>(&mut self, all: [u32; N]) -> u32 {
        all[self.below(N as u32) as usize]
    }
}

/// Both screens full of noise, the 3D engine's picture among it.
fn begin(random: &mut Random) -> Vec<(u32, u32)> {
    let bank = |bank: u32, control| (IO + 0x240 + bank + (bank > 6) as u32, control);
    let mut words: Vec<_> = (0..9).map(|n| bank(n, 0x80)).collect();
    let mut noise = |from: u32, size: u32| {
        words.extend((0..size / 4).map(|n| (from + n * 4, random.below(!0) & random.below(!0))));
    };
    noise(0x0680_0000, 0xA_4000);
    noise(0x0500_0000, 0x800);
    noise(0x0700_0000, 0x800);
    for (n, control) in [0x83, 0x81, 0x84, 0x84, 0x83, 0x82, 0x84, 0x82, 0x83].into_iter().enumerate() {
        words.push(bank(n as u32, control));
    }
    words.extend([
        (IO + 0x304, 0x820F),
        (IO, 0x1_1F18),
        (IO + 0x1000, 0x1_1F10),
        (IO + 0x60, 0x9),
        (IO + 0x350, 0x1F_1234),
        (IO + 0x580, 255 << 16 | 191 << 24),
    ]);
    words
}

/// Something a game may do, most of the time over and over the same.
fn act(random: &mut Random) -> Vec<(u32, u32)> {
    let mut words = Vec::new();
    let engine = random.below(2) * 0x1000;
    match random.below(17) {
        0 => {
            let shown = random.of([1, 1, 1, 1, 0, 2]) << 16;
            let layers = random.below(32) << 8 | random.of([0, 0, 0, 1, 7]) << 13;
            let modes = random.of([0, 3, 5]) | random.below(2) << 3 | random.below(4) << 30;
            words.push((IO + engine, shown | layers | modes | 0x10));
        }
        1 => words.push((IO + engine + random.of([0x8, 0xC]), random.below(!0) & 0x7FC7_7FC7)),
        2 => words.push((IO + engine + 0x10 + random.below(4) * 4, random.below(2) << 16 | random.below(2))),
        3 => words.push((IO + engine + random.of([0x40, 0x44, 0x48, 0x50, 0x54]), random.below(!0))),
        4 => words.push((IO + engine + 0x20 + random.below(8) * 4, random.of([0x100, 0x200, 0]))),
        5 | 6 => {
            let at = random.of([0x0500_0000, 0x0700_0000]) + random.below(0x200) * 4;
            words.push((at, random.of([0, 0x1234_5678, 0x8010_0020])));
        }
        7 | 8 => {
            let at = random.of([0x0600_0000, 0x0620_0000, 0x0640_0000, 0x0660_0000, 0x0680_0000]);
            let within = random.below(0x2_0000) & !3;
            for n in 0..64 {
                words.push((at + within + n * 4, 0x1111_1111 * (n & 7)));
            }
        }
        // The banks, by the byte below.
        9 | 10 => {
            let bank = random.below(9);
            words.push((IO + 0x240 + bank + (bank > 6) as u32, 0x80 | random.of([0, 1, 2, 3, 4, 5, 0x0B])));
        }
        11 => words.push((IO + 0x60, random.below(0x100))),
        12 => words.push((IO + 0x330 + random.below(36) * 4, random.of([0, 0x1F_7FFF, 0x001F_0000]))),
        13 => {}
        // The screens the other way round, and the capture.
        14 => words.push((IO + 0x304, random.of([0x820F, 0x020F, 0x820F, 0x820D]))),
        15 => words.push((IO + engine + 0x6C, random.of([0, 0, 0x4004, 0x8008]))),
        _ => words.push((IO + 0x64, 1 << 31 | random.below(4) << 16 | 3 << 20 | random.below(4) << 29)),
    }
    words
}

fn write(s: &mut Screen, words: &[(u32, u32)]) {
    for &(at, value) in words {
        if (IO + 0x240..IO + 0x24A).contains(&at) {
            s.0.system.write9(at, value as u8);
        } else {
            s.word(at, value);
        }
    }
}

#[test]
fn what_is_kept_is_as_drawn_anew() {
    for seed in 1..=8 {
        let mut random = Random(0x9E37_79B9_7F4A_7C15_u64.wrapping_mul(seed));
        let mut both = [Screen::new(), Screen::new()];
        let first = begin(&mut random);
        both.iter_mut().for_each(|s| write(s, &first));
        // What a finer picture needs is found on the side, and changes nothing.
        both[0].0.set_fine(seed % 2 == 0);
        for step in 0..150 {
            let mut words = Vec::new();
            for _ in 0..random.below(3) {
                words.extend(act(&mut random));
            }
            let watched = random.below(8) != 0;
            let line = random.of([0, 60, 191, 200, 213, 230]) as u16;
            for (n, s) in both.iter_mut().enumerate() {
                write(s, &words);
                s.0.set_watched(watched);
                for line in [line, (line + 131) % 263, line] {
                    if n == 1 {
                        s.0.system.lcd.canvas.kept = Kept::new();
                        s.0.system.raster.easel.from = None;
                    }
                    s.to_line(line);
                }
            }
            let [kept, anew] = &both;
            assert!(kept.0.system.lcd.picture() == anew.0.system.lcd.picture(), "{seed}, {step}");
            assert!(kept.0.system.raster.picture == anew.0.system.raster.picture);
        }
        assert_eq!(both[0].0.check_hash(), both[1].0.check_hash());
    }
}

/// A line that would come out the same is not touched, on either screen.
#[test]
fn lines_are_kept() {
    let mut s = Screen::new();
    let first = begin(&mut Random(1));
    write(&mut s, &first);
    s.draw();
    const MARK: u32 = 0x1234_5678;
    let marked = |s: &mut Screen| {
        s.0.system.lcd.canvas.picture.fill(MARK);
        s.draw();
        let (upper, lower) = s.0.system.lcd.picture().split_at(WIDTH * HEIGHT);
        [upper, lower].map(|screen| screen.iter().filter(|&&pixel| pixel == MARK).count())
    };
    const ALL: usize = WIDTH * HEIGHT;
    assert_eq!(marked(&mut s), [ALL; 2]);
    // The same again changes nothing; another colour does for the engine that has it.
    let backdrop: u32 = s.0.system.read9(0x0500_0400);
    s.word(0x0500_0400, backdrop);
    assert_eq!(marked(&mut s), [ALL; 2]);
    s.word(0x0500_0400, !backdrop);
    assert_eq!(marked(&mut s), [ALL, 0]);
}

/// Two ways on from one copy count their changes alike, and are not to be taken for each other.
#[test]
fn nothing_is_kept_over_going_back() {
    let mut s = Screen::new();
    let first = begin(&mut Random(1));
    write(&mut s, &first);
    s.draw();
    let copy = s.0.clone();
    let go_on = |nds: Nds, color: u32| {
        let mut s = Screen(nds);
        // The backdrops.
        s.word(0x0500_0000, color);
        s.word(0x0500_0400, color);
        s.draw();
        s.0
    };
    let mut nds = go_on(copy.clone(), 0x001F_001F);
    let before = nds.system.lcd.picture().to_vec();
    nds.clone_from(&copy);
    let (again, anew) = (go_on(nds, 0x7C00_7C00), go_on(copy, 0x7C00_7C00));
    assert!(again.system.lcd.picture() == anew.system.lcd.picture());
    assert!(again.system.lcd.picture() != before.as_slice());
}

/// Half a frame run again after going back is made as finely as the half before.
#[test]
fn what_a_finer_picture_needs_is_kept_over_going_back() {
    let mut s = Screen::new();
    let first = begin(&mut Random(1));
    write(&mut s, &first);
    s.0.set_fine(true);
    // The 3D picture is on the upper screen alone, so all of it must have some.
    s.word(IO, 1 << 16 | 1 << 8 | 1 << 3);
    s.draw();
    let whole = |nds: &Nds| {
        let shown = nds.fine(0).unwrap();
        shown.scene.is_some() && shown.regs.iter().all(|regs| regs[3] & last::LIVE != 0)
    };
    assert!(whole(&s.0));
    s.to_line(0);
    s.to_line(100);
    let mut back = Screen(s.0.clone());
    s.to_line(150);
    back.0.take_fine(&mut s.0);
    back.to_line(200);
    assert!(whole(&back.0));
}
