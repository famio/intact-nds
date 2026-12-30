//! How long the sound of a frame takes, with 16 channels playing at the rate given or with the
//! captures on as well. Both CPUs stand still.

use std::time::Instant;

use crate::system::Keys;
use crate::{Dumps, Nds, Settings};

const ARM9: [u32; 2] = [
    0xEE07_0F90, // MCR p15, 0, r0, c7, c0, 4
    0xEAFF_FFFD, // B the MCR
];
/// Writes the registers in the list after it, address and value each, and then waits for an
/// interrupt that never comes.
const ARM7: [u32; 8] = [
    0xE28F_0018, // ADD r0, pc, #24
    0xE8B0_0006, // LDM r0!, {r1, r2}
    0xE351_0000, // CMP r1, #0
    0x1581_2000, // STRNE r2, [r1]
    0x1AFF_FFFB, // BNE the LDM
    0xEF06_0000, // SWI 6
    0xEAFF_FFFD, // B the SWI
    0,
];

fn console(registers: &[[u32; 2]]) -> Nds {
    let mut rom = vec![0; 0x2000];
    let arm7: Vec<u32> = ARM7.iter().chain(registers.as_flattened()).copied().chain([0; 2]).collect();
    for (header, offset, to, code) in
        [(0x20, 0x200, 0x0200_0000, &ARM9[..]), (0x30, 0x800, 0x0238_0000, &arm7)]
    {
        for (n, value) in [offset, to, to, code.len() as u32 * 4].into_iter().enumerate() {
            rom[header + n * 4..][..4].copy_from_slice(&value.to_le_bytes());
        }
        for (n, op) in code.iter().enumerate() {
            rom[offset as usize + n * 4..][..4].copy_from_slice(&op.to_le_bytes());
        }
    }
    let mut nds = Nds::new(rom, &Settings::default(), Dumps::default(), 48_000).unwrap();
    for (n, byte) in nds.system.main[0x10_0000..0x20_0000].iter_mut().enumerate() {
        *byte = (n * n >> 7) as u8;
    }
    nds
}

#[test]
#[ignore = "takes long and checks nothing"]
fn bench() {
    if !super::wanted() {
        return;
    }
    // A name, how many channels, their format, their rate in Hz, and whether to capture.
    let cases = [
        ("nothing", 0, 0, 1, false),
        ("16 channels of ADPCM at 32 kHz", 16, 2, 32_768, false),
        ("16 of 16 bits at 32 kHz", 16, 1, 32_768, false),
        ("16 of ADPCM at 16 kHz", 16, 2, 16_384, false),
        ("16 of ADPCM at 32 kHz, both captures", 16, 2, 32_768, true),
        ("16 of ADPCM at 262 kHz", 16, 2, 262_144, false),
    ];
    for (name, channels, format, rate, capture) in cases {
        let mut registers = vec![[0x0400_0500, 0x807F]];
        for n in 0..channels {
            let at = 0x0400_0400 + n * 16;
            registers.push([at + 4, 0x0210_0000 + n * 0x8000]);
            registers.push([at + 8, 0x1_0000 - 16_756_991 / rate | 1 << 16]);
            registers.push([at + 12, 0x1000]);
            registers.push([at, 0x8840_0040 | format << 29]);
        }
        if capture {
            for n in 0..2 {
                registers.push([0x0400_0510 + n * 8, 0x0220_0000 + n * 0x1000]);
                registers.push([0x0400_0514 + n * 8, 0x400]);
            }
            registers.push([0x0400_0508, 0x8080]);
        }
        let mut nds = console(&registers);
        let mut sound = Vec::new();
        let mut best = f64::MAX;
        for _ in 0..5 {
            let begun = Instant::now();
            for _ in 0..60 {
                nds.play(Keys::default(), None);
            }
            best = best.min(begun.elapsed().as_secs_f64() * 1e6 / 60.0);
            sound.clear();
            nds.drain_audio(&mut sound);
        }
        let heard = sound.iter().any(|&sample| sample != 0.0);
        println!("{best:6.0} us  {name}{}", if channels > 0 && !heard { ": silent!" } else { "" });
    }
}
