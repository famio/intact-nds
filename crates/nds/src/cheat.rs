//! Cheat codes for the Action Replay DS, as GBATEK's "DS Cart Cheat Action Replay DS" describes
//! them. The device hooks the ARM7's V-blank handler, so the codes run once a frame and see what
//! the ARM7 sees: not the ARM9's TCMs, nor most of the VRAM.

use crate::mem::Unit;
use crate::system::System;

/// How much one frame's codes may do, in lines run and words copied: a loop of a code gone wrong
/// must not hold the console up.
const BUDGET: u32 = 1 << 20;

/// One line of a code: `XXXXXXXX YYYYYYYY`.
type Line = [u32; 2];

fn parse(line: &str) -> Option<Line> {
    let digits: String = line.chars().filter(|c| !matches!(c, ' ' | ':' | '\t' | '\r')).collect();
    if digits.len() != 16 || !digits.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let half = |at: usize| u32::from_str_radix(&digits[at..at + 8], 16).ok();
    Some([half(0)?, half(8)?])
}

/// How many lines after this one hold the bytes it copies.
fn parameters([code, size]: Line) -> usize {
    if code >> 28 == 0xE { size.div_ceil(8) as usize } else { 0 }
}

/// Whether there is such a code. One type is left out: C4 gives a code its own address in the
/// device's memory, to change itself.
fn known([code, _]: Line) -> bool {
    match code >> 28 {
        0xC => matches!(code >> 24, 0xC0 | 0xC5 | 0xC6),
        0xD => code >> 24 <= 0xDC,
        _ => true,
    }
}

/// A cheat, as [`Nds::set_cheats`](crate::Nds::set_cheats) takes it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cheat {
    codes: Vec<Line>,
    good: usize,
    bad: Vec<usize>,
}

impl Cheat {
    /// Reads one cheat, a code a line: eight hexadecimal digits, a space, and eight more. Blank lines
    /// are passed over; where they are between cheats, [`Cheat::read_all`] tells these apart.
    pub fn read(text: &str) -> Self {
        let mut cheat = Self::default();
        // Lines of bytes still to come, and the line that asks for them.
        let mut bytes = 0;
        let mut asking = 0;
        for (n, text) in text.split('\n').enumerate() {
            if text.trim().is_empty() {
                continue;
            }
            match parse(text) {
                Some(line) if bytes > 0 => {
                    bytes -= 1;
                    cheat.good += 1;
                    cheat.codes.push(line);
                }
                Some(line) if known(line) => {
                    bytes = parameters(line);
                    asking = n;
                    cheat.good += 1;
                    cheat.codes.push(line);
                }
                _ => cheat.bad.push(n),
            }
        }
        if bytes > 0 {
            cheat.good -= 1;
            cheat.bad.push(asking);
            cheat.bad.sort_unstable();
        }
        cheat
    }

    /// Reads all the cheats in `text`, which has a blank line between one and the next. Their
    /// [`Cheat::bad_lines`] are counted from the start of `text`.
    pub fn read_all(text: &str) -> Vec<Self> {
        let lines: Vec<&str> = text.split('\n').collect();
        let mut start = 0;
        let mut cheats = Vec::new();
        for lines in lines.split(|line| line.trim().is_empty()) {
            if !lines.is_empty() {
                let mut cheat = Self::read(&lines.join("\n"));
                cheat.bad.iter_mut().for_each(|line| *line += start);
                cheats.push(cheat);
            }
            start += lines.len() + 1;
        }
        cheats
    }

    /// How many of its lines read.
    pub fn codes(&self) -> usize {
        self.good
    }

    /// How many lines run: all of them, or none where one is bad, as what a condition lost guarded
    /// would run always.
    pub fn lines(&self) -> usize {
        if self.bad.is_empty() { self.codes.len() } else { 0 }
    }

    /// The lines that don't read, or ask for what isn't done here, counted from 0 with the blank
    /// ones.
    pub fn bad_lines(&self) -> &[usize] {
        &self.bad
    }
}

/// The cheats that are on.
#[derive(Clone, Debug, Default)]
pub(crate) struct Cheats {
    /// Each cheat's lines.
    cheats: Vec<Vec<Line>>,
}

impl Cheats {
    pub fn new(cheats: &[Cheat]) -> Self {
        let whole = cheats.iter().filter(|cheat| cheat.lines() > 0);
        Self { cheats: whole.map(|cheat| cheat.codes.clone()).collect() }
    }

    /// Runs them all once.
    pub(crate) fn run(&self, system: &mut System) {
        let mut budget = BUDGET;
        let mut counters = std::mem::take(&mut system.cheat_counters);
        // A state may be from when other cheats were on.
        counters.resize(self.cheats.len(), 0);
        for (cheat, counter) in self.cheats.iter().zip(&mut counters) {
            // What the budget doesn't reach is left out, each frame anew.
            let _ = run(cheat, counter, system, &mut budget);
        }
        system.cheat_counters = counters;
    }
}

/// Runs one cheat; it ends where there is no `budget` left, with None.
fn run(lines: &[Line], counter: &mut u32, system: &mut System, budget: &mut u32) -> Option<()> {
    let (mut offset, mut data) = (0_u32, 0_u32);
    // The conditions around the line in hand, the innermost lowest: a bit set for each not met.
    let mut unmet = 0_u32;
    // A loop's first line, how often it is still to be gone back to, and `unmet` at its start.
    let mut repeat: Option<(usize, u32, u32)> = None;
    let mut at = 0;
    while let Some(&line) = lines.get(at) {
        at += 1;
        let [code, value] = line;
        let bytes = at..(at + parameters(line)).min(lines.len());
        spend(budget, 1 + bytes.len() as u32 * 2)?;
        at = bytes.end;
        let kind = if code >> 28 < 0xC { code >> 28 << 4 } else { code >> 24 };
        let runs = unmet == 0;
        let place = code & 0x0FFF_FFFF;
        // Conditions nest in lines not run as well, so that each ENDIF ends its own.
        if let 0x30..=0xA0 | 0xC5 = kind {
            let met = if kind == 0xC5 {
                *counter = counter.wrapping_add(1);
                *counter & value & 0xFFFF == value >> 16
            } else {
                runs && {
                    let from = if place == 0 { offset } else { place };
                    let (there, wanted) = if kind < 0x70 {
                        (peek::<u32>(system, budget, from)?, value)
                    } else {
                        let half = peek::<u16>(system, budget, from)? as u32;
                        (half & !(value >> 16), value & 0xFFFF)
                    };
                    match ((kind - 0x30) >> 4) % 4 {
                        0 => wanted > there,
                        1 => wanted < there,
                        2 => wanted == there,
                        _ => wanted != there,
                    }
                }
            };
            unmet = unmet << 1 | !met as u32;
            continue;
        }
        match kind {
            0xD0 => unmet >>= 1,
            0xD1 | 0xD2 => {
                if let Some((first, times, around)) = &mut repeat {
                    unmet = *around;
                    if *times > 0 {
                        *times -= 1;
                        at = *first;
                        continue;
                    }
                    repeat = None;
                }
                if kind == 0xD2 {
                    (offset, data, unmet) = (0, 0, 0);
                }
            }
            // A loop not run still puts the conditions back at its end, but does not end another.
            0xC0 if runs || repeat.is_none() => {
                repeat = Some((at, if runs { value } else { 0 }, unmet));
            }
            _ if !runs => {}
            0x00 => poke(system, budget, place.wrapping_add(offset), value)?,
            0x10 => poke(system, budget, place.wrapping_add(offset), value as u16)?,
            0x20 => poke(system, budget, place.wrapping_add(offset), value as u8)?,
            0xB0 => offset = peek(system, budget, place.wrapping_add(offset))?,
            0xC6 => poke(system, budget, value, offset)?,
            0xD3 => offset = value,
            0xD4 => data = data.wrapping_add(value),
            0xD5 => data = value,
            0xD6 => {
                poke(system, budget, value.wrapping_add(offset), data)?;
                offset = offset.wrapping_add(4);
            }
            0xD7 => {
                poke(system, budget, value.wrapping_add(offset), data as u16)?;
                offset = offset.wrapping_add(2);
            }
            0xD8 => {
                poke(system, budget, value.wrapping_add(offset), data as u8)?;
                offset = offset.wrapping_add(1);
            }
            0xD9 => data = peek(system, budget, value.wrapping_add(offset))?,
            0xDA => data = peek::<u16>(system, budget, value.wrapping_add(offset))? as u32,
            0xDB => data = peek::<u8>(system, budget, value.wrapping_add(offset))? as u32,
            0xDC => offset = offset.wrapping_add(value),
            0xE0..=0xEF => {
                let to = place.wrapping_add(offset);
                for (n, &word) in (0..value).step_by(4).zip(lines[bytes].iter().flatten()) {
                    match value - n {
                        // The bytes past the last whole word go one by one.
                        rest @ 1..=3 => {
                            for (k, byte) in (0..rest).zip(word.to_le_bytes()) {
                                poke(system, budget, to.wrapping_add(n + k), byte)?;
                            }
                        }
                        _ => poke(system, budget, to.wrapping_add(n), word)?,
                    }
                }
            }
            0xF0..=0xFF => {
                let words = value / 4;
                spend(budget, words)?;
                for n in (0..words).map(|n| n * 4) {
                    let word: u32 = peek(system, budget, offset.wrapping_add(n))?;
                    poke(system, budget, place.wrapping_add(n), word)?;
                }
                for n in words * 4..value {
                    let byte: u8 = peek(system, budget, offset.wrapping_add(n))?;
                    poke(system, budget, place.wrapping_add(n), byte)?;
                }
            }
            _ => {}
        }
    }
    Some(())
}

/// Takes `cost` from what is left of the budget, if there is as much.
fn spend(budget: &mut u32, cost: u32) -> Option<()> {
    *budget = budget.checked_sub(cost)?;
    Some(())
}

/// What an access costs beside its line: the wireless chip works long at some.
fn cost(addr: u32) -> u32 {
    if matches!(addr, 0x0480_0000..0x0500_0000) { 100 } else { 0 }
}

/// What the ARM7 reads, for which the time stands still: it takes long at the wireless chip. None
/// where no budget is left for it.
fn peek<T: Unit>(system: &mut System, budget: &mut u32, addr: u32) -> Option<T> {
    spend(budget, cost(addr))?;
    let now = system.now;
    let value = system.read7(addr);
    system.now = now;
    Some(value)
}

/// The same for a write.
fn poke<T: Unit>(system: &mut System, budget: &mut u32, addr: u32, value: T) -> Option<()> {
    spend(budget, cost(addr))?;
    let now = system.now;
    system.write7(addr, value);
    system.now = now;
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::ARM7;
    use crate::system::Keys;
    use crate::Nds;

    const A: u32 = 0x0210_0000;

    /// Memory from `A` on, eight words, after `frames` frames with `code` on.
    fn after(code: &str, before: &[u32], frames: usize) -> [u32; 8] {
        let mut nds = crate::tests::console([&[], &[]]);
        for (n, &word) in before.iter().enumerate() {
            nds.system.write7(A + n as u32 * 4, word);
        }
        nds.set_cheats(&Cheat::read_all(code));
        (0..frames).for_each(|_| nds.play(Keys::default(), None));
        words(&mut nds)
    }

    fn words(nds: &mut Nds) -> [u32; 8] {
        std::array::from_fn(|n| nds.system.read7(A + n as u32 * 4))
    }

    #[test]
    fn writes_words_halves_and_bytes_past_the_offset() {
        let code = "02100000 11223344\n12100004 FFFF5566\n22100009 FFFFFF77\n\
                    D3000000 00000010\n02100000 00000001\nD2000000 00000000\n0210000C 00000002";
        assert_eq!(
            after(code, &[], 1),
            [0x1122_3344, 0x5566, 0x7700, 2, 1, 0, 0, 0]
        );
    }

    #[test]
    fn a_cheat_does_not_leave_its_offset_to_the_next() {
        let code = "D3000000 00000010\n02100000 00000001\n\n02100000 00000002";
        assert_eq!(after(code, &[], 1), [2, 0, 0, 0, 1, 0, 0, 0]);
    }

    #[test]
    fn conditions_compare_as_their_type_says() {
        // The value in memory is 5, and the code's is the left side.
        for (kind, value, met) in [
            (3, 6, true),
            (3, 5, false),
            (4, 4, true),
            (4, 5, false),
            (5, 5, true),
            (5, 6, false),
            (6, 6, true),
            (6, 4, true),
            (6, 5, false),
            // Unsigned, in a word and in a half.
            (3, 0x8000_0000_u32, true),
            (4, 0x8000_0000, false),
            (3, 0x8000, true),
            (4, 0x8000, false),
        ] {
            for kind in [kind, kind + 4] {
                if kind > 6 && value > 0xFFFF {
                    continue;
                }
                let code = format!("{kind:X}2100000 {value:08X}\n02100004 1\n");
                let code = code.replace(" 1\n", " 00000001\nD0000000 00000000\n02100008 00000001");
                let left = after(&code, &[5], 1);
                assert_eq!(left[1..3], [met as u32, 1], "{code}");
            }
        }
        // Bits of the mask are left out of the half; without an address, the offset is it.
        let code = "D3000000 02100002\n90000000 FF000034\nD3000000 00000000\n02100004 00000001";
        assert_eq!(after(code, &[0x1234_0000], 1)[1], 1);
        assert_eq!(after(code, &[0x1235_0000], 1)[1], 0);
    }

    #[test]
    fn conditions_nest_when_not_met_too() {
        let code = "52100000 00000001\n52100000 00000000\n02100004 00000001\nD0000000 00000000\n\
                    02100008 00000001\nD0000000 00000000\n0210000C 00000001";
        assert_eq!(after(code, &[0], 1)[1..4], [0, 0, 1]);
        assert_eq!(after(code, &[1], 1)[1..4], [0, 1, 1]);
    }

    #[test]
    fn loops_run_once_more_than_they_say_and_put_conditions_back() {
        // Fills three words with 7, 8, 9, with a condition left open in each round.
        let code = "D5000000 00000007\nC0000000 00000002\nD6000000 02100000\nD4000000 00000001\n\
                    52100000 00000000\nD1000000 00000000\nD6000000 02100004\nD2000000 00000000\n\
                    0210001C 00000001";
        assert_eq!(after(code, &[], 1), [7, 8, 9, 0, 10, 0, 0, 1]);
        // Not run, nor is what follows it inside the same condition.
        let code = format!("52100018 00000001\n{code}");
        assert_eq!(after(&code, &[], 1), [0, 0, 0, 0, 0, 0, 0, 1]);
        // One not run inside another leaves the other going: its NEXT is the other's.
        let code = "C0000000 00000003\nD4000000 00000001\nD6000000 02100000\n\
                    52100000 000000FF\nC0000000 00000005\nD1000000 00000000";
        assert_eq!(after(code, &[], 1)[..5], [1, 2, 3, 4, 0]);
        // FLUSH forgets the data as well.
        let code = "D5000000 00000007\nD2000000 00000000\nD6000000 02100000";
        assert_eq!(after(code, &[1], 1)[0], 0);
    }

    #[test]
    fn data_and_offset_are_loaded_and_stored() {
        let before = [0x0210_0008, 0, 0xAABB_CCDD];
        let code = "B2100000 00000000\nD9000000 00000000\nD6000000 00000004\nDA000000 FFFFFFFE\n\
                    D7000000 00000004\nDB000000 FFFFFFFA\nD8000000 00000004\nC6000000 0210001C";
        // The offset is 2100008h, then 4, 2 and 1 on.
        let left = after(code, &before, 1);
        assert_eq!(left[3], 0xAABB_CCDD);
        assert_eq!(left[4], 0x00DD_AABB);
        assert_eq!(left[7], 0x0210_000F);
        let code = "B2100000 00000000\nDC000000 00000004\n00000000 00000009";
        assert_eq!(after(code, &before, 1)[3], 9);
        // A pointer past the offset.
        let code = "D3000000 00000004\nB20FFFFC 00000000\n00000000 00000009";
        assert_eq!(after(code, &before, 1)[2], 9);
        let code = "D4000000 00000005\nD4000000 00000006\nD6000000 02100000";
        assert_eq!(after(code, &[], 1)[0], 11);
    }

    #[test]
    fn copies_bytes_of_the_code_and_of_memory() {
        let code = "E2100000 0000000A\n44332211 88776655\n0000AA99 00000000\n\
                    D3000000 02100000\nF2100010 00000007\nD2000000 00000000\n0210001C 00000001";
        assert_eq!(
            after(code, &[], 1),
            [0x4433_2211, 0x8877_6655, 0xAA99, 0, 0x4433_2211, 0x0077_6655, 0, 1]
        );
        let code = "D3000000 00000008\nE2100000 00000004\n00000001 00000002";
        assert_eq!(after(code, &[], 1)[..4], [0, 0, 1, 0]);
        // The bytes of a copy not run are not taken for codes.
        let code = "52100000 00000001\nE2100000 00000008\nD0000000 00000000\n02100004 00000001";
        assert_eq!(after(code, &[], 1)[1], 0);
    }

    #[test]
    fn a_counter_lets_a_code_run_every_so_many_frames() {
        // Every other frame, one more.
        let code = "C5000000 00000001\nD9000000 02100000\nD4000000 00000001\nD6000000 02100000";
        assert_eq!(after(code, &[], 6)[0], 3);
        // It counts where conditions are not met too: two a frame here, so always even at the
        // second.
        let code = "52100000 FFFFFFFF\nC5000000 00000001\nD2000000 00000000\n\
                    C5000000 00010001\n02100004 00000001";
        assert_eq!(after(code, &[], 3)[1], 0);
        // From 1 on, whatever is on; bytes to copy that look like it are not counted, and a loop's
        // rounds are.
        let mut nds = crate::tests::console([&[], &[]]);
        (0..10).for_each(|_| nds.play(Keys::default(), None));
        nds.set_cheats(&Cheat::read_all("C5000000 0001FFFF\n02100000 00000001"));
        nds.play(Keys::default(), None);
        assert_eq!(words(&mut nds)[0], 1);
        let code = "C5000000 00020003\n02100000 00000001\nD2000000 00000000\n\
                    E2100010 00000008\nC5000000 00000000";
        assert_eq!([1, 2].map(|frames| after(code, &[], frames)[0]), [0, 1]);
        let code = "C0000000 00000001\nC5000000 00030003\n02100000 00000001\nD1000000 00000000";
        assert_eq!([1, 2].map(|frames| after(code, &[], frames)[0]), [0, 1]);
    }

    #[test]
    fn a_state_goes_on_counting_as_it_did() {
        let code = "C5000000 00000001\nD9000000 02100000\nD4000000 00000001\nD6000000 02100000";
        let mut nds = crate::tests::console([&[], &[]]);
        nds.set_cheats(&Cheat::read_all(code));
        nds.play(Keys::default(), None);
        let mut state = Vec::new();
        nds.save_state(&mut state);
        let mut run = || {
            nds.load_state(&state).unwrap();
            nds.play(Keys::default(), None);
            words(&mut nds)[0]
        };
        assert_eq!([run(), run(), run()], [1; 3]);
    }

    #[test]
    fn buttons_can_be_read() {
        // R and up, as the ARM9's register has them.
        let code = "94000130 FEBF0000\n02100000 00000001\nD2000000 00000000";
        let mut nds = crate::tests::console([&[], &[]]);
        nds.set_cheats(&Cheat::read_all(code));
        nds.play(Keys(1 << 8), None);
        assert_eq!(words(&mut nds)[0], 0);
        nds.play(Keys(1 << 8 | 1 << 6), None);
        assert_eq!(words(&mut nds)[0], 1);
    }

    #[test]
    fn a_code_gone_wrong_does_not_hold_the_console_up() {
        after("C0000000 FFFFFFFF\nD1000000 00000000", &[], 1);
        after("D3000000 02000000\nF2000000 FFFFFFFF", &[], 1);
        after("C0000000 FFFFFFFF\nD4000000 00000001\nD2000000 00000000", &[], 1);
        after("D0000000 00000000\nD1000000 00000000\nE2100000 FFFFFFFF", &[], 1);
        after(&"52100000 00000001\n".repeat(100), &[], 1);
        // Copies count by their bytes.
        let bytes = "11111111 22222222\n".repeat(1000);
        let begun = std::time::Instant::now();
        after(&format!("C0000000 FFFFFFFF\nE2100000 00001F40\n{bytes}D1000000 00000000"), &[], 1);
        // Nor are the wireless chip's slow registers as cheap as memory.
        for slow in ["DA000000 04808044", "14808004 0000FFFF"] {
            let lines = format!("{slow}\n").repeat(100);
            after(&format!("14000304 00000003\nC0000000 FFFFFFFF\n{lines}D1000000 00000000"), &[], 1);
        }
        after("14000304 00000003\nD3000000 04808044\nF2100000 FFFFFFFF", &[], 1);
        assert!(begun.elapsed().as_secs() < 5);
    }

    #[test]
    fn a_reading_marks_what_is_not_a_code() {
        let lines = |text: &str| Cheat::read_all(text).iter().map(Cheat::lines).sum::<usize>();
        let reading = Cheat::read("02100000 00000001\n\n0210000000000001\nABCD-12345678\nC4000000 00000000");
        assert_eq!((reading.codes(), reading.bad_lines()), (2, &[3, 4][..]));
        // Bytes to copy may look like anything, but have to be there.
        let copied = "E2100000 0000000A\nC4000000 FFFFFFFF\nDF000000 00000000";
        let copied = Cheat::read(copied);
        assert_eq!((copied.codes(), copied.bad_lines()), (3, &[][..]));
        assert_eq!(Cheat::read("E2100000 0000000A\nC4000000 FFFFFFFF").bad_lines(), [0]);
        // Nor do they go on past the cheat's end.
        let cut = "E2100000 00000010\n11111111 22222222\n\n02100020 44444444";
        let read = Cheat::read_all(cut);
        assert_eq!(read.iter().map(Cheat::codes).collect::<Vec<_>>(), [1, 1]);
        assert_eq!(read[0].bad_lines(), [0]);
        // In one cheat, blank lines are nothing.
        let whole = Cheat::read("E2100000 00000008\n\n11111111 22222222\n");
        assert_eq!((whole.codes(), whole.bad_lines()), (2, &[][..]));
        assert_eq!(lines(cut), 1);
        // A cheat with a line that does not read is left out whole.
        assert_eq!(lines("02100000 00000001\n\nnonsense\n02100000 00000002"), 1);
        assert_eq!(lines("C4000000 00000000\nD6000000 02100000"), 0);
    }

    /// What a cheat does to the chips leaves the console where a state can be taken.
    #[test]
    fn the_chips_leave_a_state_that_loads() {
        for text in ["140001A0 0000A000\n240001A2 0000009F", "D3000000 04804000\nF2100000 00001000"] {
            let mut nds = crate::tests::console([&[], &[]]);
            // The cartridge's bus to the ARM7, and the wireless chip on.
            nds.system.write9(0x0400_0204, 0x0880u16);
            nds.system.power[ARM7] |= 2;
            nds.set_cheats(&Cheat::read_all(text));
            (0..3).for_each(|_| nds.play(Keys::default(), None));
            let mut state = Vec::new();
            nds.save_state(&mut state);
            nds.load_state(&state).unwrap();
        }
    }
}
