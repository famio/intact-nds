//! Runs a ROM in two or more consoles within reach of each other: `wireless ROM CONSOLES FRAMES OUT
//! [PLAYER:FRAME:BUTTONS]...`, with the buttons as `DOWN+B`, held for six frames, or
//! `PLAYER:FRAME:X,Y` for the pen, which stays down. Their pictures at the end go into OUT as a PPM,
//! side by side. CONSOLES as `1+3` are one with the ROM and three without a cartridge, which take
//! what it offers by DS Download Play.

use std::io::Write;

use intact_nds::party::{Input, Party};
use intact_nds::{Buttons, Dumps, HEIGHT, Nds, Settings, WIDTH};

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

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rom = std::fs::read(&args[0]).expect("the ROM cannot be read");
    let (with, without) = args[1].split_once('+').unwrap_or((&args[1], "0"));
    let (with, without): (usize, usize) = (with.parse().unwrap(), without.parse().unwrap());
    let (count, frames): (usize, u64) = (with + without, args[2].parse().unwrap());
    let console = |n: usize| {
        let settings = Settings { address: [1, 2, n as u8], ..Settings::default() };
        let rom = if n < with { rom.clone() } else { Vec::new() };
        Nds::new(rom, &settings, Dumps::default(), 48_000).unwrap()
    };
    let mut party = Party::new((0..count).map(console).collect());
    let given: Vec<Vec<&str>> = args[4..].iter().map(|arg| arg.split(':').collect()).collect();
    let started = std::time::Instant::now();
    for _ in 0..frames {
        party.run_frame(0, |player, frame| {
            let mut input = Input::default();
            for event in given.iter().filter(|event| event[0].parse() == Ok(player)) {
                let at: u64 = event[1].parse().unwrap();
                match event[2].split_once(',') {
                    Some((x, y)) if frame >= at => {
                        input.touch = Some((x.parse().unwrap(), y.parse().unwrap()));
                    }
                    None if (at..at + 6).contains(&frame) => {
                        input.buttons = buttons(event[2]);
                    }
                    _ => {}
                }
            }
            Some(input)
        });
    }
    for n in with..count {
        println!("{n}: {:?}", party.nds(n).download());
    }
    println!("{:?} a frame, {} late", started.elapsed() / frames as u32, party.late());
    let mut out = std::fs::File::create(&args[3]).unwrap();
    write!(out, "P6 {} {} 255\n", WIDTH * count, HEIGHT * 2).unwrap();
    for row in 0..HEIGHT * 2 {
        for player in 0..count {
            let picture = &party.nds(player).picture();
            for color in &picture[row * WIDTH..][..WIDTH] {
                let wide = (color << 2).to_le_bytes();
                out.write_all(&wide[..3]).unwrap();
            }
        }
    }
}
