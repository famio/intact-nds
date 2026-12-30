//! The screens: their timing, what each shows, and the capture of it.

use intact_state::{snapshot, snapshot_enum};

use crate::mem::cloned;
use crate::fine::{Fine, REGS, last};
use crate::engine::{Drawing, Engine, Scratch, WHITE, expand, shrink};
use crate::raster::Polygons;
use crate::system::{ARM7, ARM9, Event, System, VIDEO_SIZE, irq};
use crate::vram::Vram;
use crate::{HEIGHT, WIDTH, dma};

/// Ticks a line takes: 355 dots of 6 cycles.
pub(crate) const LINE: u64 = 355 * 6 * 2;
/// Ticks between the display FIFO's calls for its next four words: eight dots.
const FIFO_PERIOD: u64 = 8 * 6 * 2;
/// The most of those calls that wait for a channel that is behind: more than a program can bring
/// about in hours.
const OWED: u32 = 1 << 30;
/// When a line's H-blank flag goes up for each CPU.
const HBLANK_9: u64 = 1606 * 2;
const HBLANK_7: u64 = 1613 * 2;
pub(crate) const LINES: u16 = 263;
/// The line in which the 3D engine begins on the next frame's picture.
const POLYGONS_BEGIN: u16 = 214;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Next {
    Line,
    HBlank9,
    HBlank7,
}
snapshot_enum!(Next {
    Line,
    HBlank9,
    HBlank7
});

pub struct Lcd {
    pub(crate) canvas: Canvas,
    /// Whether anybody looks at it. Where nobody does it stays as it is, and only what a capture
    /// takes to VRAM is drawn, which the game may read.
    pub(crate) watched: bool,
    pub line: u16,
    next_line: Option<u16>,
    /// When the line began.
    pub(crate) since: u64,
    next: Next,
    hblank: [bool; 2],
    /// DISPSTAT's writable bits: the interrupt enables and the line to match.
    control: [u16; 2],
    /// Frames finished since the start.
    pub frames: u64,
    pub(crate) scratch: Scratch,
    pub(crate) fifo: Fifo,
    /// Whether the frame in hand is captured.
    capturing: bool,
}
cloned!(Lcd {
    canvas, watched, line, next_line, since, next, hblank, control, frames, scratch, fifo,
    capturing,
});
snapshot!(Lcd {
    line: u16,
    next_line: Option<u16>,
    since: u64,
    next: Next,
    hblank: [bool; 2],
    control: [u16; 2],
    frames: u64,
    fifo: Fifo,
    capturing: bool,
} skip { canvas, watched, scratch });

/// What the lines of `Canvas::picture` were drawn from, those that need not be drawn again while
/// that stays the same.
#[derive(Default)]
pub(crate) struct Kept(Box<[Option<Source>]>);

/// All that a line of an engine's layers depends on, the memories by how often they changed.
#[derive(Clone, PartialEq)]
struct Source {
    engine: usize,
    state: Engine,
    changes: u64,
    /// The 3D engine's picture, by its number.
    polygons: Option<u64>,
}

impl Kept {
    pub(crate) fn new() -> Self {
        Self(vec![None; HEIGHT * 2].into())
    }
}

impl Clone for Kept {
    /// With nothing: the counts are the console's own.
    fn clone(&self) -> Self {
        Self::new()
    }

    fn clone_from(&mut self, _: &Self) {
        self.0.fill(None);
    }
}

/// The main memory display's FIFO, as the line of pixels that comes through it.
#[derive(Clone)]
pub struct Fifo {
    pub(crate) line: [u16; WIDTH],
    /// How many have come.
    at: usize,
    /// Words asked for and not here yet, and how many of them were for a line already shown.
    /// What the console does with a picture that comes late is not known; here those words are
    /// lost, and the rest stays in its place.
    due: u32,
    late: u32,
    /// Times the FIFO asked while the channel was still at the four words before.
    pub(crate) owed: u32,
    /// Whether a DMA channel was waiting to fill it as the frame began: one started later
    /// waits for the next. One that was on by then can be started again within the frame, line
    /// by line for example, and goes on at once; whether it does on the console is not known.
    filled: bool,
}
snapshot!(Fifo {
    line: [u16; WIDTH],
    at: usize,
    due: u32,
    late: u32,
    owed: u32,
    filled: bool,
});

impl Fifo {
    pub(crate) fn forget(&mut self) {
        (self.due, self.late, self.owed) = (0, 0, 0);
    }

    pub fn push(&mut self, word: u32) {
        self.due = self.due.saturating_sub(1);
        if self.late > 0 {
            self.late -= 1;
        } else if self.at < WIDTH {
            self.line[self.at] = word as u16;
            self.line[self.at + 1] = (word >> 16) as u16;
            self.at += 2;
        }
    }
}

/// The picture and all that is kept beside it from line to line. A painter's thread has it while
/// it draws.
#[derive(Default)]
pub(crate) struct Canvas {
    /// The upper screen, then the lower one, 6 bits a channel in a word's bytes, red lowest.
    pub picture: Box<[u32]>,
    pub kept: Kept,
    pub fine: Fine,
}
cloned!(Canvas { picture, kept, fine });

/// What the engines draw from.
#[derive(Clone, Copy)]
pub(crate) struct Memories<'a> {
    pub vram: &'a Vram,
    pub palette: &'a [u8; VIDEO_SIZE],
    pub oam: &'a [u8; VIDEO_SIZE],
}

/// How a line is drawn, but for the engines' registers.
#[derive(Clone, Copy)]
pub(crate) struct Line {
    pub line: usize,
    /// Which engines have power.
    pub on: [bool; 2],
    /// Whether the screens do.
    pub lit: bool,
    /// Whether engine A's screen is the upper one.
    pub upper_a: bool,
    /// Whether engine A's is captured.
    pub captured: bool,
}

impl Canvas {
    /// Takes a line over from another one that is not finer either.
    pub fn take_line(&mut self, other: &Self, line: usize) {
        if self.kept.0[line].is_some() && self.kept.0[line] == other.kept.0[line] {
            return;
        }
        let place = line * WIDTH..(line + 1) * WIDTH;
        self.picture[place.clone()].copy_from_slice(&other.picture[place]);
        self.kept.0[line].clone_from(&other.kept.0[line]);
    }

    /// Draws an engine's line, unless it is there already. Gives its layers, and how a finer
    /// picture is in them.
    pub fn draw(
        &mut self,
        (polygons, memories): (Polygons, Memories),
        scratch: &mut Scratch,
        at: &Line,
        engines: &[Engine; 2],
        engine: usize,
        fifo: &[u16; WIDTH],
    ) -> Option<([u32; WIDTH], [u32; REGS])> {
        let line = at.line;
        let captured = at.captured && engine == 0;
        let mode = engines[engine].display() >> 16 & 3;
        let screen = ((engine == 0) != at.upper_a) as usize;
        let from = screen * HEIGHT;
        let source = (mode == 1 && at.on[engine] && at.lit && !captured).then(|| Source {
            engine,
            state: engines[engine].clone(),
            changes: memories.vram.changes.engines[engine],
            polygons: if engine == 0 { polygons.shown() } else { None },
        });
        let kept = &mut self.kept.0[from + line];
        if source.is_some() && *kept == source {
            return None;
        }
        *kept = source;
        let mut layers = [0; WIDTH];
        // How a finer picture is in the layers, whether they show or are captured.
        let mut made = [0; REGS];
        let mut fine = self.fine.0.as_mut();
        if let Some(lines) = &mut fine {
            lines.regs[from + line] = [0; REGS];
        }
        let wanted = mode == 1 || captured && engines[0].captures_layers();
        if wanted && at.on[engine] {
            let half = engine * 0x400..(engine + 1) * 0x400;
            let drawing = Drawing {
                engine,
                state: &engines[engine],
                views: memories.vram.views(engine),
                palette: memories.palette[half.clone()].try_into().unwrap(),
                oam: memories.oam[half].try_into().unwrap(),
                polygons: polygons.line(line).filter(|_| engine == 0),
            };
            let scene = polygons.scene().filter(|_| drawing.has_polygons());
            let fine = fine.as_mut().filter(|lines| {
                scene.is_some()
                    || !drawing.has_polygons()
                        && lines.captures.any()
                        && drawing.may_have_captured()
            });
            if let Some(lines) = fine {
                let dots = &mut lines.made;
                let last = drawing.draw_fine(scratch, line, &mut layers, dots, &lines.captures);
                made = drawing.state.fine_regs(last);
                if last != 0 && mode == 1 && at.lit {
                    lines.dots[from + line] = **dots;
                    lines.regs[from + line] = made;
                    if last & last::LIVE != 0 {
                        lines.scenes[screen] = scene.cloned();
                    }
                }
            } else {
                drawing.draw(scratch, line, &mut layers);
            }
        }
        let out = &mut self.picture[(from + line) * WIDTH..][..WIDTH];
        match mode {
            1 => out.copy_from_slice(&layers),
            2 => match memories.vram.whole_bank(engines[0].display() as usize >> 18 & 3) {
                Some(bank) => {
                    let row = &bank[line * WIDTH * 2..][..WIDTH * 2];
                    let row: [u16; WIDTH] =
                        std::array::from_fn(|x| u16::from_le_bytes([row[x * 2], row[x * 2 + 1]]));
                    for (pixel, &color) in out.iter_mut().zip(&row) {
                        *pixel = expand(color);
                    }
                    if at.lit && let Some(lines) = &mut self.fine.0 {
                        let display = &engines[0];
                        lines.show_bank(from + line, display.display() as usize >> 18 & 3, &row);
                        if lines.regs[from + line][3] != 0 {
                            lines.regs[from + line][2] = display.fine_regs(0)[2];
                        }
                    }
                }
                None => out.fill(0),
            },
            3 => {
                for (pixel, &color) in out.iter_mut().zip(fifo) {
                    *pixel = expand(color);
                }
            }
            _ => out.fill(WHITE),
        }
        engines[engine].brighten(out);
        if !at.lit {
            out.fill(0);
        }
        Some((layers, made))
    }
}

impl Lcd {
    pub fn new() -> Self {
        Self {
            canvas: Canvas {
                picture: vec![0; WIDTH * HEIGHT * 2].into(),
                kept: Kept::new(),
                fine: Fine::default(),
            },
            watched: true,
            line: 0,
            next_line: None,
            since: 0,
            next: Next::HBlank9,
            hblank: [false; 2],
            control: [0; 2],
            frames: 0,
            scratch: Scratch::new(),
            fifo: Fifo { line: [0; WIDTH], at: 0, due: 0, late: 0, owed: 0, filled: false },
            capturing: false,
        }
    }

    /// The upper screen, then the lower one, 6 bits a channel in a word's bytes, red lowest.
    pub fn picture(&self) -> &[u32] {
        &self.canvas.picture
    }

    /// Whether a state left it as it can be at the tick `now`.
    pub(crate) fn sane(&self, now: u64) -> bool {
        // The line is up to nine bits, as a program may set any.
        self.line < 0x200
            && self.fifo.at <= WIDTH
            && self.fifo.at % 2 == 0
            && self.since <= now
            && now - self.since < 2 * LINE
            && self.frames < 1 << 48
            && self.fifo.owed <= OWED
    }

    fn matches(&self, cpu: usize) -> bool {
        let control = self.control[cpu];
        self.line == control >> 8 | (control & 0x80) << 1
    }
}

impl System {
    pub(crate) fn start_lcd(&mut self) {
        self.schedule(Event::Lcd as usize, HBLANK_9);
    }

    /// DISPSTAT, and VCOUNT above it.
    pub(crate) fn display_status(&self, cpu: usize) -> u32 {
        let lcd = &self.lcd;
        // The V-blank flag is already down in the last line.
        let vblank = (HEIGHT as u16..LINES - 1).contains(&lcd.line);
        let status = lcd.control[cpu]
            | vblank as u16
            | (lcd.hblank[cpu] as u16) << 1
            | (lcd.matches(cpu) as u16) << 2;
        status as u32 | (lcd.line as u32) << 16
    }

    pub(crate) fn set_display_status(&mut self, cpu: usize, value: u32, mask: u32) {
        crate::mem::merge16(&mut self.lcd.control[cpu], value, mask, 0xFFB8);
        if mask >> 16 != 0 {
            self.lcd.next_line = Some((value >> 16 & 0x1FF) as u16);
        }
    }

    pub(crate) fn lcd_event(&mut self, at: u64) {
        match self.lcd.next {
            Next::HBlank9 => {
                self.hblank(ARM9);
                for engine in &mut self.engines {
                    engine.check_line(self.lcd.line);
                }
                if self.lcd.line < HEIGHT as u16 {
                    self.draw_line();
                    self.trigger_dma(ARM9, dma::When::HBlank, at);
                }
                self.lcd.next = Next::HBlank7;
                self.schedule(Event::Lcd as usize, self.lcd.since + HBLANK_7);
            }
            Next::HBlank7 => {
                self.hblank(ARM7);
                self.lcd.next = Next::Line;
                self.schedule(Event::Lcd as usize, self.lcd.since + LINE);
            }
            Next::Line => {
                self.lcd.since += LINE;
                self.begin_line(at);
                self.lcd.next = Next::HBlank9;
                self.schedule(Event::Lcd as usize, self.lcd.since + HBLANK_9);
            }
        }
    }

    /// When the next of the events comes that the ARM9 could tell.
    pub(crate) fn lcd_acts(&self) -> u64 {
        if self.lcd.next == Next::HBlank7 && self.lcd.control[ARM7] & 1 << 4 == 0 {
            self.lcd.since + LINE
        } else {
            self.event_time(Event::Lcd as usize)
        }
    }

    fn hblank(&mut self, cpu: usize) {
        self.lcd.hblank[cpu] = true;
        if self.lcd.control[cpu] & 1 << 4 != 0 {
            self.raise(cpu, irq::HBLANK);
        }
    }

    fn begin_line(&mut self, at: u64) {
        let lcd = &mut self.lcd;
        lcd.hblank = [false; 2];
        lcd.line = match lcd.next_line.take() {
            Some(line) => line,
            None if lcd.line == LINES - 1 => 0,
            None => (lcd.line + 1) & 0x1FF,
        };
        let line = lcd.line;
        for cpu in [ARM9, ARM7] {
            if self.lcd.matches(cpu) && self.lcd.control[cpu] & 1 << 5 != 0 {
                self.raise(cpu, irq::VCOUNT);
            }
        }
        if line == HEIGHT as u16 {
            self.finish_painting();
            self.lcd.frames += 1;
            self.raster.forget();
            self.swap_buffers(at);
            for cpu in [ARM9, ARM7] {
                if self.lcd.control[cpu] & 1 << 3 != 0 {
                    self.raise(cpu, irq::VBLANK);
                }
                self.trigger_dma(cpu, dma::When::VBlank, at);
            }
        }
        for engine in &mut self.engines {
            engine.begin_line(line as usize);
        }
        if line == HEIGHT as u16 + 1 {
            // Not in the line before, with which a frame ends.
            self.begin_polygons();
        }
        if line == POLYGONS_BEGIN {
            self.draw_polygons();
        }
        if line == 0 {
            self.lcd.capturing = *self.engines[0].capture() >> 31 != 0;
            self.lcd.fifo.filled = self.dma_waiting(dma::When::DisplayFifo) != 0;
        } else if line == HEIGHT as u16 && self.lcd.capturing {
            self.lcd.capturing = false;
            *self.engines[0].capture() &= !(1 << 31);
        }
        self.lcd.fifo.at = 0;
        self.lcd.fifo.late = self.lcd.fifo.due;
        if line < HEIGHT as u16 && self.lcd.fifo.filled && self.fifo_shown() {
            self.fifo_event(at);
        }
        // As the GBA's video capture mode: two lines late, and off after the last.
        if (2..HEIGHT as u16 + 2).contains(&line) {
            self.trigger_dma(ARM9, dma::When::Display, at);
        } else if line == HEIGHT as u16 + 2 {
            self.stop_display_dma();
        }
    }

    /// Whether the display or the capture takes what the FIFO has.
    fn fifo_shown(&mut self) -> bool {
        let capture = *self.engines[0].capture();
        self.engines[0].display() >> 16 & 3 == 3
            || self.lcd.capturing && capture >> 29 & 3 != 0 && capture & 1 << 25 != 0
    }

    /// The FIFO has room for four words more.
    pub(crate) fn fifo_event(&mut self, at: u64) {
        let channels = self.dma_waiting(dma::When::DisplayFifo);
        let count = if channels != 0 { self.dma_count(channels) } else { 0 };
        let running = self.dma_running[ARM9] & channels != 0;
        // More than the four words there is room for can keep the channel from ever being done
        // in time: what it misses is not made up for, or its CPU would stand still for good.
        if count != 0 && !(running && count > 4) {
            self.lcd.fifo.due = self.lcd.fifo.due.saturating_add(count);
            if running {
                self.lcd.fifo.owed = (self.lcd.fifo.owed + 1).min(OWED);
            } else {
                self.trigger_dma(ARM9, dma::When::DisplayFifo, at);
            }
        }
        let next = at + FIFO_PERIOD;
        if next < self.lcd.since + WIDTH as u64 * 6 * 2 {
            self.schedule(Event::DisplayFifo as usize, next);
        }
    }

    fn draw_line(&mut self) {
        let capture = self.lcd.capturing.then(|| *self.engines[0].capture());
        let line = Line {
            line: self.lcd.line as usize,
            on: [self.power9(1), self.power9(9)],
            lit: self.power9(0),
            upper_a: self.power9(15),
            captured: capture.is_some(),
        };
        if capture.is_none() {
            if !self.lcd.watched || self.paint_line(&line) {
                return;
            }
        } else {
            self.finish_painting();
            self.draw_put_off();
        }
        let mut canvas = std::mem::take(&mut self.lcd.canvas);
        for engine in 0..2 {
            // The capture's source A is the layers together, whatever the screen shows.
            let capture = capture.filter(|_| engine == 0);
            if capture.is_none() && !self.lcd.watched {
                continue;
            }
            let memories = Memories { vram: &self.vram, palette: &self.palette, oam: &self.oam };
            let from = (self.raster.polygons(), memories);
            let scratch = &mut self.lcd.scratch;
            let drawn = canvas.draw(from, scratch, &line, &self.engines, engine, &self.lcd.fifo.line);
            if let (Some(control), Some((layers, made))) = (capture, drawn) {
                self.capture_line(&mut canvas.fine, control, &layers, made);
            }
        }
        self.lcd.canvas = canvas;
    }

    /// Writes the line's captured pixels to VRAM.
    fn capture_line(
        &mut self,
        fine: &mut Fine,
        control: u32,
        layers: &[u32; WIDTH],
        made: [u32; REGS],
    ) {
        let line = self.lcd.line as usize;
        let (width, height) =
            [(128, 128), (256, 64), (256, 128), (256, 192)][control as usize >> 20 & 3];
        if line >= height {
            return;
        }
        let display = self.engines[0].display() as usize;
        let a: [u16; WIDTH] = if control & 1 << 24 == 0 {
            layers.map(|color| shrink(color) | 0x8000)
        } else if let Some(polygons) = self.raster.polygons().line(line) {
            // The 3D engine's picture alone.
            polygons.map(|pixel| shrink(pixel) | ((pixel >> 24 != 0) as u16) << 15)
        } else {
            [0; WIDTH]
        };
        let b = if control & 1 << 25 != 0 {
            self.lcd.fifo.line
        } else {
            // The reader is the bank display's, so its rows are taken to be a screen wide
            // whatever the capture's are; there it has no offset.
            let offset = if display >> 16 & 3 == 2 { 0 } else { control as usize >> 26 & 3 };
            let row = offset * 0x8000 + line * WIDTH * 2;
            let bank = self.vram.whole_bank(display >> 18 & 3);
            std::array::from_fn(|x| {
                let at = row + x * 2 & 0x1_FFFF;
                bank.map_or(0, |bank| u16::from_le_bytes([bank[at], bank[at + 1]]))
            })
        };
        let factor = |at: u32| (control >> at & 31).min(16);
        let (eva, evb) = (factor(0), factor(8));
        let mixed = |a: u16, b: u16| {
            let (eva, evb) = (eva * (a >> 15) as u32, evb * (b >> 15) as u32);
            let channel = |shift: u32| {
                let [a, b] = [a, b].map(|color| color as u32 >> shift & 31);
                ((a * eva + b * evb) / 16).min(31) << shift
            };
            let there = (eva > 0 || evb > 0) as u32;
            (channel(0) | channel(5) | channel(10) | there << 15) as u16
        };
        let to = (control as usize >> 18 & 3) * 0x8000 + line * width * 2;
        let number = control as usize >> 16 & 3;
        let Some(bank) = self.vram.whole_bank_mut(number, to, width * 2) else {
            return;
        };
        if let Some(lines) = &mut fine.0 {
            // Only what is source A's as it is can be told.
            let scene = self.raster.polygons().scene().filter(|_| width == WIDTH && control >> 29 & 3 == 0);
            let layers = (control & 1 << 24 == 0).then_some((layers, made));
            lines.capture(number * 0x2_0000 + (to & 0x1_FFFF), (line, height), &a, scene, layers);
        }
        for x in 0..width {
            let color = match control >> 29 & 3 {
                0 => a[x],
                1 => b[x],
                _ => mixed(a[x], b[x]),
            };
            let at = to + x * 2 & 0x1_FFFF;
            bank[at..at + 2].copy_from_slice(&color.to_le_bytes());
        }
    }
}
