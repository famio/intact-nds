//! ARM instructions decoded, a cache line at a time.

use std::ops::{Deref, DerefMut};

use super::arm::{ON_CONDITION, RUNS, Run, run_before};

/// `Word::cond` of what is on none.
pub const ALWAYS: u8 = 14;

/// An instruction decoded.
#[derive(Clone, Copy)]
pub struct Word {
    /// What runs it after the one before.
    pub run: Run,
    /// What runs it once its line has been looked at.
    pub real: Run,
    pub op: Op,
    /// The register it gives late, with `HALF` where that takes a tick longer, or `NOTHING`.
    pub gives: u8,
    /// The ticks that the next instruction is sure to wait for that, in `PAYS`; or the one after
    /// it, with `LATER`. This one takes them.
    pub pays: u8,
    /// The ticks it waits itself, of an instruction `Kind::Wait` goes before: for the one before
    /// it, and 16 for the one before that where the one before gives nothing. And `PASSES_ON`.
    pub waits: u8,
    /// The ticks from its start to the last start in its line, where no data takes any.
    pub rest: u8,
}

/// What it does, whichever CPU runs it.
#[derive(Clone, Copy)]
pub struct Op {
    /// A number, or how `m` is shifted, for `shifted`.
    pub imm: u32,
    pub d: u8,
    pub n: u8,
    pub m: u8,
    /// A register, or how many a list has.
    pub s: u8,
    /// How `m` is shifted, for `operand`; or how a transfer goes by its base.
    pub shift: u8,
    /// By how much; or the carry of a number.
    pub amount: u8,
    pub kind: Kind,
    /// The condition it is on, as in the opcode.
    pub cond: u8,
}

impl Deref for Word {
    type Target = Op;

    #[inline(always)]
    fn deref(&self) -> &Op {
        &self.op
    }
}

impl DerefMut for Word {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Op {
        &mut self.op
    }
}

pub const HALF: u8 = 0x10;
pub const NOTHING: u8 = !0;
pub const PAYS: u8 = 3;
pub const LATER: u8 = 0x80;
/// Set for a jump that leaves what the instruction before gives late to where it goes.
pub const PASSES_ON: u8 = 0x80;

/// `Word::shift` beyond the kinds 0 to 3.
pub const DOWN: u8 = 8;
pub const BACK: u8 = 16;
pub const POST: u8 = 32;

/// `Word::imm` for a shift to the right in 64 bits, by what its top byte says: what is above and
/// below, all ones for what is.
pub const ABOVE: u32 = 0xFF;
pub const SIGN_ABOVE: u32 = 0xFF00;
pub const BELOW: u32 = 0xFF_0000;

macro_rules! kinds {
    ($($operation:ident $imm:ident $reg:ident $shifted:ident $imms:ident $regs:ident $shifteds:ident,)*) => {
        kinds!(@ list
            /// What an instruction is. The operations come as six: with a number, a register or a
            /// shifted register, then the same setting the flags.
            $($imm, $reg, $shifted, $imms, $regs, $shifteds,)*
            /// r15 and a number: into `d`.
            Place,
            Clz,
            Nothing,
            /// An operation with its operand shifted by a register, `imm` the operation, and 16
            /// more where it sets the flags.
            By,
            Mul,
            Mla,
            Long,
            /// The halfword multiplies, `imm` the opcode.
            Halves,
            LdrPc,
            Ldr,
            Ldrb,
            Str,
            Strb,
            LdrR,
            LdrbR,
            StrR,
            StrbR,
            Ldrh,
            Ldrsb,
            Ldrsh,
            Strh,
            LdrhR,
            LdrsbR,
            LdrshR,
            StrhR,
            Ldrd,
            Strd,
            Swp,
            Swpb,
            Ldm,
            Stm,
            B,
            // The same on a condition.
            Beq, Bne, Bcs, Bcc, Bmi, Bpl, Bvs, Bvc, Bhi, Bls, Bge, Blt, Bgt, Ble,
            Bl,
            /// To where a register says, which gives the state too; and with r14 set.
            Bx,
            Blx,
            /// The same in ARM state in any case.
            Jump,
            LdrJump,
            LdmJump,
            /// MRS and MSR of the CPSR; and cache commands, `imm` the opcode.
            Status,
            SetStatus,
            Cache,
            /// For `Cpu::step`.
            Step,
            /// Before another: the first of a line, and one that may wait for a register.
            Enter,
            Wait,
        );
        const OPERATIONS: [[Kind; 6]; 16] = [
            $([Kind::$imm, Kind::$reg, Kind::$shifted, Kind::$imms, Kind::$regs, Kind::$shifteds],)*
        ];
    };
    (@ list $($(#[$about:meta])* $kind:ident,)*) => {
        #[derive(Clone, Copy, PartialEq, Eq)]
        #[repr(u8)]
        pub enum Kind { $($(#[$about])* $kind,)* }

        impl Kind {
            pub const ALL: &[Self] = &[$(Self::$kind,)*];
        }
    };
}

kinds! {
    And AndI AndR AndX AndIs AndRs AndXs,
    Eor EorI EorR EorX EorIs EorRs EorXs,
    Sub SubI SubR SubX SubIs SubRs SubXs,
    Rsb RsbI RsbR RsbX RsbIs RsbRs RsbXs,
    Add AddI AddR AddX AddIs AddRs AddXs,
    Adc AdcI AdcR AdcX AdcIs AdcRs AdcXs,
    Sbc SbcI SbcR SbcX SbcIs SbcRs SbcXs,
    Rsc RscI RscR RscX RscIs RscRs RscXs,
    Tst TstI TstR TstX TstIs TstRs TstXs,
    Teq TeqI TeqR TeqX TeqIs TeqRs TeqXs,
    Cmp CmpI CmpR CmpX CmpIs CmpRs CmpXs,
    Cmn CmnI CmnR CmnX CmnIs CmnRs CmnXs,
    Orr OrrI OrrR OrrX OrrIs OrrRs OrrXs,
    Mov MovI MovR MovX MovIs MovRs MovXs,
    Bic BicI BicR BicX BicIs BicRs BicXs,
    Mvn MvnI MvnR MvnX MvnIs MvnRs MvnXs,
}

/// The instructions in a line.
pub const LINE: usize = 8;
/// The lines of main memory kept, each where its address says, and after them the ITCM's.
const MAIN_LINES: usize = 0x7000;
const INNER_LINES: usize = crate::system::ITCM_SIZE / 32;
const LINES: usize = (MAIN_LINES + INNER_LINES).next_power_of_two();
/// The places there are, one for an instruction each.
pub const WORDS: usize = LINES * LINE;
/// The words of main memory that have a place of their own, and where the ITCM's begin.
pub const MAIN: usize = MAIN_LINES * LINE;

/// What a line was decoded from.
#[derive(Clone, Copy)]
pub struct Line {
    pub raw: [u8; 32],
    /// `needs` of each.
    pub needs: [u16; LINE],
}


/// The lines looked at last.
pub struct Code {
    pub words: Box<[Word; WORDS]>,
    pub lines: Box<[Line; LINES]>,
    pub registers: Box<super::Registers>,
}

/// Decodes line `line` anew from `memory`.
#[cold]
#[inline(never)]
pub fn look(words: &mut [Word; WORDS], lines: &mut [Line; LINES], line: usize, memory: &[u8; 32]) {
    let words = (&mut words[line * LINE..][..LINE]).try_into().unwrap();
    let main = line < MAIN_LINES;
    let last = line % MAIN_LINES == if main { MAIN_LINES } else { INNER_LINES } - 1;
    decode(words, &mut lines[line], [main, last], memory);
}

/// The same of a line whether in `main` memory or not, and there the `last` or not: fetches run on
/// past that, into another copy of the memory or out of it, or, of those kept, into another place's.
fn decode(words: &mut [Word; LINE], line: &mut Line, [main, last]: [bool; 2], memory: &[u8; 32]) {
    let raw: [u32; LINE] =
        std::array::from_fn(|n| u32::from_le_bytes(memory.as_chunks::<4>().0[n]));
    *words = raw.map(|raw| Word::of(if last { UNKNOWN } else { raw }));
    let needs = raw.map(|raw| needs(raw) as u16);
    *line = Line { raw: *memory, needs };
    // While the next line is fetched the clock has to be right.
    let settled = |n: usize| !main || n < CROSSES;
    for n in 1..LINE {
        let wants = |gives: u8| gives != NOTHING && needs[n] >> (gives & 15) & 1 != 0;
        let half = |gives: u8| gives != NOTHING && gives & HALF != 0;
        let gives = words[n - 1].gives;
        let ticks = 1 + half(gives) as u8;
        if wants(gives) {
            if settled(n) {
                words[n - 1].pays = ticks;
            } else {
                words[n].waits = ticks;
            }
        } else if words[n].kind.passes_on() && half(gives) {
            words[n].waits = PASSES_ON;
        }
        if n < 2 {
            continue;
        }
        let gave = words[n - 2].gives;
        if wants(gave) && half(gave) && needs[n - 1] >> (gave & 15) & 1 == 0 {
            if settled(n) && words[n - 1].kind.lone() {
                words[n - 2].pays = 1 | LATER;
            } else {
                words[n].waits |= 16;
            }
        }
    }
    let mut then = None;
    for n in (0..LINE).rev() {
        if n + 1 < LINE {
            words[n].rest = words[n + 1].rest + 1 + (words[n].pays & PAYS);
        }
        let word = &mut words[n];
        let waits = word.waits & !PASSES_ON != 0;
        word.real = if waits {
            RUNS[Kind::Wait as usize]
        } else {
            run_before(word.at(), then)
        };
        word.run = if n == 0 { RUNS[Kind::Enter as usize] } else { word.real };
        then = (!waits).then_some(word.at());
    }
}

/// The place in a line of the instruction during which the next line's first is fetched.
pub const CROSSES: usize = 6;

/// Undefined.
const UNKNOWN: u32 = 0xE7FF_FFFF;

impl Code {
    pub fn new() -> Self {
        // Zeros, as they are decoded, all lines alike but the last of each memory: a console is
        // copied often, and its copies make this anew.
        let mut some = vec![Word::of(0); LINE];
        let mut line = Line { raw: [0; 32], needs: [0; LINE] };
        let mut alike = |main| {
            decode(some.as_mut_slice().try_into().unwrap(), &mut line, [main, false], &[0; 32]);
            some.repeat(if main { MAIN_LINES } else { LINES - MAIN_LINES })
        };
        let words = [alike(true), alike(false)].concat();
        let mut code = Self {
            words: words.try_into().ok().unwrap(),
            lines: vec![line; LINES].try_into().ok().unwrap(),
            registers: Box::new([0; 256]),
        };
        for line in [MAIN_LINES - 1, MAIN_LINES + INNER_LINES - 1] {
            look(&mut code.words, &mut code.lines, line, &[0; 32]);
        }
        code
    }
}

/// The registers an instruction needs at its start, as bits: the ones it waits for. What a store
/// writes comes in time.
pub fn needs(raw: u32) -> u32 {
    let bit = |at: u32| raw >> at & 1 != 0;
    let field = |at: u32| 1 << (raw >> at & 15);
    let on = |on: bool, bits: u32| if on { bits } else { 0 };
    let (rm, rs, rd, rn) = (field(0), field(8), field(12), field(16));
    match raw >> 25 & 7 {
        // Multiplies: rd holds what MLA adds, and rd and rn the 64 bits UMLAL does.
        0 if raw & 0x0F00_00F0 == 0x90 => rm | rs | on(bit(21), rd | on(bit(23), rn)),
        0 if raw & 0x90 == 0x90 => rn | on(!bit(22), rm),
        // Those of halfwords, of which SMULxy and SMULWy add nothing.
        0 if raw & 0x0190_0090 == 0x0100_0080 => {
            rm | rs
                | match raw >> 21 & 3 {
                    0 => rd,
                    1 => on(!bit(5), rd),
                    2 => rd | rn,
                    _ => 0,
                }
        }
        0 if raw & 0x0190_0000 == 0x0100_0000 => rm | on(raw & 0x50 == 0x50, rn),
        0 | 1 => {
            let alone = raw >> 21 & 13 == 13;
            on(!alone, rn) | on(!bit(25), rm | on(bit(4), rs))
        }
        3 => rn | rm,
        2 | 4 => rn,
        7 if raw & 0x0110_0010 == 0x10 => rd,
        _ => 0,
    }
}

impl Kind {
    /// Whether it only works on registers, and takes no time but its fetch's.
    pub fn lone(self) -> bool {
        self as u8 <= Self::Nothing as u8
    }

    /// Whether it may be left to `step`, for more than where the run ends.
    pub fn may_leave(self) -> bool {
        use Kind::*;
        matches!(
            self,
            Str | Strb | StrR | StrbR | Strh | StrhR | Strd | Stm | Swp | Swpb | SetStatus | Cache | Step
        )
    }

    /// Whether it jumps, and what came late before it is late after it.
    pub fn passes_on(self) -> bool {
        let kind = self as u8;
        (Self::B as u8..Self::LdmJump as u8).contains(&kind)
    }
}

impl Op {
    /// Where in `RUNS` it is.
    #[inline(always)]
    pub fn at(&self) -> usize {
        match (self.cond, self.kind) {
            (ALWAYS, kind) => kind as usize,
            (cond, Kind::B) => Kind::Beq as usize + cond as usize,
            (_, kind) => ON_CONDITION + kind as usize,
        }
    }
}

impl Word {
    pub fn of(raw: u32) -> Self {
        let field = |at: u32| (raw >> at & 15) as u8;
        let step = RUNS[Kind::Step as usize];
        let mut word = Self {
            run: step,
            real: step,
            op: Op {
                kind: Kind::Step,
                cond: ALWAYS,
                d: field(12),
                n: field(16),
                m: field(0),
                s: field(8),
                shift: 0,
                amount: 0,
                imm: 0,
            },
            gives: NOTHING,
            pays: 0,
            waits: 0,
            rest: 0,
        };
        let cond = raw >> 28;
        if cond == 15 {
            // PLD, which does nothing.
            if raw & 0x0D70_F000 == 0x0550_F000 && raw >> 26 & 3 == 1 {
                word.kind = Kind::Nothing;
            }
            return word;
        }
        word.decode(raw);
        if word.kind != Kind::Step {
            word.cond = cond as u8;
        }
        word
    }

    /// Takes how `m` is shifted by a number; `None` for by the carry flag.
    fn shifted(&mut self, raw: u32) -> Option<bool> {
        let (kind, amount) = ((raw >> 5 & 3) as u8, (raw >> 7 & 31) as u8);
        (self.shift, self.amount) = match (kind, amount) {
            (0, 0) => {
                (self.imm, self.amount) = (BELOW, 0);
                return Some(false);
            }
            (1 | 2, 0) => (kind, 32),
            (3, 0) => return None,
            _ => (kind, amount),
        };
        self.imm = match kind {
            // To the left is to the right from above.
            0 => ABOVE | (32 - amount as u32) << 24,
            1 => BELOW | (self.amount as u32) << 24,
            2 => BELOW | SIGN_ABOVE | (self.amount as u32) << 24,
            _ => ABOVE | BELOW | (self.amount as u32) << 24,
        };
        Some(true)
    }

    fn decode(&mut self, raw: u32) {
        let bit = |at: u32| raw >> at & 1 != 0;
        let offset = ((raw << 8) as i32 >> 6) as u32;
        match raw >> 25 & 7 {
            0 if raw & 0x0190_0000 == 0x0100_0000 && raw & 0x90 != 0x90 => self.control(raw),
            0 if raw & 0x0FC0_00F0 == 0x0000_0090 => {
                // Of these, the registers' fields change places.
                (self.d, self.n) = (self.n, self.d);
                if [self.d, self.n, self.m, self.s].contains(&15) {
                    return;
                }
                self.imm = bit(20) as u32;
                self.kind = if bit(21) { Kind::Mla } else { Kind::Mul };
                if !bit(20) {
                    self.gives = self.d;
                }
            }
            0 if raw & 0x0F80_00F0 == 0x0080_0090 => {
                if [self.d, self.n, self.m, self.s].contains(&15) {
                    return;
                }
                // Bit 0 sets the flags, bit 1 adds, bit 2 is signed.
                self.imm = raw >> 20 & 7;
                self.kind = Kind::Long;
                if !bit(20) {
                    self.gives = self.n;
                }
            }
            0 if raw & 0x0FB0_0FF0 == 0x0100_0090 => {
                if [self.d, self.n, self.m].contains(&15) {
                    return;
                }
                self.kind = if bit(22) { Kind::Swpb } else { Kind::Swp };
                self.gives = self.d | if bit(22) { HALF } else { 0 };
            }
            0 if raw & 0x90 == 0x90 => self.halfword(raw),
            // MSR of a number, which nothing much uses.
            1 if raw & 0x0190_0000 == 0x0100_0000 => {}
            0 | 1 => self.operation(raw),
            2 | 3 => self.transfer(raw),
            4 => {
                let list = raw & 0xFFFF;
                let jumps = list & 1 << 15 != 0;
                let moves = bit(21);
                // Of the user's registers, of nothing, a store of r15, or a load of the base,
                // which then may move or not.
                if bit(22)
                    || list == 0
                    || jumps && !bit(20)
                    || self.n == 15
                    || moves && bit(20) && list >> self.n & 1 != 0
                {
                    return;
                }
                self.s = list.count_ones() as u8;
                self.imm = list;
                // What the base takes to the lowest address, a word at a time.
                let (before, up) = (bit(24), bit(23));
                self.amount = match (before, up) {
                    (false, true) => 0,
                    (true, true) => 1,
                    (true, false) => self.s,
                    (false, false) => self.s - 1,
                };
                self.shift = if up { 0 } else { DOWN } | if moves { BACK } else { 0 };
                self.kind = match (bit(20), jumps) {
                    (true, false) => Kind::Ldm,
                    (true, true) => Kind::LdmJump,
                    _ => Kind::Stm,
                };
                if self.kind == Kind::Ldm {
                    self.gives = list.ilog2() as u8;
                }
            }
            5 => {
                self.imm = offset;
                self.kind = if bit(24) { Kind::Bl } else { Kind::B };
            }
            // Those that write changed data back, drop it, or wait until all is written. What drops
            // code or halts is left out.
            7 if raw & 0x0FFF_0F10 == 0x0E07_0F10 && self.d != 15 => {
                if matches!(raw & 15, 6 | 10 | 14) {
                    self.imm = raw;
                    self.kind = Kind::Cache;
                }
            }
            _ => {}
        }
    }

    /// Among the PSR moves.
    fn control(&mut self, raw: u32) {
        let kind = raw >> 21 & 3;
        match raw >> 4 & 15 {
            1 | 3 if kind == 1 && self.m != 15 => {
                self.kind = if raw >> 4 & 15 == 1 { Kind::Bx } else { Kind::Blx };
            }
            0 if kind == 0 && self.d != 15 => self.kind = Kind::Status,
            0 if kind == 1 && self.m != 15 => {
                for (bit, field) in [(19, 0xFF00_0000), (18, 0xFF_0000), (17, 0xFF00), (16, 0xFF)] {
                    if raw >> bit & 1 != 0 {
                        self.imm |= field;
                    }
                }
                self.kind = Kind::SetStatus;
            }
            1 if kind == 3 && self.m != 15 && self.d != 15 => self.kind = Kind::Clz,
            low if low & 9 == 8 => {
                (self.d, self.n) = (self.n, self.d);
                // Those that add nothing may have anything for what they add.
                if [self.d, self.n, self.m, self.s].contains(&15) {
                    return;
                }
                self.imm = raw;
                self.kind = Kind::Halves;
                self.gives = self.d;
            }
            _ => {}
        }
    }

    fn operation(&mut self, raw: u32) {
        let operation = raw >> 21 & 15;
        let flags = raw >> 20 & 1 != 0;
        let lone = matches!(operation, 13 | 15);
        let by_number = raw >> 25 & 1 != 0;
        if self.d == 15 {
            // `mov pc, lr` and the like.
            if raw & 0x0FFF_FFF0 == 0x01A0_F000 && self.m != 15 {
                self.kind = Kind::Jump;
            }
            return;
        }
        if by_number {
            let turn = (raw >> 8 & 15) * 2;
            self.imm = (raw & 0xFF).rotate_right(turn);
            self.amount = if turn == 0 { 2 } else { (self.imm >> 31) as u8 };
            if self.n == 15 && !lone {
                match (operation, flags) {
                    (4, false) => self.kind = Kind::Place,
                    (2, false) => {
                        self.imm = self.imm.wrapping_neg();
                        self.kind = Kind::Place;
                    }
                    _ => {}
                }
                return;
            }
            self.kind = OPERATIONS[operation as usize][flags as usize * 3];
            return;
        }
        // `mov lr, pc`, before a call by a load.
        if raw & 0x0FFF_0FFF == 0x01A0_000F {
            self.kind = Kind::Place;
            return;
        }
        if self.m == 15 || self.n == 15 && !lone {
            return;
        }
        if raw & 0x10 != 0 {
            if self.s != 15 {
                self.shift = (raw >> 5 & 3) as u8;
                self.imm = operation | (flags as u32) << 4;
                self.kind = Kind::By;
            }
            return;
        }
        let Some(shifted) = self.shifted(raw) else { return };
        self.kind = OPERATIONS[operation as usize][flags as usize * 3 + 1 + shifted as usize];
    }

    /// How a transfer goes by its base.
    fn indexing(raw: u32) -> u8 {
        let bit = |at: u32| raw >> at & 1 != 0;
        let mut how = if bit(23) { 0 } else { DOWN };
        if !bit(24) {
            how |= POST | BACK;
        } else if bit(21) {
            how |= BACK;
        }
        how
    }

    fn transfer(&mut self, raw: u32) {
        let (loads, byte) = (raw >> 20 & 1 != 0, raw >> 22 & 1 != 0);
        let by_register = raw >> 25 & 1 != 0;
        let how = Self::indexing(raw);
        if self.d == 15 {
            if loads && !byte && !by_register && self.n != 15 {
                self.imm = raw & 0xFFF;
                if how & DOWN != 0 {
                    self.imm = self.imm.wrapping_neg();
                }
                self.shift = how;
                self.kind = Kind::LdrJump;
            }
            return;
        }
        if by_register {
            if raw & 0x10 != 0 || self.m == 15 || self.n == 15 {
                return;
            }
            if self.shifted(raw).is_none() {
                return;
            }
            self.shift = how;
            self.kind = match (loads, byte) {
                (true, false) => Kind::LdrR,
                (true, true) => Kind::LdrbR,
                (false, false) => Kind::StrR,
                (false, true) => Kind::StrbR,
            };
        } else {
            self.imm = raw & 0xFFF;
            if how & DOWN != 0 {
                self.imm = self.imm.wrapping_neg();
            }
            self.shift = how;
            self.kind = match (loads, byte) {
                (true, false) if self.n == 15 && how & BACK == 0 => Kind::LdrPc,
                _ if self.n == 15 => return,
                (true, false) => Kind::Ldr,
                (true, true) => Kind::Ldrb,
                (false, false) => Kind::Str,
                (false, true) => Kind::Strb,
            };
        }
        if loads {
            self.gives = self.d | if byte { HALF } else { 0 };
        }
    }

    fn halfword(&mut self, raw: u32) {
        let how = Self::indexing(raw);
        let (loads, by_number) = (raw >> 20 & 1 != 0, raw >> 22 & 1 != 0);
        let which = raw >> 5 & 3;
        if which == 0 || self.d == 15 || self.n == 15 || !by_number && self.m == 15 {
            return;
        }
        let kinds = match (loads, which) {
            (true, 1) => [Kind::LdrhR, Kind::Ldrh],
            (true, 2) => [Kind::LdrsbR, Kind::Ldrsb],
            (true, _) => [Kind::LdrshR, Kind::Ldrsh],
            (false, 1) => [Kind::StrhR, Kind::Strh],
            // Two words, of which the first has to have an even number, and r15 is not one.
            (false, _) if self.d & 1 != 0 || self.d == 14 => return,
            (false, 2) => [Kind::Ldrd; 2],
            (false, _) => [Kind::Strd; 2],
        };
        self.shift = how;
        self.amount = 0;
        if by_number {
            self.imm = raw >> 4 & 0xF0 | raw & 15;
            if how & DOWN != 0 {
                self.imm = self.imm.wrapping_neg();
            }
        } else {
            self.imm = BELOW;
        }
        self.kind = kinds[by_number as usize];
        if loads {
            self.gives = self.d | HALF;
        } else if self.kind == Kind::Ldrd {
            self.gives = self.d + 1;
        }
        // Read by those that go either way.
        self.s = !by_number as u8;
    }
}
