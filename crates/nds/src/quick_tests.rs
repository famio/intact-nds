//! The quick ways of the two CPUs against `Cpu::step` alone, over programs at random.

use intact_arm::cpu::{Cpu, Mode};

use crate::Nds;
use crate::bus7::Bus7;
use crate::bus9::Bus9;
use crate::reuse_tests::Random;
use crate::system::{ARM7, ARM9, NEVER};
use crate::tests::console;

const IO: u32 = 0x0400_0000;
const B: u32 = 0xEA00_0000;
/// Clear of the ITCM, which has all below main memory.
const DTCM: u32 = 0x02F0_0000;
const HANDLER: u32 = 0x0200_2000;

/// Where a program is, and what it may use.
struct Place {
    cpu: usize,
    code: u32,
    /// Put into r8 to r11: memory of each kind.
    areas: [u32; 4],
}

const PLACES: [[Place; 2]; 2] = [
    [
        Place { cpu: ARM9, code: 0x0200_4000, areas: [0x0210_0000, DTCM, 0x0300_0000, IO + 0x100] },
        Place { cpu: ARM7, code: 0x0380_0400, areas: [0x0380_4000, 0x0220_0000, 0x0380_8000, IO + 0x100] },
    ],
    [
        Place { cpu: ARM9, code: 0x0100_0400, areas: [0x0220_0000, DTCM, 0x0100_4000, 0x0210_8000] },
        // In the shared WRAM, which the ARM9 leaves to it.
        Place { cpu: ARM7, code: 0x0300_0400, areas: [0x0300_4000, 0x0220_0000, 0x0380_4000, IO + 0x100] },
    ],
];

/// What an instruction has for a number of 8 bits turned.
fn turned(value: u32) -> u32 {
    let turns = (0..16).find(|n| value.rotate_left(n * 2) < 0x100).unwrap();
    turns << 8 | value.rotate_left(turns * 2)
}

/// One instruction, or a few that belong together. r0 to r7 hold anything.
fn act(random: &mut Random, place: &Place, code: &mut Vec<u32>) {
    let nine = place.cpu == ARM9;
    let cond = random.of([14, 14, 14, 14, 14, 14, 16]);
    let cond = if cond == 16 { random.below(14) } else { cond } << 28;
    let [d, n, m, s] = [(); 4].map(|_| random.below(8));
    // Of the timers, whose counters tell what the time is, only the first area's are written.
    let area = random.below(4);
    let io = place.areas[area as usize] >= IO;
    let fast = place.areas[area as usize] < 0x0200_0000 || place.areas[area as usize] == DTCM;
    let base = 8 + area;
    let flags = random.below(2) << 20;
    match random.below(if nine { 26 } else { 22 }) {
        0..5 => {
            let what = random.below(16);
            let flags = if (8..12).contains(&what) { 1 << 20 } else { flags };
            let operand = match random.below(3) {
                0 => 1 << 25 | random.below(0x1000),
                1 => m | random.below(4) << 5 | random.below(32) << 7,
                _ => m | random.below(4) << 5 | s << 8 | 0x10,
            };
            code.push(cond | what << 21 | flags | n << 16 | d << 12 | operand);
        }
        5 => code.push(cond | 0x90 | random.below(2) << 21 | flags | d << 16 | n << 12 | s << 8 | m),
        6 => {
            // The two halves and `m` are to be others.
            let kind = random.below(4) << 21;
            let (low, high, m) = (d, (d + 1 + random.below(6)) % 8, (d + 7) % 8);
            code.push(cond | 0x0080_0090 | kind | flags | high << 16 | low << 12 | s << 8 | m);
        }
        7..11 => {
            let load = if io { 1 } else { random.below(3).min(1) };
            let offset = random.below(if io { 16 } else { 0x200 });
            let byte = random.below(4) / 3;
            let offset = if byte != 0 || random.below(8) == 0 { offset } else { offset & !3 };
            let up = if offset < 0x100 { 1 } else { random.below(2) } | io as u32;
            // Now and then past the area's start, which all have room before but the TCMs.
            let up = if fast { 1 } else { up };
            // Before, after, or before with the base moved.
            let way = random.of([1 << 24, 1 << 24, 0, 1 << 24 | 1 << 21]);
            let word = 0x0400_0000 | way | up << 23 | byte << 22 | load << 20;
            code.push(cond | word | base << 16 | d << 12 | offset);
        }
        11..13 => {
            // By a register that is small.
            code.push(0xE200_007C | n << 16 | m << 12);
            let load = if io { 1 } else { random.below(2) };
            let shift = random.of([0, 0, 1 << 7, 2 << 7, 1 << 5 | 1 << 7]);
            let byte = random.below(2) << 22;
            code.push(cond | 0x0780_0000 | byte | load << 20 | base << 16 | d << 12 | shift | m);
        }
        13..15 => {
            // Halfwords, and with a sign.
            let load = if io { 1 } else { random.below(2) };
            let kind = if load != 0 { 1 + random.below(3) } else { 1 };
            let offset = random.below(if io { 16 } else { 256 }) & if random.below(8) == 0 { 0xFF } else { 0xFE };
            let way = random.of([1 << 24, 1 << 24, 0, 1 << 24 | 1 << 21]);
            let word = 0x00C0_0090 | way | load << 20 | kind << 5;
            code.push(cond | word | base << 16 | d << 12 | (offset & 0xF0) << 4 | offset & 15);
        }
        15..17 if !io => {
            let list = 1 + random.below(255);
            let load = random.below(2);
            // After, before; from the TCMs' start only up.
            let way = random.below(2) << 24 | random.below(2) << 21;
            let down = !fast && random.below(2) == 0;
            let up = if down { 0 } else { 1 << 23 };
            code.push(cond | 0x0800_0000 | way | up | load << 20 | base << 16 | list);
        }
        17 if !io => code.push(cond | 0x0100_0090 | random.below(2) << 22 | base << 16 | d << 12 | m),
        18..20 => {
            // Over a few, or to a place of its own and back.
            let over = 1 + random.below(6);
            if random.below(3) != 0 {
                code.push(cond | 0x0A00_0000 | over - 1);
                code.extend((0..over).map(|n| 0xE280_0001 | n % 8 << 16 | n % 8 << 12));
            } else {
                // By r14, or by the stack.
                let (first, back) = match random.below(4) {
                    0 => (0xE090_1002, 0xE12F_FF1E),
                    1 => (0xE090_1002, 0xE1A0_F00E),
                    2 => (0xE92D_40F0, 0xE8BD_80F0),
                    _ => (0xE52D_E004, 0xE49D_F004),
                };
                code.extend([0xEB00_0000, 0xEA00_0001, first, back]);
            }
        }
        20 => {
            let number = 0x0328_F000 | 2 << 8 | random.below(16);
            code.push(cond | random.of([0x010F_0000 | d << 12, 0x0128_F000 | m, number]));
        }
        21 => {
            // One of the instructions after it put there by a store, another each time round: the
            // first two have been fetched by then.
            let to = (3 + random.below(8)) * 4;
            // r7 to the third word; the last word, r12's low byte into it, and the store.
            code.extend([0xE28F_7000, 0xE59F_102C, 0xE20C_20FF, 0xE181_1002, 0xE587_1000 | to]);
            code.extend((0..8).map(|n| 0xE280_0001 | n << 16 | n << 12));
            code.extend([B, 0xE280_0000 | d << 16 | d << 12]);
        }
        22 => code.push(cond | 0x016F_0F10 | d << 12 | m),
        23 => code.push(cond | 0x0100_0050 | random.below(4) << 21 | n << 16 | d << 12 | m),
        24 => {
            // Halfwords multiplied, all but the long one.
            let kind = random.of([0, 1, 3]);
            code.push(cond | 0x0100_0080 | kind << 21 | random.below(4) << 5 | d << 16 | n << 12 | s << 8 | m);
        }
        25 if !io => {
            // Two at once.
            let kind = random.of([0xD0, 0xF0]);
            code.push(cond | 0x01C0_0000 | kind | base << 16 | (d & 6) << 12 | random.below(2) << 3);
        }
        // IME as it is, whose writes end a run.
        _ if place.areas[3] >= IO => code.extend([0xE3A0_7001, 0xE58B_7108]),
        _ => {}
    }
}

/// A program that goes round and round.
fn program(random: &mut Random, place: &Place) -> Vec<u32> {
    let mut code = Vec::new();
    for _ in 0..40 {
        for (n, &area) in place.areas.iter().enumerate() {
            // A page of it.
            let page = if area >= IO || random.below(2) == 0 { 0 } else { random.below(16) << 8 };
            let d = 8 + n as u32;
            code.push(0xE3A0_0000 | d << 12 | turned(area & 0xFFF0_0000));
            code.push(0xE380_0000 | d << 16 | d << 12 | turned(area & 0xF_FFFF | page));
        }
        for _ in 0..4 + random.below(12) {
            act(random, place, &mut code);
        }
    }
    code.push(0xE28C_C001);
    let back = -(code.len() as i32 + 2);
    code.push(B | back as u32 & 0xFF_FFFF);
    code
}

/// The ARM9's caches, for the first `2 << size` bytes of main memory, with `control` its register.
fn begin_caches(nds: &mut Nds, size: u32, control: u32) {
    for (register, value) in [
        (0x60, 0x3F),
        (0x61, 0x0200_0000 | size << 1 | 1),
        (0x200, 2),
        (0x201, 2),
        (0x300, 2),
        (0x502, 0x33),
        (0x503, 0x33),
        (0x910, DTCM | 0xA),
        (0x100, control),
    ] {
        let (n, m, second) = match register {
            0..0x100 => (6, register & 15, 0),
            _ => (register >> 8, register >> 4 & 15, register & 15),
        };
        nds.system.cp15.write(0xEE00_0F10 | n << 16 | second << 5 | m, value);
    }
}

/// Both CPUs in programs of their own, with timers that interrupt them.
fn begin(random: &mut Random) -> Nds {
    let places = &PLACES[random.below(2) as usize];
    let jumps = [ARM9, ARM7].map(|cpu| [0xE51F_F004, places[cpu].code]);
    let mut nds = console([&jumps[0], &jumps[1]]);
    begin_caches(&mut nds, 21, 0x5_707D | random.below(2) << 14);
    let system = &mut nds.system;
    system.write9(IO + 0x247, 3_u8);
    // It takes what has come, and is over.
    for (n, op) in [0xE3A0_0301_u32, 0xE590_1214, 0xE580_1214, 0xE12F_FF1E].into_iter().enumerate() {
        system.write9(HANDLER + n as u32 * 4, op);
    }
    system.write9(DTCM + 0x3FFC, HANDLER);
    system.write7(0x0380_FFFC, HANDLER);
    let timers = [random.below(4000), random.below(4000)].map(|every| 0x00C0_0000 | 0xFFFF - 700 - every);
    for (at, value) in [(0x100, timers[0]), (0x104, 0x0084_0000), (0x210, 8), (0x208, 1)] {
        system.write9(IO + at, value);
    }
    for (at, value) in [(0x100, timers[1]), (0x104, 0x0084_0000), (0x210, 8), (0x208, 1)] {
        system.write7(IO + at, value);
    }
    for place in places {
        for (n, op) in (0..).zip(program(random, place)) {
            if place.cpu == ARM9 {
                system.write9(place.code + n * 4, op);
            } else {
                system.write7(place.code + n * 4, op);
            }
        }
    }
    // With the ARM9's stacks where there is memory.
    for (mode, sp) in [(Mode::Irq, DTCM + 0x3FA0), (Mode::System, DTCM + 0x3E00)] {
        nds.arm9.set_cpsr(mode as u32);
        nds.arm9.r[13] = sp;
    }
    nds
}

#[test]
fn does_as_step() {
    let seeds = if cfg!(debug_assertions) { 6 } else { 150 };
    for seed in 1..=seeds {
        let mut random = Random(seed * 0x9E37_79B9);
        let mut step = begin(&mut random);
        // The ARM9 goes on for long without the other.
        let apart = seed % 4 == 0;
        if apart {
            step.system.write7(IO + 0x210, 0_u32);
            step.system.halted[ARM7] = true;
        }
        let mut quick = step.clone();
        step.quick.off = true;
        // Some end as they please, some all the time.
        let short = [NEVER, 24, 90][seed as usize % 3];
        for turn in 0..if short == NEVER { 600 } else { 3000 } {
            for nds in [&mut step, &mut quick] {
                let now = nds.system.now[ARM9].min(nds.system.now[ARM7]);
                nds.turn(now.saturating_add(short));
            }
            let all = |nds: &Nds| (nds.arm9.clone(), nds.arm7.clone(), nds.system.now);
            assert!(all(&step) == all(&quick), "{seed}, {turn}: {:x?}\n{:x?}", all(&step), all(&quick));
        }
        assert_eq!(step.check_hash(), quick.check_hash(), "{seed}");
        assert!(step.arm9.r[12] != 0 && (apart || step.arm7.r[12] != 0), "{seed}: {:x?} {:x?}", step.arm9, step.arm7);
    }
}

const NOP: u32 = 0xE1A0_0000;
/// B to itself.
const STAY: u32 = 0xEAFF_FFFE;

/// Code among NOPs: where it begins, r0, the CPSR, how much the ITCM has of the addresses, and the
/// instructions. r1 is "MOV r2, #2" and r14 0x2005000.
type Edge<'a> = (u32, u32, u32, u32, &'a [(u32, u32)]);

/// 32 KB, and all there are.
const SMALL: u32 = 6 << 1;
const ALL: u32 = 23 << 1;

/// What the ARM9 has after each of 60 turns of `turn` ticks from `now` on, running that as it does
/// without the quick way or not.
fn runs((at, r0, cpsr, itcm, code): Edge, now: u64, turn: u64, off: bool) -> Vec<(Cpu, u64)> {
    let mut nds = console([&[STAY], &[STAY]]);
    nds.quick.off = off;
    begin_caches(&mut nds, 23, 0x5_507D);
    nds.system.halted[ARM7] = true;
    nds.system.now = [now; 2];
    nds.system.cp15.write(0xEE09_0F31, itcm);
    // A word for the ARM9 to receive.
    nds.system.write9(IO + 0x184, 0x8000_u16);
    nds.system.write7(IO + 0x184, 0x8000_u16);
    nds.system.write7(IO + 0x188, 0x0200_4040_u32);
    for memory in [&mut nds.system.main[..], &mut nds.system.itcm[..]] {
        memory.as_chunks_mut::<4>().0.fill(NOP.to_le_bytes());
        for &(at, op) in code {
            let at = at as usize & (memory.len() - 1);
            memory[at..][..4].copy_from_slice(&op.to_le_bytes());
        }
    }
    let mut cpu = Cpu::new();
    cpu.set_cpsr(cpsr);
    (cpu.r[0], cpu.r[1], cpu.r[14], cpu.r[15]) = (r0, 0xE3A0_2002, 0x0200_5000, at);
    nds.arm9 = cpu;
    nds.quick.forget();
    nds.arm9.flush(&mut Bus9(&mut nds.system));
    let mut all = Vec::new();
    for _ in 0..60 {
        nds.turn(nds.system.now[ARM9].saturating_add(turn));
        all.push((nds.arm9.clone(), nds.system.now[ARM9]));
    }
    all
}

/// Programs the random ones never come to. The quick way takes over after two instructions.
#[test]
fn does_as_step_at_the_edges() {
    let programs: &[Edge] = &[
        // BLX r14, the next line not fetched yet.
        (0x0200_4000, 0, SYSTEM, SMALL, &[(0x0200_4018, 0xE12F_FF3E), (0x0200_5000, 0xE3A0_2002), (0x0200_5004, 0xE12F_FF1E)]),
        // STR into what follows, from the end of main memory into its start.
        (0x023F_FFE0, 0x0200_0000, SYSTEM, SMALL, &[(0x023F_FFFC, 0xE580_1000), (0x0200_0000, 0xE3A0_2001), (0x0200_0004, STAY)]),
        // The same after a jump there.
        (0x0200_4000, 0x0200_0000, SYSTEM, SMALL, &[(0x0200_4010, 0xE59F_3000), (0x0200_4014, 0xE12F_FF13), (0x0200_4018, 0x023F_FFFC), (0x023F_FFFC, 0xE580_1000), (0x0200_0000, 0xE3A0_2001), (0x0200_0004, STAY)]),
        // Out of all main memory has.
        (0x02FF_FFC0, 0, SYSTEM, SMALL, &[(0x0200_0000, 0xE3A0_2002)]),
        // SWP near itself.
        (0x0200_4000, 0x0200_401C, SYSTEM, SMALL, &[(0x0200_4018, 0xE100_2091)]),
        // Jumps by what the other CPU sent, which ends a run.
        (0x0200_4000, 0x0410_0000, SYSTEM, SMALL, &[(0x0200_4010, 0xE590_F000)]),
        (0x0200_4000, 0x0410_0000, SYSTEM, SMALL, &[(0x0200_4010, 0xE890_8000)]),
        // LDRSH and STRH of the last byte there is.
        (0x0200_4000, !0, SYSTEM, ALL, &[(0x0200_4010, 0xE1D0_20F0), (0x0200_4014, 0xE1C0_10B0), (0x0200_4018, 0xE1D0_30F0)]),
        // MSR with a mode there is not.
        (0x0200_4000, 0x88, 0x88, SMALL, &[(0x0200_4010, 0xE129_F000)]),
    ];
    for &program in programs {
        // However the turns fall.
        for turn in (1..100).step_by(9).chain([NEVER]) {
            let [step, quick] = [true, false].map(|off| runs(program, 0, turn, off));
            assert!(step == quick, "{program:x?} {turn}");
        }
    }
    // With the clock about where a place in the decoded code is, and a register late over a line's
    // end.
    let code = [(0x0200_401C, 0xE5D0_1000), (0x0200_4020, 0xE281_1001)];
    for now in 3980..4100 {
        let [step, quick] = [true, false].map(|off| runs((0x0200_4000, DTCM, SYSTEM, SMALL, &code), now, 24, off));
        assert!(step == quick, "{now}");
    }
}

const SYSTEM: u32 = Mode::System as u32 | 0x80;

/// A byte or a halfword is late for two instructions, which may be in the next line or where a jump
/// goes.
#[test]
fn late_over_the_end_of_a_line() {
    const ADD_R1: u32 = 0xE281_1001;
    let loads = [0xE5D0_1000, 0xE1D0_10B2, 0xE590_1000];
    let firsts = [
        NOP,
        ADD_R1,
        // LDR, LDRB, STR and STRB, and those on a condition.
        0xE590_3004, 0xE5D0_3004, 0xE580_3008, 0xE5C0_3008, 0x0590_3004, 0x1580_3008,
        // LDM, STM, MUL, a shift by a register, and from where no cache is.
        0xE890_0030, 0xE880_0030, 0xE003_0390, 0xE1A0_3310, 0xE59E_3000,
        // B, BEQ and BNE on to 0x40 past the first line, BL, and BX to the same and to the ITCM.
        B | 6, 0x0A00_0006, 0x1A00_0006, 0xEB00_0006, 0xE12F_FF15, 0xE12F_FF16,
        // MRS and MSR.
        0xE10F_3000, 0xE129_F003,
    ];
    let seconds = [NOP, ADD_R1, 0xE081_1003, 0xE580_100C, 0xE1A0_3111];
    for at in [0x0200_4000, 0x0000_4000] {
        for (load, first, second) in loads.iter().flat_map(|&load| {
            firsts.iter().flat_map(move |&first| seconds.map(|second| (load, first, second)))
        }) {
            for place in [0x18, 0x1C] {
                let code = [
                    // ADD r5, pc, #0x34 and MOV r6, #0x5000: where the BXs go.
                    (at + 4, 0xE28F_5034),
                    (at + 8, 0xE3A0_6A05),
                    (at + place, load),
                    (at + 0x20, first),
                    (at + 0x24, second),
                    (at + 0x40, second),
                    (0x5000, second),
                    (at + 0x4C, STAY),
                    (0x500C, STAY),
                ];
                for turn in [NEVER, 1, 9, 22, 24, 26, 33, 60] {
                    let itcm = if at >> 24 == 0 { ALL } else { SMALL };
                    let [step, quick] = [true, false].map(|off| runs((at, DTCM, SYSTEM, itcm, &code), 0, turn, off));
                    assert!(step == quick, "{at:x} {load:x} {first:x} {second:x} {place:x} {turn}");
                }
            }
        }
    }
}

/// So it is wherever a run is over for now, after `AT_ONCE`, and goes on.
#[test]
fn late_where_a_run_goes_on() {
    for (load, first) in [0xE5D0_1000, 0xE1D0_10B2].into_iter().flat_map(|load| {
        // NOP, STR, STRD, LDR and MUL.
        [NOP, 0xE580_3008, 0xE1C0_20F8, 0xE590_3004, 0xE003_0390].map(|first| (load, first))
    }) {
        for way in 130..170 {
            let at = 0x4400;
            let code = [(at + 0x1C, load), (at + 0x20, first), (at + 0x24, 0xE281_1001), (at + 0x4C, STAY)];
            let from = at + 0x1C - way * 4;
            let [step, quick] = [true, false].map(|off| runs((from, 0, SYSTEM, ALL, &code), 0, 1000, off));
            assert!(step == quick, "{load:x} {first:x} {way}");
        }
    }
}

/// Jumps to the last instruction of a line fetch from two of them, there or not.
#[test]
fn jumps_to_the_end_of_a_line() {
    // Back to it, and in turn to one in another place of the same set of the cache.
    let near = [(0x0200_4024, B | 0xFF_FFFC)];
    let far = [(0x0200_4024, B | 0x7FC), (0x0200_6028, B | 0xFF_F7FB)];
    for code in [&near[..], &far] {
        for turn in [NEVER, 1, 24, 50, 77] {
            let program = (0x0200_4000, 0, SYSTEM, SMALL, code);
            let [step, quick] = [true, false].map(|off| runs(program, 0, turn, off));
            assert!(step == quick, "{code:x?} {turn}");
        }
    }
}

/// A run that an interrupt's entry takes all the time of is still of one instruction.
#[test]
fn seven_goes_on_after_an_interrupt() {
    let [step, quick] = [true, false].map(|off| {
        let mut nds = console([&[STAY], &[STAY]]);
        nds.quick.off = off;
        nds.system.write7(IO + 0x210, 8_u32);
        nds.system.write7(IO + 0x208, 1_u32);
        nds.system.irq[ARM7].requested = 8;
        nds.arm7.cpsr &= !0x80;
        nds.arm7.flush(&mut Bus7(&mut nds.system));
        nds.system.now = [1000, 900];
        nds.turn(902);
        (nds.arm7, nds.system.now)
    });
    assert_ne!(step.0.r[15], 0x18 + 8);
    assert!(step == quick, "{step:x?} {quick:x?}");
}
