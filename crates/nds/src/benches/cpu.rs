//! How long a frame takes with both CPUs busy all along: a loop of loads, stores, sums and a
//! branch, from the ARM9's cache and from the ARM7's WRAM.

use std::time::Instant;

use crate::system::Keys;
use crate::{Dumps, Nds, Settings};

/// Eleven instructions a turn, which r9 counts down.
const LOOP: [u32; 11] = [
    0xE490_4004, // LDR r4, [r0], #4
    0xE085_5004, // ADD r5, r5, r4
    0xE026_6185, // EOR r6, r6, r5, LSL #3
    0xE481_5004, // STR r5, [r1], #4
    0xE007_0594, // MUL r7, r4, r5
    0xE3C0_0A01, // BIC r0, r0, #0x1000
    0xE3C1_1A01, // BIC r1, r1, #0x1000
    0xE155_0006, // CMP r5, r6
    0x1288_8001, // ADDNE r8, r8, #1
    0xE259_9001, // SUBS r9, r9, #1
    0xEAFF_FFF4, // B the first
];

/// Main memory cached and buffered, and the caches on, from r10 to r12.
const CACHES: [u32; 5] = [
    0xEE06_AF10, // MCR p15, 0, r10, c6, c0, 0
    0xEE02_BF10, // MCR p15, 0, r11, c2, c0, 0
    0xEE02_BF30, // MCR p15, 0, r11, c2, c0, 1
    0xEE03_BF10, // MCR p15, 0, r11, c3, c0, 0
    0xEE01_CF10, // MCR p15, 0, r12, c1, c0, 0
];

#[test]
#[ignore = "takes long and checks nothing"]
fn bench() {
    if !super::wanted() {
        return;
    }
    const FRAMES: u32 = 150;
    let mut rom = vec![0_u8; 0x1_0000];
    let mut put = |at: usize, value: u32| rom[at..at + 4].copy_from_slice(&value.to_le_bytes());
    let arm9: Vec<u32> = CACHES.into_iter().chain(LOOP).collect();
    for (header, offset, to, code) in [
        (0x20, 0x200, 0x0200_0000, &arm9[..]),
        (0x30, 0x400, 0x0380_0000, &LOOP),
    ] {
        for (n, value) in [offset, to, to, code.len() as u32 * 4].into_iter().enumerate() {
            put(header + n * 4, value);
        }
        for (n, &op) in code.iter().enumerate() {
            put(offset as usize + n * 4, op);
        }
    }
    let mut best = f64::MAX;
    let mut instructions = [0; 2];
    for _ in 0..5 {
        let settings = Settings::default();
        let mut nds = Nds::new(rom.clone(), &settings, Dumps::default(), 48_000).unwrap();
        nds.arm9.r[..2].copy_from_slice(&[0x0210_0000, 0x0212_0000]);
        nds.arm9.r[10..13].copy_from_slice(&[0x0200_002B, 1, 0x5_707D]);
        nds.arm7.r[..2].copy_from_slice(&[0x0380_2000, 0x0380_4000]);
        let begun = Instant::now();
        for _ in 0..FRAMES {
            nds.play(Keys::default(), None);
        }
        best = best.min(begun.elapsed().as_secs_f64() * 1e6 / FRAMES as f64);
        instructions = [&nds.arm9, &nds.arm7].map(|cpu| cpu.r[9].wrapping_neg() * 11 / FRAMES);
    }
    let [arm9, arm7] = instructions;
    println!("{best:.0} us a frame: {arm9} instructions on the ARM9, {arm7} on the ARM7");
    println!("{:.2} ns an instruction", best * 1e3 / (arm9 + arm7) as f64);
}
