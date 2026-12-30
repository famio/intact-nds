//! Whether consoles nobody watches go the same way as those somebody does, and how much sooner
//! they are done: `unwatched FRAMES ROM...`.

use std::time::{Duration, Instant};

use intact_nds::{Buttons, Dumps, Nds, Settings};

/// What is pressed over time: a button after the other now and then, and the pen.
fn press(nds: &mut Nds, frame: u32) {
    let mut held = Buttons::default();
    if frame % 32 < 4 {
        *[&mut held.a, &mut held.right, &mut held.r, &mut held.down, &mut held.start, &mut held.b]
            [frame as usize / 32 % 6] = true;
    }
    nds.set_buttons(held);
    nds.set_touch((frame % 50 > 40).then_some((frame as u8, 90)));
}

fn main() {
    let mut args = std::env::args().skip(1);
    let frames: u32 = args.next().expect("FRAMES").parse().expect("FRAMES is a number");
    for path in args {
        let rom = std::fs::read(&path).expect("the ROM cannot be read");
        let mut took = [Duration::ZERO; 2];
        let mut both = [true, false].map(|watched| {
            let mut nds = Nds::new(rom.clone(), &Settings::default(), Dumps::default(), 48_000).unwrap();
            nds.set_watched(watched);
            nds
        });
        let mut apart = 0;
        for frame in 0..frames {
            for (nds, took) in both.iter_mut().zip(&mut took) {
                press(nds, frame);
                let start = Instant::now();
                nds.run_frame();
                *took += start.elapsed();
                nds.drain_audio(&mut Vec::new());
            }
            let [a, b] = both.each_mut().map(Nds::check_hash);
            apart += (a != b) as u32;
        }
        let [watched, unwatched] = took.map(|took| took / frames);
        println!("{apart} apart, {watched:?} watched, {unwatched:?} not: {path}");
    }
}
