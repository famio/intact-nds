//! Third-party test ROMs, from `tools/fetch-test-data.sh`.

use std::path::PathBuf;

use crate::Buttons;
use crate::engine::expand;
use crate::firmware::Settings;
use crate::nds::Dumps;
use crate::party::{Input, Party};
use crate::system::Keys;
use crate::{HEIGHT, Nds, WIDTH};

fn start(name: &str) -> Nds {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.test-data/nds")
        .join(name);
    let rom = std::fs::read(&path)
        .unwrap_or_else(|e| panic!("{}: {e}; run tools/fetch-test-data.sh", path.display()));
    let mut nds = Nds::new(rom, &Settings::default(), Dumps::default(), 48_000).unwrap();
    wait(&mut nds, 30);
    nds
}

fn wait(nds: &mut Nds, frames: usize) {
    for _ in 0..frames {
        nds.play(Keys::default(), None);
    }
}

fn press(nds: &mut Nds, keys: Keys, times: usize) {
    for _ in 0..times {
        for _ in 0..4 {
            nds.play(keys, None);
        }
        wait(nds, 12);
    }
}

/// The top screen's cells of 8 x 8 pixels, each a bit for each of its pixels that `lit` picks.
fn cells(nds: &Nds, lit: impl Fn(u32) -> bool) -> Vec<u64> {
    let picture = nds.system.lcd.picture();
    (0..24 * 32)
        .map(|cell| {
            let corner = cell / 32 * 8 * WIDTH + cell % 32 * 8;
            (0..64)
                .map(|n| (lit(picture[corner + n / 8 * WIDTH + n % 8]) as u64) << n)
                .fold(0, |all, bit| all | bit)
        })
        .collect()
}

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn rockwrestler() {
    // How many tests each menu has; the last menu, only for reading, is left out.
    let mut wrong = Vec::new();
    for (menu, tests) in [1, 11, 3, 5, 3].into_iter().enumerate() {
        for test in 0..tests {
            let mut nds = start("rockwrestler.nds");
            press(&mut nds, Keys::DOWN, menu);
            press(&mut nds, Keys::A, 1);
            press(&mut nds, Keys::DOWN, test);
            press(&mut nds, Keys::A, 1);
            wait(&mut nds, 60);
            // "OK" and nothing else is on screen; a failure writes much more.
            let background = nds.system.lcd.picture()[WIDTH - 1];
            let written = cells(&nds, |pixel| pixel != background);
            let at: Vec<_> = (0..written.len()).filter(|&n| written[n] != 0).collect();
            if at != [0, 1] {
                wrong.push((menu, test));
            }
        }
    }
    assert!(wrong.is_empty(), "(menu, test) that failed: {wrong:?}");
}

/// Goes through armwrestler's pages: each result is green, "OK", or red.
fn armwrestler(name: &str, results: [usize; 7]) {
    for (page, results) in results.into_iter().enumerate() {
        let mut nds = start(name);
        press(&mut nds, Keys::DOWN, page);
        press(&mut nds, Keys::START, 1);
        wait(&mut nds, 20);
        let count = |colour: u16| {
            let written = cells(&nds, |pixel| pixel == expand(colour));
            written.iter().filter(|&&cell| cell != 0).count()
        };
        assert_eq!(count(0x0018), 0, "page {page} has a failure");
        assert_eq!(count(0x0300), results * 2, "page {page}");
    }
}

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn armwrestler_on_the_arm9() {
    armwrestler("armwrestler.nds", [15, 16, 12, 8, 2, 0, 8]);
}

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn armwrestler_on_the_arm7() {
    armwrestler("arm7wrestler.nds", [15, 16, 12, 11, 7, 2, 8]);
}

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn gbe_plus() {
    let letter = |tile: u16| match tile as u8 {
        n @ 1..=10 => (b'0' + n - 1) as char,
        n @ 11..=36 => (b'A' + n - 11) as char,
        _ => ' ',
    };
    // How many results each entry of a ROM's menu gives.
    for (name, entries) in [
        ("DMA", &[4, 4][..]),
        ("IRQ", &[11]),
        ("Math", &[7, 2]),
        ("Memory", &[4, 2]),
        ("THUMB", &[6]),
        ("Timer", &[3]),
    ] {
        for (entry, &results) in entries.iter().enumerate() {
            let mut nds = start(&format!("gbe-plus-{name}.nds"));
            press(&mut nds, Keys::DOWN, entry);
            press(&mut nds, Keys::A, 1);
            wait(&mut nds, 300);
            let text = nds.text(letter).join("\n");
            assert!(!text.contains("FAIL"), "{name} {entry}:\n{text}");
            assert_eq!(text.matches("PASS").count(), results, "{name} {entry}:\n{text}");
        }
    }
    let mut nds = start("gbe-plus-Memory.nds");
    press(&mut nds, Keys::DOWN, 3);
    press(&mut nds, Keys::A, 1);
    wait(&mut nds, 100);
    let text = nds.text(letter).join("\n");
    assert_eq!(text.matches("PASS").count(), 5, "mirrors:\n{text}");
}

/// Consoles with one of BlocksDS's samples in each, one hosting the others.
struct Wireless {
    party: Party,
    given: Vec<Input>,
}

impl Wireless {
    fn new(name: &str, players: u8) -> Self {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.test-data/nds-wireless")
            .join(name);
        let rom = std::fs::read(&path)
            .unwrap_or_else(|e| panic!("{}: {e}; run tools/fetch-test-data.sh", path.display()));
        let console = |n| {
            let settings = Settings { address: [1, 2, n], ..Settings::default() };
            Nds::new(rom.clone(), &settings, Dumps::default(), 48_000).unwrap()
        };
        let given = vec![Input::default(); players as usize];
        let mut all = Self { party: Party::new((0..players).map(console).collect()), given };
        all.wait(60);
        all.press(0, Keys::X);
        (1..players as usize).for_each(|n| all.press(n, Keys::Y));
        all.wait(150);
        for n in 1..players as usize {
            all.press(n, Keys::A);
            all.wait(60);
        }
        all
    }

    fn wait(&mut self, frames: usize) {
        for _ in 0..frames {
            assert!(self.party.run_frame(0, |player, _| Some(self.given[player].clone())));
        }
        assert_eq!(self.party.late(), 0);
    }

    fn press(&mut self, player: usize, keys: Keys) {
        self.given[player].buttons = Buttons::held(keys);
        self.wait(5);
        self.given[player].buttons = Buttons::default();
        self.wait(20);
    }

    /// What `player` has on a screen from `row` on, a bit for each pixel that is not black.
    fn picture(&self, player: usize, lower: bool, row: usize) -> Vec<bool> {
        let picture = self.party.nds(player).system.lcd.picture();
        let from = lower as usize * HEIGHT;
        picture[(from + row) * WIDTH..(from + HEIGHT) * WIDTH].iter().map(|&c| c != 0).collect()
    }
}

/// Every player's number is where they last touched, on all of the consoles.
#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn wireless_play_shows_everyone_everywhere() {
    const BELOW_TEXT: usize = 48;
    for players in [2, 4] {
        let mut all = Wireless::new("local_multiplayer.nds", players as u8);
        all.press(0, Keys::A);
        let mut last = Vec::new();
        for round in 0..2 {
            let places: Vec<(u8, u8)> =
                (0..players).map(|n| (30 + n as u8 * 60, 70 + (n as u8 ^ round) * 30)).collect();
            for (given, &place) in all.given.iter_mut().zip(&places) {
                given.touch = Some(place);
            }
            all.wait(30);
            let picture = all.picture(0, true, BELOW_TEXT);
            for &(x, y) in &places {
                let near = (0..256).filter(|n| {
                    let (x, y) = (x as usize + n % 16, y as usize + n / 16);
                    picture[(y - 8 - BELOW_TEXT) * WIDTH + x - 8]
                });
                assert!(near.count() > 8, "{players} players: nobody at {x}, {y}");
            }
            for player in 1..players {
                assert!(all.picture(player, true, BELOW_TEXT) == picture, "{players}: {player}");
            }
            assert!(last != picture);
            last = picture;
        }
        // The host's text says how many there are.
        let text = |all: &Wireless| all.picture(0, true, 0)[..BELOW_TEXT * WIDTH].to_vec();
        let before = text(&all);
        all.press(1, Keys::START);
        assert!(text(&all) != before, "{players}: still there");
    }
}

/// Messages to one console, both ways, and a command with its reply: each adds a line of text.
#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn wireless_messages_and_commands() {
    let mut all = Wireless::new("multiplayer_packets.nds", 2);
    let lines = |all: &Wireless, player: usize| {
        let lit = all.picture(player, false, 0);
        lit.chunks(WIDTH * 8).filter(|line| line.iter().any(|&lit| lit)).count()
    };
    let start = [lines(&all, 0), lines(&all, 1)];
    let mut more = [0, 0];
    for (player, keys, here, there) in [
        (0, Keys::DOWN, 0, 1),
        (0, Keys::UP, 0, 1),
        (1, Keys::X, 0, 1),
        (0, Keys::L, 0, 1),
        // The reply made ready goes with the next command.
        (1, Keys::Y, 0, 0),
        (0, Keys::L, 1, 1),
    ] {
        all.press(player, keys);
        more[player] += here;
        more[1 - player] += there;
        let now = [lines(&all, 0) - start[0], lines(&all, 1) - start[1]];
        assert_eq!(now, more, "{keys:?} on {player}");
    }
}
