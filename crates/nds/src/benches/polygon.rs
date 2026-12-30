//! How long a frame of polygons takes: the picture's drawing, and everything else, of which the
//! geometry engine's work is the most. The ARM9 does nothing but send commands.

use std::time::Instant;

use crate::system::Keys;
use crate::{Dumps, Nds, Settings};

/// Writes the registers in the list after it, address and value each. A 0 goes on after it for
/// good, that is, back to the address behind it.
const ARM9: [u32; 7] = [
    0xE28F_0014, // ADD r0, pc, #20
    0xE8B0_0006, // LDM r0!, {r1, r2}
    0xE351_0000, // CMP r1, #0
    0x1581_2000, // STRNE r2, [r1]
    0x01A0_0002, // MOVEQ r0, r2
    0xEAFF_FFFA, // B the LDM
    0,
];
const ARM7: [u32; 1] = [0xEAFF_FFFE];
const LIST: u32 = 0x0200_0000 + ARM9.len() as u32 * 4;

struct Scene {
    list: Vec<[u32; 2]>,
}

fn pair(a: i32, b: i32) -> u32 {
    a as u32 & 0xFFFF | (b as u32) << 16
}

impl Scene {
    fn new(control: u32) -> Self {
        let mut list = vec![
            [0x0400_0000, 1 << 16 | 1 << 8 | 1 << 3],
            [0x0400_0304, 0x820F],
            [0x0400_0240, 0x8080_8080],
            [0x0400_0244, 0x80],
            [0x0400_0060, control],
            [0x0400_0350, 31 << 16 | 1 << 15],
            [0x0400_0354, 0x7FFF],
            [0x0400_035C, 0x3000],
        ];
        // 64 x 64 of 16 colours, and those.
        for n in 0..512u32 {
            list.push([0x0680_0000 + n * 4, n.wrapping_mul(0x9E37_79B1) | 0x1111_1111]);
        }
        list.extend((0..8).map(|n| [0x0688_0000 + n * 4, n * 0x0842_1084 + 0x3333_1111]));
        list.extend((0..8).map(|n| [0x0400_0360 + n * 4, 0x0404_0404 * n]));
        list.extend([[0x0400_0240, 0x8080_8083], [0x0400_0244, 0x83]]);
        let mut scene = Self { list };
        scene.gx(0x60, &[255 << 16 | 191 << 24]);
        scene.gx(0x10, &[0]);
        // w = 1 + z.
        let one = 0x1000;
        scene.gx(0x16, &[one, 0, 0, 0, 0, one, 0, 0, 0, 0, one, one, 0, 0, 0, one]);
        scene.gx(0x10, &[2]);
        scene.gx(0x15, &[]);
        scene.gx(0x2A, &[3 << 26 | 3 << 20 | 3 << 23 | 3 << 16]);
        scene.gx(0x2B, &[0]);
        let start = LIST + scene.list.len() as u32 * 8 + 8;
        scene.list.push([0, start]);
        scene
    }

    fn gx(&mut self, command: u32, parameters: &[u32]) {
        for &value in if parameters.is_empty() { &[0] } else { parameters } {
            self.list.push([0x0400_0400 + command * 4, value]);
        }
    }

    /// `across` x `down` rectangles over the whole view, further away to the right.
    fn layer(&mut self, attributes: u32, [across, down]: [i32; 2], near: i32) {
        self.gx(0x29, &[attributes]);
        self.gx(0x40, &[1]);
        for n in 0..across * down {
            let (x, y) = (n % across, n / across);
            self.gx(0x20, &[(n as u32).wrapping_mul(0x1234_5677) >> 5 & 0x7FFF]);
            for [i, j] in [[0, 0], [0, 1], [1, 1], [1, 0]] {
                let (x, y) = (x + i, y + j);
                let z = near + 0x800 * x / across;
                let w = 0x1000 + z;
                let on = |at: i32, of: i32| (at * 2 - of) * w / of;
                self.gx(0x22, &[pair(i * 1000, j * 1000)]);
                self.gx(0x23, &[pair(on(x, across), -on(y, down)), z as u32]);
            }
        }
    }

    fn time(mut self, name: &str) {
        self.gx(0x50, &[0]);
        let start = self.list.iter().find(|entry| entry[0] == 0).unwrap()[1];
        self.list.push([0, start]);
        let code: Vec<u32> = ARM9.iter().copied().chain(self.list.into_flattened()).collect();
        let mut rom = vec![0; 0x1000 + code.len() * 4];
        for (header, offset, to, code) in
            [(0x20, 0x800, 0x0200_0000, &code[..]), (0x30, 0x400, 0x0238_0000, &ARM7)]
        {
            let entry = [offset, to, to, code.len() as u32 * 4];
            for (n, value) in entry.into_iter().enumerate() {
                rom[header + n * 4..][..4].copy_from_slice(&value.to_le_bytes());
            }
            for (n, op) in code.iter().enumerate() {
                rom[offset as usize + n * 4..][..4].copy_from_slice(&op.to_le_bytes());
            }
        }
        let mut nds = Nds::new(rom, &Settings::default(), Dumps::default(), 48_000).unwrap();
        // Some take more than a frame to send.
        (0..10).for_each(|_| nds.play(Keys::default(), None));
        let time = |of: &mut dyn FnMut()| {
            (0..100)
                .map(|_| {
                    let start = Instant::now();
                    of();
                    start.elapsed().as_nanos()
                })
                .min()
                .unwrap() as f64
                / 1000.0
        };
        // The textures count as others each time, or the last picture would be taken again.
        let all = time(&mut || {
            nds.system.vram.changes.textures += 1;
            nds.play(Keys::default(), None);
        });
        let picture = time(&mut || {
            nds.system.vram.changes.textures += 1;
            nds.system.draw_polygons();
        });
        println!("{name:32} {picture:6.0} us of {all:6.0}");
    }
}

#[test]
#[ignore = "takes long and checks nothing"]
fn bench() {
    if !super::wanted() {
        return;
    }
    const SOLID: u32 = 0xC0 | 31 << 16;
    const THROUGH: u32 = 0xC0 | 16 << 16;
    let plain = 1 | 1 << 3;
    let scene = |control: u32, layers: &[(u32, [i32; 2], i32)]| {
        let mut scene = Scene::new(control);
        for &(attributes, size, near) in layers {
            scene.layer(attributes, size, near);
        }
        scene
    };
    scene(plain, &[]).time("nothing");
    scene(plain, &[(SOLID, [40, 36], 0)]).time("1440 small ones");
    let two = [(SOLID, [20, 18], 0), (SOLID, [30, 32], 0x100)];
    scene(plain, &two).time("1320 in two layers");
    let large = [0, 1, 2, 3].map(|n| (SOLID, [4, 4], 0x400 - n * 0x100));
    scene(plain, &large).time("4 layers of 16, back to front");
    let through = [0, 1, 2, 3].map(|n| (THROUGH | (n as u32) << 24, [4, 4], 0x400 - n * 0x100));
    scene(plain, &through).time("the same, light going through");
    let fog = two.map(|(attributes, size, near)| (attributes | 1 << 15, size, near));
    scene(plain | 1 << 4 | 1 << 5 | 1 << 7, &fog).time("1320 with edges, fog, smooth");
}
