//! What each kind of instruction does, and going from one to the next.

use intact_arm::bus::{Access, Bus};
use intact_arm::cpu::{Cpu, I, Mode, Q, T};

use super::decode::{
    BACK, CROSSES, Code, DOWN, HALF, Kind, LATER, LINE, Line, MAIN,
    Op, PASSES_ON, PAYS, POST, WORDS, Word, look,
};
use super::{AT_ONCE, Flags, Left, Quick, RETURNS, Registers, Unsettled, shift_by};
use crate::bus9::{Bus9, FILL_MAIN};
use crate::cp15::{CODE_CACHED, Tcm};
use crate::mem::Unit;
use crate::system::{ARM9, DTCM_SIZE, ITCM_SIZE, MAIN_SIZE, System};

type Words = [Word; WORDS];
type Lines = [Line; WORDS / LINE];

/// Runs the instruction at `i` and those after it until `Arm::out` says why not to go on. No more
/// than six arguments, here and where one hands on to another: more would not fit x86-64's
/// registers, and the calls no longer be jumps.
pub type Run = fn(&mut Arm, &mut Registers, &mut System, &Words, &Word, usize);

/// What comes after a row.
#[derive(Clone, Copy)]
enum Out {
    /// To go on at `Arm::at`, once its line has been looked at.
    Look,
    /// The quick way ends before `Arm::at`.
    Leave,
    /// It ends with a jump to `Arm::to`, the clock being `Arm::late`.
    Far,
    /// One instruction has run, and the next is at `Arm::at`.
    Next,
}

/// No place: none is this far.
const NOWHERE: usize = usize::MAX / 2;

/// What an instruction works on besides the registers and the console. A place is where in `Code`
/// an instruction is.
pub struct Arm<'a> {
    /// The clock less the place of the instruction to run: a fetch takes a tick, and data that is
    /// near is moved meanwhile, so most leave this alone.
    late: u64,
    /// The place of the instruction during which the first of the next line is fetched, where that
    /// may not be in the cache: whatever asks the time from there on has `settle` look first.
    due: usize,
    /// How long that takes at most, while `due` is a place.
    margin: u64,
    /// When the run ends. Whatever changes `late` sees to it that the rest of the line can begin
    /// before then.
    end: u64,
    /// The place after the last instruction that gives a register late. What the ones after wait
    /// for it (`Word::pays`) is in `late` then.
    late_at: usize,
    /// The place after the last instruction that leaves the next fetch not sequential.
    broken: usize,
    /// Where the last jump went.
    landed: usize,
    /// The instruction that waited for a register last, and how long.
    waited: (usize, u64),
    /// Where place 0 would be, going on from the line the code runs in.
    base: u32,
    /// The line it runs in, as `guarded` has it.
    guard: u32,
    flags: Flags,
    /// How far code may be in the ITCM, and `Tcm::itcm_end`.
    inner_end: u32,
    itcm_end: u32,
    reads: Tcm,
    writes: Tcm,
    out: Out,
    at: usize,
    /// The target of a jump that left, bit 0 the state.
    to: u32,
    /// The registers late for the instruction at `landed`, as `Unsettled::late`.
    pending: u32,
    /// Those that `cpu` has as late.
    held: u32,
    /// An interrupt was waiting as the console's run began.
    waiting: bool,
    /// Where that was.
    from: usize,
    lines: &'a mut Lines,
    cpu: &'a mut Cpu,
}

/// More than the rest of a line and a fetch take.
const ONCE_MORE: u64 = 128;

/// An offset in the ITCM or in main memory, told apart.
const IN_MAIN: u32 = 0x0200_0000;

/// How far from the start of the line that runs opcodes have been fetched or will be with no look
/// at whether they changed.
const FETCHED: u32 = 40;

impl Arm<'_> {
    #[inline(always)]
    fn leave(&mut self, i: usize) {
        self.out = Out::Leave;
        self.at = i;
    }

    /// Where the instruction at `i` is.
    #[inline(always)]
    fn here(&self, i: usize) -> u32 {
        self.base.wrapping_add(i as u32 * 4)
    }

    /// Whether the run ends before the last instruction in the line of `word`, at `i`, can begin.
    #[inline(always)]
    fn ends_in_line(&self, late: u64, word: &Word, i: usize) -> bool {
        late.wrapping_add(i as u64 + word.rest as u64 + self.margin) >= self.end
    }

    /// Looks whether the fetch of the next line's first instruction is to come, in the line of
    /// main memory that `i` is in and whose instruction after it has been fetched; false where
    /// that line is not one for the cache, or not the next in memory either.
    #[inline(always)]
    fn look_ahead(&mut self, system: &System, i: usize) -> bool {
        (self.due, self.margin) = (NOWHERE, 0);
        if i % LINE == LINE - 1 || i >= MAIN {
            return true;
        }
        let next = (self.here(i) & !31).wrapping_add(32);
        if next % MAIN_SIZE as u32 == 0 {
            return false;
        }
        if system.cp15.code.knows(next) {
            return true;
        }
        (self.due, self.margin) = (i / LINE * LINE + CROSSES, FILL_MAIN + 1);
        system.cp15.main_attributes(next) & CODE_CACHED != 0
    }

    /// Sets `late` right for the instruction at `i` past its fetch.
    #[inline(always)]
    fn settle(&mut self, system: &mut System, i: usize) {
        if i >= self.due {
            self.settle_due(system);
        }
    }

    #[inline(never)]
    fn settle_due(&mut self, system: &mut System) {
        // Nothing since then took more than its own fetch.
        system.now[ARM9] = self.late.wrapping_add(self.due as u64);
        system.fetch_time(self.here(self.due) + 8);
        self.late = system.now[ARM9].wrapping_sub(self.due as u64 + 1);
        (self.due, self.margin) = (NOWHERE, 0);
    }

    /// Whether a write of `size` bytes at `at`, as `guarded` has it, reaches the line that runs.
    #[inline(always)]
    fn is_near(&self, at: u32, size: u32) -> bool {
        at.wrapping_sub(self.guard).wrapping_add(size - 1) < FETCHED + size - 1
    }

    /// The same for one at `addr`, wherever that is.
    #[inline(always)]
    fn writes_near(&self, addr: u32, size: u32) -> bool {
        let addr = addr & !3;
        // From one memory into another, or into a copy of its own start: seldom, so left to `step`.
        if (addr ^ addr.wrapping_add(size - 1)) >= ITCM_SIZE as u32 {
            return true;
        }
        if addr < self.writes.itcm_end {
            self.is_near(addr & (ITCM_SIZE as u32 - 1), size)
        } else {
            addr >> 24 == 2 && self.is_near(addr & (MAIN_SIZE as u32 - 1) | IN_MAIN, size)
        }
    }

    /// Whether what is read at `addr` is in the DTCM.
    #[inline(always)]
    fn reads_own(&self, addr: u32) -> bool {
        addr & self.reads.dtcm_mask == self.reads.dtcm_base && addr >= self.reads.itcm_end
    }

    #[inline(always)]
    fn writes_own(&self, addr: u32) -> bool {
        addr & self.writes.dtcm_mask == self.writes.dtcm_base && addr >= self.writes.itcm_end
    }

    /// The ticks that `word`, at `i`, waits for a register besides what others took for it.
    #[inline(always)]
    fn waits(&self, word: &Word, i: usize) -> u64 {
        // Nothing before it gives anything where it came by a jump.
        match i.wrapping_sub(self.late_at) {
            0 => (word.waits & 15) as u64,
            1 => (word.waits >> 4 & 1) as u64,
            _ => 0,
        }
    }

    /// Whether `word`, at `i`, waits only after a fetch that is to come, and may then be left to
    /// `step`, which would fetch again.
    #[inline(always)]
    fn waits_for_fetch(&self, word: &Word, i: usize) -> bool {
        i >= self.due && word.kind.may_leave()
    }

    /// What `late` has in it for the instruction at `i` to come, which `step` would only take with
    /// that.
    #[inline(always)]
    fn ahead(&self, words: &Words, i: usize) -> u64 {
        let pays = |i: usize| words[(i - 1) % WORDS].pays;
        if self.waited.0 == i {
            self.waited.1
        } else if self.late_at == i {
            (pays(i) & PAYS) as u64
        } else if self.late_at.wrapping_add(1) == i && pays(i - 1) & LATER != 0 {
            (pays(i - 1) & PAYS) as u64
        } else {
            0
        }
    }

    /// Sets the console's clock for what the instruction at `i` does after its fetch.
    #[inline(always)]
    fn lend_clock(&mut self, system: &mut System, i: usize) {
        self.settle(system, i);
        system.now[ARM9] = self.late.wrapping_add(i as u64 + 1);
        system.fetched_from = Some(0);
    }

    /// Takes it back; whether to go on after `word`, at `i`.
    #[inline(always)]
    fn take_clock(&mut self, system: &System, word: &Word, i: usize) -> bool {
        let late = system.now[ARM9].wrapping_sub(i as u64 + 1);
        self.late = late.wrapping_add((word.pays & PAYS) as u64);
        if system.stop || self.ends_in_line(late, word, i) {
            self.leave(i + 1);
            return false;
        }
        true
    }

    /// Notes in the console which line the last fetch was in, the next instruction being the one
    /// at `i`.
    #[inline(always)]
    fn fetched_before(&self, system: &mut System, i: usize) {
        if self.guard & IN_MAIN != 0 {
            system.cp15.code_line = (self.here(i) + 4) & !31;
        }
    }

    /// The registers late for the instruction at `i`, as `Cpu` keeps them.
    fn delayed(&self, words: &Words, i: usize) -> u32 {
        if self.landed == i {
            return self.pending;
        }
        let gave = |i: usize| words[i % WORDS].gives as u32;
        if self.late_at == i {
            let gives = gave(i - 1);
            let bit = 1 << (gives & 15);
            return if gives & HALF as u32 != 0 { bit << 16 | bit } else { bit };
        }
        if self.late_at.wrapping_add(1) == i {
            let gives = gave(i - 2);
            let bit = 1 << (gives & 15);
            if gives & HALF as u32 != 0 && self.needs(i - 1) & bit == 0 {
                return bit;
            }
        }
        0
    }

    /// Those of them late for the one after it too, with that at `i` the first of its line and not
    /// waiting for them: they are what a line doesn't tell.
    #[inline(always)]
    fn late_for_second(&self, words: &Words, i: usize) -> u32 {
        let late = if self.late_at == i { self.delayed(words, i) >> 16 } else { 0 };
        if self.needs(i) & late != 0 { 0 } else { late }
    }

    /// Whether the instruction at `i`, a line's second, waits for one of the line before, which its
    /// own line doesn't tell.
    #[inline(always)]
    fn waits_unseen(&self, words: &Words, i: usize) -> bool {
        i % LINE == 1 && self.late_at.wrapping_add(1) == i && self.delayed(words, i) & self.needs(i) != 0
    }

    /// The registers that the instruction at `i` waits for, as bits; its line has been looked at.
    #[inline(always)]
    fn needs(&self, i: usize) -> u32 {
        self.lines[i / LINE % (WORDS / LINE)].needs[i % LINE] as u32
    }
}

/// `m` shifted as the instruction says, and the carry out.
#[inline(always)]
pub fn operand(word: &Op, value: u32) -> (u32, u32) {
    let by = word.amount as u32;
    let carry = match word.shift & 7 {
        0 => value >> (32 - by & 31),
        _ => value >> (by - 1 & 31),
    };
    (shifted(word, value), carry & 1)
}

/// `operand` without the carry out, with nothing to be guessed on the way.
#[inline(always)]
pub fn shifted(word: &Op, value: u32) -> u32 {
    let sign = (value as i32 >> 31) as u32;
    let above = value & word.imm as i8 as u32 | sign & (word.imm >> 8) as i8 as u32;
    let below = value & (word.imm >> 16) as i8 as u32;
    (((above as u64) << 32 | below as u64) >> (word.imm >> 24 & 63)) as u32
}

/// The same for a transfer that may go down by it.
#[inline(always)]
pub fn offset(word: &Op, value: u32) -> u32 {
    let value = shifted(word, value);
    if word.shift & DOWN != 0 { value.wrapping_neg() } else { value }
}

/// Does operation `operation` without setting the flags; those that only test do nothing.
#[inline(always)]
pub fn plain(operation: u32, a: u32, b: u32, carry: u32) -> u32 {
    match operation {
        0 => a & b,
        1 => a ^ b,
        2 => a.wrapping_sub(b),
        3 => b.wrapping_sub(a),
        4 => a.wrapping_add(b),
        5 => a.wrapping_add(b).wrapping_add(carry),
        6 => a.wrapping_add(!b).wrapping_add(carry),
        7 => b.wrapping_add(!a).wrapping_add(carry),
        12 => a | b,
        13 => b,
        14 => a & !b,
        _ => !b,
    }
}

/// The same setting the flags, `carry` being the shifter's.
#[inline(always)]
pub fn flagged(flags: &mut Flags, operation: u32, a: u32, b: u32, carry: u32) -> u32 {
    match operation {
        2 | 10 => flags.sub(a, b),
        3 => flags.sub(b, a),
        4 | 11 => flags.add(a, b),
        5 => flags.adc(a, b),
        6 => flags.adc(a, !b),
        7 => flags.adc(b, !a),
        _ => {
            let result = match operation {
                0 | 8 => a & b,
                1 | 9 => a ^ b,
                _ => plain(operation, a, b, 0),
            };
            flags.nz(result);
            flags.c = carry;
            result
        }
    }
}

/// The lowest address of a block transfer whose base is `base`, and what that becomes.
#[inline(always)]
pub fn block(word: &Op, base: u32) -> (u32, u32) {
    let (steps, all) = (word.amount as u32 * 4, word.s as u32 * 4);
    if word.shift & DOWN != 0 {
        (base.wrapping_sub(steps), base.wrapping_sub(all))
    } else {
        (base.wrapping_add(steps), base.wrapping_add(all))
    }
}

/// What a load gives of the aligned unit `raw` at `addr`.
#[inline(always)]
pub fn loaded<const SIZE: u32, const SIGNED: bool>(raw: u32, addr: u32) -> u32 {
    match (SIZE, SIGNED) {
        (4, _) => raw.rotate_right((addr & 3) * 8),
        (2, true) => raw as u16 as i16 as u32,
        (_, true) => raw as u8 as i8 as u32,
        _ => raw,
    }
}

#[inline(always)]
pub fn get<const SIZE: u32>(memory: &[u8], at: usize) -> u32 {
    match SIZE {
        4 => u32::get(memory, at),
        2 => u16::get(memory, at) as u32,
        _ => u8::get(memory, at) as u32,
    }
}

#[inline(always)]
pub fn put<const SIZE: u32>(memory: &mut [u8], at: usize, value: u32) {
    match SIZE {
        4 => value.put(memory, at),
        2 => (value as u16).put(memory, at),
        _ => (value as u8).put(memory, at),
    }
}

/// The line of 32 bytes that offset `at` is in.
#[inline(always)]
fn line_of<const SIZE: usize>(memory: &[u8; SIZE], at: u32) -> &[u8; 32] {
    &memory.as_chunks::<32>().0[at as usize / 32 % (SIZE / 32)]
}

/// Whether two lines are, without the call that `==` makes.
#[inline(always)]
pub fn same(a: &[u8; 32], b: &[u8; 32]) -> bool {
    // Which only pays where it is optimised.
    if RETURNS {
        return a == b;
    }
    let words = |line: &[u8; 32]| -> [u64; 4] {
        std::array::from_fn(|n| u64::from_ne_bytes(line.as_chunks::<8>().0[n]))
    };
    let (a, b) = (words(a), words(b));
    (a[0] ^ b[0]) | (a[1] ^ b[1]) | (a[2] ^ b[2]) | (a[3] ^ b[3]) == 0
}

macro_rules! table {
    ($run:ident $from:literal) => {
        table!(@ $run $from 0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15)
    };
    (@ $run:ident $from:literal $($high:literal)*) => {
        [$(table!(@@ $run $from $high 0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15),)*]
    };
    (@@ $run:ident $from:literal $high:literal $($low:literal)*) => {
        [$($run::<{ $from + $high * 16 + $low }> as Run,)*]
    };
}

/// What `run` has at `K` for `Kind` `K`, where that is on a condition.
pub const ON_CONDITION: usize = 256;
/// No instruction, for what comes after one.
const NONE: usize = usize::MAX;

/// By `Kind`, and then those on a condition.
pub static RUNS: [Run; 512] = {
    let tables = [table!(any 0), table!(any 256)];
    let mut runs = [tables[0][0][0]; 512];
    let mut i = 0;
    while i < 512 {
        runs[i] = tables[i / 256][i / 16 % 16][i % 16];
        i += 1;
    }
    runs
};

/// One instruction of `Kind` `K` and no more.
fn alone<const K: usize>(
    cx: &mut Arm,
    r: &mut Registers,
    system: &mut System,
    words: &Words,
    word: &Word,
    i: usize,
) {
    run::<K, NONE, true>(cx, r, system, words, word, i)
}

fn any<const K: usize>(
    cx: &mut Arm,
    r: &mut Registers,
    system: &mut System,
    words: &Words,
    word: &Word,
    i: usize,
) {
    run::<K, NONE, RETURNS>(cx, r, system, words, word, i)
}

/// `any` for two in the same line, that take one jump between them.
fn both<const K: usize, const THEN: usize>(
    cx: &mut Arm,
    r: &mut Registers,
    system: &mut System,
    words: &Words,
    word: &Word,
    i: usize,
) {
    run::<K, THEN, RETURNS>(cx, r, system, words, word, i)
}

/// What runs an instruction, `first` in `RUNS`, and all after it, the next in its line being
/// `then`.
pub fn run_before(first: usize, then: Option<usize>) -> Run {
    then.and_then(|then| in_a_row(first, then)).unwrap_or(RUNS[first])
}

/// Where in a list `RUNS`' instructions are, by their place in `RUNS`.
const fn places<const N: usize>(list: [usize; N]) -> [u8; 512] {
    let mut places = [NOT_THERE; 512];
    let mut i = 0;
    while i < N {
        places[list[i]] = i as u8;
        i += 1;
    }
    places
}
const NOT_THERE: u8 = !0;

/// `in_a_row`, which finds `both::<K, THEN>` for a `K` of the first list and a `THEN` of the
/// second.
macro_rules! pairs {
    ($firsts:tt $thens:tt) => {
        /// What runs the instruction that `RUNS` has at `first` and the one at `then` after it,
        /// where the two have a function between them.
        fn in_a_row(first: usize, then: usize) -> Option<Run> {
            const FIRSTS: [u8; 512] = places(pairs!(@ list $firsts));
            const THENS: [u8; 512] = places(pairs!(@ list $thens));
            const COUNT: usize = pairs!(@ list $thens).len();
            static PAIRS: &[[Run; COUNT]] = pairs!(@ rows $firsts $thens);
            // An unoptimised build would gain nothing from it.
            if RETURNS {
                return None;
            }
            PAIRS.get(FIRSTS[first] as usize)?.get(THENS[then] as usize).copied()
        }
    };
    (@ list [$($kind:ident)*]) => {
        [$(Kind::$kind as usize,)*]
    };
    (@ rows [$($first:ident)*] $thens:tt) => {
        &[$(pairs!(@ row $first $thens),)*]
    };
    (@ row $first:ident [$($then:ident)*]) => {
        [$(both::<{ if RETURNS { 0 } else { Kind::$first as usize } }, { if RETURNS { NONE } else { Kind::$then as usize } }>,)*]
    };
}

pairs! {
    [Ldr LdrPc Str CmpIs CmpRs AddI MovR MovI MovX AndIs SubI Ldrh Ldrsh AddR SubR OrrX]
    [Ldr LdrPc Str CmpIs CmpRs AddI MovR MovI MovX AndIs SubI Ldrh Ldrsh AddR SubR OrrX
     Strh Ldm Bx Bl Beq Bne Blt]
}

/// Goes on with the instruction at `i`.
#[inline(always)]
fn go_on(cx: &mut Arm, r: &mut Registers, system: &mut System, words: &Words, i: usize) {
    let word = &words[i % WORDS];
    (word.run)(cx, r, system, words, word, i)
}

pub const fn kind_of(at: usize) -> Kind {
    let at = if at == NONE { at } else { at % ON_CONDITION };
    if at < Kind::ALL.len() { Kind::ALL[at] } else { Kind::Step }
}

/// Runs an instruction that `RUNS` has at `K`, then the next, at `THEN` or not known; or with
/// `ALONE` none.
#[inline(always)]
fn run<const K: usize, const THEN: usize, const ALONE: bool>(
    cx: &mut Arm,
    r: &mut Registers,
    system: &mut System,
    words: &Words,
    word: &Word,
    i: usize,
) {
    let kind = const { kind_of(K) };
    let (d, n, m) = (word.d as usize, word.n as usize, word.m as usize);
    macro_rules! next {
        () => {
            if ALONE {
                cx.out = Out::Next;
                cx.at = i + 1;
                return;
            } else if THEN == NONE {
                return go_on(cx, r, system, words, i + 1);
            } else {
                return run::<THEN, NONE, ALONE>(cx, r, system, words, &words[(i + 1) % WORDS], i + 1);
            }
        };
    }
    if K != NONE && K >= ON_CONDITION && !cx.flags.pass(word.cond) {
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
    // For before anything is done that can't be done twice.
    macro_rules! settle {
        () => {
            if ALONE {
                cx.settle(system, i);
            } else if i >= cx.due {
                return settle_first(cx, r, system, words, word, i);
            }
        };
    }
    // Takes `$more` ticks besides the fetch's, unless the run may end then.
    macro_rules! take {
        ($more:expr) => {{
            settle!();
            let late = cx.late.wrapping_add($more as u64);
            if !ALONE && cx.ends_in_line(late, word, i) {
                return cx.leave(i);
            }
            cx.late = late;
        }};
    }
    // Notes that it gives a register late.
    macro_rules! give {
        () => {{
            cx.late_at = i + 1;
            cx.late = cx.late.wrapping_add((word.pays & PAYS) as u64);
        }};
    }
    // Where a transfer goes, and what its base becomes.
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
            let addr = if $size == 2 { addr & !1 } else { addr };
            let raw = if system.cp15.data.knows(addr) {
                get::<$size>(&system.main[..], addr as usize & (MAIN_SIZE - 1))
            } else if cx.reads_own(addr) {
                get::<$size>(&system.dtcm[..], addr as usize & (DTCM_SIZE - 1))
            } else {
                return usual_load::<$size, $signed, ALONE>(cx, r, system, words, i, [addr, moved]);
            };
            if word.shift & BACK != 0 {
                r[n] = moved;
            }
            r[d] = loaded::<$size, $signed>(raw, addr);
            cx.broken = i + 1;
            give!();
        }};
    }
    macro_rules! store {
        ($offset:expr, $size:expr) => {{
            let (addr, moved) = address!($offset);
            let addr = if $size == 2 { addr & !1 } else { addr };
            if system.cp15.data.changed(addr) {
                let at = addr as usize & (MAIN_SIZE - 1);
                if cx.is_near(at as u32 | IN_MAIN, 1) {
                    return cx.leave(i);
                }
                put::<$size>(&mut system.main[..], at, r[d]);
            } else if cx.writes_own(addr) {
                put::<$size>(&mut system.dtcm[..], addr as usize & (DTCM_SIZE - 1), r[d]);
            } else {
                return usual_store::<$size, ALONE>(cx, r, system, words, i, [addr, moved]);
            }
            if word.shift & BACK != 0 {
                r[n] = moved;
            }
            cx.broken = i + 1;
        }};
    }
    // `$more` is what it takes besides its fetch and the two after.
    macro_rules! jump {
        ($to:expr, $more:expr) => {
            jump!($to, $more, ALONE)
        };
        ($to:expr, $more:expr, $alone:tt) => {{
            let to: u32 = $to;
            settle!();
            cx.from = i;
            let now = cx.late.wrapping_add(i as u64 + 1 + $more);
            cx.pending = if word.waits & PASSES_ON != 0 && cx.late_at == i {
                1 << (words[(i - 1) % WORDS].gives & 15)
            } else {
                0
            };
            return land::<$alone>(cx, r, system, words, to, now);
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
        // Without the flags these are something else.
        Kind::TstI | Kind::TstR | Kind::TstX | Kind::TeqI | Kind::TeqR | Kind::TeqX
        | Kind::CmpI | Kind::CmpR | Kind::CmpX | Kind::CmnI | Kind::CmnR | Kind::CmnX
        | Kind::Step => return cx.leave(i),
        Kind::Nothing => {}
        Kind::Place => r[d] = (cx.here(i) + 8).wrapping_add(word.imm),
        Kind::Clz => r[d] = r[m].leading_zeros(),
        Kind::By => {
            take!(1);
            cx.broken = i + 1;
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
            let sets = word.imm != 0;
            take!(if sets { 3 } else { 1 });
            let mut result = r[m].wrapping_mul(r[word.s as usize]);
            if kind == Kind::Mla {
                result = result.wrapping_add(r[n]);
            }
            if sets {
                cx.flags.nz(result);
            } else {
                give!();
            }
            r[d] = result;
        }
        Kind::Long => {
            let sets = word.imm & 1 != 0;
            take!(if sets { 4 } else { 2 });
            let (by, times) = (r[word.s as usize], r[m]);
            let product = if word.imm & 4 != 0 {
                (times as i32 as i64).wrapping_mul(by as i32 as i64) as u64
            } else {
                times as u64 * by as u64
            };
            let more = if word.imm & 2 != 0 { (r[n] as u64) << 32 | r[d] as u64 } else { 0 };
            let result = product.wrapping_add(more);
            if sets {
                cx.flags.n = (result >> 32) as u32;
                cx.flags.z = (result != 0) as u32;
            } else {
                give!();
            }
            r[d] = result as u32;
            r[n] = (result >> 32) as u32;
        }
        Kind::Halves => {
            let half = |value: u32, top: bool| (if top { value >> 16 } else { value }) as i16 as i32;
            let (op, times) = (word.imm, r[m]);
            let by = half(r[word.s as usize], op & 0x40 != 0);
            let x = op & 0x20 != 0;
            let halves = half(times, x).wrapping_mul(by);
            let wide = (times as i32 as i64 * by as i64 >> 16) as i32;
            let (result, adds) = match op >> 21 & 3 {
                0 => (halves, true),
                1 => (wide, !x),
                2 => {
                    take!(1);
                    let sum = ((r[d] as u64) << 32 | r[n] as u64).wrapping_add(halves as i64 as u64);
                    r[n] = sum as u32;
                    ((sum >> 32) as i32, false)
                }
                _ => (halves, false),
            };
            r[d] = if adds {
                let (sum, overflow) = result.overflowing_add(r[n] as i32);
                if overflow {
                    cx.cpu.cpsr |= Q;
                }
                sum as u32
            } else {
                result as u32
            };
            give!();
        }
        Kind::LdrPc => {
            let addr = (cx.here(i) + 8).wrapping_add(word.imm);
            let raw = if system.cp15.data.knows(addr) {
                u32::get(&system.main[..], addr as usize & (MAIN_SIZE - 1))
            } else if addr < cx.itcm_end {
                // Never at once with a fetch.
                take!(1);
                u32::get(&system.itcm[..], addr as usize & (ITCM_SIZE - 1))
            } else {
                return usual_load::<4, false, ALONE>(cx, r, system, words, i, [addr, addr]);
            };
            r[d] = loaded::<4, false>(raw, addr);
            cx.broken = i + 1;
            give!();
        }
        Kind::Ldr => load!(word.imm, 4, false),
        Kind::Ldrb => load!(word.imm, 1, false),
        Kind::Str => store!(word.imm, 4),
        Kind::Strb => store!(word.imm, 1),
        Kind::LdrR => load!(offset(word, r[m]), 4, false),
        Kind::LdrbR => load!(offset(word, r[m]), 1, false),
        Kind::StrR => store!(offset(word, r[m]), 4),
        Kind::StrbR => store!(offset(word, r[m]), 1),
        Kind::Ldrh => load!(word.imm, 2, false),
        Kind::Ldrsb => load!(word.imm, 1, true),
        Kind::Ldrsh => load!(word.imm, 2, true),
        Kind::Strh => store!(word.imm, 2),
        Kind::LdrhR => load!(offset(word, r[m]), 2, false),
        Kind::LdrsbR => load!(offset(word, r[m]), 1, true),
        Kind::LdrshR => load!(offset(word, r[m]), 2, true),
        Kind::StrhR => store!(offset(word, r[m]), 2),
        Kind::Ldrd | Kind::Strd => {
            let by = if word.s != 0 { offset(word, r[m]) } else { word.imm };
            let (addr, moved) = address!(by);
            let addr = addr & !7;
            if kind == Kind::Strd && cx.writes_near(addr, 8) {
                return cx.leave(i);
            }
            cx.lend_clock(system, i);
            if kind == Kind::Ldrd {
                let low = system.load9(addr, Access::NONSEQ);
                let high = system.load9(addr | 4, Access::SEQ);
                if word.shift & BACK != 0 {
                    r[n] = moved;
                }
                (r[d], r[d + 1]) = (low, high);
                cx.late_at = i + 1;
            } else {
                system.store9(addr, r[d], Access::NONSEQ);
                system.store9(addr | 4, r[d + 1], Access::SEQ);
                if word.shift & BACK != 0 {
                    r[n] = moved;
                }
            }
            cx.broken = i + 1;
            if !cx.take_clock(system, word, i) && !ALONE {
                return;
            }
        }
        Kind::Swp | Kind::Swpb => {
            if cx.writes_near(r[n], 4) {
                return cx.leave(i);
            }
            settle!();
            return swap::<ALONE>(cx, r, system, words, word, i);
        }
        Kind::Ldm | Kind::LdmJump => {
            settle!();
            let (from, moved) = block(word, r[n]);
            cx.lend_clock(system, i);
            let Some((memory, mask)) = system.words9(from, word.s as u32, false) else {
                return usual_block::<false, ALONE>(cx, r, system, words, word, i);
            };
            if word.shift & BACK != 0 {
                r[n] = moved;
            }
            let (mut list, mut at) = (word.imm, from as usize & !3);
            let mut last = 0;
            while list != 0 {
                last = u32::get(memory, at & mask);
                r[list.trailing_zeros() as u8 as usize] = last;
                at += 4;
                list &= list - 1;
            }
            if kind == Kind::LdmJump {
                (cx.from, cx.pending) = (i, 0);
                let now = system.now[ARM9] + 2;
                return land::<ALONE>(cx, r, system, words, loaded_target(system, last), now);
            }
            cx.late_at = i + 1;
            cx.broken = i + 1;
            if !cx.take_clock(system, word, i) && !ALONE {
                return;
            }
        }
        Kind::Stm => {
            let (from, moved) = block(word, r[n]);
            if cx.writes_near(from, word.s as u32 * 4) {
                return cx.leave(i);
            }
            settle!();
            cx.lend_clock(system, i);
            let Some((memory, mask)) = system.words9(from, word.s as u32, true) else {
                return usual_block::<true, ALONE>(cx, r, system, words, word, i);
            };
            let (mut list, mut at) = (word.imm, from as usize & !3);
            while list != 0 {
                r[list.trailing_zeros() as u8 as usize].put(memory, at & mask);
                at += 4;
                list &= list - 1;
            }
            if word.shift & BACK != 0 {
                r[n] = moved;
            }
            cx.broken = i + 1;
            if !cx.take_clock(system, word, i) && !ALONE {
                return;
            }
        }
        Kind::B => jump!((cx.here(i) + 8).wrapping_add(word.imm), 0),
        Kind::Bl => {
            let back = cx.here(i) + 4;
            r[14] = back;
            jump!((back + 4).wrapping_add(word.imm), 0)
        }
        Kind::Jump => jump!(r[m] & !3, 0),
        Kind::Bx => jump!(r[m], 0),
        Kind::Blx => {
            // Which may run this again: before r14 changes.
            settle!();
            let to = r[m];
            r[14] = cx.here(i) + 4;
            jump!(to, 0)
        }
        Kind::LdrJump => {
            let (addr, moved) = address!(word.imm);
            cx.lend_clock(system, i);
            let raw = system.load9(addr, Access::NONSEQ);
            if word.shift & BACK != 0 {
                r[n] = moved;
            }
            cx.late = system.now[ARM9].wrapping_sub(i as u64 + 1);
            let to = loaded_target(system, loaded::<4, false>(raw, addr));
            if system.stop {
                jump!(to, 2, true);
            }
            jump!(to, 2)
        }
        Kind::Enter => {
            settle!();
            return match enters::<RETURNS>(cx, system, word, i) {
                Enters::No => {}
                Enters::Yes => (word.real)(cx, r, system, words, word, i),
                Enters::Late => enter_late(cx, r, system, words, word, i),
            };
        }
        Kind::Wait => {
            let ticks = cx.waits(word, i);
            if ticks != 0 {
                if cx.waits_for_fetch(word, i) {
                    return cx.leave(i);
                }
                take!(ticks);
                cx.waited = (i, ticks);
            }
            return RUNS[word.at() % 512](cx, r, system, words, word, i);
        }
        Kind::Status => {
            take!(1);
            r[d] = cx.flags.put(cx.cpu.cpsr);
        }
        Kind::SetStatus => {
            let old = cx.flags.put(cx.cpu.cpsr);
            let new = old & !word.imm | r[m] & word.imm | 0x10;
            // Another mode or state is `step`'s, and an interrupt let in.
            let kept = (new ^ old) & (0x1F | T) == 0 && old & 0x1F != Mode::User as u32;
            if !kept || new & I == 0 && cx.waiting {
                return cx.leave(i);
            }
            take!(if word.imm & 0xFF_FFFF == 0 { 0 } else { 2 });
            cx.cpu.cpsr = new;
            cx.flags = Flags::of(new);
        }
        Kind::Cache => {
            if cx.cpu.mode() == Mode::User as u32 {
                return cx.leave(i);
            }
            cx.lend_clock(system, i);
            Bus9(system).write_cp15(word.imm, r[d]);
            if !cx.take_clock(system, word, i) && !ALONE {
                return;
            }
        }
        // What is left is a branch on a condition.
        _ => {
            if cx.flags.passes((kind as u32).wrapping_sub(Kind::Beq as u32)) {
                jump!((cx.here(i) + 8).wrapping_add(word.imm), 0);
            }
        }
        }
    }
    next!()
}

/// What a load into r15 makes the target of its jump, bit 0 the state.
#[inline(always)]
fn loaded_target(system: &System, value: u32) -> u32 {
    if system.cp15.loads_switch() { value } else { value & !3 }
}

/// Runs `word`, at `i`, once `late` is right for it. The functions that need that leave it to this
/// one, as a call that comes back would have them keep all they have in registers each time.
#[inline(never)]
fn settle_first(cx: &mut Arm, r: &mut Registers, system: &mut System, words: &Words, word: &Word, i: usize) {
    cx.settle_due(system);
    (word.run)(cx, r, system, words, word, i)
}

/// Jumps to `to`, bit 0 being the state to go on in, at `now`: the time before the two fetches
/// there.
fn land<const ALONE: bool>(
    cx: &mut Arm,
    r: &mut Registers,
    system: &mut System,
    words: &Words,
    to: u32,
    now: u64,
) {
    if to & 1 == 0 && to < cx.inner_end {
        cx.fetched_before(system, cx.from + 1);
        arrive::<ALONE, true>(cx, r, system, words, to, now + 2)
    } else if to & 1 == 0 && to >> 24 == 2 && to >= cx.itcm_end {
        // One known is in the cache, whether it is the line of the last fetch or not. After a line's
        // last instruction the next line's first is fetched too.
        let code = &system.cp15.code;
        if code.knows(to) && (to as usize / 4 % LINE != LINE - 1 || code.knows(to.wrapping_add(4))) {
            arrive::<ALONE, false>(cx, r, system, words, to, now + 2)
        } else {
            land_unknown::<ALONE>(cx, r, system, words, to, now)
        }
    } else {
        leave_far(cx, to, now)
    }
}

/// The same in main memory where what the fetches take is not known.
#[inline(never)]
fn land_unknown<const ALONE: bool>(
    cx: &mut Arm,
    r: &mut Registers,
    system: &mut System,
    words: &Words,
    to: u32,
    now: u64,
) {
    let ends = to >> 5 == (to | MAIN_SIZE as u32 - 1) >> 5;
    if ends || system.cp15.main_attributes(to) & system.cp15.main_attributes(to + 4) & CODE_CACHED == 0 {
        return leave_far(cx, to, now);
    }
    cx.fetched_before(system, cx.from + 1);
    system.now[ARM9] = now;
    system.fetch_time(to & !3);
    system.fetch_time((to & !3) + 4);
    let now = system.now[ARM9];
    arrive::<ALONE, false>(cx, r, system, words, to, now)
}

/// Goes on at `to`, in the ITCM or in main memory, with both fetches done at `now`.
#[inline(always)]
fn arrive<const ALONE: bool, const INNER: bool>(
    cx: &mut Arm,
    r: &mut Registers,
    system: &mut System,
    words: &Words,
    to: u32,
    now: u64,
) {
    let (into, memory);
    if INNER {
        let at = to & (ITCM_SIZE as u32 - 1);
        into = MAIN + at as usize / 4;
        memory = line_of(&system.itcm, at);
        cx.guard = at & !31;
    } else {
        let at = to & (MAIN_SIZE as u32 - 1);
        into = at as usize / 4 % MAIN;
        memory = line_of(&system.main, at);
        cx.guard = at & !31 | IN_MAIN;
    }
    cx.base = (to & !3).wrapping_sub(into as u32 * 4);
    cx.broken = NOWHERE;
    cx.late_at = NOWHERE;
    cx.waited.0 = NOWHERE;
    (cx.due, cx.margin) = (NOWHERE, 0);
    cx.landed = into;
    cx.late = now.wrapping_sub(into as u64);
    if ALONE {
        cx.out = Out::Next;
        cx.at = into;
        return;
    }
    if !same(&cx.lines[into / LINE % (WORDS / LINE)].raw, memory) {
        cx.out = Out::Look;
        cx.at = into;
        return;
    }
    let word = &words[into % WORDS];
    if !cx.lands(system, word, into, false) {
        return cx.leave(into);
    }
    (word.real)(cx, r, system, words, word, into)
}

fn leave_far(cx: &mut Arm, to: u32, now: u64) {
    cx.out = Out::Far;
    cx.to = to;
    cx.late = now;
}

/// Goes from one line to the next, whose first instruction is `word`, at `i`, with `late` right
/// for it.
#[inline(always)]
fn enters<const ALONE: bool>(cx: &mut Arm, system: &System, word: &Word, i: usize) -> Enters {
    let at = cx.here(i);
    let (memory, guard) = if i % WORDS < MAIN {
        let at = at & (MAIN_SIZE as u32 - 1);
        (line_of(&system.main, at), at | IN_MAIN)
    } else {
        if at >= cx.inner_end {
            cx.leave(i);
            return Enters::No;
        }
        let at = at & (ITCM_SIZE as u32 - 1);
        (line_of(&system.itcm, at), at)
    };
    if !same(&cx.lines[i / LINE % (WORDS / LINE)].raw, memory) {
        cx.out = Out::Look;
        cx.at = i;
        return Enters::No;
    }
    cx.guard = guard;
    if !cx.look_ahead(system, i) || !ALONE && cx.ends_in_line(cx.late, word, i) {
        cx.leave(i);
        return Enters::No;
    }
    if i.wrapping_sub(cx.late_at) <= 1 { Enters::Late } else { Enters::Yes }
}

/// What `enters` finds.
enum Enters {
    No,
    Yes,
    /// Where `enters_late` has the last word.
    Late,
}

/// Runs `word`, the first of a line, at `i`, after what `enters_late` does, and has the one after it
/// wait too where it must before going on there. Apart for the reason that `settle_first` is.
#[inline(never)]
fn enter_late(cx: &mut Arm, r: &mut Registers, system: &mut System, words: &Words, word: &Word, i: usize) {
    if !enters_late::<RETURNS>(cx, words, word, i) {
        return;
    }
    let late = cx.late_for_second(words, i);
    if late == 0 {
        return (word.real)(cx, r, system, words, word, i);
    }
    let goes = cx.flags.pass(word.cond);
    if word.kind.lone() || !goes {
        // Then it is the same whether the second one waits or this one does.
        let waits = (cx.needs(i + 1) & late != 0) as u64;
        if cx.ends_in_line(cx.late.wrapping_add(waits), word, i) {
            return cx.leave(i);
        }
        if waits != 0 {
            cx.late = cx.late.wrapping_add(waits);
            cx.waited = (i + 1, waits);
        }
        return (word.real)(cx, r, system, words, word, i);
    }
    by_itself(cx, r, system, words, word, i);
    if word.kind.passes_on() {
        cx.pending = late;
    }
    let (Out::Next, false) = (&cx.out, system.stop) else { return };
    if cx.landed == cx.at {
        cx.out = Out::Look;
        return;
    }
    let (i, word) = (i + 1, &words[(i + 1) % WORDS]);
    if cx.late_at + 1 == i && cx.needs(i) & late != 0 {
        cx.late = cx.late.wrapping_add(1);
        cx.waited = (i, 1);
    }
    if cx.ends_in_line(cx.late, word, i) {
        return cx.leave(i);
    }
    (word.run)(cx, r, system, words, word, i)
}

/// Runs `word` and none after it.
#[inline(always)]
fn by_itself(cx: &mut Arm, r: &mut Registers, system: &mut System, words: &Words, word: &Word, i: usize) {
    const ALONE: [[Run; 16]; 16] = table!(alone 0);
    let kind = word.kind as usize;
    ALONE[kind / 16][kind % 16](cx, r, system, words, word, i)
}

/// Has the first instruction of a line, `word`, wait where one of the last two of the line before
/// gives a register late; false where the run ends with that.
fn enters_late<const ALONE: bool>(cx: &mut Arm, words: &Words, word: &Word, i: usize) -> bool {
    let late = cx.delayed(words, i);
    let needed = cx.needs(i);
    let ticks = (needed & late != 0) as u64 + (needed & late >> 16 != 0) as u64;
    if ticks != 0 {
        let late = cx.late.wrapping_add(ticks);
        if !ALONE && cx.ends_in_line(late, word, i) {
            cx.leave(i);
            return false;
        }
        cx.late = late;
        cx.waited = (i, ticks);
    }
    true
}

/// Goes on after `word`, at `i`, which the console's clock was lent for.
#[inline(always)]
fn after<const ALONE: bool>(
    cx: &mut Arm,
    r: &mut Registers,
    system: &mut System,
    words: &Words,
    word: &Word,
    i: usize,
) {
    if ALONE {
        cx.take_clock(system, word, i);
        cx.out = Out::Next;
        cx.at = i + 1;
    } else if cx.take_clock(system, word, i) {
        go_on(cx, r, system, words, i + 1)
    }
}

/// A load from `addr` the usual way, whose base becomes `moved` if it does.
#[inline(never)]
fn usual_load<const SIZE: u32, const SIGNED: bool, const ALONE: bool>(
    cx: &mut Arm,
    r: &mut Registers,
    system: &mut System,
    words: &Words,
    i: usize,
    [addr, moved]: [u32; 2],
) {
    let word = &words[i % WORDS];
    cx.lend_clock(system, i);
    let raw = match SIZE {
        4 => system.load9::<u32>(addr, Access::NONSEQ),
        2 => system.load9::<u16>(addr, Access::NONSEQ) as u32,
        _ => system.load9::<u8>(addr, Access::NONSEQ) as u32,
    };
    if word.shift & BACK != 0 && word.kind != Kind::LdrPc {
        r[word.n as usize] = moved;
    }
    r[word.d as usize] = loaded::<SIZE, SIGNED>(raw, addr);
    cx.broken = i + 1;
    cx.late_at = i + 1;
    after::<ALONE>(cx, r, system, words, word, i)
}

/// A store the usual way.
#[inline(never)]
fn usual_store<const SIZE: u32, const ALONE: bool>(
    cx: &mut Arm,
    r: &mut Registers,
    system: &mut System,
    words: &Words,
    i: usize,
    [addr, moved]: [u32; 2],
) {
    let word = &words[i % WORDS];
    if cx.writes_near(addr, 4) {
        return cx.leave(i);
    }
    cx.lend_clock(system, i);
    let value = r[word.d as usize];
    match SIZE {
        4 => system.store9(addr, value, Access::NONSEQ),
        2 => system.store9(addr, value as u16, Access::NONSEQ),
        _ => system.store9(addr, value as u8, Access::NONSEQ),
    }
    if word.shift & BACK != 0 {
        r[word.n as usize] = moved;
    }
    cx.broken = i + 1;
    after::<ALONE>(cx, r, system, words, word, i)
}

#[inline(never)]
fn swap<const ALONE: bool>(
    cx: &mut Arm,
    r: &mut Registers,
    system: &mut System,
    words: &Words,
    word: &Word,
    i: usize,
) {
    let (addr, value) = (r[word.n as usize], r[word.m as usize]);
    cx.lend_clock(system, i);
    r[word.d as usize] = if word.kind == Kind::Swpb {
        let loaded = system.load9::<u8>(addr, Access::NONSEQ) as u32;
        system.store9(addr, value as u8, Access::LOCK);
        loaded
    } else {
        let loaded = system.load9::<u32>(addr, Access::NONSEQ);
        system.store9(addr, value, Access::LOCK);
        loaded.rotate_right((addr & 3) * 8)
    };
    cx.late_at = i + 1;
    cx.broken = i + 1;
    after::<ALONE>(cx, r, system, words, word, i)
}

/// A block transfer word by word, the clock being the console's.
#[inline(never)]
fn usual_block<const STORES: bool, const ALONE: bool>(
    cx: &mut Arm,
    r: &mut Registers,
    system: &mut System,
    words: &Words,
    word: &Word,
    i: usize,
) {
    let (mut at, moved) = block(word, r[word.n as usize]);
    // What is loaded into the base stays.
    if word.shift & BACK != 0 && !STORES {
        r[word.n as usize] = moved;
    }
    let (mut list, mut access) = (word.imm, Access::NONSEQ);
    let mut last = 0;
    while list != 0 {
        let register = list.trailing_zeros() as u8 as usize;
        if STORES {
            system.store9(at, r[register], access);
        } else {
            last = system.load9(at, access);
            r[register] = last;
        }
        (at, access) = (at.wrapping_add(4), Access::SEQ);
        list &= list - 1;
    }
    if word.shift & BACK != 0 && STORES {
        r[word.n as usize] = moved;
    }
    if word.kind == Kind::LdmJump {
        (cx.from, cx.pending) = (i, 0);
        let now = system.now[ARM9] + 2;
        let to = loaded_target(system, last);
        if system.stop {
            return land::<true>(cx, r, system, words, to, now);
        }
        return land::<ALONE>(cx, r, system, words, to, now);
    }
    if !STORES {
        cx.late_at = i + 1;
    }
    cx.broken = i + 1;
    after::<ALONE>(cx, r, system, words, word, i)
}

impl Quick {
    /// Runs ARM code from where the CPU is until something is for `Cpu::step` or a run to `end`
    /// may be over. `ready` says when.
    #[inline(never)]
    pub fn run(&mut self, cpu: &mut Cpu, system: &mut System, end: u64, waiting: bool) -> Left {
        let Code { words, lines, registers: r } = &mut **self.code.get_or_insert_with(|| Box::new(Code::new()));
        let pc = cpu.r[15].wrapping_sub(8);
        let entered = system.now[ARM9];
        let (reads, writes) = (system.cp15.reads, system.cp15.writes);
        let inner_end = reads.itcm_end.saturating_sub(64);
        let mut i;
        let ahead = if pc < inner_end {
            let at = pc as usize & (ITCM_SIZE - 1);
            i = MAIN + at / 4;
            [u32::get(&system.itcm[..], at), u32::get(&system.itcm[..], (at + 4) % ITCM_SIZE)]
        } else if pc >> 24 == 2 && pc >= reads.itcm_end {
            if system.cp15.main_attributes(pc) & CODE_CACHED == 0 {
                return Left::Elsewhere;
            }
            // The next fetch goes by the line of the last.
            if system.cp15.code_line != (pc + 4) & !31 {
                return Left::Step;
            }
            let at = pc as usize & (MAIN_SIZE - 1);
            // Past the memory's last line comes its first, or other memory.
            if at >= MAIN_SIZE - 32 {
                return Left::Step;
            }
            i = at / 4 % MAIN;
            [u32::get(&system.main[..], at), u32::get(&system.main[..], at + 4)]
        } else {
            return Left::Elsewhere;
        };
        // What was fetched ahead is what runs, whatever memory has by now.
        if cpu.pipe != ahead || pc & 3 != 0 {
            return Left::Step;
        }
        let mut cx = Arm {
            late: entered.wrapping_sub(i as u64),
            due: NOWHERE,
            margin: 0,
            end: end.min(entered + AT_ONCE),
            late_at: NOWHERE,
            broken: NOWHERE,
            landed: i,
            waited: (NOWHERE, 0),
            base: pc.wrapping_sub(i as u32 * 4),
            guard: 0,
            flags: Flags::of(cpu.cpsr),
            inner_end,
            itcm_end: reads.itcm_end,
            reads,
            writes,
            out: Out::Look,
            at: i,
            to: 0,
            pending: self.unsettled.late,
            held: self.unsettled.late,
            waiting,
            from: i,
            lines,
            cpu,
        };
        r[..16].copy_from_slice(&cx.cpu.r);

        while !RETURNS {
            // Its line is entered from elsewhere, or not known.
            cx.see_line(system, words, i);
            let landed = cx.landed == i;
            let goes = if landed { cx.lands(system, &words[i], i, false) } else { !cx.waits_unseen(words, i) };
            if !goes {
                cx.leave(i);
                break;
            }
            let word = &words[i];
            (if landed { word.real } else { word.run })(&mut cx, r, system, words, word, i);
            i = cx.at;
            match cx.out {
                Out::Look => {}
                // Only as much as goes at once is over.
                Out::Leave
                    if cx.end < end
                        && !system.stop
                        && cx.late.wrapping_add(i as u64 + ONCE_MORE) >= cx.end =>
                {
                    cx.take_back(i);
                    cx.end = end.min(cx.end + AT_ONCE);
                    if cx.ends_in_line(cx.late, &words[i], i) {
                        break;
                    }
                }
                _ => break,
            }
        }
        if !matches!(cx.out, Out::Far) && !system.stop {
            cx.one_by_one(r, system, words);
        }
        self.unsettled = Unsettled { steps: 0, late: cx.finish(r, system, words, entered) };
        Left::Step
    }
}

impl Arm<'_> {
    /// Looks at the line that `i` is in, and has it decoded where it isn't as it was.
    #[inline(always)]
    fn see_line(&mut self, system: &System, words: &mut Words, i: usize) {
        let at = self.here(i);
        let memory = if i >= MAIN {
            self.guard = at & (ITCM_SIZE as u32 - 1) & !31;
            line_of(&system.itcm, at & (ITCM_SIZE as u32 - 1))
        } else {
            self.guard = at & (MAIN_SIZE as u32 - 1) & !31 | IN_MAIN;
            line_of(&system.main, at & (MAIN_SIZE as u32 - 1))
        };
        if !same(&self.lines[i / LINE].raw, memory) {
            look(words, self.lines, i / LINE, memory);
        }
    }

    /// Whether a jump to `word`, at `i`, can go on from there; with `alone` for one instruction.
    #[inline(always)]
    fn lands(&mut self, system: &System, word: &Word, i: usize, alone: bool) -> bool {
        self.look_ahead(system, i)
            && (self.pending == 0 || self.waits_landed(i))
            && (alone || !self.ends_in_line(self.late, word, i))
    }

    /// Has the instruction at `i`, just landed on, wait for `pending`; false where that is for
    /// `step`, as it is where only the one after may have to.
    #[inline(always)]
    fn waits_landed(&mut self, i: usize) -> bool {
        let (late, later) = (self.pending & 0xFFFF, self.pending >> 16);
        let needed = self.needs(i);
        if needed & late == 0 {
            return later == 0;
        }
        // The fetch that is to come goes before the wait.
        if i >= self.due {
            return false;
        }
        let ticks = 1 + (needed & later != 0) as u64;
        self.late = self.late.wrapping_add(ticks);
        self.waited = (i, ticks);
        true
    }

    /// Goes on from `at` where the rest of a line would be too much, up to where the run ends.
    #[inline(never)]
    fn one_by_one(&mut self, r: &mut Registers, system: &mut System, words: &mut Words) {
        let mut i = self.at;
        self.take_back(i);
        loop {
            if self.due < i {
                self.settle_due(system);
            }
            let now = self.late.wrapping_add(i as u64) - self.ahead(words, i);
            if system.stop || now >= self.end {
                return self.leave(i);
            }
            let landed = self.landed == i;
            if landed || i % LINE == 0 {
                self.see_line(system, words, i);
                let word = &words[i];
                let goes = if landed {
                    self.lands(system, word, i, true)
                } else {
                    self.settle(system, i);
                    match enters::<true>(self, system, word, i) {
                        Enters::No => false,
                        Enters::Yes => true,
                        Enters::Late => enters_late::<true>(self, words, word, i),
                    }
                };
                if !goes {
                    return self.leave(i);
                }
            }
            let word = &words[i];
            let ticks = if self.waits_unseen(words, i) { 1 } else { self.waits(word, i) };
            if ticks != 0 {
                if self.waits_for_fetch(word, i) {
                    return self.leave(i);
                }
                self.settle(system, i);
                self.late = self.late.wrapping_add(ticks);
                self.waited = (i, ticks);
            }
            if !self.flags.pass(word.cond) {
                i += 1;
                continue;
            }
            let late = if i % LINE == 0 { self.late_for_second(words, i) } else { 0 };
            by_itself(self, r, system, words, word, i);
            if late != 0 && word.kind.passes_on() {
                self.pending = late;
            }
            i = self.at;
            if let Out::Leave | Out::Far = self.out {
                return;
            }
        }
    }

    /// Has the instruction at `i` not begun, where it was and was left.
    #[inline(always)]
    fn take_back(&mut self, i: usize) {
        if self.waited.0 == i {
            self.late = self.late.wrapping_sub(self.waited.1);
            self.waited.0 = NOWHERE;
        }
    }

    /// Leaves the CPU and the console as `Cpu::step` would have after the instructions run since
    /// `entered`. The registers late then, as `Unsettled::late`.
    #[inline(always)]
    fn finish(
        mut self,
        r: &Registers,
        system: &mut System,
        words: &Words,
        entered: u64,
    ) -> u32 {
        let i = self.at;
        let far = matches!(self.out, Out::Far);
        if !far {
            if self.due < i {
                self.settle_due(system);
            }
            self.late = self.late.wrapping_sub(self.ahead(words, i));
        }
        let now = if far { self.late } else { self.late.wrapping_add(i as u64) };
        if now == entered {
            return self.held;
        }
        let late = if far { self.pending } else { self.delayed(words, i) };
        self.fetched_before(system, if far { self.from + 1 } else { i });
        let pc = self.here(i);
        let broken = self.broken == i;
        let cpu = &mut *self.cpu;
        if late | self.held != 0 {
            delay(cpu, system, late, self.held);
        }
        cpu.r[..15].copy_from_slice(&r[..15]);
        cpu.cpsr = self.flags.put(cpu.cpsr);
        system.now[ARM9] = now;
        if far {
            cpu.cpsr |= if self.to & 1 != 0 { T } else { 0 };
            cpu.r[15] = self.to & !1;
            cpu.flush(&mut Bus9(system));
            return late;
        }
        cpu.r[15] = pc.wrapping_add(8);
        let memory = if i >= MAIN { &system.itcm[..] } else { &system.main[..] };
        cpu.pipe = [pc, pc.wrapping_add(4)]
            .map(|at| u32::get(memory, at as usize & (memory.len() - 1)));
        let last = if broken { words[(i - 1) % WORDS].kind } else { Kind::Nothing };
        // A swap has the next fetch go on in sequence.
        let apart = broken && !matches!(last, Kind::Swp | Kind::Swpb);
        cpu.fetch = if apart { Access::NONSEQ } else { Access::SEQ }.code();
        cpu.ran_on(self.landed == i);
        // Data was moved in the last fetch's time, but for a shift by a register.
        let took = broken && last != Kind::By;
        system.fetched_from = if took { None } else { Some(0) };
        late
    }
}

/// Makes the registers in `late`, as `Unsettled::late`, late for the CPU's next instruction in
/// place of those in `held`, which only an instruction does: a load from where nothing is, or, for
/// none, a move of the one that was. What else that leaves changed but the clock is up to the
/// caller.
#[inline(never)]
fn delay(cpu: &mut Cpu, system: &mut System, late: u32, held: u32) {
    let register = if late != 0 { late } else { held }.trailing_zeros();
    // LDR or LDRH of the register from where it says, or MOV of it to itself.
    let op = match late >> 16 {
        _ if late == 0 => 0xE1A0_0000 | register,
        0 => 0xE590_0000 | register << 16,
        _ => 0xE1D0_00B0 | register << 16,
    };
    cpu.pipe = [op | register << 12, 0];
    cpu.r[register as usize] = NOTHING_THERE;
    cpu.r[15] = if system.cp15.code_line & 1 == 0 { system.cp15.code_line } else { 0 };
    cpu.step(&mut Bus9(system));
}

/// Where the ARM9 has no memory and no register.
const NOTHING_THERE: u32 = 0x0B00_0000;
