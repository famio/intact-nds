use intact_arm::bus::{Access, Bus};
use intact_arm::cpu::{C, Mode, T};

use crate::bus7::Bus7;
use crate::bus9::Bus9;
use crate::chip::SaveKind;
use crate::firmware::{self, Settings, crc16};
use crate::lcd::{LINE, LINES};
use crate::nds::Dumps;
use crate::system::{ARM7, ARM9, irq};
use crate::system::Keys;
use crate::{Nds, StartError};

const CODE: [u32; 2] = [0x0200_0000, 0x0238_0000];
pub(crate) const DATA: u32 = 0x0210_0000;
pub(crate) const OUT: u32 = 0x0211_0000;

/// A ROM whose CPUs run `code` and then stay on the spot.
pub(crate) fn rom(code: [&[u32]; 2]) -> Vec<u8> {
    let mut rom = vec![0; 0x1_0000];
    let mut put = |at: usize, value: u32| rom[at..at + 4].copy_from_slice(&value.to_le_bytes());
    for cpu in [ARM9, ARM7] {
        let offset = 0x200 + cpu * 0x1000;
        let header = 0x20 + cpu * 0x10;
        put(header, offset as u32);
        put(header + 4, CODE[cpu]);
        put(header + 8, CODE[cpu]);
        put(header + 12, code[cpu].len() as u32 * 4 + 4);
        for (n, &op) in code[cpu].iter().chain(&[0xEAFF_FFFE]).enumerate() {
            put(offset + n * 4, op);
        }
    }
    for at in (0x8000..0x1_0000).step_by(4) {
        put(at, at as u32 * 0x1_0001);
    }
    rom
}

pub(crate) fn console(code: [&[u32]; 2]) -> Nds {
    Nds::new(rom(code), &Settings::default(), Dumps::default(), 48_000).unwrap()
}

/// `cpu` alone running `code`, with `registers` in r0 on, and its stacks set as games do: the
/// firmware leaves the ARM9's in memory that is not there.
pub(crate) fn with(cpu: usize, code: &[u32], registers: &[u32]) -> Nds {
    let mut code_of = [&[][..]; 2];
    code_of[cpu] = code;
    let mut nds = console(code_of);
    let arm = if cpu == ARM9 { &mut nds.arm9 } else { &mut nds.arm7 };
    if cpu == ARM9 {
        for (mode, sp) in [
            (Mode::Irq, 0x0080_3FA0),
            (Mode::Supervisor, 0x0080_3FC0),
            (Mode::System, 0x0080_3EC0),
        ] {
            arm.set_cpsr(mode as u32);
            arm.r[13] = sp;
        }
    }
    arm.r[..registers.len()].copy_from_slice(registers);
    nds
}

/// Runs until `cpu` is through its code.
pub(crate) fn finish(nds: &mut Nds, cpu: usize, words: usize) {
    let end = CODE[cpu] + words as u32 * 4 + 8;
    for _ in 0..200_000 {
        let arm = if cpu == ARM9 { &nds.arm9 } else { &nds.arm7 };
        if arm.r[15] == end {
            return;
        }
        nds.turn(crate::system::NEVER);
    }
    panic!("never came to the end of its code");
}

impl Nds {
    /// Runs a frame with these held and the pen there.
    pub fn play(&mut self, keys: Keys, touch: Option<(u8, u8)>) {
        self.set_keys(keys);
        self.set_touch(touch);
        self.run_frame();
    }
}

fn put(nds: &mut Nds, at: u32, bytes: &[u8]) {
    for (n, &byte) in bytes.iter().enumerate() {
        nds.system.write9(at + n as u32, byte);
    }
}

fn get(nds: &mut Nds, at: u32, length: usize) -> Vec<u8> {
    (0..length).map(|n| nds.system.read9(at + n as u32)).collect()
}

/// Calls a BIOS function with `data` at `DATA`, and gives the console back after it.
pub(crate) fn call(cpu: usize, number: u32, registers: &[u32], data: &[u8]) -> Nds {
    let code = [0xEF00_0000 | number << 16];
    let mut nds = with(cpu, &code, registers);
    put(&mut nds, DATA, data);
    finish(&mut nds, cpu, 1);
    nds
}

pub(crate) fn result(nds: &Nds, cpu: usize) -> [u32; 4] {
    let arm = if cpu == ARM9 { &nds.arm9 } else { &nds.arm7 };
    arm.r[..4].try_into().unwrap()
}

#[test]
fn starts_as_the_firmware_leaves_it() {
    let mut nds = console([&[], &[]]);
    assert_eq!(nds.arm9.r[12..16], [CODE[ARM9], 0x0300_2F7C, CODE[ARM9], CODE[ARM9] + 8]);
    assert_eq!(nds.arm7.r[13], 0x0380_FD80);
    let id = nds.system.cart.chip_id();
    assert_eq!(nds.system.read9::<u32>(0x027F_F800), id);
    assert_eq!(nds.system.read7::<u32>(0x027F_FE24), CODE[ARM9]);
    // The owner's name, in the settings the firmware leaves.
    assert_eq!(nds.system.read9::<u16>(0x027F_FC86), b'I' as u16);
}

#[test]
fn turns_away_what_it_cannot_start() {
    let start = |rom: Vec<u8>| {
        Nds::new(rom, &Settings::default(), Dumps::default(), 48_000).err()
    };
    assert_eq!(start(vec![0; 0x100]), Some(StartError::NotARom));
    let mut long = rom([&[], &[]]);
    long[0x2E] = 0x10;
    assert_eq!(start(long), Some(StartError::NotARom));
    let mut astray = rom([&[], &[]]);
    astray[0x2B] = 4;
    assert_eq!(start(astray), Some(StartError::NotARom));
    let mut secure = rom([&[], &[]]);
    secure[0x21] = 0x40;
    secure[0x2C] = 0x10;
    secure[0x4000..0x4004].copy_from_slice(b"\x12\x34\x56\x78");
    assert_eq!(start(secure.clone()), Some(StartError::Encrypted));
    secure[0x4000..0x4008].copy_from_slice(&[0xFF, 0xDE, 0xFF, 0xE7, 0xFF, 0xDE, 0xFF, 0xE7]);
    assert_eq!(start(secure), None);
}

#[test]
fn many_loads_wait_for_the_fetch() {
    // From main memory's code: what LDR and LDM of r2 (and r3) from shared WRAM take.
    let time = |op: u32| {
        let mut nds = with(ARM9, &[op], &[0x0300_0000]);
        nds.system.wram_control = 0;
        // Alone, so that a turn is not cut short.
        nds.system.halted[ARM7] = true;
        let before = nds.system.now[ARM9];
        nds.arm9.step(&mut crate::bus9::Bus9(&mut nds.system));
        nds.system.now[ARM9] - before
    };
    let [one, two] = [0xE590_2000, 0xE890_000C].map(time);
    // GBATEK: 9 cycles of fetch and 4 of load, less 2 together; and 9, 4 and 1.
    assert_eq!([one, two], [22, 28]);
}

#[test]
fn comes_back_from_a_frame_without_vblank() {
    // STRH r1, [r0]; B back to it: line 10, over and over.
    let mut nds = with(ARM9, &[0xE1C0_10B0, 0xEAFF_FFFD], &[0x0400_0006, 10]);
    for _ in 0..3 {
        nds.play(Keys::default(), None);
    }
    assert_eq!(nds.system.lcd.frames, 0);
}

#[test]
fn an_engine_without_power_keeps_some_registers() {
    let system = &mut console([&[], &[]]).system;
    system.write9::<u16>(0x0400_0304, 0x8001);
    for (at, holds) in [(0x0, true), (0x8, false), (0x50, false), (0x6C, true)] {
        for engine in [0x0400_0000, 0x0400_1000] {
            system.write9::<u16>(engine + at, 0x0011);
            let kept: u16 = system.read9(engine + at);
            assert_eq!(kept & 0x11 != 0, holds, "{:x}", engine + at);
        }
    }
}

#[test]
fn a_timer_keeps_its_pace_when_written_again() {
    let system = &mut console([&[], &[]]).system;
    // A count is 64 bus cycles, 128 ticks.
    system.write9::<u32>(0x0400_0100, 0x0081_0000);
    for _ in 0..10 {
        system.now[ARM9] += 100;
        system.write9::<u16>(0x0400_0102, 0x81);
    }
    assert_eq!(system.read9::<u16>(0x0400_0100), 1000 / 128);
}

#[test]
fn loads_and_stores_two_words() {
    // STRD r2, [r0, #8]!; LDRD r4, [r0]; LDRD r6, [r0], -r1
    let code = [0xE1E0_20F8, 0xE1C0_40D0, 0xE000_60D1];
    let mut nds = with(ARM9, &code, &[DATA, 4, 0x1234_5678, 0x9ABC_DEF0]);
    finish(&mut nds, ARM9, code.len());
    assert_eq!(nds.system.read9::<u32>(DATA + 8), 0x1234_5678);
    assert_eq!(nds.system.read9::<u32>(DATA + 12), 0x9ABC_DEF0);
    assert_eq!(nds.arm9.r[4..8], [0x1234_5678, 0x9ABC_DEF0, 0x1234_5678, 0x9ABC_DEF0]);
    assert_eq!(nds.arm9.r[0], DATA + 4);
}

#[test]
fn bios_does_arithmetic() {
    for cpu in [ARM9, ARM7] {
        let divide = |a: i32, b: i32| {
            let r = result(&call(cpu, 0x09, &[a as u32, b as u32], &[]), cpu);
            (r[0] as i32, r[1] as i32, r[3])
        };
        assert_eq!(divide(-7, 2), (-3, -1, 3));
        assert_eq!(divide(7, -2), (-3, 1, 3));
        assert_eq!(divide(i32::MIN, 1), (i32::MIN, 0, 0x8000_0000));
        assert_eq!(divide(1_000_000_007, 13), (76_923_077, 6, 76_923_077));
        for n in [0, 1, 2, 3, 4, 0x8000_0000, u32::MAX, 1 << 30, 99] {
            assert_eq!(result(&call(cpu, 0x0D, &[n], &[]), cpu)[0], n.isqrt());
        }
        let text = b"123456789.";
        let nds = call(cpu, 0x0E, &[0xFFFF, DATA, 10], text);
        let r = result(&nds, cpu);
        assert_eq!((r[0], r[3]), (crc16(0xFFFF, text) as u32, 0x2E39));
    }
}

#[test]
fn bios_keeps_what_it_should() {
    for cpu in [ARM9, ARM7] {
        // Function 0x0D, with what r2 and r4 to r12 hold, and the carry.
        let mut nds = with(cpu, &[0xEF0D_0000], &std::array::from_fn::<u32, 13, _>(|n| n as u32));
        let arm = if cpu == ARM9 { &mut nds.arm9 } else { &mut nds.arm7 };
        arm.set_cpsr(arm.cpsr | C);
        let (cpsr, sp) = (arm.cpsr, arm.r[13]);
        finish(&mut nds, cpu, 1);
        let arm = if cpu == ARM9 { &nds.arm9 } else { &nds.arm7 };
        assert_eq!(arm.r[2], 2);
        assert_eq!(arm.r[4..13], [4, 5, 6, 7, 8, 9, 10, 11, 12]);
        assert_eq!((arm.cpsr, arm.r[13]), (cpsr, sp));
    }
}

#[test]
fn bios_copies_and_fills() {
    let data: Vec<u8> = (1..=64).collect();
    for cpu in [ARM9, ARM7] {
        let copy = |number, count: u32, length: usize| {
            get(&mut call(cpu, number, &[DATA, OUT, count], &data), OUT, length)
        };
        // Halfwords, words; the same to fill; then the fast one's words.
        assert_eq!(copy(0x0B, 3, 8), [1, 2, 3, 4, 5, 6, 0, 0]);
        assert_eq!(copy(0x0B, 1 << 26 | 1, 8), [1, 2, 3, 4, 0, 0, 0, 0]);
        assert_eq!(copy(0x0B, 1 << 24 | 3, 8), [1, 2, 1, 2, 1, 2, 0, 0]);
        assert_eq!(copy(0x0B, 5 << 24 | 2, 12), [1, 2, 3, 4, 1, 2, 3, 4, 0, 0, 0, 0]);
        assert_eq!(copy(0x0C, 11, 48), [&data[..44], &[0; 4]].concat());
        let filled = [[1, 2, 3, 4].repeat(11), vec![0; 4]].concat();
        assert_eq!(copy(0x0C, 1 << 24 | 11, 48), filled);
    }
}

#[test]
fn bios_unpacks() {
    // ABC, then six bytes from three back, then D.
    let lz = [0x10, 10, 0, 0, 0x10, b'A', b'B', b'C', 0x30, 2, b'D', 0];
    // Five of X, then abc.
    let runs = [0x30, 8, 0, 0, 0x82, b'X', 0x02, b'a', b'b', b'c', 0, 0];
    // A for 0 and B for 1: ABBA.
    let huffman = [0x28, 4, 0, 0, 1, 0xC0, b'A', b'B', 0, 0, 0, 0x60];
    // The callbacks keep the place themselves, as those that read a chip do.
    let place = OUT + 0x1000;
    let code = OUT + 0x1010;
    let calls = OUT + 0x1080;
    let work = OUT + 0x10A0;
    let next = |load: u32| {
        [
            0xE59F_100C, // LDR r1, the last word
            0xE591_2000, // LDR r2, [r1]
            load,
            0xE581_2000, // STR r2, [r1]
            0xE12F_FF1E, // BX lr
            place,
        ]
    };
    let open = [
        0xE59F_1010, // LDR r1, the last word
        0xE590_2000, // LDR r2, [r0]
        0xE280_3004, // ADD r3, r0, #4
        0xE581_3000, // STR r3, [r1]
        0xE1A0_0002, // MOV r0, r2
        0xE12F_FF1E, // BX lr
        place,
    ];
    // LDRB r0, [r2], #1 and LDR r0, [r2], #4.
    let functions = [&open[..], &next(0xE4D2_0001), &next(0xE492_0004)].concat();
    for cpu in [ARM9, ARM7] {
        assert_eq!(get(&mut call(cpu, 0x11, &[DATA, OUT], &lz), OUT, 11), *b"ABCABCABCD\0");
        assert_eq!(get(&mut call(cpu, 0x14, &[DATA, OUT], &runs), OUT, 9), *b"XXXXXabc\0");
        let by_callback = |number: u32, data: &[u8]| {
            let mut nds = with(cpu, &[0xEF00_0000 | number << 16], &[DATA, OUT, work, calls]);
            put(&mut nds, DATA, data);
            for (n, &op) in functions.iter().enumerate() {
                nds.system.write9::<u32>(code + n as u32 * 4, op);
            }
            for (n, function) in [code, 0, code + 28, 0, code + 52].into_iter().enumerate() {
                nds.system.write9::<u32>(calls + n as u32 * 4, function);
            }
            finish(&mut nds, cpu, 1);
            let length = data[1] as usize;
            assert_eq!(result(&nds, cpu)[0], length as u32);
            get(&mut nds, OUT, length)
        };
        assert_eq!(by_callback(0x12, &lz), *b"ABCABCABCD");
        assert_eq!(by_callback(0x15, &runs), *b"XXXXXabc");
        assert_eq!(by_callback(0x13, &huffman), *b"ABBA");

        // One bit to four, 2 added, to zeros too.
        let how = [1, 0, 1, 4, 2, 0, 0, 0x80, 0b1010_0001];
        let mut nds = call(cpu, 0x10, &[DATA + 8, OUT, DATA], &how);
        assert_eq!(get(&mut nds, OUT, 4), 0x3232_2223_u32.to_le_bytes());
    }
    let bytes = [0x81, 4, 0, 0, 1, 1, 2, 0xFF];
    assert_eq!(get(&mut call(ARM9, 0x16, &[DATA, OUT], &bytes), OUT, 4), [1, 2, 4, 3]);
    let halves = [0x82, 4, 0, 0, 0xFF, 0, 1, 1];
    assert_eq!(get(&mut call(ARM9, 0x18, &[DATA, OUT], &halves), OUT, 4), [0xFF, 0, 0, 2]);
}

#[test]
fn bios_has_the_sound_tables() {
    let entry = |number, n| result(&call(ARM7, number, &[n], &[]), ARM7)[0];
    assert_eq!([entry(0x1A, 0), entry(0x1A, 63)], [0, 0x7FF5]);
    assert_eq!([entry(0x1B, 0), entry(0x1B, 767)], [0, 0xFF8A]);
    assert_eq!([entry(0x1C, 0), entry(0x1C, 723)], [0, 0x7F]);
}

#[test]
fn bios_waits_for_vblank() {
    // VBlankIntrWait, then IntrWait with either way to take flags already up.
    for (cpu, number, any) in [
        (ARM9, 5, 0),
        (ARM9, 4, 0),
        (ARM9, 4, 1),
        (ARM7, 5, 0),
        (ARM7, 4, 0),
        (ARM7, 4, 1),
    ] {
        // What the game's handler does: clears the request, and notes it where the BIOS looks.
        let handler = [
            0xE3A0_0301, // MOV r0, #0x4000000
            0xE590_1214, // LDR r1, [r0, #0x214]
            0xE580_1214, // STR r1, [r0, #0x214]
            0xE59F_2004, // LDR r2, the last word
            0xE582_1000, // STR r1, [r2]
            0xE12F_FF1E, // BX lr
            if cpu == ARM9 { 0x0080_3FF8 } else { 0x0380_FFF8 },
        ];
        let mut nds = with(cpu, &[0xEF00_0000 | number << 16], &[any, irq::VBLANK]);
        for (n, op) in handler.into_iter().enumerate() {
            nds.system.write9::<u32>(DATA + n as u32 * 4, op);
        }
        if cpu == ARM9 {
            nds.system.dtcm[0x3FFC..].copy_from_slice(&DATA.to_le_bytes());
            nds.system.write9::<u16>(0x0400_0004, 8);
        } else {
            nds.system.write7::<u32>(0x0380_FFFC, DATA);
            nds.system.write7::<u16>(0x0400_0004, 8);
        }
        nds.system.irq[cpu].enabled = irq::VBLANK;
        finish(&mut nds, cpu, 1);
        assert_eq!(nds.system.lcd.frames, 1);
        assert_eq!(nds.system.lcd.line, 192);
        assert!(nds.system.irq[cpu].master);
    }
}

#[test]
fn bios_starts_the_game_again() {
    for cpu in [ARM9, ARM7] {
        let mut nds = with(cpu, &[0xEF00_0000], &[]);
        let back = if cpu == ARM9 { 0x027F_FE24 } else { 0x027F_FE34 };
        nds.system.write9::<u32>(back, CODE[cpu] + 4);
        finish(&mut nds, cpu, 1);
        let arm = if cpu == ARM9 { &nds.arm9 } else { &nds.arm7 };
        assert_eq!(arm.r[..13], [0; 13]);
        assert_eq!(arm.r[13], if cpu == ARM9 { 0x0080_3EC0 } else { 0x0380_FF00 });
    }
}

/// The ticks the ARM9 spends on `load`.
fn ticks(nds: &mut Nds, load: impl Fn(&mut Nds)) -> u64 {
    let before = nds.system.now[ARM9];
    load(nds);
    nds.system.now[ARM9] - before
}

#[test]
fn caches_save_time() {
    use crate::bus9::Bus9;
    use intact_arm::bus::{Access, Bus};

    let mut nds = console([&[], &[]]);
    let load = |at: u32| {
        move |nds: &mut Nds| {
            Bus9(&mut nds.system).read32(at, Access::NONSEQ);
        }
    };
    assert_eq!(ticks(&mut nds, load(DATA)), ticks(&mut nds, load(DATA)));
    let slow = ticks(&mut nds, load(DATA));

    // Region 0 is main memory, cached and buffered, and the cache goes on.
    let set = |nds: &mut Nds, op: u32, value: u32| {
        assert!(Bus9(&mut nds.system).write_cp15(op, value));
    };
    set(&mut nds, 0xEE06_0F10, 0x0200_0000 | 21 << 1 | 1);
    set(&mut nds, 0xEE02_0F10, 1);
    set(&mut nds, 0xEE03_0F10, 1);
    set(&mut nds, 0xEE01_0F10, 0x5_707D);
    let fill = ticks(&mut nds, load(DATA));
    assert!(fill > slow, "a line of eight words: {fill}, a word: {slow}");
    assert!(ticks(&mut nds, load(DATA + 28)) <= 1);
    assert!(ticks(&mut nds, load(DATA + 32)) >= fill - 1);
    // Another line, then none of them once the cache is emptied.
    set(&mut nds, 0xEE07_0F16, 0);
    assert!(ticks(&mut nds, load(DATA)) >= fill - 1);
    // Many changed lines written back one after another do not pile up in the write buffer.
    for line in 0..64 {
        load(DATA + line * 32)(&mut nds);
        Bus9(&mut nds.system).write32(DATA + line * 32, line, Access::NONSEQ);
    }
    for line in 0..64 {
        let clean = ticks(&mut nds, |nds| set(nds, 0xEE07_0F3A, DATA + line * 32));
        assert!(clean <= 48, "{clean}");
    }
    let drain = ticks(&mut nds, |nds| set(nds, 0xEE07_0F9A, 0));
    assert!((1..=64).contains(&drain), "{drain}");
}

/// Asks the cartridge for `length`, as ROMCTRL codes it, and gives what comes.
fn cart(nds: &mut Nds, command: [u8; 8], length: u32) -> Vec<u8> {
    let system = &mut nds.system;
    system.write9::<u16>(0x0400_01A0, 0xC000);
    put(nds, 0x0400_01A8, &command);
    nds.system.write9::<u32>(0x0400_01A4, 0xA000_0000 | length << 24 | 0x657);
    let mut out = Vec::new();
    for _ in 0..100_000 {
        let control: u32 = nds.system.read9(0x0400_01A4);
        if control >> 31 == 0 {
            return out;
        }
        if control >> 23 & 1 != 0 {
            let word: u32 = nds.system.cart_data(ARM9);
            out.extend(word.to_le_bytes());
        }
        nds.turn(crate::system::NEVER);
    }
    panic!("the cartridge never finished");
}

#[test]
fn reads_the_cartridge() {
    // Its ARM7 code is past 0x8000, as any but homebrew has it.
    let mut whole = rom([&[], &[]]);
    whole.copy_within(0x1200..0x1204, 0x8000);
    whole[0x30..0x34].copy_from_slice(&0x8000_u32.to_le_bytes());
    let start = |rom: &[u8]| {
        Nds::new(rom.to_vec(), &Settings::default(), Dumps::default(), 48_000).unwrap()
    };
    let mut nds = start(&whole);
    let read = |nds: &mut Nds, at: u32| {
        let [a, b, c, d] = at.to_be_bytes();
        cart(nds, [0xB7, a, b, c, d, 0, 0, 0], 1)
    };
    assert_eq!(read(&mut nds, 0x9000), whole[0x9000..0x9200]);
    // It goes round within 4 KB, and does not give away what is before 0x8000.
    assert_eq!(read(&mut nds, 0x9F00), [&whole[0x9F00..0xA000], &whole[0x9000..0x9100]].concat());
    assert!(read(&mut nds, 0x1200) == whole[0x8000..0x8200]);
    // Homebrew gets to see it all.
    let whole = rom([&[], &[]]);
    assert!(read(&mut start(&whole), 0x1200) == whole[0x1200..0x1400]);
    let id = nds.system.cart.chip_id().to_le_bytes();
    assert_eq!(cart(&mut nds, [0xB8, 0, 0, 0, 0, 0, 0, 0], 7), id);
    assert_ne!(nds.system.irq[ARM9].requested & irq::CART, 0);
}

/// A cartridge whose ROM's chip the game can write to, from `start` in 128 KB on.
fn nand_rom(code: &[u8; 4], start: u16) -> Vec<u8> {
    let mut whole = rom([&[], &[]]);
    whole[0xC..0x10].copy_from_slice(code);
    whole[0x96..0x98].copy_from_slice(&start.to_le_bytes());
    whole
}

fn start(rom: &[u8]) -> Nds {
    Nds::new(rom.to_vec(), &Settings::default(), Dumps::default(), 48_000).unwrap()
}

/// A command with an address, and what comes of it.
fn nand(nds: &mut Nds, op: u8, address: u32, length: u32) -> Vec<u8> {
    let [a, b, c, d] = address.to_be_bytes();
    cart(nds, [op, a, b, c, d, 0, 0, 0], length)
}

/// Sends 512 bytes with the command to write at `address`, by the processor or by a DMA.
fn nand_send(nds: &mut Nds, address: u32, bytes: &[u8], dma: bool) {
    let [a, b, c, d] = address.to_be_bytes();
    put(nds, 0x0400_01A8, &[0x81, a, b, c, d, 0, 0, 0]);
    nds.system.write9::<u16>(0x0400_01A0, 0xC000);
    if dma {
        put(nds, 0x0210_0000, bytes);
        nds.system.write9::<u32>(0x0400_00B0, 0x0210_0000);
        nds.system.write9::<u32>(0x0400_00B4, 0x0410_0010);
        nds.system.write9::<u32>(0x0400_00B8, 0xAE40_0001);
    }
    nds.system.write9::<u32>(0x0400_01A4, 0xE100_0657);
    let mut words = bytes.as_chunks::<4>().0.iter();
    for _ in 0..100_000 {
        let control: u32 = nds.system.read9(0x0400_01A4);
        if control >> 31 == 0 {
            assert!(dma || words.next().is_none());
            nds.system.write9::<u32>(0x0400_00B8, 0);
            return;
        }
        if !dma && control >> 23 & 1 != 0 {
            nds.system.write9(0x0410_0010, u32::from_le_bytes(*words.next().unwrap()));
        }
        nds.turn(crate::system::NEVER);
    }
    panic!("the cartridge never finished");
}

/// Writes a page as GBATEK's example does.
fn nand_write(nds: &mut Nds, address: u32, page: &[u8], dma: bool) {
    nand(nds, 0xB2, address, 0);
    nand(nds, 0x85, 0, 0);
    assert_eq!(nand(nds, 0xD6, 0, 7), [0x30; 4]);
    page.chunks(0x200).for_each(|part| nand_send(nds, address, part, dma));
    nand(nds, 0x82, 0, 0);
    assert_eq!(nand(nds, 0xD6, 0, 7), [0x20; 4]);
    nand(nds, 0x84, 0, 0);
    nand(nds, 0x8B, 0, 0);
}

#[test]
fn a_game_saves_to_its_rom_s_chip() {
    const START: u32 = 0x6A0_0000;
    let whole = nand_rom(b"UORJ", (START >> 17) as u16);
    let mut nds = start(&whole);
    assert_eq!(nand(&mut nds, 0xB8, 0, 7), [0xEC, 0x7F, 0x00, 0x88]);
    assert_eq!(nand(&mut nds, 0xD6, 0, 7), [0x20; 4]);
    assert_eq!(nand(&mut nds, 0x94, 0, 1)[..5], [0xEC, 0xF1, 0x00, 0x95, 0x40]);
    assert_eq!(nand(&mut nds, 0xB0, 0, 7), [1; 4]);
    assert_eq!(nand(&mut nds, 0xBB, 0, 1)[..6], [0x17, 0x04, 0x09, 0x20, 0x04, 0]);
    assert_eq!(nand(&mut nds, 0x94, 0, 7), [0xEC, 0xF1, 0x00, 0x95]);
    assert_eq!(nand(&mut nds, 0xBB, 0, 7), [0x17, 0x04, 0x09, 0x20]);
    nand(&mut nds, 0x94, 0, 0);
    nand(&mut nds, 0xBB, 0, 0);
    assert_eq!(nds.battery_save(), None);
    let pages: Vec<Vec<u8>> =
        (0..2).map(|n| (0..0x800).map(|at| (at / 7 + n * 5) as u8).collect()).collect();
    let places = [START, START + 0x5_1800];
    for (n, page) in pages.iter().enumerate() {
        let before = nds.save_generation();
        nand_write(&mut nds, places[n], page, n == 1);
        assert_ne!(nds.save_generation(), before);
    }
    let save = nds.battery_save().unwrap().to_vec();
    assert_eq!(save.len(), 16 << 20);
    assert!(save[..0x800] == pages[0] && save[0x5_1800..0x5_2000] == pages[1]);
    assert!(save[0x800..0x5_1800].iter().all(|&byte| byte == 0xFF));

    let check = |nds: &mut Nds| {
        // The ROM is what is read, and nothing past it, until a window is chosen.
        assert_eq!(nand(nds, 0xB7, 0x9000, 1), whole[0x9000..0x9200]);
        assert_eq!(nand(nds, 0xB7, places[1], 1), [0xFF; 0x200]);
        nand(nds, 0xB2, places[1], 0);
        for part in 0..4 {
            let at = part * 0x200;
            assert_eq!(nand(nds, 0xB7, places[1] + at as u32, 1), pages[1][at..at + 0x200]);
        }
        // Outside the window.
        assert_eq!(nand(nds, 0xB7, places[0], 1), [0xFF; 0x200]);
        nand(nds, 0xB2, START + 0x2_0000 * 127, 0);
        assert_eq!(nand(nds, 0xB7, 0x79F_F800, 1), [0xFF; 0x200]);
        // Past the end.
        nand(nds, 0xB2, 0x7A0_0000, 0);
        assert_eq!(nand(nds, 0xB7, 0x7A0_0000, 1), [0xFF; 0x200]);
        nand(nds, 0x8B, 0, 0);
    };
    check(&mut nds);
    // The save file in another console, with something added at its end.
    let mut other = start(&whole);
    let mut file = save.clone();
    file.extend([1; 122]);
    other.load_battery_save(&file).unwrap();
    assert!(other.battery_save() == Some(&save[..]));
    check(&mut other);
    assert!(other.load_battery_save(&[]).is_err());
    assert!(other.load_battery_save(&vec![0; (16 << 20) + 0x200]).is_err());
}

#[test]
fn holds_no_save_of_another_cartridge() {
    let mut large = start(&nand_rom(b"UORJ", 0x350));
    let mut small = start(&nand_rom(b"UORJ", 0x3C0));
    let mut chip = start(&rom([&[0xEAFF_FFFE], &[]]));
    large.load_battery_save(&[1; 0x200]).unwrap();
    chip.load_battery_save(&[2; 0x2000]).unwrap();
    let saves = [&large, &chip].map(|nds| nds.save_memory().unwrap());
    saves.iter().for_each(|save| small.hold_save(save));
    assert_eq!(small.battery_save(), None);
    chip.hold_save(&saves[0]);
    assert_eq!(chip.battery_save(), Some(&[2; 0x2000][..]));
    let mut state = Vec::new();
    small.save_state(&mut state);
    small.load_state(&state).unwrap();
}

#[test]
fn a_band_s_save_from_another_chip_gets_this_one_s_id() {
    let mut nds = start(&nand_rom(b"UXBP", 0x390));
    // Its own chip's ID in the last page, or nothing.
    for page in [[0x9E; 0x800], [0; 0x800], [0xFF; 0x800]] {
        let mut save = vec![7; 8 << 20];
        save[(8 << 20) - 0x800..].copy_from_slice(&page);
        nds.load_battery_save(&save).unwrap();
        nand(&mut nds, 0x8B, 0, 0);
        let id = nand(&mut nds, 0x94, 0, 1);
        nand(&mut nds, 0xB2, 0x79E_0000, 0);
        let last = nand(&mut nds, 0xB7, 0x79F_F800, 1);
        assert_eq!(last[..0x10], id[0x18..0x28]);
        assert_eq!(last[0x2C..], [0xFF; 0x200 - 0x2C]);
        assert_eq!(nand(&mut nds, 0xB7, 0x79F_F600, 1), [7; 0x200]);
    }
}

#[test]
fn nothing_is_written_without_all_a_write_takes() {
    const START: u32 = 0x720_0000;
    // The first game has no start in its header, and keeps the last 128 KB for itself.
    let mut nds = start(&nand_rom(b"UXBJ", 0));
    assert_eq!(nand(&mut nds, 0xB8, 0, 7), [0xEC, 0x7F, 0x01, 0x88]);
    let page = [7; 0x800];
    nand_write(&mut nds, 0x79E_0000, &page, false);
    // Below the writable part there is no window.
    nand(&mut nds, 0xB2, START - 0x2_0000, 0);
    nand(&mut nds, 0x85, 0, 0);
    assert_eq!(nand(&mut nds, 0xD6, 0, 7), [0x20; 4]);
    nand(&mut nds, 0xB2, START, 0);
    let send = |nds: &mut Nds, address, parts| {
        (0..parts).for_each(|_| nand_send(nds, address, &page[..0x200], false));
    };
    // Not enabled, too short, discarded, disabled again, outside the window.
    send(&mut nds, START, 4);
    nand(&mut nds, 0x82, 0, 0);
    nand(&mut nds, 0x85, 0, 0);
    send(&mut nds, START, 3);
    nand(&mut nds, 0x82, 0, 0);
    nand(&mut nds, 0x85, 0, 0);
    send(&mut nds, START, 4);
    nand(&mut nds, 0x84, 0, 0);
    nand(&mut nds, 0x82, 0, 0);
    nand(&mut nds, 0x85, 0, 0);
    send(&mut nds, START, 4);
    nand(&mut nds, 0x87, 0, 0);
    nand(&mut nds, 0x82, 0, 0);
    nand(&mut nds, 0x85, 0, 0);
    send(&mut nds, START + 0x2_0000, 4);
    nand(&mut nds, 0x82, 0, 0);
    assert_eq!((nds.battery_save(), nds.save_generation()), (None, 0));
    nand_write(&mut nds, START, &page, false);
    assert_eq!(nds.battery_save().map(<[u8]>::len), Some(8 << 20));
    // One whose header tells of none, and one that writes only in a DSi, are ROMs.
    let mut dsi = nand_rom(b"USKV", 0x100);
    dsi[0x12] = 2;
    for whole in [nand_rom(b"UORJ", 0), dsi, nand_rom(b"AORJ", 0x350)] {
        assert_eq!(nand(&mut start(&whole), 0xB8, 0, 7)[0], 0xC2);
    }
}

#[test]
fn a_state_keeps_the_rom_s_chip_in_the_middle_of_a_write() {
    const START: u32 = 0x720_0000;
    let whole = nand_rom(b"UXBP", (START >> 17) as u16);
    let mut nds = start(&whole);
    nand_write(&mut nds, START, &[1; 0x800], false);
    let first = nds.save_memory().unwrap();
    nand(&mut nds, 0xB2, START, 0);
    nand(&mut nds, 0x85, 0, 0);
    (0..2).for_each(|_| nand_send(&mut nds, START, &[2; 0x200], false));
    let mut state = Vec::new();
    nds.system.finish_painting();
    nds.save_state(&mut state);
    let end = |nds: &mut Nds| {
        (0..2).for_each(|_| nand_send(nds, START, &[3; 0x200], false));
        nand(nds, 0x82, 0, 0);
        nds.battery_save().unwrap()[..0x800].to_vec()
    };
    let whole_page = [[2; 0x400], [3; 0x400]].concat();
    assert_eq!(end(&mut nds), whole_page);
    let mut other = start(&whole);
    let written = nds.save_generation();
    for nds in [&mut nds, &mut other] {
        nds.load_state(&state).unwrap();
        assert_eq!(nds.battery_save().unwrap()[..0x800], [1; 0x800]);
    }
    assert_ne!(nds.save_generation(), written);
    assert_eq!(end(&mut other), whole_page);
    other.hold_save(&first);
    assert_eq!(other.battery_save().unwrap()[..0x800], [1; 0x800]);
}

#[test]
fn a_state_keeps_a_transfer_to_the_rom_s_chip() {
    const START: u32 = 0x6A0_0000;
    let whole = nand_rom(b"UORJ", (START >> 17) as u16);
    let mut nds = start(&whole);
    nand(&mut nds, 0xB2, START, 0);
    nand(&mut nds, 0x85, 0, 0);
    put(&mut nds, 0x0400_01A8, &[0x81, 0x06, 0xA0, 0, 0, 0, 0, 0]);
    nds.system.write9::<u16>(0x0400_01A0, 0xC000);
    nds.system.write9::<u32>(0x0400_01A4, 0xE100_0657);
    let wait = |nds: &mut Nds, bit: u32, value: u32| {
        let there = (0..100_000).any(|_| {
            nds.turn(crate::system::NEVER);
            nds.system.read9::<u32>(0x0400_01A4) >> bit & 1 == value
        });
        assert!(there, "the cartridge never got there");
    };
    let send = |nds: &mut Nds, words: std::ops::Range<u32>| {
        for word in words {
            wait(nds, 23, 1);
            nds.system.write9(0x0410_0010, word);
        }
    };
    send(&mut nds, 0..50);
    let mut state = Vec::new();
    nds.system.finish_painting();
    nds.save_state(&mut state);
    let mut other = start(&whole);
    other.load_state(&state).unwrap();
    send(&mut other, 50..128);
    wait(&mut other, 31, 0);
    (0..3).for_each(|_| nand_send(&mut other, START, &[3; 0x200], false));
    nand(&mut other, 0x82, 0, 0);
    let words: Vec<u8> = (0..128_u32).flat_map(u32::to_le_bytes).collect();
    assert_eq!(other.battery_save().unwrap()[..0x200], words);
}

#[test]
fn a_state_from_before_the_rom_s_chip_was_known_leaves_the_save() {
    let mut nds = start(&nand_rom(b"UORJ", 0x350));
    let mut state = Vec::new();
    nds.save_snapshot(&mut state);
    // Fields are told by their names.
    for (name, unknown) in [("nand", "nanx"), ("writing", "writinx")] {
        let bytes = name.as_bytes();
        let at = state.windows(bytes.len()).position(|here| here == bytes).unwrap();
        state[at..at + bytes.len()].copy_from_slice(unknown.as_bytes());
    }
    let save = vec![7; 16 << 20];
    nds.load_battery_save(&save).unwrap();
    nds.load_snapshot(&state).unwrap();
    assert!(nds.battery_save() == Some(&save[..]));
}

/// Sends a byte to a chip of the ARM7's SPI bus, and gives what comes back.
fn spi(nds: &mut Nds, control: u16, byte: u8) -> u8 {
    nds.system.write7::<u16>(0x0400_01C0, control);
    nds.system.write7::<u8>(0x0400_01C2, byte);
    while nds.system.read7::<u16>(0x0400_01C0) & 0x80 != 0 {
        nds.turn(crate::system::NEVER);
    }
    nds.system.read7(0x0400_01C2)
}

#[test]
fn reads_the_touch_screen_and_the_settings() {
    let mut nds = console([&[], &[]]);
    nds.play(Keys::default(), Some((100, 50)));
    // Enabled, the converter, the select held; the last byte lets go.
    let mut channel = |command: u8| {
        spi(&mut nds, 0x8A01, command);
        let high = spi(&mut nds, 0x8A01, 0) as u16;
        let low = spi(&mut nds, 0x8201, 0) as u16;
        (high << 8 | low) >> 3 & 0xFFF
    };
    // 14 a pixel from 100h on, and in its middle.
    assert_eq!([channel(0xD0), channel(0x90)], [0x100 + 100 * 14 + 7, 0x100 + 50 * 14 + 7]);

    // Where the settings are, from the flash's header.
    for byte in [3, 0, 0, 0x20] {
        spi(&mut nds, 0x8900, byte);
    }
    let low = spi(&mut nds, 0x8900, 0) as usize;
    let high = spi(&mut nds, 0x8100, 0) as usize;
    let first = (high << 8 | low) * 8;
    let (at, _) = firmware::settings(&nds.system.spi.flash.data).unwrap();
    assert!(at == first || at == first + 0x100);
}

/// Sends the bytes at `r1` to the save memory: `r2` of them from one place, as Nintendo's code
/// sends the command and address, and `r3` from another. Then lets go of the chip.
const SEND: [u32; 15] = [
    // ldrb r4, [r1], #1; strh r4, [r0, #2]; ldrh r4, [r0]; tst r4, #0x80; bne -2;
    // subs r2, r2, #1; bne -6
    0xE4D1_4001, 0xE1C0_40B2, 0xE1D0_40B0, 0xE314_0080, 0x1AFF_FFFC, 0xE252_2001, 0x1AFF_FFF8,
    // The same with r3.
    0xE4D1_4001, 0xE1C0_40B2, 0xE1D0_40B0, 0xE314_0080, 0x1AFF_FFFC, 0xE253_3001, 0x1AFF_FFF8,
    // strh r5, [r0]
    0xE1C0_50B0,
];

#[test]
fn a_program_shows_the_save_memorys_kind() {
    for cpu in [ARM9, ARM7] {
        for (width, kind) in [(1, SaveKind::Small), (2, SaveKind::Medium), (3, SaveKind::Large)] {
            let mut nds = with(cpu, &SEND, &[0x0400_01A0, DATA, 1 + width, 4, 0, 0]);
            if cpu == ARM7 {
                nds.system.write9(0x0400_0204, 0x0800u16);
            }
            put(&mut nds, DATA, &[2, 0, 0, 0, 0]);
            put(&mut nds, DATA + 1 + width, &[1, 2, 3, 4]);
            let io = |nds: &mut Nds, at: u32, value: u16| match cpu {
                ARM9 => nds.system.write9(0x0400_01A0 + at, value),
                _ => nds.system.write7(0x0400_01A0 + at, value),
            };
            // The write's leave.
            io(&mut nds, 0, 0xA000);
            io(&mut nds, 2, 6);
            nds.system.cart_sent(0);
            nds.system.cart_spi_event();
            io(&mut nds, 0, 0xA040);
            let generation = nds.save_generation();
            assert!(nds.battery_save().is_none());
            finish(&mut nds, cpu, SEND.len());
            assert_eq!(nds.save_kind(), kind);
            assert_eq!(nds.battery_save().unwrap()[..5], [1, 2, 3, 4, 0xFF]);
            assert_ne!(nds.save_generation(), generation);
        }
    }
}

#[test]
fn an_infrared_cartridge_passes_its_save_memory_on() {
    let mut rom = rom([&[], &[]]);
    rom[0xC..0x10].copy_from_slice(b"IPKJ");
    let mut nds = Nds::new(rom, &Settings::default(), Dumps::default(), 48_000).unwrap();
    let mut send = |bytes: &[u8]| -> Vec<u8> {
        nds.system.write9(0x0400_01A0, 0xA040u16);
        let answers = bytes
            .iter()
            .enumerate()
            .map(|(n, &byte)| {
                nds.system.write9(0x0400_01A2, byte as u16);
                nds.system.cart_sent((n > 4) as u32);
                nds.system.cart_spi_event();
                nds.system.read9::<u8>(0x0400_01A2)
            })
            .collect();
        nds.system.write9(0x0400_01A0, 0x0040u16);
        answers
    };
    assert_eq!(send(&[8, 0]), [0, 0xAA]);
    assert_eq!(send(&[1, 0, 0]), [0; 3]);
    send(&[0, 6]);
    send(&[0, 0x0A, 0, 0, 0, 5, 6]);
    assert_eq!(send(&[0, 3, 0, 0, 0, 0, 0]), [0, 0, 0, 0, 0, 5, 6]);
    assert_eq!(nds.save_kind(), SaveKind::Flash);
}

#[test]
fn the_pen_is_where_the_calibration_has_it() {
    let mut flash = firmware::make(&Settings::default());
    let (at, _) = firmware::settings(&flash).unwrap();
    for copy in [at & !0x1FF, (at & !0x1FF) + 0x100] {
        for (n, value) in [0x2B0u16, 0x300, 33 << 8 | 33, 0xD50, 0xCE0, 161 << 8 | 225].iter().enumerate() {
            flash[copy + 0x58 + n * 2..][..2].copy_from_slice(&value.to_le_bytes());
        }
        let crc = crc16(0xFFFF, &flash[copy..copy + 0x70]);
        flash[copy + 0x72..][..2].copy_from_slice(&crc.to_le_bytes());
    }
    // GBATEK's formula leads back.
    let pixel = |adc: u16, a: i32, b: i32, from: i32, to: i32| {
        (adc as i32 - a) as f64 * (to - from) as f64 / (b - a) as f64 + (from - 1) as f64
    };
    for (x, y) in [(0, 0), (10, 10), (128, 96), (240, 180), (255, 191)] {
        let [across, down] = firmware::touch_reading(&flash, x, y);
        assert_eq!(pixel(across, 0x2B0, 0xD50, 33, 225).floor(), x as f64);
        assert_eq!(pixel(down, 0x300, 0xCE0, 33, 161).floor(), y as f64);
    }
}

/// A CPU's bus that gives lists of words at once only if `at_once`, and counts them.
struct Lists<B> {
    bus: B,
    at_once: bool,
    given: u32,
}

impl<B: Bus> Bus for Lists<B> {
    fn read8(&mut self, addr: u32, access: Access) -> u8 {
        self.bus.read8(addr, access)
    }
    fn read16(&mut self, addr: u32, access: Access) -> u16 {
        self.bus.read16(addr, access)
    }
    fn read32(&mut self, addr: u32, access: Access) -> u32 {
        self.bus.read32(addr, access)
    }
    fn fetch16(&mut self, addr: u32, access: Access) -> u16 {
        self.bus.fetch16(addr, access)
    }
    fn fetch32(&mut self, addr: u32, access: Access) -> u32 {
        self.bus.fetch32(addr, access)
    }
    fn write8(&mut self, addr: u32, value: u8, access: Access) {
        self.bus.write8(addr, value, access);
    }
    fn write16(&mut self, addr: u32, value: u16, access: Access) {
        self.bus.write16(addr, value, access);
    }
    fn write32(&mut self, addr: u32, value: u32, access: Access) {
        self.bus.write32(addr, value, access);
    }
    fn idle(&mut self) {
        self.bus.idle();
    }
    fn quick_words(
        &mut self,
        addr: u32,
        count: u32,
        extra: u64,
        write: bool,
    ) -> Option<(&mut [u8], usize)> {
        if !self.at_once {
            return None;
        }
        let words = self.bus.quick_words(addr, count, extra, write);
        self.given += words.is_some() as u32;
        words
    }
    fn stop_run(&mut self) {
        self.bus.stop_run();
    }
    fn v5(&self) -> bool {
        self.bus.v5()
    }
    fn vectors(&self) -> u32 {
        self.bus.vectors()
    }
    fn loads_switch(&self) -> bool {
        self.bus.loads_switch()
    }
    fn loading_many(&mut self) {
        self.bus.loading_many();
    }
    fn read_cp15(&mut self, op: u32) -> Option<u32> {
        self.bus.read_cp15(op)
    }
    fn write_cp15(&mut self, op: u32, value: u32) -> bool {
        self.bus.write_cp15(op, value)
    }
}

/// LDM, STM and their Thumb forms leave everything the same, the time and the next fetch
/// included, whether their words are moved at once or one by one, whatever the caches and the
/// TCMs are up to.
#[test]
fn lists_moved_at_once_are_the_same_as_word_by_word() {
    let mut seed = 1_u32;
    let mut random = move |below: u32| {
        seed = seed.wrapping_mul(0x0019_660D).wrapping_add(0x3C6E_F35F);
        (seed >> 8) % below
    };
    let mut pair = [console([&[]; 2]), console([&[]; 2])];
    // Shared WRAM is the ARM9's.
    pair.iter_mut().for_each(|nds| nds.system.wram_control = 0);
    let mut given = [[0; 2]; 2];
    for step in 0..60_000 {
        if step % 100 == 0 {
            // Main memory in halves, each cached and buffered or not, below the TCMs' places.
            let control = 0x5_0079 | random(2) << 2 | random(2) << 12 | random(4) << 17;
            for (op, value) in [
                (6 << 16, 0x0200_002B),
                (6 << 16 | 1, 0x0210_0027),
                (2 << 16, random(4)),
                (2 << 16 | 1 << 5, random(4)),
                (3 << 16, random(4)),
                (9 << 16 | 1, [0x027C_000A, 0x0080_000A, 0x0200_0000][random(3) as usize]),
                (9 << 16 | 1 | 1 << 5, [0x20, 0x0C][random(2) as usize]),
                (1 << 16, control | random(2) << 19),
            ] {
                pair.iter_mut().for_each(|nds| _ = nds.system.cp15.write(op, value));
            }
        }
        let cpu = random(2) as usize;
        let thumb = random(2) != 0;
        // A list, then two instructions that show when it ended and how the next is fetched.
        let list = random(0x1_0000) & if random(4) == 0 { !0 } else { 0x7FFF };
        let base = random(13);
        let code = if thumb {
            let ops = [0xB400, 0xBC00, 0xC000 | (base & 7) << 8, 0xC800 | (base & 7) << 8];
            let kind = random(4) as usize;
            let list = list & if kind < 2 { 0x1FF } else { 0xFF };
            // Either half of a word.
            let ahead = random(2);
            let op = ops[kind] | list;
            [if ahead != 0 { 0x3201 | op << 16 } else { op | 0x3201 << 16 }, 0x3201_3201]
        } else {
            [0xE800_0000 | random(32) << 20 | base << 16 | list, 0xE282_2001]
        };
        let at = [[0x0204_0000, 0x0300_4000], [0x0238_0000, 0x0380_8000]][cpu];
        let at = at[random(2) as usize] + random(8) * 4;
        let places = [
            0x0200_0000,
            0x0210_0000,
            0x027C_0000,
            0x0080_0000,
            0x0000_8000,
            0x0300_0000,
            0x037F_FFC0,
            0x0380_4000,
        ];
        let place = places[random(places.len() as u32) as usize] + random(0x200);
        let registers: [u32; 13] = std::array::from_fn(|_| random(!0));
        let results = [0, 1].map(|n| {
            let Nds { arm9, arm7, system, .. } = &mut pair[n];
            let arm = if cpu == ARM9 { arm9 } else { arm7 };
            for (n, op) in code.into_iter().enumerate() {
                if cpu == ARM9 {
                    system.write9(at + n as u32 * 4, op);
                } else {
                    system.write7(at + n as u32 * 4, op);
                }
            }
            arm.set_cpsr(Mode::System as u32 | if thumb { T } else { 0 });
            arm.r[..13].copy_from_slice(&registers);
            arm.r[base as usize & if thumb { 7 } else { 15 }] = place;
            arm.r[13] = place;
            arm.r[14] = at;
            arm.r[15] = at;
            let at_once = n == 1;
            macro_rules! run {
                ($bus:expr) => {{
                    let mut bus = Lists { bus: $bus, at_once, given: 0 };
                    arm.flush(&mut bus);
                    (0..3).for_each(|_| arm.step(&mut bus));
                    bus.given
                }};
            }
            let times = if cpu == ARM9 { run!(Bus9(system)) } else { run!(Bus7(system)) };
            given[cpu][thumb as usize] += times;
            (arm.clone(), system.now, system.buffer_done, system.fetched_from)
        });
        assert_eq!(results[0], results[1], "step {step}: {code:08X?} at {at:08X}, {place:08X}");
    }
    assert!(given.as_flattened().iter().all(|&times| times > 500), "{given:?}");
    let states = pair.map(|nds| {
        let mut state = Vec::new();
        nds.save_state(&mut state);
        state
    });
    assert!(states[0] == states[1]);
}

#[test]
fn the_microphone_hears_the_frames_sound_through_its_amplifier() {
    let mut nds = console([&[], &[]]);
    let hear = |nds: &mut Nds| {
        spi(nds, 0x8A01, 0xE4);
        let high = spi(nds, 0x8A01, 0) as u16;
        let low = spi(nds, 0x8201, 0) as u16;
        (high << 8 | low) >> 3 & 0xFFF
    };
    let amplifier = |nds: &mut Nds, register: u8, value: u8| {
        spi(nds, 0x8800, register);
        spi(nds, 0x8000, value);
    };
    nds.play(Keys::default(), None);
    // Off after power-up.
    nds.hear(&[0x4000]);
    nds.system.spi.microphone.since = nds.system.now[ARM7];
    assert_eq!(hear(&mut nds), 0x800);
    amplifier(&mut nds, 2, 1);
    for (gain, level) in [(0, 0xA00), (1, 0xC00), (2, 0xFFF), (3, 0xFFF)] {
        amplifier(&mut nds, 3, gain);
        assert_eq!(hear(&mut nds), level);
    }

    // The first half of the frame, then the second.
    amplifier(&mut nds, 3, 1);
    nds.hear(&[0x2000, -0x2000]);
    let half = LINES as u64 * LINE / 2;
    let begun = nds.system.now[ARM7];
    nds.system.spi.microphone.since = begun;
    assert_eq!(hear(&mut nds), 0xA00);
    while nds.system.now[ARM7] < begun + half {
        nds.turn(crate::system::NEVER);
    }
    assert_eq!(hear(&mut nds), 0x600);
    // Nothing more once the frame is over.
    nds.play(Keys::default(), None);
    assert_eq!(hear(&mut nds), 0x800);
}

#[test]
fn opening_the_lid_wakes_a_sleeping_arm7() {
    // strb r1, [r0] sleeps; then a count.
    let code = [0xE5C0_1000, 0xE282_2001, 0xE583_2000];
    let mut nds = with(ARM7, &code, &[0x0400_0301, 0xC0, 0, DATA]);
    nds.system.write7(0x0400_0210, irq::LID);
    let lid = |nds: &mut Nds| nds.system.read7::<u16>(0x0400_0136) >> 7 & 1;
    let run = |nds: &mut Nds| {
        nds.play(Keys::default(), None);
        nds.system.read7::<u32>(DATA)
    };
    assert_eq!(lid(&mut nds), 0);
    nds.set_lid(true);
    assert_eq!((lid(&mut nds), run(&mut nds)), (1, 0));
    let mut asleep = Vec::new();
    nds.save_state(&mut asleep);
    nds.set_lid(false);
    assert_eq!((lid(&mut nds), run(&mut nds)), (0, 1));
    // The lid is open when the state comes back, so the game is not left asleep.
    nds.load_state(&asleep).unwrap();
    assert_eq!((lid(&mut nds), run(&mut nds)), (0, 1));
    // Under a closed lid it sleeps on.
    nds.set_lid(true);
    nds.load_state(&asleep).unwrap();
    assert_eq!((lid(&mut nds), run(&mut nds)), (1, 0));
}

#[test]
fn a_program_hears_the_whole_frames_sound() {
    // Reads the microphone over and over into memory:
    // the command, its answer's high byte, its low byte; then strh to [r3], #2.
    let send = |value: u32| [0xE3A0_1000 | value, 0xE1C0_10B2, 0xE1D0_10B0, 0xE311_0080, 0x1AFF_FFFC];
    let mut code = vec![0xE1C0_50B0];
    code.extend(send(0xE4));
    code.extend(send(0));
    // ldrb r6, [r0, #2]; strh r7, [r0]
    code.extend([0xE5D0_6002, 0xE1C0_70B0]);
    code.extend(send(0));
    // ldrb r1, [r0, #2]; orr r6, r1, r6, lsl #8; strh r6, [r3], #2; b to the start
    code.extend([0xE5D0_1002, 0xE181_6406, 0xE0C3_60B2]);
    code.push(0xEA00_0000 | (-(code.len() as i32) - 2) as u32 & 0xFF_FFFF);
    let mut nds = with(ARM7, &code, &[0x0400_01C0, 0, 0, OUT, 0, 0x8A01, 0, 0x8201]);
    for (byte, control) in [(2, 0x8800), (1, 0x8000), (3, 0x8800), (1, 0x8000)] {
        spi(&mut nds, control, byte);
    }
    nds.play(Keys::default(), None);
    let from = nds.arm7.r[3];
    nds.hear(&[0x2000, 0x4000, -0x2000]);
    nds.play(Keys::default(), None);
    let to = nds.arm7.r[3];
    let mut heard: Vec<u16> =
        (from..to).step_by(2).map(|at| nds.system.read7::<u16>(at) >> 3 & 0xFFF).collect();
    // The reading in hand when the frame began may be from before.
    heard.remove(0);
    let share = |level: u16| heard.iter().filter(|&&n| n == level).count() * 100 / heard.len();
    assert_eq!([share(0xA00), share(0xC00), share(0x600)].map(|n| (32..=34).contains(&n)), [true; 3]);
    assert!(heard.is_sorted_by_key(|&n| [0xA00, 0xC00, 0x600].iter().position(|&l| l == n)));
}
