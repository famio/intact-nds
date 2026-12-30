//! The rendering engine: draws the list of polygons the geometry engine hands over.
//!
//! The console draws a line at a time, 48 lines ahead of the screen at most; here the whole
//! picture is drawn as it is when the console begins on it, in line 214. GBATEK tells what the
//! picture is made of; how exactly the sides of a polygon go over the pixels, and what is rounded
//! where between the corners, it does not: that is worked out here from the geometry itself.

use std::ops::Range;
use std::sync::{Arc, Mutex};
use std::thread::Builder;

use intact_state::snapshot;

use crate::engine::expand;
use crate::fine::{Scene, Textures as Memory};
use crate::geometry::{CORNERS, List, Polygon, Vertex, attribute};
use crate::mem::merge;
use crate::painter;
use crate::system::System;
use crate::vram::{View, Vram};
use crate::{HEIGHT, WIDTH};

/// Bits of DISP3DCNT.
mod control {
    pub const TEXTURES: u32 = 1 << 0;
    pub const HIGHLIGHT: u32 = 1 << 1;
    pub const ALPHA_TEST: u32 = 1 << 2;
    pub const BLENDING: u32 = 1 << 3;
    pub const SMOOTH: u32 = 1 << 4;
    pub const MARKING: u32 = 1 << 5;
    pub const FOG_ALPHA_ONLY: u32 = 1 << 6;
    pub const FOG: u32 = 1 << 7;
    pub const REAR_BITMAP: u32 = 1 << 14;
    pub const ALL: u32 = 0x4FFF;
}
/// DISP3DCNT's flag for polygons there was no room for.
const OVERFLOW: u32 = 1 << 13;

/// The registers' words from 0x4000330 on.
mod reg {
    pub const EDGE_COLOR: usize = 0;
    pub const ALPHA_REF: usize = 4;
    pub const CLEAR_COLOR: usize = 8;
    /// CLRIMAGE_OFFSET above it.
    pub const CLEAR_DEPTH: usize = 9;
    pub const FOG_COLOR: usize = 10;
    pub const FOG_OFFSET: usize = 11;
    pub const FOG_TABLE: usize = 12;
    pub const TOON_TABLE: usize = 20;
    pub const COUNT: usize = 36;
}

/// What is known of a pixel besides its colour and depth. The polygon's number is in the lowest
/// six bits, that of the last translucent one over it above them.
mod mark {
    pub const OVER: u32 = 6;
    pub const TRANSLUCENT: u32 = 1 << 12;
    pub const FOG: u32 = 1 << 13;
    /// At a side of its polygon.
    pub const EDGE: u32 = 1 << 14;
    /// Where a shadow does not go.
    pub const STENCIL: u32 = 1 << 15;
    /// `STENCIL` that has kept a shadow off.
    pub const USED: u32 = 1 << 21;
    /// How much of the pixel its polygon covers, of 31.
    pub const COVER: u32 = 16;
}

const ALPHA: u32 = 24;
const RGB: u32 = 0x3F3F3F;
/// How far apart two depths can be and be the same to a polygon drawn where they are.
const SAME_DEPTH: u32 = 0x200;

/// DISP3DCNT, and the registers from 0x4000330 on, for a picture.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Registers {
    pub control: u32,
    pub regs: [u32; reg::COUNT],
}

pub struct Raster {
    control: u32,
    regs: [u32; reg::COUNT],
    /// The frame's pixels: 6 bits a channel in a word's bytes, red lowest, and 5 bits of alpha
    /// above them. Empty from the V-blank until it is drawn, and while a painter's thread has it.
    pub picture: Vec<u32>,
    pub(crate) easel: Easel,
    /// What the picture was to be drawn from, while nobody has asked for it.
    put_off: Option<Box<PutOff>>,
    /// The last of these, for its memory.
    spare: Option<Box<PutOff>>,
}
snapshot!(Raster {
    control: u32,
    regs: [u32; reg::COUNT],
    picture: Vec<u32>,
} skip { easel, put_off, spare });

/// What the picture is drawn with, and what is kept of it.
#[derive(Default)]
pub(crate) struct Easel {
    /// One for each thread that has drawn.
    works: Vec<Work>,
    /// The polygons in the order they are drawn in.
    order: Vec<Place>,
    /// What the last picture was drawn from. A game that takes two frames for a picture, or shows
    /// one that stands still, has it drawn again from the same.
    pub from: Option<Source>,
    /// That picture, once it is over or while it is begun in advance.
    last: Vec<u32>,
    /// Pictures drawn so far, not counting those that were there already.
    pub number: u64,
    /// Whether a host draws them again, and what it needs for the last one.
    fine: bool,
    scene: Option<Arc<Scene>>,
}

/// The picture there is.
#[derive(Clone, Copy)]
pub(crate) struct Polygons<'a> {
    pub picture: &'a [u32],
    pub easel: &'a Easel,
}

/// All that a picture is drawn from but the polygons, which stay until the next V-blank.
#[derive(Clone)]
struct PutOff {
    registers: Registers,
    vram: Vram,
}

/// All that a picture depends on; the memory and the list by how often they have changed.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Source {
    registers: Registers,
    textures: u64,
    list: u64,
}

/// A polygon by its number, and the lines from its highest corner to its lowest.
struct Place {
    polygon: u16,
    top: i32,
    bottom: i32,
}

/// Lines of a picture in the making.
struct Work {
    control: u32,
    regs: [u32; reg::COUNT],
    /// Those it draws: of the others the buffers have what was there before.
    lines: Range<usize>,
    buffers: Buffers,
}

/// How many lines a thread draws at a time. More would have the threads wait for each other at the
/// end, fewer have most polygons taken up several times.
const BAND: usize = 24;
/// Fewer polygons than this are not worth another thread.
const MANY: usize = 100;
/// Threads that draw, at most.
const HANDS: usize = 2;

struct Buffers {
    color: Vec<u32>,
    depth: Vec<u32>,
    marks: Vec<u32>,
    /// What is behind a pixel its polygon covers only in part; see `Style::part`.
    under_color: Vec<u32>,
    under_depth: Vec<u32>,
    under_marks: Vec<u32>,
    /// The number of the last shadow since marks were taken away, and the lines it was drawn in.
    shaded: Option<u32>,
    shaded_lines: Range<usize>,
    /// The last palette used, and which it is: its format and place.
    palette: [u32; 256],
    palette_is: Option<(u32, u32)>,
    span: Span,
}

/// The pixels of a polygon in a line, from the left.
struct Span {
    /// How far from one side to the other, 0 to 1.
    part: [f32; WIDTH],
    /// What a value has to be taken times there.
    over: [f32; WIDTH],
    depth: [u32; WIDTH],
    /// 6 bits a channel.
    color: [u32; WIDTH],
    texture: [[i32; WIDTH]; 2],
    /// 6 bits a channel and 5 of alpha.
    texel: [u32; WIDTH],
    /// `COVER`'s, and `EDGE`.
    sides: [u32; WIDTH],
}

/// The values that change over a polygon: red, green, blue, s and t.
const VALUES: usize = 5;

/// A corner or a place on a side, with what goes in straight lines over the screen.
#[derive(Clone, Copy, Default)]
struct Point {
    z: f32,
    /// 1/w, as a part of the greatest in the polygon.
    over_w: f32,
    /// The values, each times that.
    values: [f32; VALUES],
}

fn between(a: f32, b: f32, part: f32) -> f32 {
    // Exact at either end, however far apart they are, and where they are the same.
    if part < 0.5 { a + (b - a) * part } else { b - (b - a) * (1.0 - part) }
}

impl Point {
    fn between(&self, other: &Self, part: f32) -> Self {
        Self {
            z: between(self.z, other.z, part),
            over_w: between(self.over_w, other.over_w, part),
            values: std::array::from_fn(|n| between(self.values[n], other.values[n], part)),
        }
    }
}

/// A polygon's side in a line.
#[derive(Clone, Copy)]
struct Side {
    /// Where it is half way down the line.
    middle: f32,
    /// `middle` as the first pixel right of it: one whose middle is there is.
    boundary: i32,
    /// Pixels it goes along the line, at least one.
    run: f32,
    /// The values there.
    point: Point,
}

impl Side {
    fn new(from: &Vertex, to: &Vertex, points: [&Point; 2], line: i32) -> Self {
        let (height, across, down) = (to.y - from.y, to.x - from.x, line - from.y);
        // Twice the height is the whole of these.
        let middle = 2 * from.x * height + across * (2 * down + 1);
        let whole = 2 * height;
        let part = (2 * down + 1) as f32 / whole as f32;
        Self {
            middle: middle as f32 / whole as f32,
            boundary: (middle + height).div_euclid(whole),
            run: (across.abs() as f32 / height as f32).max(1.0),
            point: points[0].between(points[1], part),
        }
    }

    /// A corner alone.
    fn at(vertex: &Vertex, point: &Point) -> Self {
        let x = vertex.x as f32;
        Self { middle: x, boundary: vertex.x, run: 1.0, point: *point }
    }
}

/// What holds for all of a polygon.
struct Style {
    id: u32,
    alpha: u32,
    mode: u32,
    fog: bool,
    equal: bool,
    sets_depth: bool,
    /// Only the sides are drawn.
    wire: bool,
    /// Whether the sides are told from the rest.
    sides: bool,
    smooth: bool,
    marks: bool,
    blends: bool,
    /// Pixels are drawn if their alpha is above it.
    alpha_ref: u32,
    highlight: bool,
    /// Its pixels hide what is behind, or are clear.
    solid: bool,
    /// DISP3DCNT's smoothing, which `smooth` is for this polygon.
    smoothing: bool,
}

impl Style {
    /// Whether it is not drawn, but marks where the next shadow does not go.
    fn masks(&self) -> bool {
        self.mode == 3 && self.id == 0
    }

    /// The marks of a pixel that hides what was there.
    fn new_marks(&self) -> u32 {
        self.id | if self.fog { mark::FOG } else { 0 }
    }

    /// Whether every pixel is there whole or not at all, on nothing but its depth and texel.
    fn plain(&self) -> bool {
        self.solid && !self.smooth && self.mode != 3 && !self.wire
    }

    /// Whether something shows behind a pixel with these marks: one covered in part, or one that
    /// can yet turn out to be a marked edge, which smoothing lets half through.
    fn part(&self, marks: u32) -> bool {
        self.smoothing && (marks >> mark::COVER & 31 < 31 || marks & mark::EDGE != 0)
    }

    fn passes(&self, new: u32, old: u32) -> bool {
        if self.equal { new.abs_diff(old) <= SAME_DEPTH } else { new < old }
    }
}

/// The textures' memory and their palettes'.
type Textures<'a> = (View<'a>, View<'a>);

impl Clone for Raster {
    fn clone(&self) -> Self {
        Self {
            control: self.control,
            regs: self.regs,
            picture: self.picture.clone(),
            easel: self.easel.clone(),
            put_off: self.put_off.clone(),
            spare: None,
        }
    }

    fn clone_from(&mut self, other: &Self) {
        self.forget();
        self.control = other.control;
        self.regs = other.regs;
        self.picture.clone_from(&other.picture);
        self.easel.clone_from(&other.easel);
        self.put_off = other.put_off.clone();
    }
}

impl Clone for Easel {
    /// Without the memory a picture is drawn in, of which nothing outlasts it.
    fn clone(&self) -> Self {
        let mut new = Self::default();
        new.clone_from(self);
        new
    }

    fn clone_from(&mut self, other: &Self) {
        self.from = None;
        self.number = other.number;
        self.scene = other.scene.clone();
    }
}

impl Raster {
    pub fn new() -> Self {
        Self {
            control: 0,
            regs: [0; reg::COUNT],
            picture: Vec::new(),
            easel: Easel::default(),
            put_off: None,
            spare: None,
        }
    }

    /// The picture is over.
    pub(crate) fn forget(&mut self) {
        if !self.picture.is_empty() {
            std::mem::swap(&mut self.picture, &mut self.easel.last);
            self.picture.clear();
        }
        self.spare = self.put_off.take().or(self.spare.take());
    }

    /// The registers from 0x4000330 to 0x40003BF.
    pub fn set(&mut self, addr: u32, value: u32, mask: u32) {
        merge(&mut self.regs[(addr as usize & 0xFFF) / 4 - 0x330 / 4], value, mask);
    }

    pub(crate) fn sane(&self) -> bool {
        [0, WIDTH * HEIGHT].contains(&self.picture.len())
    }

    pub(crate) fn registers(&self) -> Registers {
        Registers { control: self.control, regs: self.regs }
    }

    pub(crate) fn polygons(&self) -> Polygons<'_> {
        Polygons { picture: &self.picture, easel: &self.easel }
    }
}

impl<'a> Polygons<'a> {
    /// A line of the picture, `None` while there is none.
    pub fn line(self, line: usize) -> Option<&'a [u32; WIDTH]> {
        self.picture.get(line * WIDTH..(line + 1) * WIDTH)?.try_into().ok()
    }

    /// The number of the picture there is: another picture has another one.
    pub fn shown(self) -> Option<u64> {
        (!self.picture.is_empty()).then_some(self.easel.number)
    }

    /// What the picture there is was drawn from, for a host to draw it finer.
    pub fn scene(self) -> Option<&'a Arc<Scene>> {
        self.easel.scene.as_ref().filter(|scene| Some(scene.number) == self.shown())
    }
}

impl Easel {
    pub fn set_fine(&mut self, on: bool) {
        self.fine = on;
        if !on {
            self.scene = None;
        }
    }

    /// Draws the picture, unless it is the last one again: of the list that is the `swaps`th.
    pub fn draw(
        &mut self,
        picture: &mut Vec<u32>,
        registers: Registers,
        list: &List,
        swaps: u64,
        vram: &Vram,
        others: bool,
    ) {
        let from = Some(Source { registers, textures: vram.changes.textures, list: swaps });
        if self.from == from {
            // As the last, or begun before.
            if picture.is_empty() {
                std::mem::swap(picture, &mut self.last);
            }
        } else {
            self.from = from;
            self.number += 1;
            sort(list, &mut self.order);
            self.draw_bands(picture, registers, list, vram.textures(), others);
        }
        if self.fine && self.scene.as_ref().is_none_or(|scene| scene.number != self.number) {
            let Registers { control, regs } = registers;
            let memory = Memory::of(vram, self.scene.as_ref().map(|scene| &scene.textures));
            // It may have been drawn for another console.
            sort(list, &mut self.order);
            let order: Vec<u16> = self.order.iter().map(|place| place.polygon).collect();
            self.scene = Some(Scene::new(self.number, (control, regs), list, &order, memory).into());
        }
    }

    /// Draws all lines, some at a time: which are drawn where changes nothing.
    fn draw_bands(
        &mut self,
        picture: &mut Vec<u32>,
        registers: Registers,
        list: &List,
        textures: Textures,
        others: bool,
    ) {
        picture.resize(WIDTH * HEIGHT, 0);
        let hands = if others && list.polygons.len() >= MANY { painter::cores().clamp(2, HANDS + 1) - 1 } else { 1 };
        while self.works.len() < hands {
            self.works.push(Work::new());
        }
        let bands = Mutex::new(picture.chunks_mut(BAND * WIDTH).enumerate());
        let order = &self.order;
        let draw = |work: &mut Work| {
            (work.control, work.regs) = (registers.control, registers.regs);
            work.buffers.palette_is = None;
            loop {
                let Some((n, band)) = bands.lock().unwrap().next() else { return };
                work.lines = n * BAND..((n + 1) * BAND).min(HEIGHT);
                work.draw(list, order, &textures, band);
            }
        };
        let (first, rest) = self.works[..hands].split_first_mut().unwrap();
        std::thread::scope(|scope| {
            for work in rest {
                // Where there is no other thread to be had this one draws all.
                let _ = Builder::new().spawn_scoped(scope, || {
                    painter::begin_thread();
                    draw(work);
                });
            }
            draw(first);
        });
    }

    /// Begins on the picture of a V-blank in advance, for `draw` to find where all it is drawn from
    /// stays as it is.
    pub fn begin(&mut self, registers: Registers, list: &List, swaps: u64, vram: &Vram) {
        let mut last = std::mem::take(&mut self.last);
        if self.from != Some(Source { registers, textures: vram.changes.textures, list: swaps }) {
            last.clear();
            self.draw(&mut last, registers, list, swaps, vram, true);
        }
        self.last = last;
    }
}

impl Buffers {
    fn new() -> Self {
        let zeroed = || vec![0; WIDTH * HEIGHT];
        Self {
            color: zeroed(),
            depth: zeroed(),
            marks: zeroed(),
            under_color: zeroed(),
            under_depth: zeroed(),
            under_marks: zeroed(),
            shaded: None,
            shaded_lines: 0..0,
            palette: [0; 256],
            palette_is: None,
            span: Span {
                part: [0.0; WIDTH],
                over: [1.0; WIDTH],
                depth: [0; WIDTH],
                color: [0; WIDTH],
                texture: [[0; WIDTH]; 2],
                texel: [0; WIDTH],
                sides: [0; WIDTH],
            },
        }
    }
}

/// The order the polygons are drawn in: those light does not go through first. The console
/// sorts by where they end and then by where they begin, down the screen; that it always
/// does so with the first ones is taken from SWAP_BUFFERS' bit, which names the others only.
fn sort(list: &List, order: &mut Vec<Place>) {
    order.clear();
    order.extend(list.polygons.iter().enumerate().map(|(n, polygon)| {
        let ys = polygon.vertices[..polygon.corners as usize]
            .iter()
            .map(|&n| list.vertices[n as usize].y);
        let (top, bottom) = (ys.clone().min().unwrap_or(0), ys.max().unwrap_or(0));
        Place { polygon: n as u16, top, bottom }
    }));
    order.sort_by_key(|&Place { polygon, top, bottom }| {
        let translucent = list.polygons[polygon as usize].translucent();
        if translucent && list.in_order() { (true, 0, 0) } else { (translucent, bottom, top) }
    });
}

impl Work {
    fn has(&self, bit: u32) -> bool {
        self.control & bit != 0
    }

    /// Entry `n` of a table of halfwords.
    fn half(&self, table: usize, n: usize) -> u16 {
        (self.regs[table + n / 2] >> (n % 2 * 16)) as u16
    }

    fn new() -> Self {
        Self { control: 0, regs: [0; reg::COUNT], lines: 0..0, buffers: Buffers::new() }
    }

    /// Draws its lines, which `picture` has the place for.
    fn draw(&mut self, list: &List, order: &[Place], textures: &Textures, picture: &mut [u32]) {
        let own = self.lines.clone();
        // The edges are found from the lines around too.
        self.lines = if self.has(control::MARKING) {
            own.start.saturating_sub(1)..(own.end + 1).min(HEIGHT)
        } else {
            own.clone()
        };
        self.buffers.shaded = None;
        self.clear(&textures.0);
        let (from, to) = (self.lines.start as i32, self.lines.end as i32);
        for &Place { polygon, top, bottom } in order {
            let polygon = &list.polygons[polygon as usize];
            let within = top < to && bottom.max(top + 1) > from;
            // Shadows depend on those before them wherever they are.
            if within || polygon.attributes >> 4 & 3 == 3 {
                self.draw_polygon(polygon, list, textures);
            }
        }
        self.lines = own;
        self.finish(picture);
    }

    /// The places its lines have in a picture.
    fn own(&self) -> Range<usize> {
        self.lines.start * WIDTH..self.lines.end * WIDTH
    }

    /// The rear plane.
    fn clear(&mut self, textures: &View) {
        let [color, depth] = [reg::CLEAR_COLOR, reg::CLEAR_DEPTH].map(|at| self.regs[at]);
        let id = color >> 24 & 63;
        let deep = |depth: u32| depth * 0x200 + (depth + 1 >> 15) * 0x1FF;
        let fog = |on: u32| if on != 0 { mark::FOG } else { 0 };
        let marks = id | 31 << mark::COVER;
        let own = self.own();
        let buffers = &mut self.buffers;
        if self.control & control::REAR_BITMAP == 0 {
            buffers.color[own.clone()].fill(expand(color as u16) | (color >> 16 & 31) << ALPHA);
            buffers.depth[own.clone()].fill(deep(depth & 0x7FFF));
            buffers.marks[own].fill(marks | fog(color & 1 << 15));
        } else {
            let (right, down) = (depth as usize >> 16 & 0xFF, depth as usize >> 24);
            for at in own {
                let (x, y) = (at % WIDTH + right & 0xFF, at / WIDTH + down & 0xFF);
                let from = (y * 256 + x) * 2;
                let color: u16 = textures.read(0x4_0000 + from);
                let depth = textures.read::<u16>(0x6_0000 + from) as u32;
                buffers.color[at] = expand(color) | (color as u32 >> 15) * 31 << ALPHA;
                buffers.depth[at] = deep(depth & 0x7FFF);
                buffers.marks[at] = marks | fog(depth & 1 << 15);
            }
        }
    }

    fn draw_polygon(&mut self, polygon: &Polygon, list: &List, textures: &Textures) {
        let count = polygon.corners as usize;
        let corners: [Vertex; CORNERS] =
            std::array::from_fn(|n| list.vertices[polygon.vertices[n % count] as usize]);
        let corners = &corners[..count];
        let range = |of: fn(&Vertex) -> i32| {
            let all = corners.iter().map(of);
            (all.clone().min().unwrap(), all.max().unwrap())
        };
        let (left, right) = range(|v| v.x);
        let (top, bottom) = range(|v| v.y);
        let least_w = corners.iter().map(|v| v.w).min().unwrap() as f32;
        let level = corners.iter().all(|v| v.w == corners[0].w);
        let points: [Point; CORNERS] = std::array::from_fn(|n| {
            let Some(vertex) = corners.get(n) else { return Point::default() };
            let over_w = if level { 1.0 } else { least_w / vertex.w as f32 };
            let [red, green, blue] = vertex.color.map(f32::from);
            let [s, t] = vertex.texture.map(|value| value as f32);
            Point {
                z: vertex.z as f32,
                over_w,
                values: [red, green, blue, s, t].map(|value| value * over_w),
            }
        });

        let alpha = polygon.alpha();
        let wire = alpha == 0;
        let translucent = polygon.translucent();
        let (smooth, marks) = (self.has(control::SMOOTH), self.has(control::MARKING));
        let solid = !translucent;
        let dot = left == right && top == bottom;
        if dot && solid && smooth && !marks {
            // As GBATEK has it: it is smoothed away.
            return;
        }
        let style = Style {
            id: polygon.attributes >> 24 & 63,
            alpha: if wire { 31 } else { alpha },
            mode: polygon.attributes >> 4 & 3,
            fog: polygon.attributes & attribute::FOG != 0,
            equal: polygon.attributes & attribute::EQUAL != 0,
            sets_depth: polygon.attributes & attribute::SETS_DEPTH != 0,
            wire,
            sides: wire || solid && (smooth || marks),
            smooth: solid && smooth,
            marks: solid && marks,
            blends: self.has(control::BLENDING),
            alpha_ref: if self.has(control::ALPHA_TEST) {
                self.regs[reg::ALPHA_REF] & 31
            } else {
                0
            },
            highlight: self.has(control::HIGHLIGHT),
            solid,
            smoothing: smooth,
        };
        self.buffers.keep_masks(&style, top as usize..bottom as usize + 1, &self.lines);
        // A line has no area; it is there whole all the same.
        let area = (0..count).fold(0, |sum, n| {
            let (a, b) = (&corners[n], &corners[(n + 1) % count]);
            sum + a.x * b.y - b.x * a.y
        });
        // The pixels the sides go through at the right are left out where nothing asks for
        // them, unless there are no others. Below the lowest corner's line there never are any:
        // GBATEK could be read either way.
        let tiny = right - left <= 1 && bottom - top <= 1;
        let full = area == 0 || tiny || style.sides || translucent && style.blends;
        let texture = (self.has(control::TEXTURES) && polygon.texture >> 26 & 7 != 0)
            .then(|| Texture::new(polygon, textures));
        if let Some(texture) = &texture {
            texture.read_palette(&mut self.buffers);
        }
        let toon: [u32; 32] = if style.mode == 2 {
            std::array::from_fn(|n| expand(self.half(reg::TOON_TABLE, n)))
        } else {
            [0; 32]
        };

        let flat = |at: i32| {
            (0..count).any(|n| {
                let next = &corners[(n + 1) % count];
                corners[n].y == at && next.y == at && corners[n].x != next.x
            })
        };
        let (flat_top, flat_bottom) = (flat(top), flat(bottom));
        let lines = self.lines.start as i32..self.lines.end as i32;
        for line in top.max(lines.start)..bottom.max(top + 1).min(lines.end) {
            let (from, to) = if top == bottom {
                let end = |x: i32| corners.iter().position(|v| v.x == x).unwrap();
                let side = |x: i32| Side::at(&corners[end(x)], &points[end(x)]);
                (side(left), side(right))
            } else {
                let mut ends: Option<(Side, Side)> = None;
                for n in 0..count {
                    let next = (n + 1) % count;
                    let (a, b) = if corners[n].y <= corners[next].y { (n, next) } else { (next, n) };
                    if !(corners[a].y..corners[b].y).contains(&line) {
                        continue;
                    }
                    let side = Side::new(&corners[a], &corners[b], [&points[a], &points[b]], line);
                    ends = Some(match ends {
                        None => (side, side),
                        Some((from, to)) => {
                            let before = side.middle < from.middle;
                            let after = side.middle > to.middle;
                            (if before { side } else { from }, if after { side } else { to })
                        }
                    });
                }
                match ends {
                    Some(ends) => ends,
                    None => continue,
                }
            };
            let (first, end) = if full {
                // Those a side covers any part of.
                let first = (from.middle - 0.5 - 0.5 * from.run).floor() as i32 + 1;
                let last = (to.middle - 0.5 + 0.5 * to.run).ceil() as i32;
                (first.max(left), last.max(first + 1).min(right.max(left + 1)))
            } else {
                (from.boundary, to.boundary)
            };
            let (first, end) = (first.max(0), end.min(WIDTH as i32));
            if first >= end {
                continue;
            }
            let pixels = first as usize..end as usize;
            let row = line as usize * WIDTH;
            let span = &mut self.buffers.span;
            span.measure(pixels.clone(), &from, &to, list.by_w().then_some(least_w), level);
            if style.sides {
                let whole = flat_top && line == top || flat_bottom && line == bottom - 1;
                span.find_sides(pixels.clone(), &from, &to, whole, area == 0);
            }
            let Some(pixels) = self.buffers.seen(row, pixels, &style) else { continue };
            let span = &mut self.buffers.span;
            span.find_colors(pixels.clone(), &from, &to, level);
            if style.mode == 2 {
                for color in &mut span.color[pixels.clone()] {
                    *color = toon[*color as usize >> 1 & 31];
                }
            }
            if let Some(texture) = &texture {
                span.find_places(pixels.clone(), &from, &to);
                texture.wrap(span, pixels.clone());
                texture.fill(span, &self.buffers.palette, pixels.clone());
            } else {
                // Nothing to put on a decal, white to take the colour times for the others.
                let texel = if style.mode == 1 { 0 } else { RGB | 31 << ALPHA };
                span.texel[pixels.clone()].fill(texel);
            }
            span.shade(pixels.clone(), &style);
            if style.plain() {
                self.buffers.put(row, pixels, &style);
            } else {
                self.buffers.plot(row, pixels, &style);
            }
        }
    }

    /// The edges' colours, the fog and the smoothing, over its lines.
    fn finish(&mut self, picture: &mut [u32]) {
        let own = self.own();
        picture.copy_from_slice(&self.buffers.color[own.clone()]);
        if self.has(control::MARKING) {
            self.mark_edges(picture);
        }
        if self.has(control::FOG) {
            self.lay_fog(picture);
        }
        if self.has(control::SMOOTH) {
            let buffers = &self.buffers;
            for (at, pixel) in own.zip(picture) {
                let cover = buffers.marks[at] >> mark::COVER & 31;
                if cover < 31 {
                    *pixel = cover_part(*pixel, buffers.under_color[at], cover);
                }
            }
        }
    }

    fn mark_edges(&mut self, picture: &mut [u32]) {
        let colors: [u32; 8] = std::array::from_fn(|n| expand(self.half(reg::EDGE_COLOR, n)));
        let rear_id = self.regs[reg::CLEAR_COLOR] >> 24 & 63;
        let rear_depth = self.regs[reg::CLEAR_DEPTH] & 0x7FFF;
        let rear = (rear_id, rear_depth * 0x200 + (rear_depth + 1 >> 15) * 0x1FF);
        let smooth = self.has(control::SMOOTH);
        let own = self.own();
        let Buffers { marks, depth, .. } = &mut self.buffers;
        for (at, pixel) in own.zip(picture) {
            if marks[at] & mark::EDGE == 0 {
                continue;
            }
            let id = marks[at] & 63;
            let (x, y) = (at % WIDTH, at / WIDTH);
            let around = [
                (x > 0).then(|| at - 1),
                (x < WIDTH - 1).then(|| at + 1),
                (y > 0).then(|| at - WIDTH),
                (y < HEIGHT - 1).then(|| at + WIDTH),
            ];
            let edge = around.iter().any(|other| {
                let (other_id, other_depth) =
                    other.map_or(rear, |other| (marks[other] & 63, depth[other]));
                other_id != id && depth[at] < other_depth
            });
            if edge {
                *pixel = *pixel & !RGB | colors[id as usize >> 3];
                let cover = if smooth { 16 } else { 31 };
                marks[at] = marks[at] & !(31 << mark::COVER) | cover << mark::COVER;
            }
        }
    }

    fn lay_fog(&mut self, picture: &mut [u32]) {
        let color = self.regs[reg::FOG_COLOR];
        let fog = expand(color as u16) | (color >> 16 & 31) << ALPHA;
        // In the depths' 24 bits.
        let offset = (self.regs[reg::FOG_OFFSET] & 0x7FFF) << 9;
        let step = (0x400 >> (self.control >> 8 & 15)) << 9;
        let table: [u32; 32] = std::array::from_fn(|n| {
            self.regs[reg::FOG_TABLE + n / 4] >> (n % 4 * 8) & 0x7F
        });
        let density = |depth: u32| {
            let past = depth.saturating_sub(offset);
            let density = if past < step || depth < offset {
                table[0]
            } else if step == 0 || past / step >= 32 {
                table[31]
            } else {
                // Between the boundaries `n` and the next one.
                let (n, part) = ((past / step - 1) as usize, past % step);
                let (a, b) = (table[n] as i64, table[n + 1] as i64);
                (a + (b - a) * part as i64 / step as i64) as u32
            };
            if density == 127 { 128 } else { density }
        };
        let alone = self.has(control::FOG_ALPHA_ONLY);
        let laid = |pixel: u32, depth: u32| {
            let density = density(depth);
            // As GBATEK has it, the fog is solid up to the first boundary.
            let fog = if depth < offset + step { fog | 31 << ALPHA } else { fog };
            let mixed = mix(fog, pixel, density, 128 - density, 7);
            if alone { pixel & RGB | mixed & !RGB } else { mixed }
        };
        let own = self.own();
        let buffers = &mut self.buffers;
        for (at, pixel) in own.zip(picture) {
            let marks = buffers.marks[at];
            if marks & mark::FOG != 0 {
                *pixel = laid(*pixel, buffers.depth[at]);
            }
            // Each layer by its own flag.
            if marks >> mark::COVER & 31 < 31 && buffers.under_marks[at] & mark::FOG != 0 {
                let under = &mut buffers.under_color[at];
                *under = laid(*under, buffers.under_depth[at]);
            }
        }
    }
}

/// `a` and `b` in these parts of 2^`shift` together, alpha as well.
#[inline(always)]
fn mix(a: u32, b: u32, part_a: u32, part_b: u32, shift: u32) -> u32 {
    let pair = |at: u32| {
        let [a, b] = [a, b].map(|color| color >> at & 0x3F003F);
        (a * part_a + b * part_b >> shift & 0x3F003F) << at
    };
    pair(0) | pair(8)
}

/// What shows of a translucent pixel over another.
#[inline(always)]
fn blend(color: u32, alpha: u32, over: u32) -> u32 {
    let under = over >> ALPHA;
    if under == 0 {
        return color | alpha << ALPHA;
    }
    mix(color, over, alpha + 1, 31 - alpha, 5) & RGB | alpha.max(under) << ALPHA
}

/// A pixel covered in part, `cover` + 1 of 32, by `color`, with `under` behind it.
fn cover_part(color: u32, under: u32, cover: u32) -> u32 {
    if under >> ALPHA == 0 {
        // Nothing to mix with: what is behind the whole picture will show.
        return color & RGB | ((color >> ALPHA) * (cover + 1) >> 5) << ALPHA;
    }
    mix(color, under, cover + 1, 31 - cover, 5)
}

impl Span {
    /// Finds the pixels at the sides and how much of them is within.
    fn find_sides(
        &mut self,
        pixels: Range<usize>,
        from: &Side,
        to: &Side,
        whole: bool,
        line: bool,
    ) {
        for x in pixels {
            // How far within either side the pixel's middle is, across the side.
            let middle = x as f32 + 0.5;
            let within = [(middle - from.middle) / from.run, (to.middle - middle) / to.run];
            let [a, b] = within.map(|within| (within + 0.5).clamp(0.0, 1.0));
            let cover = if line { a.min(b).max(0.5) } else { (a + b - 1.0).max(0.0) };
            let edge = whole || within[0].min(within[1]) <= 0.5;
            self.sides[x] = ((cover * 32.0) as u32).min(31) << mark::COVER
                | if edge { mark::EDGE } else { 0 };
        }
    }
}

/// As `floor`, which is a call on some processors.
#[inline(always)]
fn floor(value: f32) -> i32 {
    let whole = value as i32;
    whole.wrapping_sub((whole as f32 > value) as i32)
}

/// The sums are a little off; what is the same all over a polygon has to stay so. A pixel's
/// middle can rightly be 1/32 short of the next texel in one that is 256 wide.
const SLACK: f32 = 1.0 / 64.0;

impl Span {
    /// Works out how far the pixels' middles are and their depths, of w if `least_w` is given.
    fn measure(
        &mut self,
        pixels: Range<usize>,
        from: &Side,
        to: &Side,
        least_w: Option<f32>,
        level: bool,
    ) {
        let width = to.middle - from.middle;
        let over_width = if width > 0.0 { 1.0 / width } else { 0.0 };
        let first = pixels.start as f32 + 0.5 - from.middle;
        let parts = &mut self.part[pixels.clone()];
        for (n, part) in parts.iter_mut().enumerate() {
            *part = ((first + n as i32 as f32) * over_width).max(0.0).min(1.0);
        }
        let (a, b) = (&from.point, &to.point);
        let overs = &mut self.over[pixels.clone()];
        if level {
            overs.fill(1.0);
        } else {
            for (over, &part) in overs.iter_mut().zip(&*parts) {
                *over = 1.0 / between(a.over_w, b.over_w, part);
            }
        }
        let depths = &mut self.depth[pixels];
        // A rounded sum can come out past the ends.
        const MOST: i32 = 0xFF_FFFF;
        if let Some(w) = least_w {
            for (depth, &over) in depths.iter_mut().zip(&*overs) {
                *depth = ((w * over) as i32).min(MOST) as u32;
            }
        } else {
            for (depth, &part) in depths.iter_mut().zip(&*parts) {
                *depth = (between(a.z, b.z, part) as i32).min(MOST) as u32;
            }
        }
    }

    /// Works out the polygon's colours.
    fn find_colors(&mut self, pixels: Range<usize>, from: &Side, to: &Side, level: bool) {
        let (a, b) = (&from.point, &to.point);
        let whole = |value: f32| ((value + SLACK) as i32).clamp(0, 63) as u32;
        let colors = &mut self.color[pixels.clone()];
        if level && a.values[..3] == b.values[..3] {
            let [red, green, blue] = [0, 1, 2].map(|n| whole(a.values[n]));
            colors.fill(red | green << 8 | blue << 16);
            return;
        }
        let across = self.part[pixels.clone()].iter().zip(&self.over[pixels]);
        for (color, (&part, &over)) in colors.iter_mut().zip(across) {
            let channel = |n: usize| whole(between(a.values[n], b.values[n], part) * over);
            *color = channel(0) | channel(1) << 8 | channel(2) << 16;
        }
    }

    /// Works out the places in the texture.
    fn find_places(&mut self, pixels: Range<usize>, from: &Side, to: &Side) {
        for (axis, places) in self.texture.iter_mut().enumerate() {
            let [a, b] = [from, to].map(|side| side.point.values[3 + axis]);
            let across = self.part[pixels.clone()].iter().zip(&self.over[pixels.clone()]);
            for (place, (&part, &over)) in places[pixels.clone()].iter_mut().zip(across) {
                *place = floor(between(a, b, part) * over + SLACK);
            }
        }
    }

    /// Puts the texels and the polygon's colours together: the result, with its alpha, is in
    /// the colours' place.
    fn shade(&mut self, pixels: Range<usize>, style: &Style) {
        let both = self.color[pixels.clone()].iter_mut().zip(&self.texel[pixels]);
        let alpha = style.alpha;
        match style.mode {
            1 => both.for_each(|(color, &texel)| *color = decal(*color, texel) | alpha << ALPHA),
            2 if style.highlight => both.for_each(|(color, &texel)| {
                *color = modulate(*color, texel, alpha, |channel, color| (channel + color).min(63));
            }),
            _ => both.for_each(|(color, &texel)| {
                *color = modulate(*color, texel, alpha, |channel, _| channel);
            }),
        }
    }
}

/// A colour times a texel's, with the alpha of both; `then` gets a channel and the colour's.
#[inline(always)]
fn modulate(color: u32, texel: u32, alpha: u32, then: impl Fn(u32, u32) -> u32) -> u32 {
    let channel = |at: u32| {
        let (texel, color) = (texel >> at & 63, color >> at & 63);
        then((texel + 1) * (color + 1) - 1 >> 6, color) << at
    };
    let alpha = ((texel >> ALPHA) + 1) * (alpha + 1) - 1 >> 5;
    channel(0) | channel(8) | channel(16) | alpha << ALPHA
}

/// A texel over a colour by its alpha.
#[inline(always)]
fn decal(color: u32, texel: u32) -> u32 {
    let part = match texel >> ALPHA {
        0 => return color,
        31 => return texel & RGB,
        // Of 63.
        part => part * 2 + 1,
    };
    let channel = |at: u32| {
        ((texel >> at & 63) * part + (color >> at & 63) * (63 - part) >> 6) << at
    };
    channel(0) | channel(8) | channel(16)
}

impl Buffers {
    /// Takes the marks a shadow has used away before the next one: when a mask comes after it,
    /// or a shadow with another number.
    ///
    /// GBATEK has the shadow's polygons take the marks away as they are drawn over, but tells to
    /// draw both sides of the volume, the second of which would then go where the first did
    /// not: so that it is put off until here is a guess. It fails a volume whose mask is out of
    /// view, after another one of the same number.
    fn keep_masks(&mut self, style: &Style, lines: Range<usize>, own: &Range<usize>) {
        if style.mode != 3 {
            return;
        }
        if self.shaded.is_some_and(|id| id != style.id) {
            let first = self.shaded_lines.start.max(own.start);
            let end = self.shaded_lines.end.min(own.end).max(first);
            let lines = first * WIDTH..end * WIDTH;
            for marks in [&mut self.marks, &mut self.under_marks] {
                for marks in &mut marks[lines.clone()] {
                    if *marks & mark::USED != 0 {
                        *marks &= !(mark::STENCIL | mark::USED);
                    }
                }
            }
            self.shaded = None;
        }
        if style.masks() {
            return;
        }
        let lines = lines.start.min(HEIGHT)..lines.end.min(HEIGHT);
        self.shaded_lines = if self.shaded.is_none() {
            lines
        } else {
            self.shaded_lines.start.min(lines.start)..self.shaded_lines.end.max(lines.end)
        };
        self.shaded = Some(style.id);
    }

    /// The pixels from the first to the last where the polygon can be seen.
    fn seen(
        &self,
        row: usize,
        pixels: Range<usize>,
        style: &Style,
    ) -> Option<Range<usize>> {
        if style.masks() {
            return Some(pixels);
        }
        let seen = |&x: &usize| {
            let (new, at) = (self.span.depth[x], row + x);
            // What is behind one that covers its pixel in part shows too.
            style.passes(new, self.depth[at])
                || style.part(self.marks[at])
                    && style.passes(new, self.under_depth[at])
        };
        let first = pixels.clone().find(seen)?;
        let last = pixels.rev().find(seen)?;
        Some(first..last + 1)
    }

    /// Puts a line of a `plain` polygon in the picture.
    fn put(&mut self, row: usize, pixels: Range<usize>, style: &Style) {
        if style.alpha_ref == 31 {
            return;
        }
        let there = row + pixels.start..row + pixels.end;
        let new = style.new_marks() | 31 << mark::COVER;
        let edges = if style.marks { mark::EDGE } else { 0 };
        let span = &self.span;
        let from = span.color[pixels.clone()]
            .iter()
            .zip(&span.depth[pixels.clone()])
            .zip(&span.sides[pixels]);
        let to = self.color[there.clone()]
            .iter_mut()
            .zip(&mut self.depth[there.clone()])
            .zip(&mut self.marks[there]);
        for (((color, depth), marks), ((&new_color, &new_depth), &side)) in to.zip(from) {
            let shows = style.passes(new_depth, *depth) & (new_color >> ALPHA == 31);
            *color = if shows { new_color } else { *color };
            *depth = if shows { new_depth } else { *depth };
            *marks = if shows { new | side & edges } else { *marks };
        }
    }

    /// Puts a polygon's line in the picture.
    fn plot(&mut self, row: usize, pixels: Range<usize>, style: &Style) {
        for x in pixels {
            let at = row + x;
            let side = self.span.sides[x];
            if style.wire && side & mark::EDGE == 0 {
                continue;
            }
            let depth = self.span.depth[x];
            let marks = self.marks[at];
            if style.masks() {
                if style.passes(depth, self.depth[at]) {
                    self.marks[at] |= mark::STENCIL;
                }
                if style.part(marks) && style.passes(depth, self.under_depth[at]) {
                    self.under_marks[at] |= mark::STENCIL;
                }
                continue;
            }
            let color = self.span.color[x];
            let alpha = color >> ALPHA;
            if alpha <= style.alpha_ref {
                continue;
            }
            let mut front = Layer {
                color: &mut self.color[at],
                depth: &mut self.depth[at],
                marks: &mut self.marks[at],
            };
            let mut under = Layer {
                color: &mut self.under_color[at],
                depth: &mut self.under_depth[at],
                marks: &mut self.under_marks[at],
            };
            let part = style.part(marks);
            if style.mode == 3 {
                front.use_mask(depth, style);
                if part {
                    under.use_mask(depth, style);
                }
            }
            if alpha < 31 {
                front.lay(color, depth, style);
                if part {
                    under.lay(color, depth, style);
                }
            } else if front.takes(depth, style) {
                let mut new = style.new_marks() | 31 << mark::COVER;
                if style.smooth {
                    new = style.new_marks() | side & 31 << mark::COVER;
                }
                if style.marks {
                    new |= side & mark::EDGE;
                }
                if style.part(new) {
                    (*under.color, *under.depth) = (*front.color, *front.depth);
                    *under.marks = *front.marks;
                }
                (*front.color, *front.depth, *front.marks) = (color, depth, new);
            } else if part && under.takes(depth, style) {
                (*under.color, *under.depth, *under.marks) = (color, depth, style.new_marks());
            }
        }
    }
}

/// A pixel, or what is behind it.
struct Layer<'a> {
    color: &'a mut u32,
    depth: &'a mut u32,
    marks: &'a mut u32,
}

impl Layer<'_> {
    /// Whether a polygon at this depth goes there. A shadow does not where its mask is, nor on
    /// what has its number.
    #[inline(always)]
    fn takes(&self, depth: u32, style: &Style) -> bool {
        let kept = || *self.marks & mark::STENCIL != 0 || *self.marks & 63 == style.id;
        style.passes(depth, *self.depth) && !(style.mode == 3 && kept())
    }

    /// Notes that a shadow has come upon its mask here, if it has.
    fn use_mask(&mut self, depth: u32, style: &Style) {
        if *self.marks & mark::STENCIL != 0 && style.passes(depth, *self.depth) {
            *self.marks |= mark::USED;
        }
    }

    /// Lays a translucent pixel over it, unless one of the same number is there.
    #[inline(always)]
    fn lay(&mut self, color: u32, depth: u32, style: &Style) {
        const LAST: u32 = 63 << mark::OVER | mark::TRANSLUCENT;
        let last = style.id << mark::OVER | mark::TRANSLUCENT;
        if !self.takes(depth, style) || *self.marks & LAST == last {
            return;
        }
        let alpha = color >> ALPHA;
        *self.color = if style.blends { blend(color & RGB, alpha, *self.color) } else { color };
        if style.sets_depth {
            *self.depth = depth;
        }
        let fog = if style.fog { mark::FOG } else { 0 };
        *self.marks = (*self.marks & !LAST | last) & (!mark::FOG | fog);
    }
}

/// The texture of a polygon.
struct Texture<'a> {
    memory: View<'a>,
    /// As much of it from `at` on as lies in one piece.
    near: &'a [u8],
    palettes: View<'a>,
    control: u32,
    at: usize,
    palette: usize,
    /// Texels each way.
    size: [i32; 2],
}

impl<'a> Texture<'a> {
    fn new(polygon: &Polygon, &(memory, palettes): &Textures<'a>) -> Self {
        let control = polygon.texture;
        let format = control >> 26 & 7;
        let at = (control as usize & 0xFFFF) * 8;
        Self {
            memory,
            near: memory.piece(at),
            palettes,
            control,
            at,
            palette: (polygon.palette as usize).wrapping_mul(if format == 2 { 8 } else { 16 }),
            size: [20, 23].map(|at| 8 << (control >> at & 7)),
        }
    }

    /// Gets the colours of a palette ready, with their alpha.
    fn read_palette(&self, buffers: &mut Buffers) {
        let format = self.control >> 26 & 7;
        let (count, clear) = match format {
            1 => (32, false),
            2 => (4, true),
            3 => (16, true),
            4 => (256, true),
            6 => (8, false),
            _ => return,
        };
        // Colour 0 can be clear.
        let clear = clear && self.control & 1 << 29 != 0;
        let is = Some((format | (clear as u32) << 3, self.palette as u32));
        if buffers.palette_is == is {
            return;
        }
        buffers.palette_is = is;
        let solid = if matches!(format, 1 | 6) { 0 } else { 31 << ALPHA };
        for (n, entry) in buffers.palette[..count].iter_mut().enumerate() {
            *entry = self.color(n) | solid;
        }
        if clear {
            buffers.palette[0] &= RGB;
        }
    }

    /// Turns the places of a span, in sixteenths of a texel and past the texture's ends too, into
    /// those within it.
    fn wrap(&self, span: &mut Span, pixels: Range<usize>) {
        for (axis, places) in span.texture.iter_mut().enumerate() {
            let places = &mut places[pixels.clone()];
            let size = self.size[axis];
            if self.control & 1 << (16 + axis) == 0 {
                places.iter_mut().for_each(|at| *at = (*at >> 4).max(0).min(size - 1));
            } else if self.control & 1 << (18 + axis) == 0 {
                places.iter_mut().for_each(|at| *at = *at >> 4 & size - 1);
            } else {
                // Every second one goes the other way.
                places.iter_mut().for_each(|at| {
                    let other_way = -((*at >> 4 & size != 0) as i32);
                    *at = (*at >> 4 ^ other_way) & size - 1;
                });
            }
        }
    }

    /// The texels at the places of a span.
    fn fill(&self, span: &mut Span, palette: &[u32; 256], pixels: Range<usize>) {
        let read = |at: usize| match self.near.get(at) {
            Some(&byte) => byte,
            None => self.memory.read(self.at + at),
        };
        let width = self.size[0] as usize;
        match self.control >> 26 & 7 {
            1 => each(span, pixels, |s, t| {
                let texel = read(t * width + s);
                let alpha = texel as u32 >> 5;
                palette[texel as usize & 31] | (alpha * 4 + alpha / 2) << ALPHA
            }),
            2 => each(span, pixels, |s, t| {
                palette[(read((t * width + s) / 4) >> (s % 4 * 2) & 3) as usize]
            }),
            3 => each(span, pixels, |s, t| {
                palette[(read((t * width + s) / 2) >> (s % 2 * 4) & 15) as usize]
            }),
            4 => each(span, pixels, |s, t| palette[read(t * width + s) as usize]),
            5 => {
                // Most pixels are in the block of the one before.
                let mut last = usize::MAX;
                let mut block = (0, [0; 4]);
                each(span, pixels, |s, t| {
                    let at = (t / 4 * (width / 4) + s / 4) * 4;
                    if at != last {
                        (last, block) = (at, self.block(self.at + at));
                    }
                    block.1[block.0 as usize >> (t % 4 * 8 + s % 4 * 2) & 3]
                });
            }
            6 => each(span, pixels, |s, t| {
                let texel = read(t * width + s);
                palette[texel as usize & 7] | (texel as u32 >> 3) << ALPHA
            }),
            _ => each(span, pixels, |s, t| {
                let color: u16 = self.memory.read(self.at + (t * width + s) * 2);
                expand(color) | (color as u32 >> 15) * 31 << ALPHA
            }),
        }
    }

    #[inline(always)]
    fn color(&self, index: usize) -> u32 {
        expand(self.palettes.read(self.palette + index * 2))
    }

    /// The block of 4 x 4 texels at `at` in the format that has those: two bits a texel, and the
    /// four colours they choose from.
    fn block(&self, at: usize) -> (u32, [u32; 4]) {
        // The blocks' palettes are in slot 1: the first half for slot 0, the second for slot 2.
        let blocks = 0x2_0000 + (at & 0x1_FFFF) / 2 + (at >> 18 & 1) * 0x1_0000;
        let block: u16 = self.memory.read(blocks);
        let from = (block as usize & 0x3FFF) * 2;
        let opaque = 31 << ALPHA;
        let color = |n: usize| self.color(from + n) | opaque;
        let (a, b) = (color(0), color(1));
        let mixed = |part_a, part_b, shift| mix(a, b, part_a, part_b, shift) & RGB | opaque;
        let (c, d) = match block >> 14 {
            0 => (color(2), 0),
            1 => (mixed(1, 1, 1), 0),
            2 => (color(2), color(3)),
            _ => (mixed(5, 3, 3), mixed(3, 5, 3)),
        };
        (self.memory.read(at), [a, b, c, d])
    }
}

/// Finds the texel at each of the places of a span.
#[inline(always)]
fn each(
    span: &mut Span,
    pixels: Range<usize>,
    mut texel: impl FnMut(usize, usize) -> u32,
) {
    let Span { texture: [s, t], texel: texels, .. } = span;
    let places = s[pixels.clone()].iter().zip(&t[pixels.clone()]);
    for (to, (&s, &t)) in texels[pixels].iter_mut().zip(places) {
        *to = texel(s as usize, t as usize);
    }
}

impl System {
    /// DISP3DCNT.
    pub(crate) fn raster_control(&mut self) -> u32 {
        self.raster.control | if self.geometry_overflow() { OVERFLOW } else { 0 }
    }

    pub(crate) fn set_raster_control(&mut self, value: u32, mask: u32) {
        merge(&mut self.raster.control, value & control::ALL, mask & control::ALL);
        if value & mask & OVERFLOW != 0 {
            self.acknowledge_overflow();
        }
    }

    /// Has the painter begin on the picture in advance, as games are seldom done with a frame's work
    /// in the V-blank but with what it is drawn from.
    pub(crate) fn begin_polygons(&mut self) {
        if self.lcd.watched && self.power9(2) {
            self.paint_early();
        }
    }

    /// Draws the 3D engine's picture for the frame to come.
    pub fn draw_polygons(&mut self) {
        if !self.power9(2) {
            return;
        }
        if self.lcd.watched {
            if !self.paint_polygons() {
                let registers = self.raster.registers();
                let Raster { picture, easel, .. } = &mut self.raster;
                let (list, swaps) = (&self.geometry.drawn, self.geometry.swaps);
                easel.draw(picture, registers, list, swaps, &self.vram, false);
            }
            return;
        }
        // Whether it will be captured is known only once the frame begins, when the textures may
        // be others.
        let raster = &mut self.raster;
        raster.put_off = Some(match raster.spare.take() {
            Some(mut last) => {
                last.registers = raster.registers();
                last.vram.clone_from(&self.vram);
                last
            }
            None => PutOff { registers: raster.registers(), vram: self.vram.clone() }.into(),
        });
    }

    /// Draws the picture that was put off, if one was.
    pub(crate) fn draw_put_off(&mut self) {
        let raster = &mut self.raster;
        let Some(put_off) = raster.put_off.take() else { return };
        let (list, swaps) = (&self.geometry.drawn, self.geometry.swaps);
        raster.easel.draw(&mut raster.picture, put_off.registers, list, swaps, &put_off.vram, false);
        raster.spare = Some(put_off);
    }
}
