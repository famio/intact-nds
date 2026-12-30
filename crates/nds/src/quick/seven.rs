//! The ARM7's quick way, made as the ARM9's: ARM code in the WRAMs, where games have all of it.
//! There every access takes a cycle and nothing comes late, so the time is only counted.

use intact_arm::bus::Access;
use intact_arm::cpu::{Cpu, I, Mode, T, multiply};

use super::arm::{ON_CONDITION, block, flagged, get, kind_of, loaded, offset, operand, plain, put, same, shifted};
use super::decode::{BACK, Kind, LINE, Op, POST, Word};
use super::{Flags, Left, RETURNS, Registers, shift_by};
use crate::bus7::near7;
use crate::system::{ARM7, SHARED_SIZE, System, WRAM7_SIZE};

/// A place for each word of the shared WRAM, and from `OWN` on for each of the ARM7's own.
const WORDS: usize = 2 * OWN;
const OWN: usize = WRAM7_SIZE / 4;

type Words = [Seven; WORDS];

/// As `arm::Run`.
type Run = fn(&mut Arm, &mut Registers, &mut System, &Words, &Seven, usize);

/// An instruction decoded: `Word` as far as it matters here.
#[derive(Clone, Copy)]
struct Seven {
    run: Run,
    /// What runs it once its line has been looked at.
    real: Run,
    op: Op,
}

/// What the ARM7's quick way keeps between runs.
pub struct Code {
    words: Box<Words>,
    lines: Box<[[u8; 32]; WORDS / LINE]>,
    registers: Box<Registers>,
}

impl Code {
    fn new() -> Self {
        // Zeros, as they are decoded.
        let word = Seven::of(0);
        let mut line = [word; LINE];
        line[0].run = first;
        Self {
            words: line.repeat(WORDS / LINE).try_into().ok().unwrap(),
            lines: vec![[0; 32]; WORDS / LINE].try_into().ok().unwrap(),
            registers: Box::new([0; 256]),
        }
    }
}

#[derive(Clone, Copy)]
enum Out {
    /// To go on at `Arm::at`, once its line has been looked at.
    Look,
    /// The quick way ends before `Arm::at`.
    Leave,
    /// One instruction has run, and the next is at `Arm::at`.
    Next,
}

struct Arm<'a> {
    /// The place where the run would be over were all to take no more than their fetches: how far
    /// that is from the instruction to run is how many cycles there are left until `end`.
    till: isize,
    end: u64,
    /// Where place 0 would be, going on from the line the code runs in.
    base: u32,
    /// The place after the last instruction that leaves the next fetch not sequential.
    broken: usize,
    /// Where the last jump went.
    landed: usize,
    /// As `arm::Arm::waiting`.
    waiting: bool,
    flags: Flags,
    out: Out,
    at: usize,
    lines: &'a mut [[u8; 32]; WORDS / LINE],
    cpu: &'a mut Cpu,
}

const NOWHERE: usize = usize::MAX / 2;
/// Cycles a run may go on for before all its functions return; see `quick::AT_ONCE`.
const AT_ONCE: u64 = super::AT_ONCE / 2;

/// The place of `addr`, if code runs there the quick way. The last line of either WRAM is left out:
/// what is fetched ahead there is from elsewhere.
#[inline(always)]
fn place(system: &System, addr: u32) -> Option<usize> {
    let at = spot(system, addr)? / 4;
    (at % OWN < if at < OWN { SHARED_SIZE / 4 } else { OWN } - LINE).then_some(at)
}

/// Where in both WRAMs `addr` is, by bytes, where that is plain to see.
#[inline(always)]
fn spot(system: &System, addr: u32) -> Option<usize> {
    if addr >> 23 == 7 {
        Some(WRAM7_SIZE | addr as usize & (WRAM7_SIZE - 1))
    } else if addr >> 23 == 6 && system.wram_control == 3 {
        Some(addr as usize & (SHARED_SIZE - 1))
    } else {
        None
    }
}

/// The line that place `i` is in.
#[inline(always)]
fn line_at(system: &System, i: usize) -> &[u8; 32] {
    let line = i / LINE;
    if i < OWN {
        &system.shared.as_chunks::<32>().0[line % (SHARED_SIZE / 32)]
    } else {
        &system.wram7.as_chunks::<32>().0[line % (WRAM7_SIZE / 32)]
    }
}

impl Arm<'_> {
    #[inline(always)]
    fn leave(&mut self, i: usize) {
        self.out = Out::Leave;
        self.at = i;
    }

    #[inline(always)]
    fn here(&self, i: usize) -> u32 {
        self.base.wrapping_add(i as u32 * 4)
    }

    /// The clock when the instruction at `i` begins.
    #[inline(always)]
    fn now(&self, i: usize) -> u64 {
        self.end.wrapping_sub(((self.till - i as isize) as u64).wrapping_mul(2))
    }

    /// Whether a write of `size` bytes at `at`, a `spot`, reaches the line of `i` or what is fetched
    /// after it.
    #[inline(always)]
    fn is_near(&self, i: usize, at: usize, size: usize) -> bool {
        let line = i / LINE * LINE * 4;
        at < line + 40 && line < (at & !3) + size
    }

    /// Sets the console's clock for what the instruction at `i` does after its fetch.
    #[inline(always)]
    fn lend_clock(&self, system: &mut System, i: usize) {
        system.now[ARM7] = self.now(i + 1);
        system.pc7 = self.here(i) + 8;
    }

    /// Takes it back.
    #[inline(always)]
    fn take_clock(&mut self, system: &System, i: usize) {
        self.till = i as isize + 1 + (self.end.wrapping_sub(system.now[ARM7]) as i64 >> 1) as isize;
    }
}

/// `any` for the first of a line.
fn first(
    cx: &mut Arm,
    r: &mut Registers,
    system: &mut System,
    words: &Words,
    seven: &Seven,
    i: usize,
) {
    if !enters(cx, system, i) {
        return;
    }
    (seven.real)(cx, r, system, words, seven, i)
}

/// Whether the line that `i` is the first of is as it was decoded.
#[inline(always)]
fn enters(cx: &mut Arm, system: &System, i: usize) -> bool {
    let last = if i < OWN { SHARED_SIZE / 4 } else { WORDS } - LINE;
    if i >= last {
        cx.leave(i);
        return false;
    }
    if !same(&cx.lines[i / LINE % (WORDS / LINE)], line_at(system, i)) {
        (cx.out, cx.at) = (Out::Look, i);
        return false;
    }
    true
}

macro_rules! table {
    ($from:literal) => {
        table!(@ $from 0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15)
    };
    (@ $from:literal $($high:literal)*) => {
        [$(table!(@@ $from $high 0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15),)*]
    };
    (@@ $from:literal $high:literal $($low:literal)*) => {
        [$(any::<{ $from + $high * 16 + $low }> as Run,)*]
    };
}

/// By `Kind`, and then those on a condition.
static RUNS: [Run; 512] = {
    let tables = [table!(0), table!(256)];
    let mut runs = [tables[0][0][0]; 512];
    let mut i = 0;
    while i < 512 {
        runs[i] = tables[i / 256][i / 16 % 16][i % 16];
        i += 1;
    }
    runs
};

impl Seven {
    fn of(raw: u32) -> Self {
        let mut op = Word::of(raw).op;
        // What the ARMv4 doesn't have, or does its own way.
        let other = match op.kind {
            Kind::Clz | Kind::Halves | Kind::Ldrd | Kind::Strd | Kind::Swp | Kind::Swpb | Kind::Blx | Kind::Cache => true,
            // The carry of these is the multiplier's.
            Kind::Mul | Kind::Mla | Kind::Long => op.imm & 1 != 0,
            Kind::Bx => raw & 0x0FFF_FFF0 != 0x012F_FF10,
            Kind::Status | Kind::SetStatus => raw & 0xF0 != 0,
            // Whether the base is stored as it was or moved.
            Kind::Stm => op.shift & BACK != 0 && op.imm >> op.n & 1 != 0,
            Kind::Enter | Kind::Wait => true,
            _ => false,
        };
        if other {
            op.kind = Kind::Step;
        }
        let run = RUNS[op.at()];
        Self { run, real: run, op }
    }
}

/// Decodes the line of `i` anew.
#[cold]
#[inline(never)]
fn look(cx: &mut Arm, system: &System, words: &mut Words, i: usize) {
    let memory = line_at(system, i);
    cx.lines[i / LINE] = *memory;
    let line = &mut words[i / LINE * LINE..][..LINE];
    for (word, raw) in line.iter_mut().zip(memory.as_chunks::<4>().0) {
        *word = Seven::of(u32::from_le_bytes(*raw));
    }
    line[0].run = first;
}

/// Goes on with the instruction at `i`, if the run does.
#[inline(always)]
fn go_on(cx: &mut Arm, r: &mut Registers, system: &mut System, words: &Words, i: usize) {
    if i as isize >= cx.till {
        return cx.leave(i);
    }
    if RETURNS {
        (cx.out, cx.at) = (Out::Next, i);
        return;
    }
    let next = &words[i % WORDS];
    (next.run)(cx, r, system, words, next, i)
}

/// Runs an instruction of `Kind` `K`, or 256 less on its condition, and all after it.
fn any<const K: usize>(
    cx: &mut Arm,
    r: &mut Registers,
    system: &mut System,
    words: &Words,
    seven: &Seven,
    i: usize,
) {
    let word = &seven.op;
    let kind = const { kind_of(K) };
    let (d, n, m) = (word.d as usize, word.n as usize, word.m as usize);
    macro_rules! next {
        () => {
            return go_on(cx, r, system, words, i + 1)
        };
    }
    if K >= ON_CONDITION && !cx.flags.pass(word.cond) {
        next!();
    }

    macro_rules! put {
        ($operation:expr, $value:expr) => {{
            let value = $value;
            if !(8..=11).contains(&$operation) {
                r[d] = value;
            }
        }};
    }
    macro_rules! imm_s {
        ($operation:expr) => {{
            let carry = if word.amount == 2 { cx.flags.c } else { word.amount as u32 };
            put!($operation, flagged(&mut cx.flags, $operation, r[n], word.imm, carry));
        }};
    }
    macro_rules! reg_s {
        ($operation:expr) => {{
            let carry = cx.flags.c;
            put!($operation, flagged(&mut cx.flags, $operation, r[n], r[m], carry));
        }};
    }
    macro_rules! shifted_s {
        ($operation:expr) => {{
            let (b, carry) = operand(word, r[m]);
            put!($operation, flagged(&mut cx.flags, $operation, r[n], b, carry));
        }};
    }
    // Takes this many cycles besides the fetch's, after which the next fetch is not sequential.
    macro_rules! take {
        ($cycles:expr) => {{
            cx.till -= $cycles;
            cx.broken = i + 1;
        }};
    }
    macro_rules! address {
        ($offset:expr) => {{
            let base = r[n];
            let moved = base.wrapping_add($offset);
            (if word.shift & POST != 0 { base } else { moved }, moved)
        }};
    }
    macro_rules! load {
        ($offset:expr, $size:expr, $signed:expr) => {{
            let (addr, moved) = address!($offset);
            // Halves of two halfwords.
            if $size == 2 && addr & 1 != 0 {
                return cx.leave(i);
            }
            if !near7(addr) {
                return far_load::<$size, $signed>(cx, r, system, words, i, [addr, moved]);
            }
            take!(2);
            let raw = near::<$size>(system, addr);
            if word.shift & BACK != 0 {
                r[n] = moved;
            }
            r[d] = loaded::<$size, $signed>(raw, addr);
        }};
    }
    macro_rules! store {
        ($offset:expr, $size:expr) => {{
            let (addr, moved) = address!($offset);
            let Some(at) = spot(system, addr) else {
                if near7(addr) {
                    return cx.leave(i);
                }
                return far_store::<$size>(cx, r, system, words, i, [addr, moved]);
            };
            if cx.is_near(i, at, 4) {
                return cx.leave(i);
            }
            if at >= WRAM7_SIZE {
                put::<$size>(&mut system.wram7[..], at & (WRAM7_SIZE - 1), r[d]);
            } else {
                put::<$size>(&mut system.shared[..], at & (SHARED_SIZE - 1), r[d]);
            }
            take!(1);
            if word.shift & BACK != 0 {
                r[n] = moved;
            }
        }};
    }
    // `$cycles` is what it takes besides its fetch and the two after; nothing has been done yet.
    macro_rules! jump {
        ($to:expr, $cycles:expr, $then:expr) => {{
            let to: u32 = $to;
            // r15 keeps bit 1, and bit 0 is the state.
            let Some(into) = (if to & 3 == 0 { place(system, to) } else { None }) else {
                return cx.leave(i);
            };
            $then;
            cx.till += into as isize - (i as isize + 3 + $cycles);
            cx.base = to.wrapping_sub(into as u32 * 4);
            cx.broken = NOWHERE;
            cx.landed = into;
            if into as isize >= cx.till {
                return cx.leave(into);
            }
            if RETURNS || !same(&cx.lines[into / LINE % (WORDS / LINE)], line_at(system, into)) {
                (cx.out, cx.at) = (Out::Look, into);
                return;
            }
            let next = &words[into % WORDS];
            return (next.real)(cx, r, system, words, next, into);
        }};
    }
    macro_rules! kinds {
        (
            $($number:literal $imm:ident $reg:ident $shifted:ident $imms:ident $regs:ident $shifteds:ident,)*
            { $($rest:tt)* }
        ) => {
            match kind {
                $(
                    Kind::$imm => r[d] = plain($number, r[n], word.imm, cx.flags.c),
                    Kind::$reg => r[d] = plain($number, r[n], r[m], cx.flags.c),
                    Kind::$shifted => {
                        let b = shifted(word, r[m]);
                        r[d] = plain($number, r[n], b, cx.flags.c);
                    }
                    Kind::$imms => imm_s!($number),
                    Kind::$regs => reg_s!($number),
                    Kind::$shifteds => shifted_s!($number),
                )*
                $($rest)*
            }
        };
    }
    let by_register = |r: &Registers| offset(word, r[m]);
    kinds! {
        0 AndI AndR AndX AndIs AndRs AndXs,
        1 EorI EorR EorX EorIs EorRs EorXs,
        2 SubI SubR SubX SubIs SubRs SubXs,
        3 RsbI RsbR RsbX RsbIs RsbRs RsbXs,
        4 AddI AddR AddX AddIs AddRs AddXs,
        5 AdcI AdcR AdcX AdcIs AdcRs AdcXs,
        6 SbcI SbcR SbcX SbcIs SbcRs SbcXs,
        7 RscI RscR RscX RscIs RscRs RscXs,
        12 OrrI OrrR OrrX OrrIs OrrRs OrrXs,
        13 MovI MovR MovX MovIs MovRs MovXs,
        14 BicI BicR BicX BicIs BicRs BicXs,
        15 MvnI MvnR MvnX MvnIs MvnRs MvnXs,
        {
        Kind::TstIs => imm_s!(8),
        Kind::TstRs => reg_s!(8),
        Kind::TstXs => shifted_s!(8),
        Kind::TeqIs => imm_s!(9),
        Kind::TeqRs => reg_s!(9),
        Kind::TeqXs => shifted_s!(9),
        Kind::CmpIs => imm_s!(10),
        Kind::CmpRs => reg_s!(10),
        Kind::CmpXs => shifted_s!(10),
        Kind::CmnIs => imm_s!(11),
        Kind::CmnRs => reg_s!(11),
        Kind::CmnXs => shifted_s!(11),
        Kind::Nothing => {}
        Kind::Place => r[d] = (cx.here(i) + 8).wrapping_add(word.imm),
        Kind::By => {
            take!(1);
            let amount = r[word.s as usize] & 0xFF;
            let (b, carry) = shift_by(word.shift, r[m], amount, cx.flags.c);
            let operation = word.imm & 15;
            if word.imm & 16 != 0 {
                put!(operation, flagged(&mut cx.flags, operation, r[n], b, carry));
            } else {
                r[d] = plain(operation, r[n], b, cx.flags.c);
            }
        }
        Kind::Mul | Kind::Mla => {
            let by = r[word.s as usize];
            let mut result = r[m].wrapping_mul(by);
            let adds = kind == Kind::Mla;
            take!(multiply::cycles(by, true) as isize + adds as isize);
            if adds {
                result = result.wrapping_add(r[n]);
            }
            r[d] = result;
        }
        Kind::Long => {
            let (by, times) = (r[word.s as usize], r[m]);
            let (signed, adds) = (word.imm & 4 != 0, word.imm & 2 != 0);
            let product = if signed {
                (times as i32 as i64).wrapping_mul(by as i32 as i64) as u64
            } else {
                times as u64 * by as u64
            };
            take!(1 + multiply::cycles(by, signed) as isize + adds as isize);
            let more = if adds { (r[n] as u64) << 32 | r[d] as u64 } else { 0 };
            let result = product.wrapping_add(more);
            r[d] = result as u32;
            r[n] = (result >> 32) as u32;
        }
        Kind::LdrPc => {
            let addr = (cx.here(i) + 8).wrapping_add(word.imm);
            if !near7(addr) {
                return cx.leave(i);
            }
            take!(2);
            r[d] = loaded::<4, false>(near::<4>(system, addr), addr);
        }
        Kind::Ldr => load!(word.imm, 4, false),
        Kind::Ldrb => load!(word.imm, 1, false),
        Kind::Str => store!(word.imm, 4),
        Kind::Strb => store!(word.imm, 1),
        Kind::LdrR => load!(by_register(r), 4, false),
        Kind::LdrbR => load!(by_register(r), 1, false),
        Kind::StrR => store!(by_register(r), 4),
        Kind::StrbR => store!(by_register(r), 1),
        Kind::Ldrh => load!(word.imm, 2, false),
        Kind::Ldrsb => load!(word.imm, 1, true),
        Kind::Ldrsh => load!(word.imm, 2, true),
        Kind::Strh => store!(word.imm, 2),
        Kind::LdrhR => load!(by_register(r), 2, false),
        Kind::LdrsbR => load!(by_register(r), 1, true),
        Kind::LdrshR => load!(by_register(r), 2, true),
        Kind::StrhR => store!(by_register(r), 2),
        Kind::Ldm | Kind::LdmJump | Kind::Stm => {
            let (from, moved) = block(word, r[n]);
            let count = word.s as usize;
            let Some(at) = spot(system, from) else { return cx.leave(i) };
            let (memory, mask) = if at >= WRAM7_SIZE {
                (&mut system.wram7[..], WRAM7_SIZE - 1)
            } else {
                (&mut system.shared[..], SHARED_SIZE - 1)
            };
            // Not over its end.
            let mut place = at & mask & !3;
            if place + count * 4 > mask {
                return cx.leave(i);
            }
            let mut list = word.imm;
            if kind == Kind::Stm {
                if cx.is_near(i, at, count * 4) {
                    return cx.leave(i);
                }
                while list != 0 {
                    put::<4>(memory, place & mask, r[list.trailing_zeros() as u8 as usize]);
                    place += 4;
                    list &= list - 1;
                }
                if word.shift & BACK != 0 {
                    r[n] = moved;
                }
                take!(count as isize);
            } else {
                if kind == Kind::LdmJump {
                    let to = get::<4>(memory, place + count * 4 - 4 & mask);
                    if to & 3 != 0 || self::place(system, to).is_none() {
                        return cx.leave(i);
                    }
                }
                let memory = if at >= WRAM7_SIZE { &system.wram7[..] } else { &system.shared[..] };
                if word.shift & BACK != 0 {
                    r[n] = moved;
                }
                while list != 0 {
                    r[list.trailing_zeros() as u8 as usize] = get::<4>(memory, place & mask);
                    place += 4;
                    list &= list - 1;
                }
                if kind == Kind::LdmJump {
                    jump!(r[15], count as isize + 1, {});
                }
                take!(count as isize + 1);
            }
        }
        Kind::B => jump!((cx.here(i) + 8).wrapping_add(word.imm), 0, {}),
        Kind::Bl => {
            let back = cx.here(i) + 4;
            jump!((back + 4).wrapping_add(word.imm), 0, r[14] = back)
        }
        Kind::Jump | Kind::Bx => jump!(r[m], 0, {}),
        Kind::LdrJump => {
            let (addr, moved) = address!(word.imm);
            if !near7(addr) || addr & 3 != 0 {
                return cx.leave(i);
            }
            jump!(near::<4>(system, addr), 2, if word.shift & BACK != 0 {
                r[n] = moved;
            })
        }
        Kind::Status => r[d] = cx.flags.put(cx.cpu.cpsr),
        Kind::SetStatus => {
            let old = cx.flags.put(cx.cpu.cpsr);
            let new = old & !word.imm | r[m] & word.imm | 0x10;
            // Another mode or state is `step`'s, and an interrupt let in.
            let kept = (new ^ old) & (0x1F | T) == 0 && old & 0x1F != Mode::User as u32;
            if !kept || new & I == 0 && cx.waiting {
                return cx.leave(i);
            }
            cx.cpu.cpsr = new;
            cx.flags = Flags::of(new);
        }
        Kind::Beq | Kind::Bne | Kind::Bcs | Kind::Bcc | Kind::Bmi | Kind::Bpl | Kind::Bvs
        | Kind::Bvc | Kind::Bhi | Kind::Bls | Kind::Bge | Kind::Blt | Kind::Bgt | Kind::Ble => {
            if cx.flags.passes((kind as u32).wrapping_sub(Kind::Beq as u32)) {
                jump!((cx.here(i) + 8).wrapping_add(word.imm), 0, {});
            }
        }
        _ => return cx.leave(i),
        }
    }
    next!()
}

/// What is at an address that is `near7`.
#[inline(always)]
fn near<const SIZE: u32>(system: &System, addr: u32) -> u32 {
    match SIZE {
        4 => system.read_near7::<u32>(addr),
        2 => system.read_near7::<u16>(addr) as u32,
        _ => system.read_near7::<u8>(addr) as u32,
    }
}

/// A load from `addr`, which is not `near7`, whose base becomes `moved` if it does.
#[inline(never)]
fn far_load<const SIZE: u32, const SIGNED: bool>(
    cx: &mut Arm,
    r: &mut Registers,
    system: &mut System,
    words: &Words,
    i: usize,
    [addr, moved]: [u32; 2],
) {
    let word = &words[i % WORDS].op;
    cx.lend_clock(system, i);
    let raw = match SIZE {
        4 => system.load7::<u32>(addr, Access::NONSEQ),
        2 => system.load7::<u16>(addr, Access::NONSEQ) as u32,
        _ => system.load7::<u8>(addr, Access::NONSEQ) as u32,
    };
    system.now[ARM7] += 2;
    if word.shift & BACK != 0 {
        r[word.n as usize] = moved;
    }
    r[word.d as usize] = loaded::<SIZE, SIGNED>(raw, addr);
    after(cx, r, system, words, i)
}

/// A store there.
#[inline(never)]
fn far_store<const SIZE: u32>(
    cx: &mut Arm,
    r: &mut Registers,
    system: &mut System,
    words: &Words,
    i: usize,
    [addr, moved]: [u32; 2],
) {
    let word = &words[i % WORDS].op;
    cx.lend_clock(system, i);
    let value = r[word.d as usize];
    match SIZE {
        4 => system.store7(addr, value, Access::NONSEQ),
        2 => system.store7(addr, value as u16, Access::NONSEQ),
        _ => system.store7(addr, value as u8, Access::NONSEQ),
    }
    if word.shift & BACK != 0 {
        r[word.n as usize] = moved;
    }
    after(cx, r, system, words, i)
}

/// Goes on after the instruction at `i`, which the console's clock was lent for.
#[inline(always)]
fn after(cx: &mut Arm, r: &mut Registers, system: &mut System, words: &Words, i: usize) {
    cx.take_clock(system, i);
    cx.broken = i + 1;
    if system.stop {
        return cx.leave(i + 1);
    }
    go_on(cx, r, system, words, i + 1)
}

/// Runs ARM code from where the ARM7 is until something is for `Cpu::step` or the run is over.
#[inline(never)]
pub fn run(code: &mut Option<Box<Code>>, cpu: &mut Cpu, system: &mut System, end: u64, waiting: bool) -> Left {
    let pc = cpu.r[15].wrapping_sub(8);
    let entered = system.now[ARM7];
    let Some(from) = place(system, pc) else { return Left::Elsewhere };
    // What was fetched ahead is what runs, whatever memory has by now.
    let ahead = [pc, pc + 4].map(|at| system.read_near7::<u32>(at));
    if cpu.pipe != ahead || pc & 3 != 0 || entered >= end {
        return Left::Step;
    }
    let Code { words, lines, registers: r } = &mut **code.get_or_insert_with(|| Box::new(Code::new()));
    let cycles = (end - entered).div_ceil(2);
    let now = cycles.min(AT_ONCE);
    let mut cx = Arm {
        till: from as isize + now as isize,
        end: entered + now * 2,
        base: pc.wrapping_sub(from as u32 * 4),
        broken: NOWHERE,
        landed: NOWHERE,
        waiting,
        flags: Flags::of(cpu.cpsr),
        out: Out::Look,
        at: from,
        lines,
        cpu,
    };
    r[..16].copy_from_slice(&cx.cpu.r);
    let mut i = from;
    loop {
        if !same(&cx.lines[i / LINE], line_at(system, i)) {
            look(&mut cx, system, words, i);
        }
        if i >= if i < OWN { SHARED_SIZE / 4 } else { WORDS } - LINE {
            cx.leave(i);
            break;
        }
        let word = &words[i];
        (word.real)(&mut cx, r, system, words, word, i);
        i = cx.at;
        if let Out::Leave = cx.out {
            break;
        }
    }
    let now = cx.now(i);
    if now == entered {
        return Left::Step;
    }
    let pc = cx.here(i);
    let (broken, landed) = (cx.broken == i, cx.landed == i);
    let cpu = cx.cpu;
    cpu.r[..15].copy_from_slice(&r[..15]);
    cpu.r[15] = pc.wrapping_add(8);
    cpu.cpsr = cx.flags.put(cpu.cpsr);
    cpu.pipe = [pc, pc + 4].map(|at| system.read_near7::<u32>(at));
    cpu.fetch = if broken { Access::NONSEQ } else { Access::SEQ }.code();
    cpu.ran_on(landed);
    system.now[ARM7] = now;
    system.pc7 = pc + 4;
    Left::Step
}
