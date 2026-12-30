//! What a frame of one to four linked consoles takes, only the first of them watched, and a copy
//! of them all: `party_bench FRAMES ROM...`.

use std::time::{Duration, Instant};

use intact_nds::party::{Input, MOST_PLAYERS, Party};
use intact_nds::{Buttons, Dumps, Nds, Settings};

fn main() {
    let mut args = std::env::args().skip(1);
    let frames: u32 = args.next().expect("FRAMES").parse().expect("FRAMES is a number");
    for path in args {
        let rom = std::fs::read(&path).expect("the ROM cannot be read");
        for players in 1..=MOST_PLAYERS {
            let console = |_| {
                Nds::new(rom.clone(), &Settings::default(), Dumps::default(), 48_000).unwrap()
            };
            let mut party = Party::new((0..players).map(console).collect());
            party.watch(0, 0);
            let (mut ran, mut copied, mut worst) = (Duration::ZERO, Duration::ZERO, Duration::ZERO);
            let mut kept = party.clone();
            for frame in 0..frames {
                let start = Instant::now();
                let buttons = Buttons { a: frame % 40 < 4, ..Buttons::default() };
                while !party.run_frame(0, |_, _| Some(Input { buttons, ..Default::default() })) {}
                (ran, worst) = (ran + start.elapsed(), worst.max(start.elapsed()));
                let start = Instant::now();
                kept.clone_from(&party);
                copied += start.elapsed();
                (0..players).for_each(|p| party.nds_mut(p).drain_audio(&mut Vec::new()));
            }
            let [ran, copied] = [ran, copied].map(|took| took / frames);
            println!("{players}: {ran:?} a frame, {worst:?} at worst, {copied:?} a copy: {path}");
        }
    }
}
