//! What ROMs show and play, as a number each, to tell whether a change made for speed changed
//! anything else: `check FRAMES ROM...`. Buttons are pressed now and then. The states at the
//! end have a number of their own, which also changes with how a state is laid out.

use std::hash::{DefaultHasher, Hash, Hasher};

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
        let mut nds = Nds::new(rom, &Settings::default(), Dumps::default(), 48_000).unwrap();
        let mut sound = Vec::new();
        let mut hash = DefaultHasher::new();
        for frame in 0..frames {
            press(&mut nds, frame);
            nds.run_frame();
            nds.picture().hash(&mut hash);
            sound.clear();
            nds.drain_audio(&mut sound);
            sound.iter().for_each(|sample| sample.to_bits().hash(&mut hash));
        }
        let mut state = Vec::new();
        nds.save_state(&mut state);
        let shown = hash.finish();
        state.hash(&mut hash);
        println!("{shown:016x} {:016x} {path}", hash.finish());
    }
}
