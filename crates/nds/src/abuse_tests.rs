//! Files, programs and states made up at random: a console refuses them or runs them, and never
//! panics or hangs. `ABUSE_ROUNDS=2000 cargo test abuse` tries more of them, and `ABUSE_SEED`
//! others.

use intact_state::{Layout, Snapshot};

use crate::{Language, Settings};
use crate::nds::Dumps;
use crate::party::{Input, Party};
use crate::system::{ARM7, ARM9, System};
use crate::system::Keys;
use crate::cheat::Cheat;
use crate::{Buttons, Nds, save_fits};

/// Marsaglia's xorshift.
struct Dice(u64);

impl Dice {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn roll(&mut self) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 8) as usize
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.roll().is_multiple_of(n)
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.roll() % from.len()]
    }

    fn fill(&mut self, bytes: &mut [u8]) {
        bytes.fill_with(|| self.roll() as u8);
    }

    /// A number that is often at an end of its range, or has few bits.
    fn word(&mut self) -> u32 {
        let any = self.roll() as u32;
        match self.roll() % 8 {
            0 => 0,
            1 => !0,
            2 => 1 << (any & 31),
            3 => any & 0xFF,
            4 => any & 0xFFFF,
            5 => 0x0200_0000 | any & 0x3F_FFFC,
            _ => any,
        }
    }

    /// Somewhere a register or a memory is.
    fn place(&mut self, cpu: usize) -> u32 {
        const BASES: [(u32, u32); 14] = [
            (0x0400_0000, 0x6F),
            (0x0400_00B0, 0x3F),
            (0x0400_0100, 0xFF),
            (0x0400_01A0, 0x1F),
            (0x0400_0200, 0xFF),
            (0x0400_0280, 0x3F),
            (0x0400_0300, 0xFF),
            (0x0400_0400, 0x2FF),
            (0x0400_1000, 0x6F),
            (0x0410_0000, 0x1F),
            (0x0480_0000, 0x7FFF),
            (0x0500_0000, 0x3FFF),
            (0x0600_0000, 0xFF_FFFF),
            (0x0200_0000, 0x3F_FFFF),
        ];
        // The chips the ARM7 alone has, and the wireless one, are worth more tries there.
        let (base, mask) = match self.roll() % 4 {
            0 if cpu != ARM9 => (0x0480_0000, 0x2FF),
            1 if cpu == ARM9 => (0x0400_0400, 0x1FF),
            _ => self.pick(&BASES),
        };
        base + (self.roll() as u32 & mask)
    }
}

/// A program that writes to registers and reads them, over and over, with a few instructions of
/// any kind in between.
fn program(dice: &mut Dice, cpu: usize) -> Vec<u32> {
    let mut code = Vec::new();
    for _ in 0..dice.pick(&[4, 40, 200]) {
        // LDR r0 and r1 from the two words after a jump over them.
        code.extend([0xE59F_0004, 0xE59F_1004, 0xEA00_0001]);
        code.extend([dice.place(cpu), dice.word()]);
        code.push(dice.pick(&[
            0xE580_1000, // STR r1, [r0]
            0xE580_1000,
            0xE1C0_10B0, // STRH
            0xE5C0_1000, // STRB
            0xE590_2000, // LDR r2, [r0]
            0xE1D0_20B0, // LDRH
            0xE880_00FF, // STMIA r0, {r0-r7}
        ]));
        match dice.roll() % 24 {
            // Cp15's registers, of which not all are there.
            0 if cpu == ARM9 => {
                let register = dice.pick(&[1, 2, 3, 5, 6, 7, 9]) << 16;
                code.push(0xEE00_1F10 | register | dice.roll() as u32 & 0xE7);
            }
            1 => code.push(0xEF00_0000 | (dice.roll() as u32 & 0x1F) << 16),
            2 => code.push(dice.roll() as u32),
            _ => {}
        }
    }
    let back = code.len() as u32 + 2;
    code.push(0xEA00_0000 | back.wrapping_neg() & 0xFF_FFFF);
    code
}

fn cartridge(dice: &mut Dice) -> Vec<u8> {
    let code = [0, 1].map(|cpu| program(dice, cpu));
    let mut rom = crate::tests::rom([&code[0], &code[1]]);
    // What the header tells of a chip: how large it is, and whether it has a NAND.
    if dice.one_in(4) {
        rom[0x14] = dice.roll() as u8;
        rom[..0x10].copy_from_slice(b"GAME        UORJ");
        let start = dice.roll() as u16 & 0x3FF;
        rom[0x96..0x98].copy_from_slice(&start.to_le_bytes());
    }
    if dice.one_in(4) {
        for _ in 0..dice.pick(&[1, 4, 40]) {
            let at = dice.roll() % 0x170;
            rom[at] = dice.word() as u8;
        }
    }
    if dice.one_in(8) {
        rom.truncate(dice.roll() % rom.len());
    }
    rom
}

fn dumps(dice: &mut Dice) -> Dumps {
    let mut dump = |sizes: &[usize]| {
        dice.one_in(6).then(|| {
            let mut dump = vec![0; dice.pick(sizes)];
            dice.fill(&mut dump);
            dump
        })
    };
    Dumps {
        bios9: dump(&[0, 1, 0x1000, 0x8000]),
        bios7: dump(&[0, 1, 0x4000]),
        firmware: dump(&[0, 1, 0x100, 0x2_0000, 0x2_0001, 0x4_0000, 0x8_0000]),
    }
}

/// The settings, and where they say the lists of the radio's values are, made to look right: a
/// flash of random bytes is passed over early.
fn firmware(dice: &mut Dice) -> Vec<u8> {
    let mut flash = crate::firmware::make(&settings(dice));
    let end = flash.len();
    for at in [0..0x200, end - 0x200..end] {
        for _ in 0..dice.pick(&[1, 4, 40]) {
            flash[at.start + dice.roll() % at.len()] = dice.word() as u8;
        }
    }
    flash
}

fn settings(dice: &mut Dice) -> Settings {
    Settings {
        name: dice.pick(&["", "INTACT", "a name longer than ten letters", "\u{1F600}"]).into(),
        message: dice.pick(&["", "a message longer than the twenty-six letters there is room for"]).into(),
        colour: dice.roll() as u8,
        birthday: (dice.roll() as u8, dice.roll() as u8),
        language: Language::Japanese,
        address: [dice.roll() as u8; 3],
    }
}

fn play(dice: &mut Dice, nds: &mut Nds, frames: usize) {
    let mut sound = Vec::new();
    for _ in 0..frames {
        nds.set_resample_ratio(dice.pick(&[0.1, 0.99, 1.0, 9.0, f64::NAN, f64::INFINITY]));
        nds.set_lid(dice.one_in(8));
        nds.set_watched(!dice.one_in(4));
        nds.set_clock_speed(dice.pick(&[0, 1, 8, u32::MAX]));
        nds.catch_up_clock(dice.pick(&[0, 1_798_588_800_000, u64::MAX, dice.0]), dice.roll() as u64);
        if dice.one_in(4) {
            nds.hear(&vec![dice.roll() as i16; dice.pick(&[0, 1, 800, 5000])]);
        }
        let touch = dice.one_in(3).then(|| (dice.roll() as u8, dice.roll() as u8));
        nds.play(Keys(dice.roll() as u16), touch);
        nds.drain_audio(&mut sound);
    }
    assert!(sound.iter().all(|sample| sample.is_finite()));
}

/// Finds in `bytes`, written as `layout`, the places of all values but a memory's: each with its
/// size. Returns where the value ends.
fn places(layout: &Layout, bytes: &[u8], at: usize, out: &mut Vec<(usize, usize)>) -> usize {
    const MEMORY: usize = 0x700;
    let many = |item: &Layout, len: usize, mut at: usize, out: &mut Vec<_>| {
        let size = match item {
            Layout::Plain(name) => size(name),
            _ => 0,
        };
        if size * len >= MEMORY {
            // Its ends will do.
            out.extend([(at, size), (at + size * (len - 1), size)]);
            return at + size * len;
        }
        for _ in 0..len {
            at = places(item, bytes, at, out);
        }
        at
    };
    match layout {
        Layout::Plain(name) => {
            out.push((at, size(name)));
            at + size(name)
        }
        Layout::Enum(_) => {
            out.push((at, 1));
            at + 1
        }
        Layout::Option(item) => {
            out.push((at, 1));
            if bytes[at] != 0 { places(item, bytes, at + 1, out) } else { at + 1 }
        }
        Layout::Pair(a, b) => {
            let at = places(a, bytes, at, out);
            places(b, bytes, at, out)
        }
        Layout::Array(item, len) => many(item, *len, at, out),
        Layout::List(item) => {
            out.push((at, 4));
            let len = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
            many(item, len as usize, at + 4, out)
        }
        Layout::Struct(fields) => {
            fields.iter().fold(at, |at, (_, field)| places(field, bytes, at, out))
        }
        _ => panic!("a layout of another kind"),
    }
}

fn size(name: &str) -> usize {
    match name {
        // How a CPU's fetch goes is a byte.
        "u8" | "i8" | "bool" | "Access" => 1,
        "u16" | "i16" => 2,
        "u32" | "i32" | "f32" => 4,
        "u64" | "i64" | "f64" | "usize" => 8,
        _ => panic!("{name} is new here"),
    }
}

/// Which of a state's bytes are worth changing.
fn fields(nds: &Nds, state: &[u8]) -> Vec<(usize, usize)> {
    type Whole = ((intact_arm::cpu::Cpu, intact_arm::cpu::Cpu), System);
    let mut text = String::new();
    Whole::layout(&mut text);
    let mut body = Vec::new();
    nds.arm9.save_to(&mut body);
    nds.arm7.save_to(&mut body);
    nds.system.save_to(&mut body);
    // After it comes the seal's place.
    let end = state.len() - 8;
    let start = end - body.len();
    assert!(state[start..end] == body);
    let mut out = Vec::new();
    assert_eq!(places(&Layout::parse(&text).unwrap(), state, start, &mut out), end);
    out
}

fn damage(dice: &mut Dice, state: &mut [u8], fields: &[(usize, usize)]) {
    for _ in 0..dice.pick(&[1, 1, 2, 4]) {
        let (at, size) = dice.pick(fields);
        let field = &mut state[at..at + size];
        let mut value = [0; 8];
        value[..size].copy_from_slice(field);
        let old = u64::from_le_bytes(value);
        let new = match dice.roll() % 8 {
            0 => 0,
            1 => u64::MAX,
            2 => old.wrapping_add(1),
            3 => old.wrapping_sub(1),
            4 => old ^ 1 << (dice.roll() % (size * 8)),
            5 => 1 << (size * 8 - 1),
            6 => dice.word() as u64,
            _ => dice.0,
        };
        field.copy_from_slice(&new.to_le_bytes()[..size]);
    }
}

fn states(dice: &mut Dice, nds: &mut Nds, tries: usize) {
    let mut whole = Vec::new();
    nds.save_snapshot(&mut whole);
    let fields = fields(nds, &whole);
    let mut state = whole.clone();
    for _ in 0..tries {
        state.clone_from(&whole);
        damage(dice, &mut state, &fields);
        if dice.one_in(20) {
            state.truncate(dice.roll() % state.len());
        }
        if nds.load_snapshot(&state).is_ok() {
            play(dice, nds, 2);
            let mut again = Vec::new();
            nds.save_snapshot(&mut again);
            // What ran on from a state it took is one it takes.
            nds.load_snapshot(&again).unwrap();
        }
    }
    nds.load_snapshot(&whole).unwrap();
}

fn try_one(dice: &mut Dice, tries: usize) {
    let rom = if dice.one_in(16) { Vec::new() } else { cartridge(dice) };
    save_fits(&rom, dice.roll() % 0x20_0000);
    let mut dumps = dumps(dice);
    if dice.one_in(4) {
        dumps.firmware = Some(firmware(dice));
    }
    let Ok(mut nds) = Nds::new(rom.clone(), &settings(dice), dumps, 48_000) else { return };
    if dice.one_in(2) {
        let words: Vec<String> = (0..dice.pick(&[2, 20, 200]))
            .map(|n| format!("{:08X}{}", dice.word(), if n % 2 == 1 { "\n" } else { " " }))
            .collect();
        nds.set_cheats(&Cheat::read_all(&words.concat()));
    } else if dice.one_in(2) {
        nds.set_cheats(&meddling(dice));
    }
    nds.set_fine(dice.one_in(2));
    play(dice, &mut nds, 4);
    if dice.one_in(4) {
        let mut save = vec![0; dice.pick(&[0, 1, 512, 0x2000, 0x1_0000, 0x4_0000, 0x10_0000])];
        dice.fill(&mut save);
        let taken = nds.load_battery_save(&save).is_ok();
        assert_eq!(taken, save_fits(&rom, save.len()));
        play(dice, &mut nds, 2);
    }
    if let Some(save) = nds.battery_save().map(<[u8]>::to_vec) {
        assert!(save_fits(&rom, save.len()));
        nds.load_battery_save(&save).unwrap();
    }
    states(dice, &mut nds, tries);
}

/// Cheats that write to the ARM7's registers and read them.
fn meddling(dice: &mut Dice) -> Vec<Cheat> {
    let mut text = String::from("14000304 00000003\n");
    for _ in 0..dice.pick(&[4, 40, 200]) {
        let (place, word) = (dice.place(ARM7), dice.word());
        text += &match dice.roll() % 5 {
            0 => format!("D9000000 {place:08X}\n"),
            kind => format!("{}{place:07X} {word:08X}\n", [0, 0, 1, 2, 1][kind]),
        };
    }
    Cheat::read_all(&text)
}

fn rounds(few: u64, many: u64, mut one: impl FnMut(&mut Dice)) {
    let set = |name| std::env::var(name).ok().and_then(|value| value.parse().ok());
    let rounds = set("ABUSE_ROUNDS").unwrap_or(if cfg!(debug_assertions) { few } else { many });
    let seed: u64 = set("ABUSE_SEED").unwrap_or(1);
    for seed in seed..seed + rounds {
        // Named by what makes it again with one round.
        println!("ABUSE_SEED={seed} ABUSE_ROUNDS=1");
        one(&mut Dice::new(seed));
    }
}

#[test]
fn abuse_one_console() {
    rounds(4, 40, |dice| try_one(dice, 20));
}

#[test]
fn abuse_a_party() {
    rounds(2, 20, |dice| {
        let consoles = (0..1 + dice.roll() % 4).filter_map(|_| {
            let rom = if dice.one_in(3) { Vec::new() } else { cartridge(dice) };
            Nds::new(rom, &settings(dice), Dumps::default(), 48_000).ok()
        });
        let mut consoles: Vec<Nds> = consoles.collect();
        let players = consoles.len();
        let begun: Vec<Vec<u8>> = consoles.iter().map(|nds| {
            let mut state = Vec::new();
            nds.save_state(&mut state);
            state
        }).collect();
        consoles.iter_mut().for_each(|nds| play(dice, nds, 2));
        if players == 0 {
            return;
        }
        let mut party = Party::new(consoles);
        let mut kept = begun.clone();
        let mut before: Option<Party> = None;
        for _ in 0..8 {
            let player = dice.roll() % players;
            if dice.one_in(4) {
                states(dice, party.nds_mut(player), 2);
            }
            if dice.one_in(8) {
                party.nds_mut(player).load_state(&begun[player]).unwrap();
            }
            match dice.roll() % 12 {
                0 => {
                    kept[player].clear();
                    party.nds(player).save_state(&mut kept[player]);
                }
                1 => {
                    // One of another's too, which it takes if the game is the same.
                    let _ = party.nds_mut(dice.roll() % players).load_state(&kept[player]);
                }
                2 => party.nds_mut(player).set_fine(dice.one_in(2)),
                3 => {
                    let mut copy = party.clone();
                    copy.inherit(&mut party);
                    before = Some(std::mem::replace(&mut party, copy));
                }
                4 => {
                    if let Some(before) = &before {
                        party.clone_from(before);
                    }
                }
                5 => {
                    let cheats = meddling(dice);
                    party.nds_mut(player).set_cheats(&cheats);
                }
                6 => party.watch(player, dice.roll() as u64 % 20),
                7 => party.watch_all(),
                8 => {
                    if let Some(save) = party.nds(player).save_memory() {
                        party.nds_mut(dice.roll() % players).hold_save(&save);
                    }
                }
                _ => {}
            }
            party.run_frame(player, |_, _| {
                let keys = Keys(dice.roll() as u16);
                (!dice.one_in(50)).then(|| Input {
                    buttons: Buttons::held(keys),
                    sound: vec![keys.0 as i16; dice.pick(&[0, 0, 1, 800])],
                    ..Input::default()
                })
            });
        }
        party.split();
    });
}
