//! What the 3D engine's picture and the layers around it are made of, for `gpu`. Nothing here goes
//! into a state.

use std::sync::Arc;

use crate::engine::{WHITE, expand};
use crate::geometry::{CORNERS, List, Polygon, Vertex};
use crate::vram::Vram;
use crate::{HEIGHT, Nds, WIDTH};

/// Words of a corner in `Scene::points`: x and y as floats, z, w, the colour with 6 bits a channel
/// in its bytes, and the place in the texture, s in the lower half.
pub const POINT: usize = 6;
/// Words of a polygon in `Scene::polygons`: its attributes, TEXIMAGE_PARAM, PLTT_BASE, how many
/// corners it has with the bits of `shape` above, the least w of them, its upper and its lower
/// end, and where in `Scene::rings` its corners are. The three before the last are floats.
pub const POLYGON: usize = 8;
/// Bytes of `Textures::memory` before the palettes begin.
pub const PALETTES: usize = 0x8_0000;

/// Bits of a polygon's fourth word.
pub mod shape {
    /// What changes over it does not do so evenly: it goes from side to side, a line at a time.
    pub const UNEVEN: u32 = 1 << 8;
    /// Its upper end is a side.
    pub const FLAT_TOP: u32 = 1 << 9;
    /// Its lower end is one.
    pub const FLAT_BOTTOM: u32 = 1 << 10;
    /// A line or a dot, which is all edge.
    pub const THIN: u32 = 1 << 11;
    /// All of it is as far away, so another there that is as far has to come out the same.
    pub const LEVEL: u32 = 1 << 12;
}

/// How the triangles of a draw go onto the picture. With `equal`, only those pixels show that are
/// about as far away as what is there, instead of the nearer ones; `sets_depth` has them count as
/// what is there from then on, for those after them.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// The pixels that hide what is behind them. They are drawn first, in the polygons' order.
    Solid { equal: bool },
    /// Those light goes through.
    Laid { equal: bool, sets_depth: bool },
    /// Marks where the shadow after it does not go, and leaves the picture as it is.
    Mask { equal: bool },
    /// As `Laid`, but not where it is marked nor over a polygon of its own number.
    Shadow { equal: bool, sets_depth: bool },
    /// Takes the marks away. It has no triangles.
    Unmask,
}

/// Triangles that go onto the picture together, one draw after the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Draw {
    /// How they do.
    pub kind: Kind,
    /// The polygons' number, or the shadow's that a mask is for.
    pub id: u32,
    /// Where in `Scene::corners` they begin.
    pub first: u32,
    /// How many corners they have, three each.
    pub count: u32,
}

/// The four slots of texture memory, and from `PALETTES` on the palettes'.
pub struct Textures {
    changes: u64,
    /// Its bytes.
    pub memory: Vec<u8>,
}

/// A picture of the 3D engine's.
pub struct Scene {
    /// Another picture has another one, until the console is turned off or goes back.
    pub number: u64,
    /// DISP3DCNT, and [`BY_W`] above it.
    pub control: u32,
    /// The registers from 0x4000330 to 0x40003BF.
    pub regs: [u32; 36],
    /// The polygons' corners: see [`POINT`].
    pub points: Vec<[u32; POINT]>,
    /// The polygons: see [`POLYGON`].
    pub polygons: Vec<[u32; POLYGON]>,
    /// Each polygon's corners in turn, by their number in `points`.
    pub rings: Vec<u32>,
    /// The triangles' corners: the point, and the polygon in the upper half.
    pub corners: Vec<u32>,
    /// What to draw, in this order.
    pub draws: Vec<Draw>,
    /// What the polygons' textures were then.
    pub textures: Arc<Textures>,
}

/// How many points a corner can tell apart: more than any list the console makes comes to, but a
/// state may hold another.
const MOST_POINTS: usize = 1 << 16;
/// `Scene::control`'s bit for w being the depth.
pub const BY_W: u32 = 1 << 31;

impl Scene {
    pub(crate) fn new(
        number: u64,
        (control, regs): (u32, [u32; 36]),
        list: &List,
        order: &[u16],
        textures: Arc<Textures>,
    ) -> Self {
        let mut scene = Self {
            number,
            control: control | if list.by_w() { BY_W } else { 0 },
            regs,
            points: list.vertices.iter().map(point).collect(),
            polygons: Vec::with_capacity(order.len()),
            rings: Vec::with_capacity(order.len() * 4),
            corners: Vec::with_capacity(order.len() * 6),
            draws: Vec::new(),
            textures,
        };
        let all: Vec<_> = order.iter().map(|&n| &list.polygons[n as usize]).collect();
        let ranges: Vec<_> = all.iter().map(|polygon| scene.add(polygon, list)).collect();
        let equal = |polygon: &Polygon| polygon.attributes & 1 << 14 != 0;
        let id = |polygon: &Polygon| polygon.attributes >> 24 & 63;
        let shadow = |polygon: &Polygon| polygon.attributes >> 4 & 3 == 3;
        let masks = |polygon: &Polygon| shadow(polygon) && id(polygon) == 0;
        // Those that hide what is behind go first, and with them such pixels of the others.
        for (polygon, range) in all.iter().zip(&ranges) {
            let solid = polygon.alpha() == 31 && matches!(polygon.texture >> 26 & 7, 1 | 6);
            if !shadow(polygon) && (solid || !polygon.translucent()) {
                scene.draw(Kind::Solid { equal: equal(polygon) }, 0, range.clone());
            }
        }
        let mut shaded = false;
        for (n, (&polygon, range)) in all.iter().zip(&ranges).enumerate() {
            let (equal, sets_depth) = (equal(polygon), polygon.attributes & 1 << 11 != 0);
            if masks(polygon) {
                if std::mem::take(&mut shaded) {
                    scene.draws.push(Draw { kind: Kind::Unmask, id: 0, first: 0, count: 0 });
                }
                let next = all[n..].iter().find(|next| shadow(next) && !masks(next));
                if let Some(next) = next {
                    scene.draw(Kind::Mask { equal }, id(next), range.clone());
                }
            } else if shadow(polygon) {
                shaded = true;
                // One nothing goes through is as any other solid one.
                let sets_depth = sets_depth || polygon.alpha() == 31;
                scene.draw(Kind::Shadow { equal, sets_depth }, id(polygon), range.clone());
            } else if polygon.translucent() {
                scene.draw(Kind::Laid { equal, sets_depth }, id(polygon), range.clone());
            }
        }
        scene
    }

    /// Whether one of its polygons needs to know what is below it.
    pub fn has_shadows(&self) -> bool {
        self.draws.iter().any(|draw| matches!(draw.kind, Kind::Shadow { .. }))
    }

    /// Draws a range of the corners, with the last ones if they are drawn the same way.
    fn draw(&mut self, kind: Kind, id: u32, range: std::ops::Range<u32>) {
        let count = range.end - range.start;
        if count == 0 {
            return;
        }
        if let Some(last) = self.draws.last_mut()
            && (last.kind, last.id, last.first + last.count) == (kind, id, range.start)
        {
            last.count += count;
            return;
        }
        self.draws.push(Draw { kind, id, first: range.start, count });
    }

    /// Adds a polygon's triangles, and tells where their corners are.
    fn add(&mut self, polygon: &Polygon, list: &List) -> std::ops::Range<u32> {
        let first = self.corners.len() as u32;
        let count = polygon.corners as usize;
        let ring = &polygon.vertices[..count];
        let corners: [Corner; CORNERS] = std::array::from_fn(|n| {
            ring.get(n).map_or(Corner::default(), |&n| Corner::new(&list.vertices[n as usize]))
        });
        let corners = &corners[..count];
        let ends = |axis: usize| {
            let all = corners.iter().map(|corner| corner.at[axis]);
            all.fold((f32::MAX, f32::MIN), |(least, most), at| (least.min(at), most.max(at)))
        };
        let ((left, right), (top, bottom)) = (ends(0), ends(1));
        let least_w = corners.iter().fold(f32::MAX, |least, corner| least.min(corner.w));
        let mut bits = count as u32;
        let number = (self.polygons.len() as u32) << 16;

        let turns: [f32; CORNERS] = std::array::from_fn(|n| {
            if n < count { turn(corners[n], corners[(n + 1) % count], corners[(n + 2) % count]) } else { 0.0 }
        });
        let turns = &turns[..count];
        // Twice the area, if the shape is a plain one.
        let area = (1..count - 1).map(|n| turn(corners[0], corners[n], corners[n + 1])).sum::<f32>();
        const LEAST: f32 = 1e-3;
        if turns.iter().all(|turn| turn.abs() <= LEAST) && area.abs() <= LEAST {
            bits |= shape::THIN;
            let dot = right - left < LEAST && bottom - top < LEAST;
            // The console smooths these away.
            let smoothed = self.control & (1 << 4 | 1 << 5) == 1 << 4 && !polygon.translucent();
            if !(dot && smoothed) {
                self.add_line(ring, corners, right - left >= bottom - top, number);
            }
        } else if turns.iter().all(|&turn| turn >= -LEAST) || turns.iter().all(|&turn| turn <= LEAST) {
            if !even(corners, least_w) {
                bits |= shape::UNEVEN;
            }
            for n in 1..count - 1 {
                self.corners.extend([ring[0], ring[n], ring[n + 1]].map(|n| number | n as u32));
            }
        } else {
            bits |= shape::UNEVEN;
            self.add_bands(corners, number);
        }
        if corners.iter().all(|corner| (corner.w, corner.values[0]) == (corners[0].w, corners[0].values[0])) {
            bits |= shape::LEVEL;
        }
        let flat = |at: f32| {
            (0..count).any(|n| {
                let (a, b) = (corners[n].at, corners[(n + 1) % count].at);
                a[1] == at && b[1] == at && a[0] != b[0]
            })
        };
        bits |= if flat(top) { shape::FLAT_TOP } else { 0 };
        bits |= if flat(bottom) { shape::FLAT_BOTTOM } else { 0 };
        self.polygons.push([
            polygon.attributes,
            polygon.texture,
            polygon.palette,
            bits,
            least_w.to_bits(),
            top.to_bits(),
            bottom.to_bits(),
            self.rings.len() as u32,
        ]);
        self.rings.extend(ring.iter().map(|&n| n as u32));
        first..self.corners.len() as u32
    }

    /// A polygon without an area, as wide as one of the console's pixels.
    fn add_line(&mut self, ring: &[u16], corners: &[Corner], across: bool, number: u32) {
        let axis = !across as usize;
        let by = |a: &usize, b: &usize| corners[*a].at[axis].total_cmp(&corners[*b].at[axis]);
        let (from, to) = ((0..ring.len()).min_by(by).unwrap(), (0..ring.len()).max_by(by).unwrap());
        if self.points.len() + 4 > MOST_POINTS {
            return;
        }
        let first = self.points.len() as u32;
        let longer = (1.0 - (corners[to].at[axis] - corners[from].at[axis])).max(0.0);
        for (n, more, wide) in [(from, 0.0, 0.0), (to, longer, 0.0), (from, 0.0, 1.0), (to, longer, 1.0)] {
            let mut point = self.points[ring[n] as usize];
            let mut at = corners[n].at;
            at[axis] += more;
            at[1 - axis] += wide;
            [point[0], point[1]] = at.map(f32::to_bits);
            self.points.push(point);
        }
        self.corners.extend([0, 1, 2, 2, 1, 3].map(|n| number | first + n));
    }

    /// A polygon with a dent, or whose sides cross: from the first side to the last in each line.
    fn add_bands(&mut self, corners: &[Corner], number: u32) {
        let count = corners.len();
        let side = |n: usize| (corners[n].at, corners[(n + 1) % count].at);
        let mut ends: Vec<f32> = corners.iter().map(|corner| corner.at[1]).collect();
        for a in 0..count {
            for b in a + 1..count {
                ends.extend(crossing(side(a), side(b)));
            }
        }
        ends.sort_by(f32::total_cmp);
        for band in ends.windows(2) {
            let (top, bottom) = (band[0], band[1]);
            let middle = (top + bottom) / 2.0;
            if !(top < middle && middle < bottom) {
                continue;
            }
            let crossed = (0..count).map(side).filter(|(a, b)| (a[1] < middle) != (b[1] < middle));
            let along = |(a, b): ([f32; 2], [f32; 2]), y: f32| {
                a[0] + (b[0] - a[0]) * ((y - a[1]) / (b[1] - a[1])).clamp(0.0, 1.0)
            };
            let by = |a: &_, b: &_| along(*a, middle).total_cmp(&along(*b, middle));
            let (Some(from), Some(to)) = (crossed.clone().min_by(by), crossed.max_by(by)) else {
                continue;
            };
            if self.points.len() + 4 > MOST_POINTS {
                return;
            }
            let first = self.points.len() as u32;
            for (side, y) in [(from, top), (to, top), (from, bottom), (to, bottom)] {
                // The rest is worked out from the sides.
                self.points.push([along(side, y).to_bits(), y.to_bits(), 0, 1, 0, 0]);
            }
            self.corners.extend([0, 1, 2, 2, 1, 3].map(|n| number | first + n));
        }
    }
}

fn point(vertex: &Vertex) -> [u32; POINT] {
    let Corner { at: [x, y], .. } = Corner::new(vertex);
    let [red, green, blue] = vertex.color.map(u32::from);
    let [s, t] = vertex.texture.map(|at| at.clamp(-0x8000, 0x7FFF) as u32 & 0xFFFF);
    [x.to_bits(), y.to_bits(), vertex.z, vertex.w, red | green << 8 | blue << 16, s | t << 16]
}

#[derive(Clone, Copy, Default)]
struct Corner {
    at: [f32; 2],
    w: f32,
    /// The depth, the colours, and the place in the texture, each in its own steps.
    values: [f32; 6],
}

impl Corner {
    fn new(vertex: &Vertex) -> Self {
        let [red, green, blue] = vertex.color.map(f32::from);
        let [s, t] = vertex.texture.map(|at| at as f32);
        Self {
            at: [vertex.x as f32 + vertex.past[0], vertex.y as f32 + vertex.past[1]],
            w: vertex.w as f32,
            values: [vertex.z as f32, red, green, blue, s, t],
        }
    }
}

/// Twice the area of the triangle, below 0 one way round.
fn turn(a: Corner, b: Corner, c: Corner) -> f32 {
    let [[ax, ay], [bx, by], [cx, cy]] = [a.at, b.at, c.at];
    (bx - ax) * (cy - ay) - (by - ay) * (cx - ax)
}

/// How far down two sides cross, if they do between their ends.
fn crossing((a, b): ([f32; 2], [f32; 2]), (c, d): ([f32; 2], [f32; 2])) -> Option<f32> {
    let (ab, cd, ac) = (sub(b, a), sub(d, c), sub(c, a));
    let whole = ab[0] * cd[1] - ab[1] * cd[0];
    let along = (ac[0] * cd[1] - ac[1] * cd[0]) / whole;
    let other = (ac[0] * ab[1] - ac[1] * ab[0]) / whole;
    let within = |part: f32| part > 0.0 && part < 1.0;
    (within(along) && within(other)).then(|| a[1] + ab[1] * along)
}

fn sub(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
    [a[0] - b[0], a[1] - b[1]]
}

/// Whether all that changes over a polygon does so evenly on the screen, so that it can be drawn
/// as triangles and look no different.
fn even(corners: &[Corner], least_w: f32) -> bool {
    if corners.len() == 3 {
        return true;
    }
    // From the largest of the triangles, for the others to be told by.
    let last = (2..corners.len()).max_by(|&a, &b| {
        let area = |n: usize| turn(corners[0], corners[n - 1], corners[n]).abs();
        area(a).total_cmp(&area(b))
    });
    let last = last.unwrap();
    let [a, b, c] = [corners[0], corners[last - 1], corners[last]];
    let whole = turn(a, b, c);
    // The depths' steps are of 1/2^24, and those of a texel of 1/16.
    const OFF: [f32; 7] = [256.0, 0.5, 0.5, 0.5, 4.0, 4.0, 1.0 / 512.0];
    corners.iter().all(|corner| {
        let parts = [turn(b, c, *corner), turn(c, a, *corner), turn(a, b, *corner)];
        let parts = parts.map(|part| part / whole);
        let value = |corner: &Corner, n: usize| {
            let over_w = least_w / corner.w;
            match n {
                0 => corner.values[0],
                6 => over_w,
                _ => corner.values[n] * over_w,
            }
        };
        (0..7).all(|n| {
            let told = value(&a, n) * parts[0] + value(&b, n) * parts[1] + value(&c, n) * parts[2];
            // What is there is that by w, and more is off the smaller it is.
            let least = if (1..6).contains(&n) { least_w / corner.w } else { 1.0 };
            (told - value(corner, n)).abs() <= OFF[n] * least
        })
    })
}

impl Textures {
    /// The memory as it is, which is `last`'s if nothing has changed since.
    pub(crate) fn of(vram: &Vram, last: Option<&Arc<Self>>) -> Arc<Self> {
        let changes = vram.changes.textures;
        if let Some(last) = last.filter(|last| last.changes == changes) {
            return last.clone();
        }
        let (textures, palettes) = vram.textures();
        let mut memory = Vec::with_capacity(PALETTES + 0x2_0000);
        textures.all(&mut memory);
        palettes.all(&mut memory);
        Arc::new(Self { changes, memory })
    }
}

/// A line's dots: for each what it is made of in three words, see `dot`; and its registers.
pub type Dots = [[u32; 3]; WIDTH];

/// A dot's words. The first is its colour, or the layer right behind the finer picture's or right
/// before it; the second the layer after that. Both are in the 2D engine's own form: 6 bits a
/// channel in the bytes, from bit 24 on a bit for the layer, and two that tell how it blends. In
/// the bits left over in the bytes are these; and the third is the place in the finer picture.
pub mod dot {
    /// In the first: the finer picture is before that layer. With neither this nor `BEHIND` the dot
    /// has this colour whatever the picture shows.
    pub const BEFORE: u32 = 1 << 6;
    /// The same behind it.
    pub const BEHIND: u32 = 1 << 7;
    /// The window lets the effects through.
    pub const EFFECTS: u32 = 1 << 14;
    /// In the second: the alpha of the first where that is an object with one, a bit at each.
    pub const ALPHA: [u32; 4] = [6, 7, 14, 15];
    /// In the third: x in the lowest eight bits, y in the next.
    pub const Y: u32 = 8;
    /// In the next eight 0 for the scene, or 1 more than the slot of a captured picture, which is
    /// the layer that the bits after those tell, as in a layer's word.
    pub const SLOT: u32 = 16;
}

/// Words of a line's registers: BLDCNT with BLDALPHA, BLDY, MASTER_BRIGHT, and `last`.
pub const REGS: usize = 4;

/// Bits of a line's last word. All of its words are 0 if it is as the console's.
pub mod last {
    /// The line has anything of a finer picture.
    pub const FINE: u32 = 1;
    /// Nothing but the 3D engine's picture, clear where that is.
    pub const ALONE: u32 = 1 << 1;
    /// It has dots of the scene.
    pub const LIVE: u32 = 1 << 2;
    /// From here on a bit for each slot of captured pictures that it has dots of.
    pub const SLOTS: u32 = 8;
}

/// How many captured pictures are kept at most, more than one frame shows.
pub const SLOTS: usize = 8;

/// A picture that the console captured in memory: all of what it was made of, for when it shows
/// that. The lines not captured are as those of `Shown`.
pub struct Captured {
    /// Another one has another number, until the console is turned off or goes back.
    pub number: u64,
    /// The finer picture in it.
    pub scene: Arc<Scene>,
    /// Its lines' dots.
    pub dots: Box<[Dots]>,
    /// Its lines' registers.
    pub regs: Box<[[u32; REGS]]>,
}

/// Rows of 256 pixels in banks A to D.
const ROWS: usize = 256;

/// What a capture left in a row of a bank.
#[derive(Clone, Copy)]
struct Row {
    /// The captured picture's, 0 for none.
    number: u64,
    slot: u8,
    line: u8,
    /// The row's pixels: where there are others now, something was written over them.
    values: [u16; WIDTH],
}

pub(crate) struct Captures {
    rows: Box<[Row]>,
    slots: [Option<Arc<Captured>>; SLOTS],
    /// The one in the making, and its slot.
    taking: Option<(usize, Captured)>,
    number: u64,
}

impl Captures {
    fn new() -> Self {
        let none = Row { number: 0, slot: 0, line: 0, values: [0; WIDTH] };
        Self {
            rows: vec![none; ROWS * 4].into(),
            slots: [const { None }; SLOTS],
            taking: None,
            number: 0,
        }
    }

    pub fn forget(&mut self) {
        self.rows.iter_mut().for_each(|row| row.number = 0);
        self.slots = [const { None }; SLOTS];
        self.taking = None;
    }

    pub fn any(&self) -> bool {
        self.slots.iter().any(Option::is_some)
    }

    /// Where in a captured picture the pixel `at` this byte of video memory is from, as in the
    /// third of a dot's words, and whether it is clear.
    #[inline(always)]
    pub fn find(&self, at: usize, value: u16) -> Option<u32> {
        let row = self.rows.get(at / (WIDTH * 2)).filter(|row| row.number != 0)?;
        let x = at % (WIDTH * 2) / 2;
        let there = self.slots[row.slot as usize].as_ref()?;
        (there.number == row.number && row.values[x] == value)
            .then(|| x as u32 | (row.line as u32) << dot::Y | (row.slot as u32 + 1) << dot::SLOT)
    }

    /// Notes that the captured `line` went to the row `at` this byte of video memory, made as
    /// told if a finer picture is in it.
    pub fn take(
        &mut self,
        at: usize,
        line: usize,
        values: &[u16; WIDTH],
        made: Option<(&Arc<Scene>, Dots, [u32; REGS])>,
    ) {
        if line == 0 {
            self.taking = None;
        }
        self.rows[at / (WIDTH * 2)].number = 0;
        let Some((scene, dots, regs)) = made else { return };
        if self.taking.as_ref().is_some_and(|(_, taking)| !Arc::ptr_eq(&taking.scene, scene)) {
            return;
        }
        if self.taking.is_none() {
            let used = |slot: usize| {
                let number = self.slots[slot].as_ref().map(|there| there.number);
                number.is_some_and(|number| self.rows.iter().any(|row| row.number == number))
            };
            let Some(slot) = (0..SLOTS).find(|&slot| !used(slot)) else { return };
            self.slots[slot] = None;
            self.number += 1;
            let captured = Captured {
                number: self.number,
                scene: scene.clone(),
                dots: vec![[[0; 3]; WIDTH]; HEIGHT].into(),
                regs: vec![[0; REGS]; HEIGHT].into(),
            };
            self.taking = Some((slot, captured));
        }
        let (slot, taking) = self.taking.as_mut().unwrap();
        taking.dots[line] = dots;
        taking.regs[line] = regs;
        self.rows[at / (WIDTH * 2)] =
            Row { number: taking.number, slot: *slot as u8, line: line as u8, values: *values };
    }

    /// The last line has been captured.
    pub fn end(&mut self) {
        if let Some((slot, taking)) = self.taking.take() {
            self.slots[slot] = Some(taking.into());
        }
    }
}

/// What the screens' lines are made of where a finer picture is among their layers.
pub(crate) struct Lines {
    /// The upper screen's lines, then the lower one's.
    pub dots: Box<[Dots]>,
    pub regs: Box<[[u32; REGS]]>,
    pub scenes: [Option<Arc<Scene>>; 2],
    /// The dots of the engine's line in hand, which can be captured and not shown.
    pub made: Box<Dots>,
    pub captures: Captures,
}

impl Lines {
    pub fn new() -> Self {
        Self {
            dots: vec![[[0; 3]; WIDTH]; HEIGHT * 2].into(),
            regs: vec![[0; REGS]; HEIGHT * 2].into(),
            scenes: [None, None],
            made: [[0; 3]; WIDTH].into(),
            captures: Captures::new(),
        }
    }
}

impl Lines {
    /// A line that shows a row of a bank as it is.
    pub fn show_bank(&mut self, at: usize, bank: usize, row: &[u16; WIDTH]) {
        if !self.captures.any() {
            return;
        }
        let start = (bank * ROWS + at % HEIGHT) * WIDTH * 2;
        let mut last = 0;
        for (x, (dot, &color)) in self.dots[at].iter_mut().zip(row).enumerate() {
            let plain = expand(color);
            *dot = match self.captures.find(start + x * 2, color) {
                Some(place) => {
                    last |= last::FINE | 1 << (last::SLOTS - 1 + (place >> dot::SLOT));
                    [plain | dot::BEFORE, 0, place]
                }
                None => [plain, 0, 0],
            };
        }
        self.regs[at] = [0, 0, 0, last];
    }

    /// Line `line` of a capture of `count`, which goes to the row `at` this byte of video memory:
    /// the layers' colours, with the registers for `made`, or the 3D engine's picture alone.
    /// There is no scene if it can't be told what it is made of.
    pub fn capture(
        &mut self,
        at: usize,
        (line, count): (usize, usize),
        values: &[u16; WIDTH],
        scene: Option<&Arc<Scene>>,
        layers: Option<(&[u32; WIDTH], [u32; REGS])>,
    ) {
        let made = scene.and_then(|scene| {
            let mut dots = [[0; 3]; WIDTH];
            let Some((colors, [blending, bright, _, last])) = layers else {
                for (x, dot) in dots.iter_mut().enumerate() {
                    *dot = [dot::BEFORE, 0, x as u32 | (line as u32) << dot::Y];
                }
                return Some((scene, dots, [0, 0, 0, last::FINE | last::LIVE | last::ALONE]));
            };
            if last & last::LIVE == 0 {
                return None;
            }
            for ((dot, from), &color) in dots.iter_mut().zip(&*self.made).zip(colors) {
                // One captured before is taken as it is on the console's.
                let live = from[0] & (dot::BEFORE | dot::BEHIND) != 0 && from[2] >> dot::SLOT & 0xFF == 0;
                *dot = if live { *from } else { [color & WHITE, 0, 0] };
            }
            // The brightness comes after a capture.
            Some((scene, dots, [blending, bright, 0, last::FINE | last::LIVE]))
        });
        self.captures.take(at, line, values, made);
        if line + 1 == count {
            self.captures.end();
        }
    }
}

/// A console's copy starts with none: it is for the one that is looked at.
#[derive(Default)]
pub(crate) struct Fine(pub Option<Lines>);

impl Clone for Fine {
    fn clone(&self) -> Self {
        Self(None)
    }

    fn clone_from(&mut self, _: &Self) {
        self.forget();
    }
}

impl Fine {
    pub fn forget(&mut self) {
        if let Some(lines) = &mut self.0 {
            lines.regs.fill([0; REGS]);
            lines.scenes = [None, None];
            lines.captures.forget();
        }
    }
}

/// A screen that shows the 3D engine's picture, or what was captured of it.
pub struct Shown<'a> {
    /// The 3D engine's picture, if it is on this screen.
    pub scene: Option<&'a Arc<Scene>>,
    /// The captured pictures it has, with their slots.
    pub captured: Vec<(usize, &'a Arc<Captured>)>,
    /// Its lines' dots.
    pub dots: &'a [Dots],
    /// Its lines' registers.
    pub regs: &'a [[u32; REGS]],
    /// The console's own, 6 bits a channel, for the lines whose registers are all 0.
    pub picture: &'a [u32],
}

impl Nds {
    /// Has what [`Nds::fine`] gives kept from the next frame on, or no longer. It takes memory and a
    /// little time. States don't hold it.
    pub fn set_fine(&mut self, on: bool) {
        let system = &mut self.system;
        if on != system.lcd.canvas.fine.0.is_some() {
            system.lcd.canvas.fine.0 = on.then(Lines::new);
            system.lcd.canvas.kept = crate::lcd::Kept::new();
            system.raster.easel.set_fine(on);
        }
    }

    /// Whether it is: see [`Nds::set_fine`].
    pub fn is_fine(&self) -> bool {
        self.system.lcd.canvas.fine.0.is_some()
    }

    /// Goes on from what `other`, the same console at another moment, has kept.
    pub fn take_fine(&mut self, other: &mut Nds) {
        self.set_fine(other.is_fine());
        std::mem::swap(&mut self.system.lcd.canvas.fine, &mut other.system.lcd.canvas.fine);
        other.set_fine(false);
    }

    /// What `screen`, 0 for the upper one, was made of in the last frame, if there is a finer
    /// picture to lay in: what a host needs to draw it on its GPU, as [`gpu`](crate::gpu) tells.
    ///
    /// # Panics
    ///
    /// With another `screen`.
    pub fn fine(&self, screen: usize) -> Option<Shown<'_>> {
        assert!(screen < 2, "screen {screen}");
        let lines = self.system.lcd.canvas.fine.0.as_ref()?;
        let range = screen * HEIGHT..(screen + 1) * HEIGHT;
        let regs = &lines.regs[range.clone()];
        let used = regs.iter().fold(0, |all, regs| all | regs[3]);
        if used == 0 {
            return None;
        }
        let captured = (0..SLOTS).filter(|slot| used >> last::SLOTS & 1 << slot != 0);
        Some(Shown {
            scene: lines.scenes[screen].as_ref().filter(|_| used & last::LIVE != 0),
            captured: captured
                .map(|slot| Some((slot, lines.captures.slots[slot].as_ref()?)))
                .collect::<Option<_>>()?,
            dots: &lines.dots[range.clone()],
            regs,
            picture: &self.system.lcd.canvas.picture[range.start * WIDTH..range.end * WIDTH],
        })
    }
}
