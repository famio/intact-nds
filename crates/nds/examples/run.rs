//! Runs a ROM without a window: `run ROM FRAMES [KEYS] [PICTURE.ppm] [SOUND.wav]`, where KEYS is like
//! `60:A,62:,100:DOWN+B,120:40/60`: the buttons held from that frame on, or where the pen is.
//! The clock starts at 2009-07-14 12:34:56.

use intact_nds::{Buttons, Dumps, HEIGHT, Nds, Settings, WIDTH};

const SAMPLE_RATE: u32 = 48_000;

/// The buttons in `names`, as `DOWN+B`.
fn buttons(names: &str) -> Buttons {
    let mut held = Buttons::default();
    for name in names.split('+').filter(|name| !name.is_empty()) {
        *match name {
            "A" => &mut held.a,
            "B" => &mut held.b,
            "X" => &mut held.x,
            "Y" => &mut held.y,
            "L" => &mut held.l,
            "R" => &mut held.r,
            "START" => &mut held.start,
            "SELECT" => &mut held.select,
            "UP" => &mut held.up,
            "DOWN" => &mut held.down,
            "LEFT" => &mut held.left,
            "RIGHT" => &mut held.right,
            _ => panic!("no such button: {name}"),
        } = true;
    }
    held
}

/// Stereo samples as a 16-bit WAV file.
fn wav(samples: &[f32]) -> Vec<u8> {
    let size = samples.len() as u32 * 2;
    let mut out = b"RIFF".to_vec();
    out.extend((36 + size).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend([1, 0, 2, 0]);
    out.extend(SAMPLE_RATE.to_le_bytes());
    out.extend((SAMPLE_RATE * 4).to_le_bytes());
    out.extend([4, 0, 16, 0]);
    out.extend(b"data");
    out.extend(size.to_le_bytes());
    for sample in samples {
        out.extend(((sample * 32767.0) as i16).to_le_bytes());
    }
    out
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rom = std::fs::read(&args[0]).expect("the ROM cannot be read");
    let frames: u64 = args[1].parse().expect("FRAMES is a number");
    let script: Vec<(u64, Buttons, Option<(u8, u8)>)> = args
        .get(2)
        .into_iter()
        .flat_map(|script| script.split(','))
        .filter(|step| !step.is_empty())
        .map(|step| {
            let (frame, names) = step.split_once(':').expect("KEYS is FRAME:BUTTONS,...");
            let frame = frame.parse().expect("a frame number");
            match names.split_once('/') {
                Some((x, y)) => {
                    let place = |at: &str| at.parse().expect("the pen is at X/Y");
                    (frame, Buttons::default(), Some((place(x), place(y))))
                }
                None => (frame, buttons(names), None),
            }
        })
        .collect();
    let mut nds = Nds::new(rom, &Settings::default(), Dumps::default(), SAMPLE_RATE)
        .unwrap_or_else(|error| panic!("cannot start: {error}"));
    // Always the same time, 2009-07-14 12:34:56, for runs to be the same.
    nds.catch_up_clock(1_247_574_896_000, 0);
    let begun = std::time::Instant::now();
    let mut sound = Vec::new();
    for frame in 0..frames {
        if let Some(step) = script.iter().find(|step| step.0 == frame) {
            nds.set_buttons(step.1);
            nds.set_touch(step.2);
        }
        nds.run_frame();
        nds.drain_audio(&mut sound);
    }
    let taken = begun.elapsed().as_secs_f64() * 1e6 / frames as f64;
    eprintln!("{taken:.0} us a frame");
    if let Some(path) = args.get(3) {
        let mut out = format!("P6\n{WIDTH} {}\n255\n", HEIGHT * 2).into_bytes();
        let mut rgba = vec![0; WIDTH * HEIGHT * 4];
        for screen in 0..2 {
            nds.write_screen(screen, &mut rgba);
            out.extend(rgba.chunks_exact(4).flat_map(|pixel| &pixel[..3]));
        }
        std::fs::write(path, out).expect("the picture cannot be written");
    }
    if let Some(path) = args.get(4) {
        std::fs::write(path, wav(&sound)).expect("the sound cannot be written");
    }
}
