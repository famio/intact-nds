//! How long the drawing of a frame takes, both screens, for pictures of the kinds games show.
//! Both CPUs stand still, so nearly all of it is the 2D engines'.

use std::time::Instant;

use crate::system::Keys;
use crate::{Dumps, Nds, Settings};

const A: u32 = 0x0400_0000;

/// Writes the registers in the list after it, address and value each, and then waits for an
/// interrupt that never comes.
const ARM9: [u32; 8] = [
    0xE28F_0018, // ADD r0, pc, #24
    0xE8B0_0006, // LDM r0!, {r1, r2}
    0xE351_0000, // CMP r1, #0
    0x1581_2000, // STRNE r2, [r1]
    0x1AFF_FFFB, // BNE the LDM
    0xEE07_0F90, // MCR p15, 0, r0, c7, c0, 4
    0xEAFF_FFFD, // B the MCR
    0,
];
const ARM7: [u32; 2] = [
    0xEF06_0000, // SWI 6
    0xEAFF_FFFD, // B the SWI
];

fn console(registers: &[[u32; 2]]) -> Nds {
    let mut rom = vec![0; 0x1000];
    let arm9: Vec<u32> = ARM9.iter().chain(registers.as_flattened()).copied().chain([0; 2]).collect();
    for (header, offset, to, code) in
        [(0x20, 0x200, 0x0200_0000, &arm9[..]), (0x30, 0x800, 0x0238_0000, &ARM7)]
    {
        for (n, value) in [offset, to, to, code.len() as u32 * 4].into_iter().enumerate() {
            rom[header + n * 4..][..4].copy_from_slice(&value.to_le_bytes());
        }
        for (n, op) in code.iter().enumerate() {
            rom[offset as usize + n * 4..][..4].copy_from_slice(&op.to_le_bytes());
        }
    }
    let mut nds = Nds::new(rom, &Settings::default(), Dumps::default(), 48_000).unwrap();
    // Every bank full of a pattern with some clear pixels, then A and B, C and D each for the
    // backgrounds and objects of the engines.
    let mut seed = 1_u32;
    for byte in nds.system.vram.memory.chunks_exact_mut(4) {
        seed = seed.wrapping_mul(0x0019_660D).wrapping_add(0x3C6E_F35F);
        let word = seed ^ seed >> 15;
        let word = if seed >> 28 < 4 { word & 0x0F0F_00FF } else { word };
        byte.copy_from_slice(&word.to_le_bytes());
    }
    for (n, byte) in nds.system.palette.iter_mut().enumerate() {
        *byte = (n * 37) as u8;
    }
    for (bank, control) in [0x81, 0x82, 0x84, 0x84].into_iter().enumerate() {
        nds.system.vram.control(bank, control);
    }
    nds
}

#[test]
#[ignore = "takes long and checks nothing"]
fn bench() {
    if !super::wanted() {
        return;
    }
    let text = 0x0001_0F00;
    let objects = 1 << 12 | 1 << 4;
    // A name, DISPCNT, BG0CNT to BG3CNT, BLDCNT with BLDALPHA, whether there are objects, and
    // whether they are turned.
    type Case = (&'static str, u32, [u16; 4], u32, bool, bool);
    let maps = [0x0004, 0x0105, 0x0206, 0x0307];
    let deep = maps.map(|control| control | 0x80);
    let cases: [Case; 9] = [
        ("nothing", 0x0001_0000, maps, 0, false, false),
        ("four text layers", text, maps, 0, false, false),
        ("of 256 colours", text, deep, 0, false, false),
        ("with objects", text | objects, maps, 0, true, false),
        ("with turned objects", text | objects, maps, 0, true, true),
        ("blended", text | objects, maps, 0x0808_3F42, true, false),
        ("with a window too", text | objects | 1 << 13, maps, 0x0808_3F42, true, false),
        ("two affine layers", text | 2, maps, 0, false, false),
        ("two bitmaps", text | 5, [4, 0x105, 0x84, 0x80], 0, false, false),
    ];
    for (name, display, backgrounds, blend, with_objects, turned) in cases {
        let mut registers = Vec::new();
        for engine in 0..2_u32 {
            let base = A + engine * 0x1000;
            let mut put = |at: u32, value: u32| registers.push([base + at, value]);
            put(0, display);
            put(8, backgrounds[0] as u32 | (backgrounds[1] as u32) << 16);
            put(12, backgrounds[2] as u32 | (backgrounds[3] as u32) << 16);
            put(0x10, 0x0003_0005);
            for bg in [0x20, 0x30] {
                put(bg, 0x0020_00F0);
                put(bg + 4, 0x00F0_FFE0);
            }
            put(0x40, 0x1080);
            put(0x44, 0x10A0);
            put(0x48, 0x001F_003F);
            put(0x50, blend);
        }
        let mut nds = console(&registers);
        let system = &mut nds.system;
        for n in 0..256_u32 {
            let at = n as usize * 8;
            // 32 x 32 each, over the whole screen.
            let y = n % 128 / 8 * 12 | if turned { 0x100 } else { 0 };
            let x = n % 8 * 32 | 2 << 14;
            let words = [y | x << 16, n * 4 & 0x3FF | (n % 4) << 10];
            let hidden = [0x200, 0];
            for (n, word) in if with_objects { words } else { hidden }.into_iter().enumerate() {
                system.oam[at + n * 4..][..4].copy_from_slice(&word.to_le_bytes());
            }
            let parameter = [0xF0_u16, 0x20, 0xFFE0, 0xF0][n as usize % 4];
            system.oam[at + 6..][..2].copy_from_slice(&parameter.to_le_bytes());
        }
        let mut best = f64::MAX;
        for _ in 0..5 {
            let begun = Instant::now();
            for _ in 0..60 {
                // Or the lines of the last frame would stay.
                nds.system.vram.changes.engines = nds.system.vram.changes.engines.map(|n| n + 1);
                nds.play(Keys::default(), None);
            }
            best = best.min(begun.elapsed().as_secs_f64() * 1e6 / 60.0);
        }
        println!("{best:6.0} us  {name}");
    }
}
