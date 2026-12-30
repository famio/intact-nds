//! The stand-in BIOSes, function by function: what games see of them, against models in Rust.

use intact_arm::bus::{Access, Bus};
use intact_arm::cpu::{C, Cpu, F, I, Mode, N, T};

use crate::bus7::Bus7;
use crate::bus9::Bus9;
use crate::firmware::crc16;
use crate::reuse_tests::Random;
use crate::system::{ARM7, ARM9, irq};
use crate::tests::{DATA, OUT, call, console, finish, result, with};
use crate::{Nds, bios};

const IO: u32 = 0x0400_0000;
const BOTH: [usize; 2] = [ARM9, ARM7];
/// Where functions that are Rust closures seem to be, a word each.
const HOOKS: u32 = 0x0220_0000;
const CALLER: u32 = 0x0220_1000;
const COUNTS: u32 = 0x0220_2000;
const HANDLER: u32 = 0x0220_3000;
const CALLS: u32 = 0x0220_4000;
const WORK: u32 = 0x0220_5000;
/// Where the wait flags are, with the pointer to the interrupt handler after them.
const FLAGS: [u32; 2] = [0x0080_3FF8, 0x0380_FFF8];
const DEBUG_TOP: [u32; 2] = [0x027F_FD9C, 0x0380_FFDC];
const VECTORS: [u32; 2] = [0xFFFF_0000, 0];
const UNUSED: [&[u32]; 2] = [
    &[1, 2, 7, 8, 0xA, 0x17, 0x19, 0x1A, 0x1B, 0x1C, 0x1D, 0x1E],
    &[1, 2, 0xA, 0x16, 0x17, 0x18, 0x19, 0x1E],
];

/// Counts itself in and out, and calls Div with interrupts let in, as a game's handler may: it
/// adds 1000 / 7 to the third count, and leaves rubbish where it can.
const NESTING_HANDLER: [u32; 29] = [
    0xE92D_4010, // PUSH {r4, lr}
    0xE14F_4000, // MRS r4, SPSR
    0xE52D_4004, // PUSH {r4}
    0xE59F_405C, // LDR r4, the last word
    0xE594_0000, // LDR r0, [r4]
    0xE280_0001, // ADD r0, r0, #1
    0xE584_0000, // STR r0, [r4]
    0xE594_0004, // LDR r0, [r4, #4]
    0xE280_0001, // ADD r0, r0, #1
    0xE584_0004, // STR r0, [r4, #4]
    0xE321_F01F, // MSR CPSR_c, #0x1F
    0xE92D_4010, // PUSH {r4, lr}
    0xE3A0_0FFA, // MOV r0, #1000
    0xE3A0_1007, // MOV r1, #7
    0xEF09_0000, // SWI 9
    0xE3E0_3000, // MVN r3, #0
    0xE3E0_C000, // MVN r12, #0
    0xE8BD_4010, // POP {r4, lr}
    0xE321_F092, // MSR CPSR_c, #0x92
    0xE594_2008, // LDR r2, [r4, #8]
    0xE082_2000, // ADD r2, r2, r0
    0xE584_2008, // STR r2, [r4, #8]
    0xE594_0000, // LDR r0, [r4]
    0xE240_0001, // SUB r0, r0, #1
    0xE584_0000, // STR r0, [r4]
    0xE49D_4004, // POP {r4}
    0xE16F_F004, // MSR SPSR, r4
    0xE8BD_8010, // POP {r4, pc}
    COUNTS,
];

/// A CPU alone, an instruction at a time.
struct Bench {
    nds: Nds,
    cpu: usize,
    /// The caller's state, and that of the closures that are called.
    thumb: bool,
    /// Has an interrupt come after so many instructions that let one in, again and again, and
    /// others while its handler runs; 0 for never.
    every: u64,
    /// How many there were outside the handler, and in it.
    open: [u64; 2],
    steps: u64,
    /// How far down the last call took the caller's stack.
    depth: u32,
}

type Hook<'a> = &'a mut dyn FnMut(&mut Bench, u32) -> u32;

fn no_hook(_: &mut Bench, which: u32) -> u32 {
    panic!("called function {which}");
}

impl Bench {
    fn new(cpu: usize) -> Self {
        let nds = with(cpu, &[], &[]);
        Self { nds, cpu, thumb: false, every: 0, open: [0; 2], steps: 0, depth: 0 }
    }

    fn arm(&mut self) -> &mut Cpu {
        if self.cpu == ARM9 { &mut self.nds.arm9 } else { &mut self.nds.arm7 }
    }

    /// Does something to the CPU that needs its bus.
    fn drive(&mut self, act: impl Fn(&mut Cpu, &mut dyn Driven)) {
        if self.cpu == ARM9 {
            act(&mut self.nds.arm9, &mut Bus9(&mut self.nds.system));
        } else {
            act(&mut self.nds.arm7, &mut Bus7(&mut self.nds.system));
        }
    }

    fn read(&mut self, at: u32) -> u32 {
        if self.cpu == ARM9 {
            Bus9(&mut self.nds.system).read32(at, Access::NONSEQ)
        } else {
            Bus7(&mut self.nds.system).read32(at, Access::NONSEQ)
        }
    }

    fn write(&mut self, at: u32, value: u32) {
        if self.cpu == ARM9 {
            Bus9(&mut self.nds.system).write32(at, value, Access::NONSEQ);
        } else {
            Bus7(&mut self.nds.system).write32(at, value, Access::NONSEQ);
        }
    }

    fn put(&mut self, at: u32, bytes: &[u8]) {
        for (n, &byte) in bytes.iter().enumerate() {
            self.nds.system.write9(at + n as u32, byte);
        }
    }

    fn get(&mut self, at: u32, length: usize) -> Vec<u8> {
        (0..length).map(|n| self.nds.system.read9(at + n as u32)).collect()
    }

    /// Another mode's sp and lr, and its SPSR.
    fn banked(&mut self, mode: Mode) -> [u32; 3] {
        let arm = self.arm();
        let cpsr = arm.cpsr;
        arm.set_cpsr(mode as u32 | I);
        let banked = [arm.r[13], arm.r[14], arm.spsr()];
        arm.set_cpsr(cpsr);
        banked
    }

    fn jump(&mut self, to: u32) {
        let arm = self.arm();
        arm.set_cpsr(arm.cpsr & !T | if to & 1 != 0 { T } else { 0 });
        arm.r[15] = to & !1;
        self.drive(|arm, bus| bus.flush(arm));
    }

    /// The address of the next instruction.
    fn pc(&mut self) -> u32 {
        let arm = self.arm();
        arm.r[15] - if arm.thumb() { 4 } else { 8 }
    }

    /// One of the closures' addresses, in the caller's state.
    fn hook(&self, which: u32) -> u32 {
        HOOKS + which * 4 + self.thumb as u32
    }

    /// Runs one instruction, or the closure that is called there.
    fn step(&mut self, hook: Hook) {
        let pc = self.pc();
        if pc & !0xFFF == HOOKS {
            assert_eq!(self.arm().thumb(), self.thumb);
            let value = hook(self, (pc - HOOKS) / 4);
            // What a function may leave.
            let arm = self.arm();
            arm.r[..4].copy_from_slice(&[value, 0xBAD1, 0xBAD2, 0xBAD3]);
            arm.r[12] = 0xBAD4;
            let back = arm.r[14];
            self.jump(back);
            return;
        }
        self.steps += 1;
        if self.every != 0 && self.arm().cpsr & I == 0 {
            // Only two within each other.
            let within = self.read(COUNTS) as usize;
            if within < 2 {
                self.open[within] += 1;
                if self.open[within] % [self.every, 37][within] == 0 {
                    self.drive(|arm, bus| bus.interrupt(arm));
                }
            }
        }
        self.drive(|arm, bus| bus.step(arm));
    }

    /// Runs until the CPU gets to an address in the caller's state.
    fn run_to(&mut self, end: u32, hook: Hook) {
        let top = self.arm().user_sp();
        self.depth = 0;
        for _ in 0..10_000_000 {
            if self.pc() == end {
                return;
            }
            self.step(hook);
            self.depth = self.depth.max(top.wrapping_sub(self.arm().user_sp()));
        }
        panic!("never came to {end:x}, but is at {:x}", self.arm().r[15]);
    }

    /// Sets the CPU up to call a function, with a number of its own in each register that isn't
    /// given.
    fn prepare(&mut self, number: u32, registers: &[u32]) -> [u32; 15] {
        if self.thumb {
            self.nds.system.write9::<u16>(CALLER, 0xDF00 | number as u16);
        } else {
            self.nds.system.write9::<u32>(CALLER, 0xEF00_0000 | number << 16);
        }
        let arm = self.arm();
        let sp = arm.r[13];
        for n in 0..15 {
            arm.r[n] = registers.get(n).copied().unwrap_or(0xC0DE_0000 + n as u32 * 0x111);
        }
        arm.r[13] = sp;
        let before = arm.r[..15].try_into().unwrap();
        self.jump(CALLER + self.thumb as u32);
        self.steps = 0;
        before
    }

    /// Calls a function and checks that it keeps what every one does.
    fn call_with(&mut self, number: u32, registers: &[u32], hook: Hook) -> [u32; 4] {
        let supervisor = self.banked(Mode::Supervisor)[0];
        let before = self.prepare(number, registers);
        let cpsr = self.arm().cpsr;
        self.run_to(CALLER + if self.thumb { 2 } else { 4 }, hook);
        let arm = self.arm();
        assert_eq!(arm.cpsr, cpsr, "function {number:x}");
        assert_eq!(arm.r[2], before[2], "function {number:x}");
        assert_eq!(arm.r[4..15], before[4..15], "function {number:x}");
        let result = arm.r[..4].try_into().unwrap();
        assert_eq!(self.banked(Mode::Supervisor)[0], supervisor);
        assert!(self.depth <= 150, "{} bytes of stack in {number:x}", self.depth);
        result
    }

    fn call(&mut self, number: u32, registers: &[u32]) -> [u32; 4] {
        let result = self.call_with(number, registers, &mut no_hook);
        assert!(self.depth < 100, "{} bytes of stack in {number:x}", self.depth);
        result
    }

    /// Has interrupts come all the time.
    fn interrupt_every(&mut self, every: u64) {
        for (n, op) in NESTING_HANDLER.into_iter().enumerate() {
            self.nds.system.write9::<u32>(HANDLER + n as u32 * 4, op);
        }
        let handler = FLAGS[self.cpu] + 4;
        self.write(handler, HANDLER);
        // The usual stacks have no room for a handler within another's SWI.
        for (mode, stack) in [(Mode::Supervisor, WORK + 0x1000), (Mode::Irq, WORK + 0x2000)] {
            let arm = self.arm();
            let cpsr = arm.cpsr;
            arm.set_cpsr(mode as u32 | I);
            arm.r[13] = stack;
            arm.set_cpsr(cpsr);
        }
        self.every = every;
    }

    /// Checks that all interrupts were handled to the end; how many there were.
    fn interrupts(&mut self) -> u32 {
        let [within, count, sum] = [0, 4, 8].map(|n| self.read(COUNTS + n));
        assert_eq!((within, sum), (0, count * (1000 / 7)));
        count
    }
}

/// What a bench does with either CPU's bus.
trait Driven {
    fn flush(&mut self, arm: &mut Cpu);
    fn step(&mut self, arm: &mut Cpu);
    fn interrupt(&mut self, arm: &mut Cpu);
    fn fast_interrupt(&mut self, arm: &mut Cpu);
}

impl<B: Bus> Driven for B {
    fn flush(&mut self, arm: &mut Cpu) {
        arm.flush(self);
    }
    fn step(&mut self, arm: &mut Cpu) {
        arm.step(self);
    }
    fn interrupt(&mut self, arm: &mut Cpu) {
        assert!(arm.interrupt(self));
    }
    fn fast_interrupt(&mut self, arm: &mut Cpu) {
        assert!(arm.fast_interrupt(self));
    }
}

/// Each CPU with callers in ARM and in Thumb code.
fn benches() -> impl Iterator<Item = Bench> {
    BOTH.into_iter().flat_map(|cpu| [false, true].map(|thumb| Bench { thumb, ..Bench::new(cpu) }))
}

fn noise(random: &mut Random, length: usize) -> Vec<u8> {
    (0..length).map(|_| random.below(256) as u8).collect()
}

#[test]
fn bios_images_are_as_long_as_they_may_be() {
    assert!(bios::arm9().len() <= 0x1000);
    assert!(bios::arm7().len() <= 0x4000);
}

// ---- Exceptions

#[test]
fn bios_ignores_numbers_past_the_last() {
    for mut bench in benches() {
        for number in 0x20..0x100 {
            let registers = [1, 2, 3, 4];
            assert_eq!(bench.call(number, &registers), registers);
            assert_eq!(bench.depth, 0);
        }
    }
}

#[test]
fn bios_keeps_the_callers_flags_and_mode() {
    for mut bench in benches() {
        for flags in 0..16 {
            for mask in [0, I] {
                let thumb = if bench.thumb { T } else { 0 };
                bench.arm().set_cpsr(flags << 28 | mask | F | thumb | Mode::System as u32);
                assert_eq!(bench.call(0x09, &[100, 7])[..2], [14, 2]);
            }
        }
    }
    // From user mode, and from an interrupt's, whose own stack stays out of it.
    for mut bench in benches() {
        bench.arm().set_cpsr(Mode::User as u32);
        assert_eq!(bench.call(0x09, &[100, 7])[..2], [14, 2]);
        bench.arm().set_cpsr(Mode::Irq as u32 | I);
        let before = bench.prepare(0x09, &[100, 7]);
        let end = CALLER + if bench.thumb { 2 } else { 4 };
        bench.run_to(end, &mut no_hook);
        let arm = bench.arm();
        assert_eq!(arm.r[..2], [14, 2]);
        assert_eq!(arm.r[4..15], before[4..15]);
        assert_eq!(arm.mode(), Mode::Irq as u32);
    }
}

#[test]
fn bios_leaves_four_words_for_an_swi() {
    for mut bench in benches() {
        for mask in [0, I] {
            let calls = [bench.hook(0), 0, 0, 0, 0];
            for (n, function) in calls.into_iter().enumerate() {
                bench.write(CALLS + n as u32 * 4, function);
            }
            let thumb = if bench.thumb { T } else { 0 };
            let cpsr = C | mask | F | thumb | Mode::System as u32;
            bench.arm().set_cpsr(cpsr);
            let sp = bench.banked(Mode::Supervisor)[0];
            let back = CALLER + if bench.thumb { 2 } else { 4 };
            let mut looked = false;
            bench.call_with(0x12, &[DATA, OUT, WORK, CALLS], &mut |bench, _| {
                let frame = bench.banked(Mode::Supervisor)[0];
                assert_eq!(frame, sp - 16);
                let words = [0, 4, 8, 12].map(|n| bench.read(frame + n));
                assert_eq!(words, [cpsr, 0xC0DE_0BBB, 0xC0DE_0CCC, back]);
                // In system mode, FIQs let in, and interrupts if the caller had them so.
                assert_eq!(bench.arm().cpsr & 0xDF, Mode::System as u32 | mask);
                looked = true;
                0
            });
            assert!(looked);
        }
    }
}

#[test]
fn bios_calls_the_interrupt_handler() {
    for mut bench in benches() {
        // The ARM7's handler is always ARM code.
        let caller = bench.thumb;
        if bench.cpu == ARM7 {
            bench.thumb = false;
        }
        // The ARM9's DTCM may be elsewhere.
        let mut end = FLAGS[bench.cpu] + 8;
        if bench.cpu == ARM9 && caller {
            Bus9(&mut bench.nds.system).write_cp15(0xEE09_0F11, 0x0300_000A);
            end = 0x0300_4000;
        }
        let stack = if bench.cpu == ARM9 { end - 0x60 } else { 0x0380_FF80 };
        bench.arm().set_cpsr(Mode::Irq as u32 | I);
        bench.arm().r[13] = stack;
        bench.arm().set_cpsr(Mode::System as u32);
        let handler = bench.hook(3);
        bench.write(end - 4, handler);
        for n in 0..15 {
            bench.arm().r[n] = 0xACE0_0000 + n as u32;
        }
        let before = bench.arm().r;
        bench.jump(CALLER + caller as u32);
        bench.arm().cpsr |= N | C;
        let cpsr = bench.arm().cpsr;
        bench.drive(|arm, bus| bus.interrupt(arm));
        let mut called = 0;
        while bench.arm().mode() == Mode::Irq as u32 {
            bench.step(&mut |bench, which| {
                assert_eq!(which, 3);
                called += 1;
                let r = bench.arm().r;
                assert_eq!(r[0], if bench.cpu == ARM9 { end } else { IO });
                assert_eq!(r[4..12], before[4..12]);
                assert_eq!(r[13], stack - 24);
                assert_eq!(bench.arm().cpsr & 0x9F, Mode::Irq as u32 | I);
                let frame: Vec<u32> = (0..6).map(|n| bench.read(r[13] + n * 4)).collect();
                assert_eq!(frame[..4], before[..4]);
                assert_eq!(frame[4..], [before[12], CALLER + 4]);
                0
            });
        }
        assert_eq!(called, 1);
        assert_eq!(bench.arm().cpsr, cpsr);
        assert_eq!(bench.arm().r[..15], before[..15]);
        assert_eq!(bench.pc(), CALLER);
        assert_eq!(bench.banked(Mode::Irq)[0], stack);
    }
}

#[test]
fn bios_calls_the_debug_handler() {
    for mut bench in benches() {
        let top = DEBUG_TOP[bench.cpu];
        let handler = bench.hook(1);
        bench.write(top, handler);
        let base = VECTORS[bench.cpu];
        for (vector, mode) in [
            (0x00, Mode::Supervisor),
            (0x04, Mode::Undefined),
            (0x0C, Mode::Abort),
            (0x10, Mode::Abort),
            (0x14, Mode::Supervisor),
            (0x1C, Mode::Fiq),
        ] {
            let state = if bench.thumb { T } else { 0 };
            let spsr = Mode::System as u32 | N | state;
            bench.arm().set_cpsr(mode as u32 | I);
            bench.arm().set_spsr(spsr);
            for n in 0..15 {
                bench.arm().r[n] = 0xDEB0_0000 + n as u32;
            }
            bench.arm().r[14] = CALLER + 4;
            let before = bench.arm().r;
            bench.jump(base + vector);
            let mut called = 0;
            while bench.arm().mode() == mode as u32 {
                bench.step(&mut |bench, which| {
                    assert_eq!(which, 1);
                    called += 1;
                    let r = bench.arm().r;
                    assert_eq!(r[..12], before[..12]);
                    assert_eq!(r[13], top + 1 - 12);
                    let frame = [0, 4, 8].map(|n| bench.read((r[13] & !3) + n));
                    assert_eq!(frame, [spsr, before[12], CALLER + 4]);
                    // The handler may have it go on elsewhere.
                    bench.write(top - 4, CALLER + 0x24);
                    r[0]
                });
            }
            assert_eq!(called, 1);
            assert_eq!(bench.pc(), CALLER + 0x20);
            assert_eq!(bench.arm().cpsr, spsr);
            bench.arm().set_cpsr(mode as u32 | I);
            assert_eq!(bench.arm().r[12..15], [before[12], top + 1, CALLER + 0x24]);
        }
    }
}

#[test]
fn bios_takes_exceptions_to_the_debug_handler() {
    // An undefined instruction, whose handler steps over it: real code, ARM and Thumb, that
    // changes lr on the stack.
    for (cpu, handler) in [
        // LDR r1, [sp, #7]; ADD r1, r1, #4; STR r1, [sp, #7]; BX lr: with sp a byte on, at lr.
        (ARM9, [0xE59D_1007, 0xE281_1004, 0xE58D_1007, 0xE12F_FF1E]),
        (ARM7, [0xE59D_1007, 0xE281_1004, 0xE58D_1007, 0xE12F_FF1E]),
        // PUSH {lr}; LDR r1, [r0]; ADDS r1, #4; STR r1, [r0]; POP {pc}, with r0 = where lr is.
        (ARM9, [0x6801_B500, 0x6001_3104, 0x0000_BD00, 0]),
        (ARM7, [0x6801_B500, 0x6001_3104, 0x0000_BD00, 0]),
    ] {
        let mut bench = Bench::new(cpu);
        let thumb = handler[3] == 0;
        for (n, op) in handler.into_iter().enumerate() {
            bench.write(HANDLER + n as u32 * 4, op);
        }
        let top = DEBUG_TOP[cpu];
        bench.write(top, HANDLER + thumb as u32);
        for (n, op) in [0xE7F0_00F0, 0xE3A0_4005].into_iter().enumerate() {
            bench.write(CALLER + n as u32 * 4, op);
        }
        bench.arm().r[0] = top - 4;
        bench.jump(CALLER);
        bench.run_to(CALLER + 8, &mut no_hook);
        assert_eq!(bench.arm().r[4], 5);
        assert_eq!(bench.arm().mode(), Mode::System as u32);
    }
    // FIQs, which nothing on the console makes.
    for mut bench in benches() {
        let handler = bench.hook(0);
        bench.write(DEBUG_TOP[bench.cpu], handler);
        bench.jump(CALLER);
        let cpsr = bench.arm().cpsr;
        bench.drive(|arm, bus| bus.fast_interrupt(arm));
        let mut called = 0;
        bench.run_to(CALLER, &mut |_, _| {
            called += 1;
            0
        });
        assert_eq!((called, bench.arm().cpsr), (1, cpsr));
    }
}

#[test]
fn bios_stays_put_without_a_debug_handler() {
    for mut bench in benches() {
        bench.write(DEBUG_TOP[bench.cpu], 0);
        bench.jump(VECTORS[bench.cpu] + 0x0C);
        for _ in 0..100 {
            bench.step(&mut no_hook);
        }
        let pc = bench.pc();
        assert_eq!(pc & !0xFFFF, VECTORS[bench.cpu]);
        for _ in 0..10 {
            bench.step(&mut no_hook);
            assert_eq!(bench.pc(), pc);
        }
    }
}

#[test]
fn bios_resets_at_unused_numbers() {
    for mut bench in benches() {
        let top = DEBUG_TOP[bench.cpu];
        let handler = bench.hook(0);
        for &number in UNUSED[bench.cpu] {
            bench.write(top, handler);
            let sp = bench.arm().r[13];
            let before = bench.prepare(number, &[]);
            let mut called = false;
            while !called {
                bench.step(&mut |bench, _| {
                    let arm = bench.arm();
                    assert_eq!(arm.mode(), Mode::System as u32);
                    assert_eq!(arm.r[..12], before[..12]);
                    assert_eq!(arm.r[13], top + 1 - 12);
                    assert_eq!(bench.read(top - 4), before[14]);
                    called = true;
                    0
                });
            }
            bench.arm().r[13] = sp;
            // As the four words that nobody takes back would fill the stack.
            let system = bench.arm().cpsr;
            bench.arm().set_cpsr(Mode::Supervisor as u32 | I);
            bench.arm().r[13] += 16;
            bench.arm().set_cpsr(system);
        }
    }
}

#[test]
fn bios_functions_go_on_through_interrupts() {
    for mut bench in benches() {
        let mut random = Random(0x1DEA);
        let data = noise(&mut random, 0x400);
        bench.put(DATA, &data);
        for every in [2, 3, 7, 40, 111] {
            bench.interrupt_every(every);
            for _ in 0..8 {
                let [a, b] = [random.below(!0), random.below(0x1000) + 1];
                let expected = (a as i32 / b as i32, a as i32 % b as i32);
                let r = bench.call_with(0x09, &[a, b], &mut no_hook);
                assert_eq!((r[0] as i32, r[1] as i32), expected);
                let r = bench.call_with(0x0D, &[a], &mut no_hook);
                assert_eq!(r[0], a.isqrt());
            }
            let r = bench.call_with(0x0E, &[0xFFFF, DATA, 0xF1], &mut no_hook);
            assert_eq!(r[0], crc16(0xFFFF, &data[..0xF1]) as u32);
            bench.put(OUT, &[0; 0x400]);
            bench.call_with(0x0C, &[DATA, OUT, 0xFF], &mut no_hook);
            assert_eq!(bench.get(OUT, 0x400), [&data[..0x3FC], &[0; 4]].concat());
            let (packed, plain) = lz77(&mut random, 200, 1);
            bench.put(WORK, &packed);
            bench.call_with(0x11, &[WORK, OUT], &mut no_hook);
            assert_eq!(bench.get(OUT, 200), plain);
        }
        assert!(bench.interrupts() > 1000);
        // None comes where the caller masks them.
        let count = bench.interrupts();
        bench.arm().cpsr |= I;
        bench.call(0x0D, &[1 << 30]);
        assert_eq!(bench.interrupts(), count);
    }
}

// ---- The reset and the waits

#[test]
fn bios_resets_the_cpu() {
    for mut bench in benches() {
        let cpu = bench.cpu;
        let back = if cpu == ARM9 { 0x027F_FE24 } else { 0x027F_FE34 };
        bench.write(back, CALLER + 0x100 + bench.thumb as u32);
        let mut end = 0x0381_0000;
        if cpu == ARM9 {
            // The DTCM at another place, which the stacks' pointers don't follow.
            Bus9(&mut bench.nds.system).write_cp15(0xEE09_0F11, 0x02F0_000A);
            Bus9(&mut bench.nds.system).write_cp15(0xEE01_0F10, 0x5_307D);
            end = 0x02F0_4000;
            let cp15 = &mut bench.nds.system.cp15;
            for line in (DATA..DATA + 0x400).step_by(32) {
                cp15.code.fill(line);
                cp15.data.fill(line);
                assert!(cp15.code.has(line) && cp15.data.has(line));
            }
        }
        for at in (end - 0x300..end).step_by(4) {
            bench.write(at, !0);
        }
        for mode in [Mode::Supervisor, Mode::Irq] {
            bench.arm().set_cpsr(mode as u32 | I);
            bench.arm().r[13] = OUT;
            bench.arm().r[14] = 5;
            bench.arm().set_spsr(6);
        }
        bench.arm().set_cpsr(Mode::System as u32 | N | F);
        bench.nds.system.irq[cpu].master = true;
        bench.arm().r[13] = OUT + 0x100;
        bench.prepare(0, &[]);
        bench.run_to(CALLER + 0x100, &mut no_hook);
        let thumb = bench.thumb;
        let arm = bench.arm();
        assert_eq!(arm.r[..13], [0; 13]);
        assert_eq!(arm.r[14], CALLER + 0x100 + thumb as u32);
        assert_eq!(arm.cpsr & 0xFF, if thumb { 0x7F } else { 0x5F });
        let stacks: [u32; 3] = if cpu == ARM9 {
            [0x0080_3FC0, 0x0080_3FA0, 0x0080_3EC0]
        } else {
            [0x0380_FFDC, 0x0380_FFB0, 0x0380_FF00]
        };
        assert_eq!(bench.arm().r[13], stacks[2]);
        assert_eq!(bench.banked(Mode::Supervisor), [stacks[0], 0, 0]);
        assert_eq!(bench.banked(Mode::Irq), [stacks[1], 0, 0]);
        assert!(!bench.nds.system.irq[cpu].master);
        for at in (end - 0x300..end).step_by(4) {
            assert_eq!(bench.read(at), if at < end - 0x200 { !0 } else { 0 }, "{at:x}");
        }
        if cpu == ARM9 {
            let cp15 = &mut bench.nds.system.cp15;
            assert_eq!(cp15.control, 0x1_2078);
            for line in (DATA..DATA + 0x400).step_by(32) {
                assert!(!cp15.code.has(line) && !cp15.data.has(line));
            }
        }
    }
}

#[test]
fn bios_waits_by_the_turn() {
    for mut bench in benches() {
        let mut time = |turns: u32| {
            bench.call(0x03, &[turns]);
            bench.prepare(0x03, &[turns]);
            let before = bench.nds.system.now[bench.cpu];
            bench.run_to(CALLER + if bench.thumb { 2 } else { 4 }, &mut no_hook);
            (bench.steps, bench.nds.system.now[bench.cpu] - before)
        };
        let [none, one, many] = [0, 1, 1001].map(&mut time);
        assert_eq!(none, one);
        assert_eq!(time(0x8000_0001), one);
        assert_eq!(many.0 - one.0, 2000);
        // GBATEK: a millisecond is 0x20BA turns on the ARM7, 4 cycles each.
        if bench.cpu == ARM7 {
            assert_eq!(many.1 - one.1, 1000 * 8);
        }
        // Both instructions come in one of the ARM9's fetches only from a word's start.
        bench.prepare(0x03, &[5]);
        while !bench.arm().thumb() || bench.pc() >> 12 == CALLER >> 12 {
            bench.step(&mut no_hook);
        }
        assert_eq!(bench.pc() % 4, 0);
    }
}

#[test]
fn bios_halts() {
    for mut bench in benches() {
        let cpu = bench.cpu;
        let numbers: &[u32] = if cpu == ARM9 { &[6] } else { &[6, 7, 0x1F] };
        for &number in numbers {
            let registers = [1, 2, 0x1280, 4];
            bench.nds.system.halted[cpu] = false;
            let after = bench.call(number, &registers);
            assert!(bench.nds.system.halted[cpu], "function {number:x}");
            assert_eq!(after, registers);
        }
        if cpu == ARM7 {
            // Only the low byte is written, and only its top bits halt.
            bench.nds.system.halted[cpu] = false;
            bench.call(0x1F, &[1, 2, 0x8000]);
            assert!(!bench.nds.system.halted[cpu]);
        }
    }
}

/// Calls one of the two waits. Each halt ends with the next of `woken` in the flags, as a handler
/// leaves them; the flags left at the end.
fn wait(bench: &mut Bench, number: u32, registers: &[u32], old: u32, woken: &[u32]) -> u32 {
    let cpu = bench.cpu;
    let flags = FLAGS[cpu];
    bench.write(flags, old);
    bench.nds.system.irq[cpu].master = false;
    bench.nds.system.halted[cpu] = false;
    let before = bench.prepare(number, registers);
    let mut woken = woken.iter();
    let mut last = old;
    let end = CALLER + if bench.thumb { 2 } else { 4 };
    while bench.pc() != end {
        bench.step(&mut no_hook);
        let now = bench.read(flags);
        // The game's handler must not come between the look and the change.
        assert!(now == last || !bench.nds.system.irq[cpu].master);
        last = now;
        if bench.nds.system.halted[cpu] {
            assert!(bench.nds.system.irq[cpu].master);
            last |= woken.next().expect("one halt more");
            bench.write(flags, last);
            bench.nds.system.halted[cpu] = false;
        }
    }
    assert_eq!(woken.len(), 0);
    assert!(bench.nds.system.irq[cpu].master);
    assert_eq!(bench.arm().r[2], before[2]);
    assert_eq!(bench.arm().r[4..15], before[4..15]);
    last
}

#[test]
fn bios_waits_for_flags() {
    for mut bench in benches() {
        let bench = &mut bench;
        // New ones only.
        assert_eq!(wait(bench, 4, &[1, 6], 0xF, &[0, 0x100, 4]), 0x109);
        assert_eq!(wait(bench, 4, &[8, 1 << 24], 0, &[1 << 24]), 0);
        assert_eq!(wait(bench, 5, &[], 3, &[4, 8, 1]), 0xE);
        // Old ones too, which the ARM9 looks at only after an interrupt.
        let any: &[u32] = if bench.cpu == ARM9 { &[0x10] } else { &[] };
        let left = if bench.cpu == ARM9 { 0x19 } else { 9 };
        assert_eq!(wait(bench, 4, &[0, 6], 0xF, any), left);
        assert_eq!(wait(bench, 4, &[0, 6], 9, &[0x10, 2]), 0x19);
    }
}

#[test]
fn bios_waits_through_real_interrupts() {
    // A timer that comes many times before what is waited for, with the nesting handler's SWIs;
    // the ARM9's flags are in the DTCM.
    for cpu in BOTH {
        let handler = [
            0xE92D_4000, // PUSH {lr}
            0xE3A0_3301, // MOV r3, #0x4000000
            0xE593_1214, // LDR r1, [r3, #0x214]
            0xE583_1214, // STR r1, [r3, #0x214]
            0xE59F_2018, // LDR r2, the last word
            0xE592_0000, // LDR r0, [r2]
            0xE180_0001, // ORR r0, r0, r1
            0xE582_0000, // STR r0, [r2]
            0xE3A0_0064, // MOV r0, #100
            0xEF0D_0000, // SWI 0xD
            0xE8BD_8000, // POP {pc}
            0,
            FLAGS[cpu],
        ];
        let mut nds = with(cpu, &[0xEF04_0000], &[1, irq::VBLANK]);
        for (n, op) in handler.into_iter().enumerate() {
            nds.system.write9::<u32>(HANDLER + n as u32 * 4, op);
        }
        if cpu == ARM9 {
            nds.system.dtcm[0x3FFC..].copy_from_slice(&HANDLER.to_le_bytes());
            nds.system.write9::<u16>(IO + 4, 8);
            nds.system.write9::<u32>(IO + 0x100, 0x00C0_C000);
        } else {
            nds.system.write7::<u32>(0x0380_FFFC, HANDLER);
            nds.system.write7::<u16>(IO + 4, 8);
            nds.system.write7::<u32>(IO + 0x100, 0x00C0_C000);
        }
        nds.system.irq[cpu].enabled = irq::VBLANK | irq::TIMER;
        finish(&mut nds, cpu, 1);
        assert_eq!((nds.system.lcd.frames, nds.system.lcd.line), (1, 192));
        let mut bench = Bench { nds, ..Bench::new(cpu) };
        assert_eq!(bench.read(FLAGS[cpu]), irq::TIMER);
    }
}

// ---- Arithmetic

/// What Div gives by the letter.
fn divide(a: i32, b: i32) -> [u32; 3] {
    if b == 0 {
        return [if a < 0 { !0 } else { 1 }, a as u32, 1];
    }
    let quotient = a.wrapping_div(b);
    [quotient as u32, a.wrapping_rem(b) as u32, quotient.unsigned_abs()]
}

#[test]
fn bios_divides() {
    let mut random = Random(0xD1F);
    let edges =
        [0, 1, -1, 2, -2, 3, 7, -7, 255, 256, 0xFFFF, 0x1_0000, i32::MAX, -i32::MAX, i32::MIN];
    for mut bench in benches() {
        let mut check = |a: i32, b: i32| {
            let r = bench.call(0x09, &[a as u32, b as u32]);
            assert_eq!([r[0], r[1], r[3]], divide(a, b), "{a} / {b}");
            assert_eq!(bench.depth, 0);
        };
        for a in edges {
            edges.iter().for_each(|&b| check(a, b));
        }
        for _ in 0..1000 {
            let [a, b] = [(); 2].map(|_| random.below(!0) as i32 >> random.below(32));
            check(a, b);
        }
    }
}

#[test]
fn bios_takes_roots() {
    let mut random = Random(0x5047);
    for mut bench in benches() {
        let mut check = |n: u32| assert_eq!(bench.call(0x0D, &[n])[0], n.isqrt(), "{n}");
        for bit in 0..32 {
            check(1 << bit);
            check((1 << bit) - 1);
        }
        check(u32::MAX);
        for _ in 0..300 {
            let root = random.below(0x1_0000);
            check(root * root);
            check((root * root).wrapping_sub(1));
            check(random.below(!0) >> random.below(32));
        }
    }
}

#[test]
fn bios_sums_up() {
    let mut random = Random(0xC4C);
    for mut bench in benches() {
        let data = noise(&mut random, 600);
        bench.put(DATA, &data);
        for n in 0..60 {
            let from = random.below(64) as usize;
            let length = if n < 10 { n } else { random.below(500) as usize };
            // Only the start's 16 bits count.
            let start = random.below(!0);
            let r = bench.call(0x0E, &[start, DATA + from as u32, length as u32]);
            let bytes = &data[from..from + length];
            assert_eq!(r[0], crc16(start as u16, bytes) as u32, "{length} bytes");
            assert_eq!(r[1], DATA + from as u32);
            if length > 1 {
                let last = u16::from_le_bytes([bytes[length - 2], bytes[length - 1]]);
                assert_eq!(r[3], last as u32);
            }
        }
    }
}

// ---- Copies

/// CpuSet on memory of 0x400 bytes at `DATA`, as GBATEK has it: a unit after another.
fn copy_units(memory: &mut [u8], from: usize, to: usize, count: usize, size: usize, fill: bool) {
    let (from, to) = (from & !(size - 1), to & !(size - 1));
    let first = memory[from..from + size].to_vec();
    for at in (0..count * size).step_by(size) {
        if fill {
            memory[to + at..to + at + size].copy_from_slice(&first);
        } else {
            memory.copy_within(from + at..from + at + size, to + at);
        }
    }
}

#[test]
fn bios_copies_like_the_model() {
    let mut random = Random(0xC0B1);
    for mut bench in benches() {
        for n in 0..400 {
            let mut memory = noise(&mut random, 0x400);
            bench.put(DATA, &memory);
            let fast = n % 2 != 0;
            let fill = random.below(3) == 0;
            let size = if fast || random.below(2) != 0 { 4 } else { 2 };
            let most = random.of([12, 120]);
            let count = random.below(most) as usize;
            let from = random.below(0x200) as usize;
            // Often over each other.
            let to = match random.below(2) {
                0 => (from + random.below(80) as usize).saturating_sub(40),
                _ => random.below(0x200) as usize,
            };
            let mut mode = count as u32 | (fill as u32) << 24;
            mode |= random.below(8) << 21 | random.below(2) << 25 | random.below(32) << 27;
            if fast {
                let blocks = count / 32 * 8;
                let (from, to) = (from & !3, to & !3);
                let first = memory[from..from + 4].to_vec();
                if fill {
                    memory[to..to + count * 4].copy_from_slice(&first.repeat(count));
                } else {
                    for at in (0..blocks * 4).step_by(32) {
                        memory.copy_within(from + at..from + at + 32, to + at);
                    }
                    let done = blocks * 4;
                    copy_units(&mut memory, from + done, to + done, count - blocks, 4, false);
                }
                mode |= random.below(2) << 26;
            } else {
                copy_units(&mut memory, from, to, count, size, fill);
                mode |= (size as u32 / 4) << 26;
            }
            let number = if fast { 0x0C } else { 0x0B };
            bench.call(number, &[DATA + from as u32, DATA + to as u32, mode]);
            assert_eq!(bench.get(DATA, 0x400), memory, "{from:x} {to:x} {mode:x}");
        }
    }
}

#[test]
fn bios_of_the_arm7_is_not_given_away() {
    let mut bench = Bench::new(ARM7);
    let untouched = vec![0x5A; 0x100];
    let words = 1 << 26;
    let fill = 1 << 24;
    let how = WORK;
    // 32 bytes of bits to bits.
    bench.put(how, &[32, 0, 8, 8, 0, 0, 0, 0]);
    // The last ends at 0, past the top of the address space.
    for from in [0, 0x20, 0x1202, 0x1210, 0x3FFC, 0xFFFF_FFE0] {
        for (number, r2) in [
            (0x0B, 16),
            (0x0B, 16 | fill),
            (0x0B, 8 | words),
            (0x0B, 8 | words | fill),
            (0x0C, 8),
            (0x0C, 8 | fill),
            (0x10, how),
        ] {
            bench.put(OUT, &untouched);
            bench.call(number, &[from, OUT, r2]);
            assert_eq!(bench.get(OUT, 0x100), untouched, "{number:x} from {from:x}");
        }
    }
    // Whether one runs, writing where nothing is, by where its source ends.
    for (from, bytes, runs) in [
        (0xFFFF_FFE0, 0x1C, true),
        (0xFFFF_FFE0, 0x20, false),
        (0xFFFF_FFE0, 0x401C, false),
        (0xFFFF_FFE0, 0x4020, true),
        (0xFFFF_FFE0, 0x20_0020, true),
        (0xFFE0_0000, 0x20_0000, false),
        (0xFF90_0000, 0x70_0000, false),
        (0x4000, 0x20, true),
        (0x3FFC, 0x20, false),
    ] {
        for number in [0x0B, 0x0C] {
            bench.call(number, &[from, 0x0500_0000, bytes / 4 | fill | words]);
            assert_eq!(bench.steps > 32, runs, "{number:x} of {bytes:x} from {from:x}");
        }
    }
    // Everything there that would pass for a header of a small size.
    let bios = bios::arm7();
    for from in (0..bios.len() as u32 - 4).step_by(4) {
        let size = u32::from_le_bytes(bios[from as usize..][..4].try_into().unwrap()) >> 8;
        if (1..0x200).contains(&size) {
            for number in [0x11, 0x14] {
                bench.put(OUT, &untouched);
                bench.call(number, &[from, OUT]);
                assert_eq!(bench.get(OUT, 0x100), untouched, "{number:x} from {from:x}");
            }
        }
    }
    // From its end on it is all right, and GetCRC16 reads everything.
    bench.put(OUT, &untouched);
    bench.call(0x0B, &[0x4000, OUT, 8]);
    assert_eq!(bench.get(OUT, 17), [&[0; 16][..], &[0x5A]].concat());
    let r = bench.call(0x0E, &[0, 0, 0x1000]);
    assert_eq!(r[0], crc16(0, &bios[..0x1000]) as u32);
    // Game code sees nothing of it, nor the BIOS's code past 0x1204 of what is before.
    assert_eq!(bench.nds.system.bios_protect, 0x1204);
    bench.jump(CALLER);
    assert_eq!(bench.read(8), !0);
}

#[test]
fn bios_refuses_packed_data_that_ends_in_it() {
    let mut bench = Bench::new(ARM7);
    let end = CALLER + 4;
    for (from, size, runs) in [
        (0xFFFF_FF00, 0xFF, true),
        (0xFFFF_FF00, 0x100, false),
        (0xFFFF_FF00, 0x40FF, false),
        (0xFFFF_FF00, 0x4100, true),
        (0xFFE0_0000, 0x20_0000, false),
        (0xFF00_0100, 0xFF_FFFF, false),
    ] {
        for number in [0x11, 0x14] {
            bench.put(OUT, &[0x5A]);
            bench.prepare(number, &[from, OUT]);
            // There is no memory so far up: the load of the header is given one.
            let mut loads = 0;
            while bench.pc() != end {
                let arm = bench.arm();
                let op = arm.pipe[0];
                let base = arm.r[(op >> 16 & 15) as usize];
                let header = !arm.thumb() && op & 0x0C50_0000 == 0x0410_0000 && base == from;
                bench.step(&mut no_hook);
                if header {
                    bench.arm().r[(op >> 12 & 15) as usize] = size << 8;
                    loads += 1;
                }
            }
            assert_eq!(loads, 1);
            let wrote = bench.get(OUT, 1) != [0x5A];
            assert_eq!(wrote, runs, "{number:x} of {size:x} from {from:x}");
        }
    }
}

#[test]
fn bios_of_the_arm9_copies_itself() {
    let mut bench = Bench::new(ARM9);
    bench.call(0x0C, &[0xFFFF_0000, OUT, 0x100]);
    assert_eq!(bench.get(OUT, 0x400), bios::arm9()[..0x400]);
}

// ---- Unpacking

#[test]
fn bios_unpacks_bits() {
    let mut random = Random(0xB175);
    for mut bench in benches() {
        for _ in 0..200 {
            let from_width = random.of([1, 2, 4, 8]);
            let to_width = random.of([1, 2, 4, 8, 16, 32]);
            let length = random.below(20);
            // Now and then too big for its unit, so that it runs into the next.
            let offset = match random.below(3) {
                0 => 0,
                1 => random.below(4),
                _ => random.below(1 << 31),
            };
            let flag = random.below(2) << 31;
            let mut data = noise(&mut random, length as usize);
            data.iter_mut().step_by(3).for_each(|byte| *byte &= 0x0F);
            let mut how = length.to_le_bytes()[..2].to_vec();
            how.extend([from_width as u8, to_width as u8]);
            how.extend((offset | flag).to_le_bytes());
            let mut expected = Vec::new();
            let (mut word, mut filled) = (0u32, 0);
            for byte in &data {
                for n in 0..8 / from_width {
                    let unit = (*byte as u32 >> (n * from_width)) & ((1 << from_width) - 1);
                    let added = if unit != 0 || flag != 0 { offset } else { 0 };
                    word |= (unit + added) << filled;
                    filled += to_width;
                    if filled == 32 {
                        expected.extend(word.to_le_bytes());
                        (word, filled) = (0, 0);
                    }
                }
            }
            expected.extend([0xEE; 8]);
            bench.put(OUT, &vec![0xEE; expected.len()]);
            bench.put(WORK, &how);
            // The source may be anywhere.
            let from = DATA + random.below(4);
            bench.put(from, &data);
            bench.call(0x10, &[from, OUT, WORK]);
            assert_eq!(bench.get(OUT, expected.len()), expected);
        }
    }
}

#[test]
fn bios_does_nothing_with_units_of_no_bits() {
    for mut bench in benches() {
        bench.put(OUT, &[0xEE; 8]);
        bench.put(DATA, &[0xFF; 8]);
        bench.put(WORK, &[8, 0, 0, 8, 1, 0, 0, 0x80]);
        bench.call(0x10, &[DATA, OUT, WORK]);
        assert_eq!(bench.get(OUT, 8), [0xEE; 8]);

        // The callbacks are told of the end as after any other data.
        let packed = [0x20, 4, 0, 0, 1, 0xC0, b'A', b'B', 0, 0, 0, 0x60];
        for (close, expected) in [(None, 0), (Some(0), 0), (Some(-3i32 as u32), -3i32 as u32)] {
            let (r, log) = by_calls(&mut bench, 0x13, OUT, &packed, None, close);
            assert_eq!(r, expected);
            let calls = [(0, 0), (1, 4)];
            assert_eq!(log, calls[..1 + close.is_some() as usize]);
            assert_eq!(bench.get(OUT, 8), [0xEE; 8]);
        }
    }
}

/// Data packed at random, with copies from `nearest` back at the least; and what it is.
fn lz77(random: &mut Random, size: usize, nearest: u32) -> (Vec<u8>, Vec<u8>) {
    let mut packed = vec![0x10];
    packed.extend(&(size as u32).to_le_bytes()[..3]);
    let mut plain = Vec::new();
    let mut flags_at = 0;
    let mut blocks = 0;
    while plain.len() < size {
        if blocks % 8 == 0 {
            flags_at = packed.len();
            packed.push(0);
        }
        let there = plain.len() as u32;
        if there >= nearest && random.below(2) != 0 {
            packed[flags_at] |= 0x80 >> (blocks % 8);
            let reach = if random.below(2) != 0 { 6 } else { 0x1000 };
            let back = nearest + random.below((there - nearest + 1).min(reach));
            let count = random.below(16);
            packed.extend([(count << 4 | (back - 1) >> 8) as u8, (back - 1) as u8]);
            for _ in 0..count + 3 {
                plain.push(plain[plain.len() - back as usize]);
            }
        } else {
            let byte = random.below(256) as u8;
            packed.push(byte);
            plain.push(byte);
        }
        blocks += 1;
    }
    plain.truncate(size);
    (packed, plain)
}

fn runs(random: &mut Random, size: usize) -> (Vec<u8>, Vec<u8>) {
    let mut packed = vec![0x30];
    packed.extend(&(size as u32).to_le_bytes()[..3]);
    let mut plain = Vec::new();
    while plain.len() < size {
        let most = random.of([10, 10, 10, 128]);
        let length = random.below(most);
        if random.below(2) != 0 {
            let byte = random.below(256) as u8;
            packed.extend([0x80 | length as u8, byte]);
            plain.resize(plain.len() + length as usize + 3, byte);
        } else {
            packed.push(length as u8);
            for _ in 0..length + 1 {
                // Nothing is read past the end of the output.
                if plain.len() < size {
                    let byte = random.below(256) as u8;
                    packed.push(byte);
                    plain.push(byte);
                }
            }
        }
    }
    plain.truncate(size);
    (packed, plain)
}

#[test]
fn bios_unpacks_bytes() {
    let mut random = Random(0x1277);
    for mut bench in benches() {
        for n in 0..120 {
            let size = if n < 20 { n } else { random.below(700) as usize };
            for number in [0x11, 0x14] {
                let (packed, plain) = if number == 0x11 {
                    lz77(&mut random, size, 1)
                } else {
                    runs(&mut random, size)
                };
                bench.put(DATA, &packed);
                bench.put(OUT, &vec![0xEE; size + 8]);
                // Bytes may go to odd addresses.
                let to = OUT + random.below(4);
                bench.call(number, &[DATA, to]);
                let expected = [&plain[..], &[0xEE; 4]].concat();
                assert_eq!(bench.get(to, size + 4), expected, "{number:x}, {size} bytes");
            }
        }
    }
}

/// Which function was called, and with what.
type Log = Vec<(u32, u32)>;

/// Calls a function that reads by callbacks, all of them closures, and gives what it returns and
/// which it called. `close` is what that one returns, if there is one.
fn by_calls(
    bench: &mut Bench,
    number: u32,
    to: u32,
    packed: &[u8],
    open: Option<u32>,
    close: Option<u32>,
) -> (u32, Log) {
    let functions = [0, 1, 2, 3, 4].map(|n| bench.hook(n));
    for (n, function) in functions.into_iter().enumerate() {
        let there = n != 1 || close.is_some();
        bench.write(CALLS + n as u32 * 4, if there { function } else { 0 });
    }
    let mut log = Log::new();
    // The place that a chip keeps, whatever address it is given.
    let mut place = 4;
    let word = |at: usize| {
        let byte = |n: usize| packed.get(at + n).copied().unwrap_or(0) as u32;
        byte(0) | byte(1) << 8 | byte(2) << 16 | byte(3) << 24
    };
    // An address that isn't there: only the functions may read the source.
    let from = 0x4000_0000;
    let r = bench.call_with(number, &[from, to, WORK, CALLS], &mut |bench, which| {
        let r = bench.arm().r;
        log.push((which, r[0] - from));
        match which {
            0 => {
                assert_eq!(r[1..3], [to, WORK]);
                open.unwrap_or(word(0))
            }
            1 => close.unwrap(),
            2 => {
                place += 1;
                // Bits past the byte are none of the BIOS's business, but a load leaves none.
                packed[place - 1] as u32
            }
            4 => {
                place += 4;
                word(place - 4)
            }
            _ => panic!("the halfwords' function is never used"),
        }
    });
    (r[0], log)
}

/// What the calls have to be: the header, then each byte once.
fn bytes_in_order(packed: &[u8]) -> Log {
    let mut log = vec![(0, 0)];
    log.extend((4..packed.len() as u32).map(|at| (2, at)));
    log
}

#[test]
fn bios_unpacks_through_calls() {
    let mut random = Random(0xCA11);
    for mut bench in benches() {
        for n in 0..80 {
            let size = if n < 20 { n } else { random.below(500) as usize };
            for number in [0x12, 0x15] {
                let (packed, plain) = if number == 0x12 {
                    lz77(&mut random, size, 2)
                } else {
                    runs(&mut random, size)
                };
                bench.put(OUT, &vec![0xEE; size + 4]);
                let close = [None, Some(0), Some(77)][n % 3];
                let (r, log) = by_calls(&mut bench, number, OUT, &packed, None, close);
                assert_eq!(r, size as u32);
                // An odd size's last byte is not written.
                let mut expected = plain[..size & !1].to_vec();
                expected.extend([0xEE; 4]);
                assert_eq!(bench.get(OUT, expected.len()), expected, "{number:x}, {size} bytes");
                let mut calls = bytes_in_order(&packed);
                if close.is_some() {
                    calls.push((1, packed.len() as u32));
                }
                assert_eq!(log, calls);
            }
        }
    }
}

#[test]
fn bios_unpacks_through_calls_in_interrupts() {
    let mut random = Random(0x1DEA);
    for mut bench in benches() {
        bench.interrupt_every(5);
        let (packed, plain) = lz77(&mut random, 300, 2);
        let (r, log) = by_calls(&mut bench, 0x12, OUT, &packed, None, None);
        assert_eq!((r, log), (300, bytes_in_order(&packed)));
        assert_eq!(bench.get(OUT, 300), plain);
        assert!(bench.interrupts() > 100);
    }
}

#[test]
fn bios_unpacks_to_video_memory() {
    // The palette, which has no byte writes.
    const PALETTE: u32 = 0x0500_0000;
    let mut bench = Bench::new(ARM9);
    let mut random = Random(0xF1D);
    for number in [0x12, 0x15] {
        let (packed, plain) =
            if number == 0x12 { lz77(&mut random, 400, 2) } else { runs(&mut random, 400) };
        by_calls(&mut bench, number, PALETTE, &packed, None, None);
        assert_eq!(bench.get(PALETTE, 400), plain);
    }
    // Bytes do nothing there.
    bench.put(DATA, &[0x30, 4, 0, 0, 0x81, 0xAA]);
    bench.call(0x14, &[DATA, PALETTE + 0x200]);
    assert_eq!(bench.get(PALETTE + 0x200, 4), [0; 4]);
}

#[test]
fn bios_does_not_see_a_byte_it_holds() {
    // A, then three bytes from one back: the first of them comes from memory's old byte.
    let packed = [0x10, 4, 0, 0, 0x40, b'A', 0x00, 0x00];
    for mut bench in benches() {
        bench.put(OUT, b"wxyz");
        by_calls(&mut bench, 0x12, OUT, &packed, None, None);
        // At 1 it reads w, at 2 what it then wrote there, w, and at 3 memory's y.
        assert_eq!(bench.get(OUT, 4), *b"Awwy");
    }
}

#[test]
fn bios_gives_the_calls_errors_back() {
    let lz = [0x10, 2, 0, 0, 0, b'A', b'B', 0];
    let runs = [0x30, 2, 0, 0, 1, b'A', b'B', 0];
    let huffman = [0x28, 4, 0, 0, 1, 0xC0, b'A', b'B', 0, 0, 0, 0x60];
    for mut bench in benches() {
        for (number, packed) in [(0x12, &lz[..]), (0x15, &runs), (0x13, &huffman)] {
            bench.put(OUT, &[0xEE; 4]);
            for error in [-1i32 as u32, 0x8000_0000] {
                let (r, log) = by_calls(&mut bench, number, OUT, packed, Some(error), Some(0));
                assert_eq!((r, log), (error, vec![(0, 0)]));
                assert_eq!(bench.get(OUT, 4), [0xEE; 4]);
            }
            let (r, log) = by_calls(&mut bench, number, OUT, packed, None, Some(-5i32 as u32));
            assert_eq!(r, -5i32 as u32);
            assert_eq!(log.last().unwrap().0, 1);
            assert_eq!(bench.get(OUT, 2), *b"AB");
            // What the source holds doesn't matter if the header comes from elsewhere.
            let (r, _) = by_calls(&mut bench, number, OUT, packed, Some(0), None);
            assert_eq!(r, 0);
        }
    }
}

/// Units of `width` bits packed with a tree at random; and the words they are.
fn huffman(random: &mut Random, width: u32, size: usize) -> (Vec<u8>, Vec<u8>) {
    // Row by row, so that every child is near enough: each entry is its place and the way there.
    let mut table = vec![0u8; 2];
    let mut waiting = std::collections::VecDeque::from([(1usize, Vec::new())]);
    let mut nodes = 1 + random.below(if width == 4 { 12 } else { 40 });
    let mut codes = Vec::new();
    while let Some((at, way)) = waiting.pop_front() {
        let children = table.len();
        table.extend([0; 2]);
        table[at] |= ((children - (at & !1)) / 2 - 1) as u8;
        nodes -= 1;
        for one in 0..2 {
            let way = [&way[..], &[one == 1]].concat();
            let room = nodes > waiting.len() as u32;
            // The last that could go on has to while there are nodes left.
            if room && (random.below(2) != 0 || one == 1 && waiting.is_empty()) {
                waiting.push_back((children + one, way));
            } else {
                table[at] |= 0x80 >> one;
                table[children + one] = random.below(1 << width) as u8;
                codes.push((table[children + one], way));
            }
        }
    }
    table[0] = (table.len() / 2 - 1) as u8;
    let mut packed = vec![0x20 | width as u8];
    packed.extend(&(size as u32).to_le_bytes()[..3]);
    packed.extend(&table);

    let mut plain = Vec::new();
    let mut bits: Vec<bool> = Vec::new();
    while plain.len() < size.next_multiple_of(4) {
        let mut byte = 0;
        for shift in (0..8).step_by(width as usize) {
            let (unit, way) = &codes[random.below(codes.len() as u32) as usize];
            byte |= unit << shift;
            bits.extend(way);
        }
        plain.push(byte);
    }
    for word in bits.chunks(32) {
        let word =
            word.iter().enumerate().fold(0u32, |word, (n, &bit)| word | (bit as u32) << (31 - n));
        packed.extend(word.to_le_bytes());
    }
    (packed, plain)
}

#[test]
fn bios_unpacks_trees() {
    let mut random = Random(0x40FF);
    for mut bench in benches() {
        for n in 0..60 {
            let width = random.of([4, 8]);
            let size = if n < 10 { n } else { random.below(200) as usize };
            let (packed, plain) = huffman(&mut random, width, size);
            bench.put(OUT, &vec![0xEE; plain.len() + 4]);
            let (r, log) = by_calls(&mut bench, 0x13, OUT, &packed, None, Some(0));
            assert_eq!(r, size as u32);
            let expected = [&plain[..], &[0xEE; 4]].concat();
            assert_eq!(bench.get(OUT, expected.len()), expected);
            let tree = packed[4] as u32 * 2 + 2;
            assert_eq!(bench.get(WORK, tree as usize), packed[4..][..tree as usize]);
            let mut calls = vec![(0, 0)];
            calls.extend((0..tree).map(|n| (2, 4 + n)));
            calls.extend((4 + tree..packed.len() as u32).step_by(4).map(|at| (4, at)));
            calls.push((1, packed.len() as u32));
            assert_eq!(log, calls);
        }
    }
}

#[test]
fn bios_takes_calls_in_real_code() {
    // Loads from the address they are given, in ARM code and in Thumb code that returns with POP.
    let code =
        [0xE590_0000, 0xE12F_FF1E, 0xE5D0_0000, 0xE12F_FF1E, 0x6800_B500, 0xB500_BD00, 0xBD00_7800];
    let mut random = Random(0x7EA1);
    for mut bench in benches() {
        for (n, op) in code.into_iter().enumerate() {
            bench.write(HANDLER + n as u32 * 4, op);
        }
        let arm = [HANDLER, HANDLER + 8];
        let thumb = [HANDLER + 17, HANDLER + 23];
        for (open, get8) in [(arm[0], arm[1]), (thumb[0], thumb[1]), (arm[0], thumb[1])] {
            for (n, function) in [open, 0, get8, 0, open].into_iter().enumerate() {
                bench.write(CALLS + n as u32 * 4, function);
            }
            for number in [0x12, 0x13, 0x15] {
                let (packed, plain) = match number {
                    0x12 => lz77(&mut random, 256, 2),
                    0x13 => {
                        // The words have to be at their own addresses for LDR.
                        let mut pair = huffman(&mut random, 8, 64);
                        while pair.0[4] % 2 == 0 {
                            pair = huffman(&mut random, 8, 64);
                        }
                        pair
                    }
                    _ => runs(&mut random, 256),
                };
                bench.put(DATA, &packed);
                let r = bench.call_with(number, &[DATA, OUT, WORK, CALLS], &mut no_hook);
                assert_eq!(r[0], plain.len() as u32);
                assert_eq!(bench.get(OUT, plain.len()), plain);
            }
        }
    }
}

#[test]
fn bios_adds_differences_up() {
    let mut random = Random(0xADD);
    for thumb in [false, true] {
        let mut bench = Bench { thumb, ..Bench::new(ARM9) };
        for size in 0..60 {
            let data = noise(&mut random, size);
            let header = (size as u32) << 8;
            bench.put(DATA, &(header | 0x81).to_le_bytes());
            bench.put(DATA + 4, &data);
            bench.put(OUT, &[0xEE; 64]);
            bench.call(0x16, &[DATA, OUT]);
            let mut sum = 0u8;
            let mut expected: Vec<u8> = data
                .iter()
                .map(|&byte| {
                    sum = sum.wrapping_add(byte);
                    sum
                })
                .collect();
            expected.resize(64, 0xEE);
            assert_eq!(bench.get(OUT, 64), expected);

            bench.put(DATA, &(header | 0x82).to_le_bytes());
            bench.put(OUT, &[0xEE; 64]);
            bench.call(0x18, &[DATA, OUT]);
            let mut sum = 0u16;
            let mut expected: Vec<u8> = data
                .as_chunks::<2>()
                .0
                .iter()
                .flat_map(|&two| {
                    sum = sum.wrapping_add(u16::from_le_bytes(two));
                    sum.to_le_bytes()
                })
                .collect();
            expected.resize(64, 0xEE);
            assert_eq!(bench.get(OUT, 64), expected);
        }
        // It writes halfwords, to video memory too.
        bench.put(DATA, &[0x82, 4, 0, 0, 1, 2, 3, 4]);
        bench.call(0x18, &[DATA, 0x0500_0000]);
        assert_eq!(bench.get(0x0500_0000, 4), [1, 2, 4, 6]);
    }
}

// ---- The rest

#[test]
fn bios_is_no_debugger() {
    for mut bench in benches() {
        bench.put(0x027F_FFF4, &[0xEE; 12]);
        assert_eq!(bench.call(0x0F, &[])[0], 0);
        let mut expected = [0xEE; 12];
        let at = if bench.cpu == ARM9 { 4 } else { 6 };
        expected[at..at + 2].fill(0);
        assert_eq!(bench.get(0x027F_FFF4, 12), expected);
    }
}

#[test]
fn bios_tables_end_where_they_should() {
    for thumb in [false, true] {
        let mut bench = Bench { thumb, ..Bench::new(ARM7) };
        for (number, length) in [(0x1A, 0x40), (0x1B, 0x300), (0x1C, 0x2D4)] {
            let mut last = 0;
            for n in 0..length {
                let value = bench.call(number, &[n])[0];
                last = value;
                let part = n as f64;
                let formula = match number {
                    0x1A => (part * std::f64::consts::PI / 128.0).sin() * 32767.0,
                    0x1B => (2f64.powf(part / 768.0) - 1.0) * 65536.0,
                    _ => {
                        // Tenths of a dB, louder where the channel's divider makes up for it.
                        let louder = [16.0, 4.0, 2.0, 1.0];
                        let row = [483, 603, 663].into_iter().filter(|&row| n >= row).count();
                        (10f64.powf((part - 723.0) / 200.0) * 127.0 * louder[row])
                            .round()
                            .min(127.0)
                    }
                };
                assert_eq!(value, formula.round() as u32, "{number:x} at {n:x}");
            }
            assert_eq!(last, [0x7FF5, 0xFF8A, 0x7F][number as usize - 0x1A]);
            for n in [length, length + 1, 0x1_0000, 0x8000_0000, !0] {
                assert_eq!(bench.call(number, &[n])[0], 0);
            }
        }
        assert_eq!(bench.call(0x1D, &[5])[0], 0);
    }
}

#[test]
fn bios_sets_the_post_flag() {
    let mut nds = console([&[], &[]]);
    nds.system.post_flag[ARM9] = 1;
    let mut bench = Bench { nds, ..Bench::new(ARM9) };
    bench.arm().r[13] = 0x0080_3EC0;
    bench.arm().set_cpsr(Mode::Supervisor as u32);
    bench.arm().r[13] = 0x0080_3FC0;
    bench.arm().set_cpsr(Mode::System as u32);
    bench.call(0x1F, &[3]);
    assert_eq!(bench.nds.system.post_flag[ARM9], 3);
}

#[test]
fn bios_moves_the_sound_level_step_by_step() {
    const BIAS: u32 = IO + 0x504;
    for thumb in [false, true] {
        let mut bench = Bench { thumb, ..Bench::new(ARM7) };
        for (from, on, to) in
            [(0x200, 0, 0), (0, 1, 0x200), (0x3FF, !0, 0x200), (0x1F0, 0, 0), (0, 0, 0)]
        {
            let mut spent = [0; 2];
            for (n, delay) in [4, 24].into_iter().enumerate() {
                bench.nds.system.write7::<u16>(BIAS, from);
                bench.prepare(0x08, &[on, delay]);
                let (mut last, mut changes) = (from, 0);
                let end = CALLER + if thumb { 2 } else { 4 };
                while bench.pc() != end {
                    bench.step(&mut no_hook);
                    let level = bench.nds.system.read7::<u16>(BIAS);
                    if level != last {
                        assert_eq!(level.abs_diff(last), 1);
                        (last, changes) = (level, changes + 1);
                    }
                }
                assert_eq!((last, changes), (to, from.abs_diff(to)));
                spent[n] = bench.steps;
            }
            // Two instructions a turn.
            assert_eq!(spent[1] - spent[0], from.abs_diff(to) as u64 * 40);
        }
        bench.nds.system.write7::<u16>(BIAS, 0x180);
        bench.call(0x08, &[1, 0]);
        assert_eq!(bench.nds.system.read7::<u16>(BIAS), 0x200);
    }
}

#[test]
fn bios_is_quick_enough() {
    for cpu in BOTH {
        let mut bench = Bench::new(cpu);
        bench.call(0x20, &[]);
        let nothing = bench.steps;
        bench.call(0x06, &[]);
        let way = bench.steps;
        bench.call(0x09, &[1, 2]);
        let short = bench.steps;
        bench.call(0x09, &[i32::MAX as u32, 1]);
        let long = bench.steps;
        bench.call(0x0D, &[!0]);
        let root = bench.steps;
        // A letter and copies of 18 bytes; then of 3; then letters alone.
        let block = |first: u8, flags: u8| {
            let mut packed = vec![0x10, 0, 4, 0, flags & 0x7F, b'A'];
            for n in 1..1024 {
                if n % 8 == 0 {
                    packed.push(flags);
                }
                packed.push(first);
                if flags != 0 {
                    packed.push(0);
                }
            }
            packed
        };
        let copies = [block(0xF0, 0xFF), block(0x00, 0xFF), block(0, 0)].map(|packed| {
            bench.put(DATA, &packed);
            bench.call(0x11, &[DATA, OUT]);
            bench.steps
        });
        bench.call(0x0B, &[DATA, OUT, 1 << 26 | 1024]);
        let words = bench.steps;
        bench.call(0x0C, &[DATA, OUT, 1024]);
        let fast = bench.steps;
        eprintln!(
            "{}: SWI {nothing}, Halt {way}, Div {short} to {long}, Sqrt {root}, 1024 bytes of LZ77 \
             {copies:?}, 1024 words {words}, fast {fast}",
            ["ARM9", "ARM7"][cpu]
        );
        assert!((long - short) / 31 < 12);
        assert!(copies.into_iter().all(|steps| steps / 1024 < 15));
    }
}

#[test]
fn bios_works_with_both_cpus_running() {
    // As the emulator runs it, by its quick ways where those can.
    for cpu in BOTH {
        let r = result(&call(cpu, 0x09, &[-100i32 as u32, 7], &[]), cpu);
        assert_eq!([r[0], r[1], r[3]], divide(-100, 7));
        let mut nds = with(cpu, &[0xEF0B_0000, 0xEF0F_0000], &[DATA, OUT, 1 << 26 | 0x40]);
        nds.system.write9::<u32>(DATA, 0x1234_5678);
        finish(&mut nds, cpu, 2);
        assert_eq!(nds.system.read9::<u32>(OUT), 0x1234_5678);
    }
}
