//! A 2D engine: its registers, and the drawing of a line from them. What the display does with
//! the line then is lcd.rs's.
//!
//! Colours are 6 bits a channel in the bytes of a word, red lowest, as the screens take them.
//! GBATEK gives the 3D engine's way from 5 bits to 6 (zero stays, the rest is doubled plus one)
//! and has the brightness at the end count to 63; that 2D colours go the same way, before they
//! are blended, is taken from there and not measured.

use intact_state::snapshot;

use std::hint::select_unpredictable;

use crate::fine::{Captures, Dots, dot, last};
use crate::mem::merge;
use crate::vram::{View, Views};
use crate::{HEIGHT, WIDTH};

/// The registers, by their words' offsets.
mod reg {
    pub const DISPCNT: u32 = 0x00;
    pub const BG01CNT: u32 = 0x08;
    pub const BG01OFS: u32 = 0x10;
    pub const BG2PA: u32 = 0x20;
    pub const WINH: u32 = 0x40;
    pub const WINV: u32 = 0x44;
    pub const WININ: u32 = 0x48;
    pub const MOSAIC: u32 = 0x4C;
    pub const BLDCNT: u32 = 0x50;
    pub const BLDY: u32 = 0x54;
    pub const MASTER_BRIGHT: u32 = 0x6C;
}

const OBJ: usize = 4;
const BACKDROP: usize = 5;
/// The bit of a window's mask that lets the effects through.
const EFFECTS: u8 = 1 << 5;

/// In the 15-bit colours of layers: the pixel is there.
const OPAQUE: u16 = 0x8000;

pub const WHITE: u32 = 0x3F3F3F;

/// An object's pixel: its colour with `OPAQUE`, and above them these and the priority.
mod object {
    pub const PRIORITY: u32 = 16;
    pub const SEMI: u32 = 1 << 18;
    pub const BITMAP: u32 = 1 << 19;
    pub const ALPHA: u32 = 20;
    pub const MOSAIC: u32 = 1 << 24;
}

// In a composed pixel, above its colour: a bit for its layer, and for an object's how it blends;
// both are the 3D engine's.
const LAYER: u32 = 24;
const POLYGON: u32 = SEMI | BITMAP;
const SEMI: u32 = 1 << 30;
const BITMAP: u32 = 1 << 31;

/// Object sizes by shape and size, in pixels.
const OBJ_SIZES: [[(i32, i32); 4]; 3] = [
    [(8, 8), (16, 16), (32, 32), (64, 64)],
    [(16, 8), (32, 8), (32, 16), (64, 32)],
    [(8, 16), (8, 32), (16, 32), (32, 64)],
];

/// The bits of the register word at `offset` that hold, and those that can be read.
fn known(engine: usize, offset: u32) -> (u32, u32) {
    let both = |bits| (bits, bits);
    match offset {
        0x00 if engine == 0 => both(!0),
        0x00 => both(0xC0B1_FFF7),
        0x08 | 0x0C => both(!0),
        0x10..=0x1C => (0x01FF_01FF, 0),
        0x20..=0x44 => (!0, 0),
        0x48 => both(0x3F3F_3F3F),
        0x4C => (0xFFFF, 0),
        0x50 => both(0x1F1F_3FFF),
        0x54 => (0x1F, 0),
        0x64 if engine == 0 => both(0xEF3F_1F1F),
        0x6C => both(0xC01F),
        _ => (0, 0),
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Engine {
    regs: [u32; 0x1C],
    /// Where the affine backgrounds, 2 and 3, are for the line: x and y each.
    points: [[i32; 2]; 2],
    /// `points` as the last line a vertical mosaic begins at had them.
    held: [[i32; 2]; 2],
    /// Those written since the line began, a bit each: they count from the next line on. That
    /// is what tests show on the GBA; GBATEK has it from the line in hand.
    written: u8,
    /// Whether the line is within windows 0 and 1.
    open: [bool; 2],
}
snapshot!(Engine {
    regs: [u32; 0x1C],
    points: [[i32; 2]; 2],
    held: [[i32; 2]; 2],
    written: u8,
    open: [bool; 2],
});

impl Engine {
    pub fn read(&self, engine: usize, offset: u32) -> u32 {
        self.word(offset) & known(engine, offset).1
    }

    pub fn write(&mut self, engine: usize, offset: u32, value: u32, mask: u32) {
        merge(&mut self.regs[offset as usize / 4], value, mask & known(engine, offset).0);
        if let 0x28 | 0x2C | 0x38 | 0x3C = offset {
            self.written |= 1 << (offset / 4 % 2 + (offset - 0x28) / 0x10 * 2);
        }
    }

    #[inline(always)]
    fn word(&self, offset: u32) -> u32 {
        self.regs[offset as usize / 4]
    }

    /// The upper or lower half of a word.
    #[inline(always)]
    fn half(&self, offset: u32) -> usize {
        (self.word(offset & !3) >> (offset % 4 * 8) & 0xFFFF) as usize
    }

    pub fn display(&self) -> u32 {
        self.word(reg::DISPCNT)
    }

    /// The capture's control, engine A's only.
    pub fn capture(&mut self) -> &mut u32 {
        &mut self.regs[0x64 / 4]
    }

    /// Whether the capture, if one is on, has a use for the layers.
    pub fn captures_layers(&self) -> bool {
        self.word(0x64) >> 29 & 3 != 1
    }

    pub fn begin_line(&mut self, line: usize) {
        for n in 0..4 {
            let (bg, axis) = (n / 2, n % 2);
            let base = reg::BG2PA + bg as u32 * 0x10;
            // PB or PD.
            let step = self.half(base + 2 + axis as u32 * 4) as i16 as i32;
            let point = &mut self.points[bg][axis];
            if line == HEIGHT || self.written & 1 << n != 0 {
                let raw = self.regs[(base as usize + 8) / 4 + axis];
                *point = (raw << 4) as i32 >> 4;
            } else if (1..HEIGHT).contains(&line) {
                *point = point.wrapping_add(step);
            }
        }
        self.written = 0;
    }

    /// What goes on from line to line, whether the line is drawn or not. The windows' upper and
    /// lower edges open and shut them by the low eight bits of every line's number, V-blank's
    /// too, so one whose lower edge is above its upper one goes round, as on the GBA; GBATEK
    /// has it end with the screen.
    pub fn check_line(&mut self, line: u16) {
        if (line as usize) < HEIGHT && line as usize % self.mosaic(1) == 0 {
            self.held = self.points;
        }
        for n in 0..2 {
            let edges = self.half(reg::WINV + n * 2);
            let line = line as usize & 0xFF;
            let open = &mut self.open[n as usize];
            *open = (*open || line == edges >> 8) && line != edges & 0xFF;
        }
    }

    /// A mosaic's size: the backgrounds' across and down, then the objects'.
    fn mosaic(&self, n: u32) -> usize {
        (self.word(reg::MOSAIC) >> (n * 4) & 15) as usize + 1
    }

    /// What the end of a line's drawing goes by, for a host that does it again: see `fine::REGS`.
    pub fn fine_regs(&self, last: u32) -> [u32; 4] {
        [self.word(reg::BLDCNT), self.word(reg::BLDY), self.word(reg::MASTER_BRIGHT), last]
    }

    /// The colours after MASTER_BRIGHT.
    pub fn brighten(&self, line: &mut [u32]) {
        let control = self.word(reg::MASTER_BRIGHT);
        let factor = (control & 31).min(16);
        match control >> 14 {
            1 => line.iter_mut().for_each(|c| *c = lighter(*c, factor)),
            2 => line.iter_mut().for_each(|c| *c = darker(*c, factor)),
            _ => {}
        }
    }
}

/// 5 bits a channel to 6.
#[inline(always)]
pub fn expand(color: u16) -> u32 {
    let c = color as u32;
    let bytes = c & 0x1F | (c & 0x3E0) << 3 | (c & 0x7C00) << 6;
    bytes * 2 + ((bytes + 0x1F1F1F) >> 5 & 0x010101)
}

/// And back.
#[inline(always)]
pub fn shrink(color: u32) -> u16 {
    (color >> 1 & 0x1F | color >> 4 & 0x3E0 | color >> 7 & 0x7C00) as u16
}

const RED_BLUE: u32 = 0x3F003F;
const GREEN: u32 = 0x3F00;

#[inline(always)]
fn scaled(color: u32, factor: u32) -> u32 {
    ((color & RED_BLUE) * factor >> 4 & RED_BLUE) | ((color & GREEN) * factor >> 4 & GREEN)
}

#[inline(always)]
fn lighter(color: u32, factor: u32) -> u32 {
    let color = color & WHITE;
    color + scaled(WHITE - color, factor)
}

#[inline(always)]
fn darker(color: u32, factor: u32) -> u32 {
    let color = color & WHITE;
    color - scaled(color, factor)
}

/// A pixel of the 3D engine's over another, by its alpha.
fn blend_polygon(a: u32, b: u32, alpha: u32) -> u32 {
    let of = |mask: u32| ((a & mask) * (alpha + 1) + (b & mask) * (31 - alpha) >> 5) & mask;
    of(RED_BLUE) | of(GREEN)
}

/// The sum of both by their factors out of 16, no channel going past its most.
#[inline(always)]
fn blend(a: u32, b: u32, eva: u32, evb: u32) -> u32 {
    let red_blue = ((a & RED_BLUE) * eva + (b & RED_BLUE) * evb) >> 4 & 0x7F007F;
    let green = ((a & GREEN) * eva + (b & GREEN) * evb) >> 4 & 0x7F00;
    let sum = red_blue | green;
    let over = sum & 0x404040;
    (sum | (over - (over >> 6))) & WHITE
}

/// The working memory for a line, kept so as not to clear it anew.
#[derive(Clone)]
pub struct Scratch {
    /// The background in hand, `MARGIN` pixels before and after the line too: tiles go in whole.
    layer: [u16; WIDTH + MARGIN * 2],
    objects: [u32; WIDTH],
    object_window: [bool; WIDTH],
    /// The layers that show and whether effects do, by the windows.
    masks: [u8; WIDTH],
    /// The top pixel so far, and what it hides.
    top: [u32; WIDTH],
    under: [u32; WIDTH],
    /// The alpha of the 3D engine's pixels, 1 to 31.
    alphas: [u8; WIDTH],
    /// The next are for `draw_fine` alone. What `under` hides.
    third: [u32; WIDTH],
    /// The top pixel so far that a capture left there, as in the third of a dot's words, and
    /// how many layers are over it if it is a clear one, which is none itself.
    captured: [u32; WIDTH],
    over: [u8; WIDTH],
}

const MARGIN: usize = 8;

/// What the line has of objects.
#[derive(Clone, Default)]
struct Objects {
    /// The priorities they have, a bit each.
    levels: u8,
    /// Whether any blends of itself.
    blends: bool,
    /// Whether any is a bitmap.
    bitmaps: bool,
    mosaic: bool,
}

impl Scratch {
    pub fn new() -> Self {
        Self {
            layer: [0; WIDTH + MARGIN * 2],
            objects: [0; WIDTH],
            object_window: [false; WIDTH],
            masks: [0; WIDTH],
            top: [0; WIDTH],
            under: [0; WIDTH],
            alphas: [0; WIDTH],
            third: [0; WIDTH],
            captured: [0; WIDTH],
            over: [0; WIDTH],
        }
    }
}

/// What a background is in its mode.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Text,
    Affine,
    /// Affine, with the choice of what its control register has.
    Extended,
    Large,
    /// The 3D engine's picture.
    Polygons,
}

/// One engine with all it draws from.
pub struct Drawing<'a> {
    pub engine: usize,
    pub state: &'a Engine,
    pub views: Views<'a>,
    /// Its half of each.
    pub palette: &'a [u8; 0x400],
    pub oam: &'a [u8; 0x400],
    /// The line of the 3D engine's picture, which engine A can have as background 0.
    pub polygons: Option<&'a [u32; WIDTH]>,
}

#[inline(always)]
fn halfword(memory: &[u8; 0x400], at: usize) -> u16 {
    let at = at & 0x3FE;
    u16::from_le_bytes([memory[at], memory[at + 1]])
}

/// The colour of a pixel: `OPAQUE` with it, or 0 for colour number 0. Which it is is as good as
/// random, so this is made to be no branch.
#[inline(always)]
fn visible(index: usize, color: u16) -> u16 {
    select_unpredictable(index != 0, color | OPAQUE, 0)
}

impl Drawing<'_> {
    /// The line with its layers together and the effects made.
    pub fn draw(&self, scratch: &mut Scratch, line: usize, out: &mut [u32; WIDTH]) {
        let control = self.state.display();
        // Forced blank.
        if control & 1 << 7 != 0 {
            out.fill(WHITE);
            return;
        }
        let objects = if control & 1 << 12 != 0 {
            self.draw_objects(scratch, line)
        } else {
            Objects::default()
        };
        let windows = control & 0xE000 != 0;
        if windows {
            self.find_masks(scratch);
        }
        let blending = self.state.half(reg::BLDCNT);
        // Only a blend asks what lies under the top.
        let polygons = self.kind(0) == Some(Kind::Polygons) && control & 1 << 8 != 0;
        let blends = objects.blends || polygons;
        let under = blends || blending >> 6 & 3 == 1;
        let backdrop = expand(halfword(self.palette, 0)) | 1 << (LAYER + BACKDROP as u32);
        scratch.top.fill(backdrop);
        scratch.under.fill(0);

        let shown: [Option<(Kind, usize)>; 4] = std::array::from_fn(|bg| {
            let kind = (control & 0x100 << bg != 0).then(|| self.kind(bg))??;
            Some((kind, self.background(bg) & 3))
        });
        for priority in (0..4).rev() {
            for bg in (0..4).rev() {
                if let Some((kind, at)) = shown[bg]
                    && at == priority
                {
                    if kind == Kind::Polygons {
                        self.paint_polygons(scratch, windows);
                        continue;
                    }
                    self.draw_background(bg, kind, scratch, line);
                    match (windows, under) {
                        (false, false) => paint::<false, false>(scratch, bg),
                        (false, true) => paint::<false, true>(scratch, bg),
                        (true, false) => paint::<true, false>(scratch, bg),
                        (true, true) => paint::<true, true>(scratch, bg),
                    }
                }
            }
            if objects.levels & 1 << priority != 0 {
                paint_objects(scratch, priority as u32, windows);
            }
        }
        self.finish(scratch, windows, blends, out);
    }

    /// Whether the 3D engine's picture is one of the layers.
    pub fn has_polygons(&self) -> bool {
        let control = self.state.display();
        control & (1 << 7 | 1 << 8) == 1 << 8 && self.kind(0) == Some(Kind::Polygons)
    }

    /// Whether a layer may show what was captured.
    pub fn may_have_captured(&self) -> bool {
        let control = self.state.display();
        let shows = |bg: usize| control & 0x100 << bg != 0 && self.is_direct(bg);
        // Objects that are bitmaps have a mode of their own.
        control & 1 << 7 == 0 && (control & 1 << 12 != 0 || shows(2) || shows(3))
    }

    /// Whether a background is a bitmap of colours.
    fn is_direct(&self, bg: usize) -> bool {
        self.kind(bg) == Some(Kind::Extended) && self.background(bg) & (1 << 7 | 1 << 2) == 1 << 7 | 1 << 2
    }

    /// As `draw`, for a line that may have the 3D engine's picture in it, now or as it was
    /// captured: tells in `dots` what the line is made of around that, and gives the last word of
    /// its `fine::REGS`.
    pub fn draw_fine(
        &self,
        scratch: &mut Scratch,
        line: usize,
        out: &mut [u32; WIDTH],
        dots: &mut Dots,
        captures: &Captures,
    ) -> u32 {
        // In the picture's place, whatever it has there: no pixel is of all layers.
        const HOLE: u32 = 0x3F << LAYER;
        let lay = |scratch: &mut Scratch, x: usize, pixel: u32| {
            scratch.third[x] = scratch.under[x];
            scratch.under[x] = scratch.top[x];
            scratch.top[x] = pixel;
            scratch.over[x] = scratch.over[x].saturating_add(1);
        };
        let control = self.state.display();
        let objects = if control & 1 << 12 != 0 {
            self.draw_objects(scratch, line)
        } else {
            scratch.objects.fill(0);
            Objects::default()
        };
        if control & 0xE000 != 0 {
            self.find_masks(scratch);
        } else {
            scratch.masks.fill(0x3F);
        }
        scratch.top.fill(expand(halfword(self.palette, 0)) | 1 << (LAYER + BACKDROP as u32));
        scratch.under.fill(0);
        scratch.third.fill(0);
        scratch.captured.fill(0);
        scratch.over.fill(0);
        let traces = captures.any();
        let across = self.state.word(reg::BG01OFS) as usize;
        for priority in (0..4).rev() {
            for bg in (0..4).rev() {
                let kind = if control & 0x100 << bg != 0 { self.kind(bg) } else { None };
                let Some(kind) = kind.filter(|_| self.background(bg) & 3 == priority) else {
                    continue;
                };
                let shows = |scratch: &Scratch, x: usize| scratch.masks[x] & 1 << bg != 0;
                if kind == Kind::Polygons {
                    for x in 0..WIDTH {
                        if shows(scratch, x) && x + across & 0x1FF < WIDTH {
                            lay(scratch, x, HOLE);
                        }
                    }
                    continue;
                }
                self.draw_background(bg, kind, scratch, line);
                let bitmap = if traces { self.straight_bitmap(bg) } else { None };
                for x in 0..WIDTH {
                    if !shows(scratch, x) {
                        continue;
                    }
                    let color = scratch.layer[MARGIN + x];
                    let layer = 1 << (LAYER + bg as u32);
                    if color & OPAQUE != 0 {
                        lay(scratch, x, expand(color) | layer);
                    }
                    if let Some(bitmap) = &bitmap
                        && let Some(place) = bitmap.find(x, captures)
                    {
                        scratch.captured[x] = place | layer;
                        scratch.over[x] = 0;
                    }
                }
            }
            if objects.levels & 1 << priority != 0 {
                for x in 0..WIDTH {
                    let pixel = scratch.objects[x];
                    if shows_object(pixel, priority as u32) && scratch.masks[x] & 1 << OBJ != 0 {
                        lay(scratch, x, object_pixel(pixel));
                    }
                }
            }
        }
        if traces && objects.bitmaps {
            self.find_captured_objects(scratch, line, captures);
        }

        let effects = Effects::new(self.state);
        let mut found = 0;
        for x in 0..WIDTH {
            let [top, under, third] = [scratch.top[x], scratch.under[x], scratch.third[x]];
            let lets = scratch.masks[x] & EFFECTS != 0;
            let object = scratch.objects[x] >> object::ALPHA & 15;
            let from = x + across & 0x1FF;
            let polygon = match self.polygons {
                Some(polygons) if from < WIDTH => polygons[from],
                _ => 0,
            };
            let (alpha, shown) = (polygon >> 24, polygon & WHITE | 1 << LAYER | POLYGON);
            let there = alpha != 0;
            let (first, second, how) = match (top == HOLE, under == HOLE) {
                (true, _) => (under, third, dot::BEFORE),
                (_, true) => (top, third, dot::BEHIND),
                _ => (top, under, 0),
            };
            let (above, below) = match how {
                dot::BEFORE if there => (shown, first),
                dot::BEHIND if there => (first, shown),
                _ => (first, second),
            };
            out[x] = effects.make(above, below, lets, alpha, object);
            let mut place = from as u32 | (line as u32) << dot::Y;
            let (mut first, mut second, mut how) = (first, second, how);
            let captured = scratch.captured[x];
            if how == 0 && captured != 0 {
                let is = |pixel: u32| pixel >> LAYER == captured >> LAYER;
                // A clear one has none of its own among the layers.
                (first, second, how) = match scratch.over[x] {
                    _ if is(top) => (under, third, dot::BEFORE),
                    _ if is(under) => (top, third, dot::BEHIND),
                    0 => (top, under, dot::BEFORE),
                    1 => (top, under, dot::BEHIND),
                    _ => (top, under, 0),
                };
                place = captured;
            }
            dots[x] = if how == 0 {
                [out[x], 0, 0]
            } else {
                found |= match place >> dot::SLOT & 0xFF {
                    0 => last::FINE | last::LIVE,
                    slot => last::FINE | 1 << (last::SLOTS + slot - 1),
                };
                let spread = dot::ALPHA.iter().enumerate();
                let object = spread.fold(0, |all, (n, at)| all | (object >> n & 1) << at);
                let lets = if lets { dot::EFFECTS } else { 0 };
                [first | how | lets, second | object, place]
            };
        }
        found
    }

    /// The line's pixels in a background that is a bitmap of colours, if it is neither turned nor
    /// scaled.
    fn straight_bitmap(&self, bg: usize) -> Option<Straight<'_>> {
        if !self.is_direct(bg) {
            return None;
        }
        let control = self.background(bg);
        let base = reg::BG2PA + (bg as u32 - 2) * 0x10;
        let mosaic = control & 1 << 6 != 0 && self.state.word(reg::MOSAIC) & 0xFF != 0;
        if self.state.word(base) != 0x100 || self.state.word(base + 4) != 0x100_0000 || mosaic {
            return None;
        }
        let [x, y] = self.state.points[bg - 2].map(|at| at >> 8);
        let (width, height) = [(128, 128), (256, 256), (512, 256), (512, 512)][control >> 14];
        let round = control & 1 << 13 != 0;
        let y = if round { y & height - 1 } else { y };
        (0..height).contains(&y).then(|| Straight {
            view: self.views.bg,
            row: (control >> 8 & 31) * 0x4000 + (y * width) as usize * 2,
            x,
            width,
            round,
        })
    }

    /// Finds which of the bitmap objects' pixels were captured.
    fn find_captured_objects(&self, scratch: &mut Scratch, line: usize, captures: &Captures) {
        let mut open = [true; WIDTH];
        for n in 0..128 {
            let [a0, a1, a2] = [0, 2, 4].map(|at| halfword(self.oam, n * 8 + at) as usize);
            // Those that are bitmaps, in one piece, and neither turned nor made of blocks.
            let shape = a0 >> 14;
            if a0 & 0x1F00 != 3 << 10 || a1 & 0x3000 != 0 || shape == 3 {
                continue;
            }
            let (width, height) = OBJ_SIZES[shape][a1 >> 14];
            let row = (line.wrapping_sub(a0) & 0xFF) as i32;
            if row >= height {
                continue;
            }
            let left = ((a1 & 0x1FF) as i32) << 23 >> 23;
            let picture = self.picture(a0, a2, width as usize);
            let marks = ((a2 >> 10 & 3) as u32) << object::PRIORITY
                | object::BITMAP
                | (a2 as u32 >> 12) << object::ALPHA;
            for column in (-left).max(0)..(WIDTH as i32 - left).min(width) {
                let x = (left + column) as usize;
                let at = picture.at + row as usize * picture.stride + column as usize * 2;
                let color = picture.direct(at);
                // The first of those that are the same is the one that shows.
                if !open[x] || color == 0 || scratch.objects[x] != color as u32 | marks {
                    continue;
                }
                open[x] = false;
                let layer = object_pixel(scratch.objects[x]) & !WHITE;
                let is = |pixel: u32| pixel & !WHITE == layer;
                if (is(scratch.top[x]) || is(scratch.under[x]))
                    && let Some(place) = self.views.obj.place(at).and_then(|at| captures.find(at, color))
                {
                    scratch.captured[x] = place | layer;
                }
            }
        }
    }

    /// What background `bg` is, if the mode has it.
    fn kind(&self, bg: usize) -> Option<Kind> {
        use Kind::*;
        let control = self.state.display();
        let mode = control & 7;
        match (mode, bg) {
            (_, 0) if control & 8 != 0 && self.engine == 0 => {
                self.polygons.is_some().then_some(Polygons)
            }
            (0..=5, 0 | 1) => Some(Text),
            (0 | 1 | 3, 2) | (0, 3) => Some(Text),
            (2 | 4, 2) | (1 | 2, 3) => Some(Affine),
            (5, 2) | (3..=5, 3) => Some(Extended),
            (6, 2) if self.engine == 0 => Some(Large),
            _ => None,
        }
    }

    /// Lays the 3D engine's picture over the layers so far. It moves across only, 256 clear
    /// pixels going after it.
    fn paint_polygons(&self, scratch: &mut Scratch, windows: bool) {
        let Some(polygons) = self.polygons else { return };
        let across = self.state.word(reg::BG01OFS) as usize;
        for x in 0..WIDTH {
            let from = x + across & 0x1FF;
            let pixel = if from < WIDTH { polygons[from] } else { 0 };
            let alpha = pixel >> 24;
            if alpha == 0 || windows && scratch.masks[x] & 1 == 0 {
                continue;
            }
            scratch.under[x] = scratch.top[x];
            scratch.top[x] = pixel & WHITE | 1 << LAYER | POLYGON;
            scratch.alphas[x] = alpha as u8;
        }
    }

    /// BGxCNT.
    fn background(&self, bg: usize) -> usize {
        self.state.half(reg::BG01CNT + bg as u32 * 2)
    }

    // Backgrounds.

    fn draw_background(&self, bg: usize, kind: Kind, scratch: &mut Scratch, line: usize) {
        let control = self.background(bg);
        let layer = &mut scratch.layer;
        layer.fill(0);
        let mosaic = control & 1 << 6 != 0;
        match kind {
            Kind::Text => {
                let held = if mosaic { line - line % self.state.mosaic(1) } else { line };
                self.draw_text(bg, control, layer, held);
            }
            _ => self.draw_affine(bg, control, kind, layer),
        }
        let size = self.state.mosaic(0);
        if mosaic && size > 1 {
            for block in layer[MARGIN..MARGIN + WIDTH].chunks_mut(size) {
                block.fill(block[0]);
            }
        }
    }

    /// Where the tiles and the maps begin, in steps of 64 KB; engine B's are always 0.
    fn bases(&self) -> (usize, usize) {
        let control = self.state.display() as usize;
        ((control >> 24 & 7) * 0x1_0000, (control >> 27 & 7) * 0x1_0000)
    }

    /// Colour `index` in palette `palette` of the backgrounds' 16.
    #[inline(always)]
    fn color(&self, palette: usize, index: usize) -> u16 {
        visible(index, halfword(self.palette, (palette * 16 + index) * 2))
    }

    /// Colour `index` of an extended palette.
    #[inline(always)]
    fn extended(&self, slot: usize, palette: usize, index: usize) -> u16 {
        let at = slot * 0x2000 + palette * 0x200 + index * 2;
        visible(index, self.views.bg_palette.read(at))
    }

    fn draw_text(&self, bg: usize, control: usize, layer: &mut [u16], line: usize) {
        let offsets = self.state.word(reg::BG01OFS + bg as u32 * 4) as usize;
        let (across, down) = (offsets & 0x1FF, offsets >> 16);
        let (wide, tall) = (control >> 14 & 1, control >> 15);
        let (tiles, maps) = self.bases();
        let tiles = tiles + (control >> 2 & 15) * 0x4000;
        let y = line + down & (0xFF | tall << 8);
        // Of the 32 x 32 maps, those side by side come first.
        let map = maps + (control >> 8 & 31) * 0x800 + (y >> 8 << wide) * 0x800;
        let row = map + (y >> 3 & 31) * 64;
        let deep = control & 1 << 7 != 0;
        let extended = deep && self.state.display() & 1 << 30 != 0;
        let slot = bg + if bg < 2 { control >> 13 & 1 } else { 0 } * 2;
        let view = self.views.bg;
        let mut out = MARGIN - across % 8;
        for n in 0..33 {
            let column = across / 8 + n;
            let at = row + (column & 31) * 2 + (column >> 5 & wide) * 0x800;
            let entry = view.read::<u16>(at) as usize;
            let within = if entry & 0x800 != 0 { 7 - y % 8 } else { y % 8 };
            let pixels = &mut layer[out..out + 8];
            out += 8;
            let palette = entry >> 12;
            let flip = if entry & 0x400 != 0 { 7 } else { 0 };
            if !deep {
                let bits = view.read::<u32>(tiles + (entry & 0x3FF) * 32 + within * 4);
                if bits != 0 {
                    for (n, pixel) in pixels.iter_mut().enumerate() {
                        *pixel = self.color(palette, (bits >> ((n ^ flip) * 4) & 15) as usize);
                    }
                }
                continue;
            }
            let bits = row_of_8(&view, tiles + (entry & 0x3FF) * 64 + within * 8);
            if bits != 0 {
                for (n, pixel) in pixels.iter_mut().enumerate() {
                    let index = (bits >> ((n ^ flip) * 8) & 0xFF) as usize;
                    *pixel = if extended {
                        self.extended(slot, palette, index)
                    } else {
                        self.color(0, index)
                    };
                }
            }
        }
    }

    fn draw_affine(&self, bg: usize, control: usize, kind: Kind, layer: &mut [u16]) {
        let view = self.views.bg;
        let (tiles, maps) = self.bases();
        let tiles = tiles + (control >> 2 & 15) * 0x4000;
        let screen = control >> 8 & 31;
        let map = maps + screen * 0x800;
        let bitmap = screen * 0x4000;
        let size = control >> 14;
        let square = 128 << size;
        let bitmap_size = [(128, 128), (256, 256), (512, 256), (512, 512)][size];
        let indexed = |index: u8| self.color(0, index as usize);
        match kind {
            // Maps of a byte a tile.
            Kind::Text | Kind::Affine => {
                self.walk(bg, control, (square, square), layer, |x, y| {
                    let tile = view.read::<u8>(map + (y / 8) * (square / 8) + x / 8) as usize;
                    indexed(view.read(tiles + tile * 64 + y % 8 * 8 + x % 8))
                });
            }
            // And of a halfword, as text backgrounds have.
            Kind::Extended if control & 1 << 7 == 0 => {
                let extended = self.state.display() & 1 << 30 != 0;
                self.walk(bg, control, (square, square), layer, |x, y| {
                    let at = map + ((y / 8) * (square / 8) + x / 8) * 2;
                    let entry = view.read::<u16>(at) as usize;
                    let x = if entry & 0x400 != 0 { 7 - x % 8 } else { x % 8 };
                    let y = if entry & 0x800 != 0 { 7 - y % 8 } else { y % 8 };
                    let index = view.read::<u8>(tiles + (entry & 0x3FF) * 64 + y * 8 + x);
                    if extended {
                        self.extended(bg, entry >> 12, index as usize)
                    } else {
                        indexed(index)
                    }
                });
            }
            Kind::Extended if control & 1 << 2 == 0 => {
                self.walk(bg, control, bitmap_size, layer, |x, y| {
                    indexed(view.read(bitmap + y * bitmap_size.0 + x))
                });
            }
            Kind::Extended => {
                self.walk(bg, control, bitmap_size, layer, |x, y| {
                    let color = view.read::<u16>(bitmap + (y * bitmap_size.0 + x) * 2);
                    if color & OPAQUE != 0 { color } else { 0 }
                });
            }
            Kind::Polygons => {}
            Kind::Large => {
                let size = if size & 1 == 0 { (512, 1024) } else { (1024, 512) };
                self.walk(bg, control, size, layer, |x, y| indexed(view.read(y * size.0 + x)));
            }
        }
    }

    /// Goes along the line's path through a picture of the size given, a power of two each way,
    /// for the pixel at each step.
    #[inline(always)]
    fn walk(
        &self,
        bg: usize,
        control: usize,
        (width, height): (usize, usize),
        layer: &mut [u16],
        pixel: impl Fn(usize, usize) -> u16,
    ) {
        let base = reg::BG2PA + (bg as u32 - 2) * 0x10;
        let points = if control & 1 << 6 != 0 { &self.state.held } else { &self.state.points };
        let [mut x, mut y] = points[bg - 2];
        let across = self.state.half(base) as i16 as i32;
        let down = self.state.half(base + 4) as i16 as i32;
        let round = control & 1 << 13 != 0;
        for out in &mut layer[MARGIN..MARGIN + WIDTH] {
            // Below zero these are past any size.
            let (mut at_x, mut at_y) = ((x >> 8) as usize, (y >> 8) as usize);
            x = x.wrapping_add(across);
            y = y.wrapping_add(down);
            if round {
                at_x &= width - 1;
                at_y &= height - 1;
            } else if at_x >= width || at_y >= height {
                continue;
            }
            *out = pixel(at_x, at_y);
        }
    }

    // Objects.

    fn draw_objects(&self, scratch: &mut Scratch, line: usize) -> Objects {
        scratch.objects.fill(0);
        scratch.object_window.fill(false);
        let mut found = Objects::default();
        for n in 0..128 {
            let attributes = [0, 2, 4].map(|at| halfword(self.oam, n * 8 + at) as usize);
            let affine = attributes[0] & 0x100 != 0;
            let double = attributes[0] & 0x200 != 0;
            let shape = attributes[0] >> 14;
            // Without scaling the double size's bit hides it.
            if !affine && double || shape == 3 {
                continue;
            }
            let size = OBJ_SIZES[shape][attributes[1] >> 14];
            let area = if double { (size.0 * 2, size.1 * 2) } else { size };
            // One that goes past line 255 shows at the top as well as at the bottom.
            let row = (line.wrapping_sub(attributes[0]) & 0xFF) as i32;
            if row < area.1 {
                self.draw_object(attributes, size, area, row, line, scratch, &mut found);
            }
        }
        if found.mosaic {
            self.hold_objects(scratch);
        }
        found
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_object(
        &self,
        [a0, a1, a2]: [usize; 3],
        (width, height): (i32, i32),
        (area_width, area_height): (i32, i32),
        mut row: i32,
        line: usize,
        scratch: &mut Scratch,
        found: &mut Objects,
    ) {
        let left = ((a1 & 0x1FF) as i32) << 23 >> 23;
        let columns = (-left).max(0)..(WIDTH as i32 - left).min(area_width);
        if columns.is_empty() {
            return;
        }
        let mode = a0 >> 10 & 3;
        // One whose alpha is zero is taken not to show at all.
        if mode == 3 && a2 >> 12 == 0 {
            return;
        }
        found.bitmaps |= mode == 3;
        let window = mode == 2;
        let mosaic = a0 & 0x1000 != 0;
        if mosaic {
            row -= ((line % self.state.mosaic(3)) as i32).min(row);
        }
        let across = self.state.mosaic(2) as i32;
        let mosaic = mosaic && across > 1;
        found.mosaic |= mosaic && !window;
        let priority = (a2 >> 10 & 3) as u32;
        let marks = priority << object::PRIORITY
            | match mode {
                1 => object::SEMI,
                3 => object::BITMAP | (a2 as u32 >> 12) << object::ALPHA,
                _ => 0,
            }
            | if mosaic { object::MOSAIC } else { 0 };
        let picture = self.picture(a0, a2, width as usize);
        let turned = a0 & 0x100 != 0;
        let row = if !turned && a1 & 0x2000 != 0 { height - 1 - row } else { row };
        let flip = if !turned && a1 & 0x1000 != 0 { width - 1 } else { 0 };
        let mut colors = [0; 64];
        if !turned {
            picture.row(row as usize, &mut colors[..width as usize]);
        }

        if !turned && !window && !mosaic {
            // What nearly all are.
            let mut seen = 0;
            let start = (left + columns.start) as usize;
            for (pixel, column) in scratch.objects[start..].iter_mut().zip(columns) {
                let color = colors[(column ^ flip) as usize & 63];
                let goes = color != 0 && goes_before(priority, *pixel);
                *pixel = select_unpredictable(goes, color as u32 | marks, *pixel);
                seen |= goes as u8;
            }
            found.levels |= seen << priority;
            found.blends |= mode & 1 != 0;
            return;
        }

        let mut plot = |column: i32, color: u16| {
            let x = (left + column) as usize;
            if window {
                scratch.object_window[x] |= color != 0;
                return;
            }
            let pixel = &mut scratch.objects[x];
            if !goes_before(priority, *pixel) {
                return;
            }
            if color != 0 {
                *pixel = color as u32 | marks;
                found.levels |= 1 << priority;
                found.blends |= mode & 1 != 0;
            } else if mosaic
                && *pixel & OPAQUE as u32 == 0
                && (*pixel & object::MOSAIC == 0 || priority < *pixel >> object::PRIORITY & 3)
            {
                // Clear, but the mosaic holds it all the same.
                *pixel = marks;
            }
        };
        // The object window is held within its object; other pixels once the line is whole.
        let held = |column: i32| {
            if window && mosaic {
                column - ((left + column) % across).min(column)
            } else {
                column
            }
        };
        if turned {
            let group = (a1 >> 9 & 31) * 32;
            let [pa, pb, pc, pd] =
                [6, 14, 22, 30].map(|at| halfword(self.oam, group + at) as i16 as i32);
            let down = row - area_height / 2;
            for column in columns {
                let along = held(column) - area_width / 2;
                let x = (pa * along + pb * down >> 8) + width / 2;
                let y = (pc * along + pd * down >> 8) + height / 2;
                if (0..width).contains(&x) && (0..height).contains(&y) {
                    plot(column, picture.pixel(x as usize, y as usize));
                } else if mosaic {
                    plot(column, 0);
                }
            }
        } else {
            for column in columns {
                plot(column, colors[(held(column) ^ flip) as usize]);
            }
        }
    }

    /// Where an object's pixels are.
    fn picture(&self, a0: usize, a2: usize, width: usize) -> Picture<'_> {
        let control = self.state.display() as usize;
        let number = a2 & 0x3FF;
        let deep = a0 & 0x2000 != 0;
        let (texels, at, stride);
        if a0 >> 10 & 3 == 3 {
            texels = Texels::Direct;
            if control & 1 << 6 != 0 {
                (at, stride) = (number * 128 << (control >> 22 & 1), width * 2);
            } else {
                let columns = if control & 1 << 5 != 0 { 31 } else { 15 };
                at = (number & columns) * 0x10 + (number & !columns) * 0x80;
                stride = (columns + 1) * 16;
            }
        } else {
            texels = if !deep {
                Texels::Standard16(256 + (a2 >> 12) * 16)
            } else if control & 1 << 31 != 0 {
                Texels::Extended((a2 >> 12) * 0x200)
            } else {
                Texels::Standard256
            };
            if control & 1 << 4 != 0 {
                (at, stride) = (number * 32 << (control >> 20 & 3), width << (2 + deep as u32));
            } else {
                // A tile of 256 colours begins at an even number there.
                (at, stride) = ((number & !(deep as usize)) * 32, 32 * 32);
            }
        }
        Picture {
            view: self.views.obj,
            palette: self.palette,
            extended: self.views.obj_palette,
            texels,
            at,
            stride,
        }
    }

    /// The mosaic across, which the GBA makes of the line's objects as they go out, whichever
    /// each pixel is of: one under mosaic between the multiples of the size shows the pixel
    /// before it, held, unless that is not under mosaic or is behind it.
    fn hold_objects(&self, scratch: &mut Scratch) {
        let size = self.state.mosaic(2);
        let level = |pixel: u32| pixel >> object::PRIORITY & 3;
        let mut held = 0;
        for (x, pixel) in scratch.objects.iter_mut().enumerate() {
            let both = *pixel & held & object::MOSAIC != 0;
            if x % size == 0 || !both || level(*pixel) < level(held) {
                held = *pixel;
            } else {
                *pixel = held;
            }
        }
    }

    // Putting it together.

    fn find_masks(&self, scratch: &mut Scratch) {
        let control = self.state.display();
        let inside = self.state.word(reg::WININ).to_le_bytes();
        let masks = &mut scratch.masks;
        // From the lowest up: outside, the object window, window 1, window 0.
        masks.fill(inside[2]);
        if control & 1 << 15 != 0 && control & 1 << 12 != 0 {
            for (mask, &within) in masks.iter_mut().zip(&scratch.object_window) {
                if within {
                    *mask = inside[3];
                }
            }
        }
        for n in [1, 0] {
            if control & 1 << (13 + n) == 0 || !self.state.open[n] {
                continue;
            }
            let edges = self.state.half(reg::WINH + n as u32 * 2);
            // A right edge of 0 is the screen's, but not with a left one of 0.
            match (edges >> 8, edges & 0xFF) {
                (0, 0) => {}
                (left, 0) => masks[left..].fill(inside[n]),
                (left, right) if left <= right => masks[left..right].fill(inside[n]),
                // Round the edge, as on the GBA; GBATEK has it end there.
                (left, right) => {
                    masks[left..].fill(inside[n]);
                    masks[..right].fill(inside[n]);
                }
            }
        }
    }

    /// Makes the effects.
    fn finish(&self, scratch: &Scratch, windows: bool, blends: bool, out: &mut [u32; WIDTH]) {
        let effects = Effects::new(self.state);
        if effects.effect == 0 && !blends {
            for (out, &top) in out.iter_mut().zip(&scratch.top) {
                *out = top & WHITE;
            }
            return;
        }
        for x in 0..WIDTH {
            let lets = !windows || scratch.masks[x] & EFFECTS != 0;
            let (alpha, object) = (scratch.alphas[x] as u32, scratch.objects[x] >> object::ALPHA & 15);
            out[x] = effects.make(scratch.top[x], scratch.under[x], lets, alpha, object);
        }
    }
}

/// A line of a bitmap background.
struct Straight<'a> {
    view: View<'a>,
    row: usize,
    x: i32,
    width: i32,
    round: bool,
}

impl Straight<'_> {
    /// Where in a captured picture its pixel at `x` is from.
    #[inline(always)]
    fn find(&self, x: usize, captures: &Captures) -> Option<u32> {
        let x = self.x + x as i32;
        let x = if self.round { x & self.width - 1 } else { x };
        if !(0..self.width).contains(&x) {
            return None;
        }
        let at = self.row + x as usize * 2;
        captures.find(self.view.place(at)?, self.view.read(at))
    }
}

/// How the last two layers of a pixel go together, by the registers.
struct Effects {
    effect: u32,
    eva: u32,
    evb: u32,
    evy: u32,
    first: u32,
    second: u32,
}

impl Effects {
    fn new(state: &Engine) -> Self {
        let control = state.word(reg::BLDCNT);
        let factor = |at: u32| (control >> at & 31).min(16);
        Self {
            effect: control >> 6 & 3,
            eva: factor(16),
            evb: factor(24),
            evy: (state.word(reg::BLDY) & 31).min(16),
            first: (control & 0x3F) << LAYER,
            second: (control >> 8 & 0x3F) << LAYER,
        }
    }

    /// The pixel; `lets` tells whether the window lets the effects through, `alpha` is that of the
    /// 3D engine's pixel, and `object` that of a bitmap object.
    #[inline(always)]
    fn make(&self, top: u32, under: u32, lets: bool, alpha: u32, object: u32) -> u32 {
        let plain = top & WHITE;
        let meets = under & self.second != 0;
        let polygon = top & POLYGON == POLYGON;
        // Its own alpha goes before the effect. GBATEK is not sure of the windows, which are left
        // out of it here; that BLDCNT need not name BG0 first is a guess, as are the 32 steps.
        if polygon && alpha < 31 && meets {
            return blend_polygon(top, under, alpha);
        }
        if !lets {
            return plain;
        }
        if top & POLYGON != 0 && !polygon && meets {
            let (eva, evb) =
                if top & BITMAP != 0 { (object + 1, 15 - object) } else { (self.eva, self.evb) };
            return blend(top, under, eva, evb);
        }
        if top & self.first == 0 {
            return plain;
        }
        match self.effect {
            1 if meets && !polygon => blend(top, under, self.eva, self.evb),
            2 => lighter(top, self.evy),
            3 => darker(top, self.evy),
            _ => plain,
        }
    }
}

/// Whether an object of this priority shows before the pixel there is, if any. Between two of
/// one priority the lower number shows, which has been here before.
#[inline(always)]
fn goes_before(priority: u32, pixel: u32) -> bool {
    pixel & OPAQUE as u32 == 0 || priority < pixel >> object::PRIORITY & 3
}

/// Eight bytes in a row, the first lowest.
#[inline(always)]
fn row_of_8(view: &View, at: usize) -> u64 {
    view.read::<u32>(at) as u64 | (view.read::<u32>(at + 4) as u64) << 32
}

/// Lays the background in hand over the layers so far.
fn paint<const WINDOWS: bool, const UNDER: bool>(scratch: &mut Scratch, bg: usize) {
    let layer = &scratch.layer[MARGIN..MARGIN + WIDTH];
    for x in 0..WIDTH {
        let color = layer[x];
        let shows = color & OPAQUE != 0 && (!WINDOWS || scratch.masks[x] & 1 << bg != 0);
        let top = scratch.top[x];
        if UNDER {
            scratch.under[x] = if shows { top } else { scratch.under[x] };
        }
        let pixel = expand(color) | 1 << (LAYER + bg as u32);
        scratch.top[x] = if shows { pixel } else { top };
    }
}

/// The same for the objects of a priority.
fn paint_objects(scratch: &mut Scratch, priority: u32, windows: bool) {
    for x in 0..WIDTH {
        let pixel = scratch.objects[x];
        let shows = shows_object(pixel, priority) && (!windows || scratch.masks[x] & 1 << OBJ != 0);
        let top = scratch.top[x];
        scratch.under[x] = if shows { top } else { scratch.under[x] };
        scratch.top[x] = if shows { object_pixel(pixel) } else { top };
    }
}

/// Whether an object's pixel is there and has this priority.
#[inline(always)]
fn shows_object(pixel: u32, priority: u32) -> bool {
    let wanted = OPAQUE as u32 | priority << object::PRIORITY;
    pixel & (OPAQUE as u32 | 3 << object::PRIORITY) == wanted
}

/// An object's pixel as one of the layers'.
#[inline(always)]
fn object_pixel(pixel: u32) -> u32 {
    // How it blends goes up to SEMI and BITMAP.
    let blends = (pixel & (object::SEMI | object::BITMAP)) << 12;
    expand(pixel as u16) | 1 << (LAYER + OBJ as u32) | blends
}

enum Texels {
    /// 16 colours, from this entry of the standard palette on.
    Standard16(usize),
    /// The standard palette's object half.
    Standard256,
    /// 256 colours, from this byte of the extended palette on.
    Extended(usize),
    /// The colours themselves.
    Direct,
}

/// An object's picture.
struct Picture<'a> {
    view: View<'a>,
    palette: &'a [u8; 0x400],
    extended: View<'a>,
    texels: Texels,
    at: usize,
    /// Bytes from a row of tiles, or of pixels in a bitmap, to the next.
    stride: usize,
}

impl Picture<'_> {
    /// The colour with `OPAQUE`, or 0 where it is clear.
    #[inline(always)]
    fn pixel(&self, x: usize, y: usize) -> u16 {
        match self.texels {
            Texels::Standard16(_) => {
                let at = self.at + y / 8 * self.stride + x / 8 * 32 + y % 8 * 4 + x % 8 / 2;
                let byte = self.view.read::<u8>(at);
                self.color((byte >> (x % 2 * 4) & 15) as usize)
            }
            Texels::Direct => self.direct(self.at + y * self.stride + x * 2),
            _ => {
                let at = self.at + y / 8 * self.stride + x / 8 * 64 + y % 8 * 8 + x % 8;
                self.color(self.view.read::<u8>(at) as usize)
            }
        }
    }

    /// A row of it.
    fn row(&self, y: usize, out: &mut [u16]) {
        let row = self.at + y / 8 * self.stride;
        match self.texels {
            Texels::Standard16(_) => {
                for (n, out) in out.chunks_exact_mut(8).enumerate() {
                    let bits = self.view.read::<u32>(row + n * 32 + y % 8 * 4);
                    if bits != 0 {
                        for (n, out) in out.iter_mut().enumerate() {
                            *out = self.color((bits >> (n * 4) & 15) as usize);
                        }
                    }
                }
            }
            Texels::Direct => {
                for (x, out) in out.iter_mut().enumerate() {
                    *out = self.direct(self.at + y * self.stride + x * 2);
                }
            }
            _ => {
                for (n, out) in out.chunks_exact_mut(8).enumerate() {
                    let bits = row_of_8(&self.view, row + n * 64 + y % 8 * 8);
                    if bits != 0 {
                        for (n, out) in out.iter_mut().enumerate() {
                            *out = self.color((bits >> (n * 8) & 0xFF) as usize);
                        }
                    }
                }
            }
        }
    }

    #[inline(always)]
    fn direct(&self, at: usize) -> u16 {
        let color = self.view.read::<u16>(at);
        if color & OPAQUE != 0 { color } else { 0 }
    }

    #[inline(always)]
    fn color(&self, index: usize) -> u16 {
        visible(
            index,
            match self.texels {
                Texels::Standard16(from) => halfword(self.palette, (from + index) * 2),
                Texels::Extended(from) => self.extended.read(from + index * 2),
                _ => halfword(self.palette, (256 + index) * 2),
            },
        )
    }
}
