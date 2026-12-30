//! The geometry engine: the commands' FIFO, how long each command takes, and the lists of polygons
//! the rendering engine draws. What the commands do to matrices, lights and lists is in `shapes`.
//!
//! The commands are run when something asks how far the engine is, at the times they would have
//! been: each takes the cycles GBATEK lists, one after the other. What a command does counts from
//! when it starts, and is worked out by when something asks for it.

use std::collections::VecDeque;

use intact_state::{Layout, Reader, Snapshot, StateError, snapshot};

use crate::clip::Corner;
use crate::shapes::{Light, Matrix, Shapes};
use crate::system::{ARM9, Event, NEVER, System, irq};
use crate::dma;

/// Entries the FIFO and the pipe after it hold.
const FIFO: usize = 256;
const PIPE: usize = 4;
/// Words a DMA channel moves each time the FIFO is less than half full.
pub(crate) const BURST: u32 = 112;

pub(crate) const POLYGONS: usize = 2048;
pub(crate) const VERTICES: usize = 6144;

/// Bits of a polygon's attributes.
pub mod attribute {
    pub const BACK: u32 = 1 << 6;
    pub const FRONT: u32 = 1 << 7;
    /// Pixels that let light through leave their depth too.
    pub const SETS_DEPTH: u32 = 1 << 11;
    pub const PAST_FAR: u32 = 1 << 12;
    pub const FAR_DOTS: u32 = 1 << 13;
    pub const EQUAL: u32 = 1 << 14;
    pub const FOG: u32 = 1 << 15;
}

/// How many parameters a command takes, `None` where there is no such command.
const fn parameters(command: u8) -> Option<u32> {
    Some(match command {
        0x10 | 0x12..=0x14 => 1,
        0x11 | 0x15 => 0,
        0x16 | 0x18 => 16,
        0x17 | 0x19 => 12,
        0x1A => 9,
        0x1B | 0x1C => 3,
        0x20..=0x22 | 0x24..=0x2B => 1,
        0x23 => 2,
        0x30..=0x33 => 1,
        0x34 => 32,
        0x40 => 1,
        0x41 => 0,
        0x50 | 0x60 => 1,
        0x70 => 3,
        0x71 => 2,
        0x72 => 1,
        _ => return None,
    })
}

/// The cycles a command takes by GBATEK, and how many more in the mode that changes both the
/// position's and the direction's matrix. A normal takes one more for each light but the first.
const fn cycles(command: u8) -> (u8, u8) {
    match command {
        0x11 | 0x13 => (17, 0),
        0x12 | 0x14 => (36, 0),
        0x15 => (19, 0),
        0x16 => (34, 0),
        0x17 => (30, 0),
        0x18 => (35, 30),
        0x19 => (31, 30),
        0x1A => (28, 30),
        0x1B => (22, 0),
        0x1C => (22, 30),
        NORMAL => (9, 0),
        0x23 => (9, 0),
        0x24..=0x28 => (8, 0),
        0x30 | 0x31 => (4, 0),
        0x32 => (6, 0),
        0x34 => (32, 0),
        0x70 => (103, 0),
        0x71 => (9, 0),
        0x72 => (5, 0),
        _ => (1, 0),
    }
}

/// What is asked of a command for each of its words.
#[derive(Clone, Copy)]
struct Command {
    there: bool,
    parameters: u8,
    /// Those it has in the FIFO: one a parameter, and one without any.
    entries: u8,
    cycles: u8,
    both: u8,
    /// 1 for one of the tests, and for one of the stacks'.
    test: u8,
    stack: u8,
}

static COMMANDS: [Command; 256] = {
    let none = Command { there: false, parameters: 0, entries: 1, cycles: 1, both: 0, test: 0, stack: 0 };
    let mut all = [none; 256];
    let mut n = 0;
    while n < 256 {
        let command = n as u8;
        if let Some(count) = parameters(command) {
            let (cycles, both) = cycles(command);
            all[n] = Command {
                there: true,
                parameters: count as u8,
                entries: if count == 0 { 1 } else { count as u8 },
                cycles,
                both,
                test: matches!(command, 0x70..=0x72) as u8,
                stack: matches!(command, 0x11..=0x14) as u8,
            };
        }
        n += 1;
    }
    all
};

/// How many entries of the queue a command takes.
#[inline(always)]
pub(crate) fn entries(command: u8) -> usize {
    COMMANDS[command as usize].entries as usize
}

pub(crate) const PUSH: u8 = 0x11;
pub(crate) const POP: u8 = 0x12;
pub(crate) const STORE: u8 = 0x13;
pub(crate) const RESTORE: u8 = 0x14;
const NORMAL: u8 = 0x21;
const SWAP: u8 = 0x50;
/// Not the console's: the stacks' error flag is cleared, and DISP_1DOT_DEPTH is written.
pub(crate) const CLEAR_STACKS: u8 = 0xFE;
pub(crate) const DOT_DEPTH: u8 = 0xFF;

/// An instruction can put 16 words of 4 commands each behind a full FIFO.
const MOST: usize = FIFO + PIPE + 16 * 4;
/// Entries `Shapes` gets at a time.
const AT_ONCE: usize = 1024;

/// Commands and a parameter each: first those that `Shapes` has yet to run, of which the time has
/// been, and from `start` on those to come.
#[derive(Clone)]
struct Queue {
    entries: Box<Entries>,
    start: usize,
    end: usize,
}

/// Room for what comes before anybody looks whether `AT_ONCE` have been.
const ROOM: usize = 2048;

#[derive(Clone)]
struct Entries {
    commands: [u8; ROOM],
    parameters: [u32; ROOM],
}

impl Default for Queue {
    fn default() -> Self {
        let entries = Entries { commands: [0; ROOM], parameters: [0; ROOM] };
        Self { entries: entries.into(), start: 0, end: 0 }
    }
}

impl Queue {
    #[inline(always)]
    fn len(&self) -> usize {
        self.end - self.start
    }

    #[inline(always)]
    fn push(&mut self, command: u8, parameter: u32) {
        debug_assert!(self.end < ROOM);
        let at = self.end % ROOM;
        (self.entries.commands[at], self.entries.parameters[at]) = (command, parameter);
        self.end += 1;
    }

    /// Entry `n`, which there has to be.
    #[inline(always)]
    fn at(&self, n: usize) -> (u8, u32) {
        let at = (self.start + n) % ROOM;
        (self.entries.commands[at], self.entries.parameters[at])
    }

    #[inline(always)]
    fn drop_first(&mut self, count: usize) {
        self.start += count;
    }

    /// Puts one after those whose time has been.
    fn put_in(&mut self, command: u8, parameter: u32) {
        let (start, end) = (self.start, self.end);
        self.entries.commands.copy_within(start..end, start + 1);
        self.entries.parameters.copy_within(start..end, start + 1);
        (self.entries.commands[start], self.entries.parameters[start]) = (command, parameter);
        (self.start, self.end) = (start + 1, end + 1);
    }

    /// Those whose time has been.
    fn past(&self) -> (&[u8], &[u32]) {
        (&self.entries.commands[..self.start], &self.entries.parameters[..self.start])
    }

    /// Drops those.
    fn forget_past(&mut self) {
        let (start, end) = (self.start, self.end);
        self.entries.commands.copy_within(start..end, 0);
        self.entries.parameters.copy_within(start..end, 0);
        (self.start, self.end) = (0, end - start);
    }

    /// Takes those out for `Shapes`, in `used` if there is one.
    fn take_run(&mut self, used: Option<Run>) -> Run {
        let mut run = used.unwrap_or_default();
        run.commands.clear();
        run.parameters.clear();
        let (commands, parameters) = self.past();
        run.commands.extend_from_slice(commands);
        run.parameters.extend_from_slice(parameters);
        self.forget_past();
        run
    }

    fn iter(&self) -> impl Iterator<Item = (u8, u32)> {
        (0..self.len()).map(|n| self.at(n))
    }
}

/// Commands for `Shapes`, with a parameter each.
#[derive(Default)]
pub(crate) struct Run {
    pub commands: Vec<u8>,
    pub parameters: Vec<u32>,
}

type Saved = VecDeque<(u8, u32)>;

impl Snapshot for Queue {
    fn layout(out: &mut String) {
        Saved::layout(out);
    }

    fn save_to(&self, out: &mut Vec<u8>) {
        self.iter().collect::<Saved>().save_to(out);
    }

    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        let mut entries = Saved::new();
        entries.load_from(r, from)?;
        if entries.len() > MOST {
            return Err(StateError::Corrupt);
        }
        *self = Self::default();
        entries.into_iter().for_each(|(command, parameter)| self.push(command, parameter));
        Ok(())
    }
}

/// A vertex on the screen.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vertex {
    pub x: i32,
    pub y: i32,
    /// The depth, 24 bits.
    pub z: u32,
    /// The other depth, once cut to 24 bits.
    pub w: u32,
    /// 6 bits a channel.
    pub color: [u8; 3],
    /// In sixteenths of a texel.
    pub texture: [i32; 2],
    /// How far past x and y it is, below 1, which the console leaves out: for a finer picture.
    pub past: [f32; 2],
}
snapshot!(Vertex {
    x: i32,
    y: i32,
    z: u32,
    w: u32,
    color: [u8; 3],
    texture: [i32; 2],
} skip { past });

/// The most corners a polygon has once it is clipped: each of the six planes can add one.
pub const CORNERS: usize = 10;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Polygon {
    pub vertices: [u16; CORNERS],
    pub corners: u8,
    pub attributes: u32,
    /// TEXIMAGE_PARAM and PLTT_BASE.
    pub texture: u32,
    pub palette: u32,
}
snapshot!(Polygon {
    vertices: [u16; CORNERS],
    corners: u8,
    attributes: u32,
    texture: u32,
    palette: u32,
});

impl Polygon {
    pub fn alpha(&self) -> u32 {
        self.attributes >> 16 & 31
    }

    /// Whether light can go through it, so that it is drawn after the others. That a texture
    /// with alpha is enough, whatever its texels and with textures off as well, is a guess.
    pub fn translucent(&self) -> bool {
        matches!(self.alpha(), 1..=30) || matches!(self.texture >> 26 & 7, 1 | 6)
    }
}

/// What a frame is drawn from.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct List {
    pub polygons: Vec<Polygon>,
    pub vertices: Vec<Vertex>,
    /// The parameter of the SWAP_BUFFERS before the first of them.
    pub mode: u32,
}
snapshot!(List {
    polygons: Vec<Polygon>,
    vertices: Vec<Vertex>,
    mode: u32,
});

impl List {
    /// Whether the translucent polygons are drawn in the order they came in.
    pub fn in_order(&self) -> bool {
        self.mode & 1 != 0
    }

    /// Whether w is the depth, and not z.
    pub fn by_w(&self) -> bool {
        self.mode & 2 != 0
    }

    pub(crate) fn sane(&self) -> bool {
        self.polygons.len() <= POLYGONS
            && self.vertices.len() <= VERTICES
            && self.vertices.iter().all(|v| {
                (0..=511).contains(&v.x) && (0..=255).contains(&v.y) && v.z >> 24 == 0 && (1..1 << 31).contains(&v.w)
            })
            && self.polygons.iter().all(|polygon| {
                let corners = polygon.corners as usize;
                (3..=CORNERS).contains(&corners)
                    && polygon.vertices[..corners]
                        .iter()
                        .all(|&n| (n as usize) < self.vertices.len())
            })
    }
}

/// How deep the matrices' stacks are filled. Of them only entries 0, or 0 to 30, are there by
/// rights: any other sets the error flag, but is one all the same.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Stacks {
    pub projection: u32,
    pub texture: u32,
    pub position: u32,
    pub error: bool,
}

impl Stacks {
    /// Does what a stack command does to them in matrix mode `mode`; the position's entry it is
    /// about.
    pub fn follow(&mut self, command: u8, mode: u32, parameter: u32) -> usize {
        let level = match (command, mode) {
            (PUSH, 0) => {
                self.error |= self.projection > 0;
                self.projection ^= 1;
                0
            }
            (PUSH, 3) => {
                self.error |= self.texture > 0;
                self.texture ^= 1;
                0
            }
            (POP, 0) => {
                self.projection ^= 1;
                self.error |= self.projection > 0;
                0
            }
            (POP, 3) => {
                self.texture ^= 1;
                self.error |= self.texture > 0;
                0
            }
            (_, 0 | 3) => 0,
            (PUSH, _) => {
                let level = self.position;
                self.position = level + 1 & 63;
                level
            }
            (POP, _) => {
                self.position = self.position.wrapping_sub(parameter) & 63;
                self.position
            }
            _ => parameter & 31,
        };
        self.error |= level > 30;
        level as usize & 31
    }

    pub fn clear(&mut self) {
        (self.error, self.projection, self.texture) = (false, 0, 0);
    }
}

#[derive(Clone)]
pub struct Geometry {
    /// The commands to come.
    queue: Queue,
    /// The packed commands whose parameters GXFIFO has yet to get, the next lowest, and how
    /// many the next still takes.
    packed: u32,
    awaited: u32,
    /// When the command in hand is done.
    free_at: u64,
    /// A SWAP_BUFFERS waits for the V-blank.
    swapping: Option<u32>,
    /// How many tests and how many stack commands are in the queue, and whether the command in
    /// hand is one.
    tests: u32,
    stackings: u32,
    testing: bool,
    stacking: bool,
    /// GXSTAT's bits that hold.
    irq_mode: u32,
    /// Whether the ARM9 stands still for the queue to have room.
    pub(crate) stalled: bool,

    /// What the time of the commands to come hangs on, which `shapes` has too.
    mode: u32,
    next_attributes: u32,
    attributes: u32,
    stacks: Stacks,
    /// Whether the queue has a BOX_TEST for `shapes`, or a painter got one; and what the last
    /// before that found.
    tested: bool,
    box_result: bool,

    /// All else, brought up to date where it is asked for. Not here while a painter has it.
    pub(crate) shapes: Option<Box<Shapes>>,
    /// How many corners were given since the last swap, by the commands whose time has been.
    corners: u32,

    /// The list that is drawn.
    pub(crate) drawn: List,
    /// How often another list than the last came to be drawn.
    pub(crate) swaps: u64,
    /// How many entries have left the queue, and what `down_to` found last.
    gone: u64,
    ahead: Option<Ahead>,
}

/// Where the queue will be down to some place, and how things are then: the command there has
/// not begun. That stays so while the queue only grows and runs on as foreseen.
#[derive(Clone, Copy)]
struct Ahead {
    /// Entries that will have left before it.
    gone: u64,
    at: u64,
    mode: u32,
    attributes: u32,
    next_attributes: u32,
}

/// `Snapshot` for `Geometry` and its `Shapes` as one, whichever of them has a field.
macro_rules! together {
    ($geometry:ident, $shapes:ident: $($owner:ident $field:ident: $ty:ty = $($at:ident).+,)*) => {
        impl Snapshot for Geometry {
            fn layout(out: &mut String) {
                out.push_str("Geometry{");
                $(
                    out.push_str(concat!(stringify!($field), ":"));
                    <$ty>::layout(out);
                    out.push(',');
                )*
                out.push('}');
            }

            fn save_to(&self, out: &mut Vec<u8>) {
                if self.queue.start > 0 {
                    let mut settled = self.clone();
                    settled.settle();
                    return settled.save_to(out);
                }
                let $geometry = self;
                let $shapes = self.shapes.as_ref().expect("no painter has it");
                $(<$ty>::save_to(&$owner.$($at).+, out);)*
            }

            fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
                let Layout::Struct(fields) = from else { return Err(StateError::Incompatible) };
                let mut new = Self::new();
                let mut $shapes = new.shapes.take().unwrap();
                let $geometry = &mut new;
                for (name, written) in fields {
                    match name.as_str() {
                        $(stringify!($field) => <$ty>::load_from(&mut $owner.$($at).+, r, written)?,)*
                        _ => written.skip(r)?,
                    }
                }
                new.box_result = $shapes.box_result;
                $shapes.stand_as(new.mode, [new.next_attributes, new.attributes], new.stacks);
                new.shapes = Some($shapes);
                *self = new;
                Ok(())
            }
        }
    };
}

together! { geometry, shapes:
    geometry queue: Queue = queue,
    geometry packed: u32 = packed,
    geometry awaited: u32 = awaited,
    geometry free_at: u64 = free_at,
    geometry swapping: Option<u32> = swapping,
    geometry tests: u32 = tests,
    geometry stackings: u32 = stackings,
    geometry testing: bool = testing,
    geometry stacking: bool = stacking,
    geometry irq_mode: u32 = irq_mode,
    geometry stack_error: bool = stacks.error,
    geometry stalled: bool = stalled,
    shapes overflow: bool = overflow,
    geometry mode: u32 = mode,
    shapes projection: Matrix = projection,
    shapes position: Matrix = position,
    shapes direction: Matrix = direction,
    shapes texture: Matrix = texture,
    shapes projection_stack: Matrix = projection_stack,
    shapes texture_stack: Matrix = texture_stack,
    shapes position_stack: [Matrix; 32] = position_stack,
    shapes direction_stack: [Matrix; 32] = direction_stack,
    geometry projection_level: u32 = stacks.projection,
    geometry texture_level: u32 = stacks.texture,
    geometry position_level: u32 = stacks.position,
    shapes viewport: u32 = viewport,
    shapes lights: [Light; 4] = lights,
    shapes material: [u32; 2] = material,
    shapes shininess: [u32; 32] = shininess,
    geometry next_attributes: u32 = next_attributes,
    geometry attributes: u32 = attributes,
    shapes texture_control: u32 = texture_control,
    shapes palette_base: u32 = palette_base,
    shapes dot_depth: u32 = dot_depth,
    shapes color: [u8; 3] = color,
    shapes given: [i32; 2] = given,
    shapes coordinates: [i32; 2] = coordinates,
    shapes vertex: [i32; 3] = vertex,
    shapes primitive: u32 = primitive,
    shapes corners: [Corner; 4] = corners,
    shapes placed: [Option<u16>; 4] = placed,
    shapes held: u32 = held,
    shapes odd: bool = odd,
    shapes box_result: bool = box_result,
    shapes position_result: [i32; 4] = position_result,
    shapes vector_result: [i32; 3] = vector_result,
    shapes making: List = making,
    geometry drawn: List = drawn,
}

impl Geometry {
    pub fn new() -> Self {
        Self {
            queue: Queue::default(),
            packed: 0,
            awaited: 0,
            free_at: 0,
            swapping: None,
            tests: 0,
            stackings: 0,
            testing: false,
            stacking: false,
            irq_mode: 0,
            stalled: false,
            mode: 0,
            next_attributes: 0,
            attributes: 0,
            stacks: Stacks::default(),
            tested: false,
            box_result: false,
            shapes: Some(Box::new(Shapes::new())),
            corners: 0,
            drawn: List::default(),
            swaps: 0,
            gone: 0,
            ahead: None,
        }
    }

    /// Whether a state left it as it can be at the tick `now`.
    pub(crate) fn sane(&self, now: u64) -> bool {
        let known = |(command, _): (u8, u32)| parameters(command).is_some();
        let queued = |commands: std::ops::RangeInclusive<u8>| {
            self.queue.iter().filter(|(command, _)| commands.contains(command)).count() as u32
        };
        // The next packed command is one whose parameters are to come.
        let awaited = match parameters(self.packed as u8) {
            Some(count) if self.packed != 0 => (1..=count).contains(&self.awaited),
            _ => self.packed == 0 && self.awaited == 0,
        };
        self.queue.len() <= MOST
            && self.queue.iter().all(known)
            && awaited
            && self.free_at <= now + 2 * crate::lcd::LINE
            && self.tests == queued(0x70..=0x72)
            && self.stackings == queued(0x11..=0x14)
            && self.mode < 4
            && self.irq_mode < 4
            && self.stacks.projection < 2
            && self.stacks.texture < 2
            && self.stacks.position < 64
            && self.shapes.as_ref().is_some_and(|shapes| shapes.sane())
            && self.drawn.sane()
    }

    // The FIFO.

    #[inline(always)]
    fn push(&mut self, command: u8, parameter: u32) {
        self.queue.push(command, parameter);
        // For GXSTAT's flags.
        self.tests += COMMANDS[command as usize].test as u32;
        self.stackings += COMMANDS[command as usize].stack as u32;
    }

    /// Brings the engine up to the tick `now`, when a word comes to GXFIFO.
    #[inline(always)]
    fn feed(&mut self, now: u64, word: u32) {
        if self.free_at > now {
            self.unpack(word);
            return;
        }
        if self.is_due(now) {
            self.run(now);
        }
        self.begin_from(now);
        self.unpack(word);
        if self.is_due(now) {
            self.run(now);
        }
    }

    /// The same for `words` from one tick to the next, `apart` ticks each, until the queue has more
    /// than `most` entries. When it got the last, and how many are left.
    fn feed_all(&mut self, mut now: u64, apart: u64, words: &[[u8; 4]], most: usize) -> (u64, usize) {
        for (n, &word) in words.iter().enumerate() {
            now += apart;
            self.feed(now, u32::from_le_bytes(word));
            if self.queue.len() > most {
                return (now, words.len() - 1 - n);
            }
        }
        (now, 0)
    }

    /// Whether `run` has anything to do.
    #[inline(always)]
    fn is_due(&self, now: u64) -> bool {
        let there = self.queue.len();
        there != 0
            && self.free_at <= now
            && there >= COMMANDS[self.queue.at(0).0 as usize].entries as usize
            && self.swapping.is_none()
    }

    /// What is there for it to do by now it has begun.
    #[inline(always)]
    fn begin_from(&mut self, now: u64) {
        if self.free_at < now {
            self.free_at = now;
            self.ahead = None;
        }
    }

    /// A word to GXFIFO.
    #[inline(always)]
    fn unpack(&mut self, word: u32) {
        if self.packed == 0 {
            self.packed = word;
        } else {
            self.push(self.packed as u8, word);
            self.awaited -= 1;
            if self.awaited > 0 {
                return;
            }
            self.packed >>= 8;
        }
        while self.packed != 0 {
            let command = self.packed as u8;
            let Command { there, parameters, .. } = COMMANDS[command as usize];
            if parameters > 0 {
                self.awaited = parameters as u32;
                return;
            }
            if there {
                self.push(command, 0);
            }
            self.packed >>= 8;
        }
    }

    /// How many entries the FIFO has; the first ones are in the pipe.
    fn waiting(&self) -> usize {
        self.queue.len().saturating_sub(PIPE)
    }

    fn half_empty(&self) -> bool {
        self.waiting() < FIFO / 2
    }

    fn full(&self) -> bool {
        self.queue.len() > FIFO + PIPE
    }

    /// Whether what GXSTAT's interrupt is on for is so.
    fn calls(&self) -> bool {
        match self.irq_mode {
            1 => self.half_empty(),
            2 => self.waiting() == 0,
            _ => false,
        }
    }

    /// Ticks a command takes in this matrix mode and with these attributes.
    #[inline(always)]
    fn ticks(command: u8, mode: u32, attributes: u32) -> u64 {
        let known = &COMMANDS[command as usize];
        let mut cycles = known.cycles as u64;
        if mode == 2 {
            cycles += known.both as u64;
        }
        if command == NORMAL {
            cycles += (attributes & 15).count_ones().saturating_sub(1) as u64;
        }
        cycles * 2
    }

    /// Runs the commands that start by the tick `now`.
    fn run(&mut self, now: u64) {
        while self.swapping.is_none() && self.free_at <= now {
            if self.queue.len() == 0 {
                return;
            }
            let (command, first) = self.queue.at(0);
            let known = &COMMANDS[command as usize];
            let count = known.entries as usize;
            if self.queue.len() < count {
                return;
            }
            let ticks = Self::ticks(command, self.mode, self.attributes);
            self.free_at += ticks;
            self.testing = known.test != 0;
            self.stacking = known.stack != 0;
            self.gone += count as u64;
            // After too few parameters these are other commands' words.
            for n in 0..if self.tests + self.stackings > 0 { count } else { 0 } {
                let known = &COMMANDS[self.queue.at(n).0 as usize];
                self.tests -= known.test as u32;
                self.stackings -= known.stack as u32;
            }
            self.queue.drop_first(count);
            match command {
                0x10 => self.mode = first & 3,
                PUSH | POP | STORE | RESTORE => {
                    self.stacks.follow(command, self.mode, first);
                }
                0x23..=0x28 => self.corners = self.corners.wrapping_add(1),
                0x29 => self.next_attributes = first,
                0x40 => self.attributes = self.next_attributes,
                SWAP => self.swapping = Some(first & 3),
                0x70 => self.tested = true,
                _ => {}
            }
        }
    }

    /// The commands whose time has been, for whoever has `shapes`; in `used` if there is one.
    pub(crate) fn take_run(&mut self, used: Option<Run>) -> Run {
        self.queue.take_run(used)
    }

    /// Has `shapes`, which is here, run the commands whose time has been.
    pub(crate) fn settle(&mut self) -> &mut Shapes {
        let shapes = self.shapes.as_mut().expect("no painter has it");
        if self.queue.start > 0 {
            let (commands, parameters) = self.queue.past();
            shapes.run(commands, parameters);
            self.queue.forget_past();
        }
        (self.tested, self.box_result) = (false, shapes.box_result);
        debug_assert!(shapes.stands_as(self.mode, [self.next_attributes, self.attributes], self.stacks));
        shapes
    }

    /// When the queue will be down to `most` entries, by the commands in it; `None` when that
    /// takes a V-blank or words yet to come. The cycles of some hang on those before them, so
    /// this is only when to look again.
    fn down_to(&mut self, most: usize) -> Option<u64> {
        if self.swapping.is_some() {
            return None;
        }
        let now = Ahead {
            gone: self.gone,
            at: self.free_at,
            mode: self.mode,
            attributes: self.attributes,
            next_attributes: self.next_attributes,
        };
        let wanted = self.gone + self.queue.len().saturating_sub(most) as u64;
        // Only the farthest place is kept: a nearer one takes few steps to find.
        self.ahead = self.ahead.filter(|ahead| ahead.gone >= self.gone);
        let known = self.ahead.filter(|ahead| ahead.gone < wanted);
        let farthest = known.is_some() || self.ahead.is_none();
        let Ahead { gone, mut at, mut mode, mut attributes, mut next_attributes } = known.unwrap_or(now);
        let mut n = (gone - self.gone) as usize;
        while n < self.queue.len() {
            let ahead = Ahead { gone: self.gone + n as u64, at, mode, attributes, next_attributes };
            let (command, parameter) = self.queue.at(n);
            n += COMMANDS[command as usize].entries as usize;
            if n > self.queue.len() {
                return None;
            }
            if self.queue.len() - n <= most {
                if farthest {
                    self.ahead = Some(ahead);
                }
                return Some(at);
            }
            if command == SWAP {
                return None;
            }
            at += Self::ticks(command, mode, attributes);
            match command {
                0x10 => mode = parameter & 3,
                0x29 => next_attributes = parameter,
                0x40 => attributes = next_attributes,
                _ => {}
            }
        }
        None
    }

    fn busy(&self, now: u64) -> bool {
        self.queue.len() != 0 || self.swapping.is_some() || now < self.free_at
    }

    /// GXSTAT but for the box test's result.
    fn status(&self, now: u64) -> u32 {
        let running = now < self.free_at;
        let waiting = self.waiting().min(FIFO) as u32;
        (self.tests > 0 || self.testing && running) as u32
            | (self.stacks.position & 31) << 8
            | self.stacks.projection << 13
            | ((self.stackings > 0 || self.stacking && running) as u32) << 14
            | (self.stacks.error as u32) << 15
            | waiting << 16
            | (self.half_empty() as u32) << 25
            | ((waiting == 0) as u32) << 26
            | (self.busy(now) as u32) << 27
            | self.irq_mode << 30
    }

    /// The V-blank at the tick `at`: a swap that waits is made.
    fn swap(&mut self, at: u64) {
        if let Some(mode) = self.swapping.take() {
            self.settle();
            self.shapes.as_mut().unwrap().swap(mode, &mut self.drawn, &mut self.swaps);
            self.corners = 0;
            self.free_at = self.free_at.max(at) + 392 * 2;
            self.ahead = None;
        }
    }

}

impl System {
    /// Brings the geometry engine up to the tick `now`, and does what that calls for.
    fn run_geometry(&mut self, now: u64) {
        self.geometry.run(now);
        self.heed_geometry(now);
    }

    fn heed_geometry(&mut self, now: u64) {
        let geometry = &mut self.geometry;
        if geometry.stalled && !geometry.full() {
            geometry.stalled = false;
            self.now[ARM9] = self.now[ARM9].max(now);
        }
        // The interrupt is asked for as long as its cause lasts.
        if self.geometry.calls() && self.irq[ARM9].requested & irq::GEOMETRY == 0 {
            self.raise(ARM9, irq::GEOMETRY);
        }
        let fed = self.dma_waiting(dma::When::Geometry) != 0;
        if fed && self.geometry.half_empty() {
            self.trigger_dma(ARM9, dma::When::Geometry, now);
        }
        // Someone who waits for it has to be told in time.
        let geometry = &mut self.geometry;
        let half = PIPE + FIFO / 2 - 1;
        let next = [
            (geometry.stalled, PIPE + FIFO),
            (!geometry.half_empty() && (fed || geometry.irq_mode == 1), half),
            (geometry.irq_mode == 2 && geometry.waiting() > 0, PIPE),
        ]
        .map(|(on, most)| if on { geometry.down_to(most) } else { None });
        let next = next.into_iter().flatten().min().map_or(NEVER, |at| at.max(now + 1));
        if next != self.event_time(Event::Geometry as usize) {
            self.schedule(Event::Geometry as usize, next);
        }
    }

    pub(crate) fn geometry_event(&mut self, at: u64) {
        self.run_geometry(at);
    }

    /// The V-blank begins at the tick `at`.
    pub(crate) fn swap_buffers(&mut self, at: u64) {
        self.geometry.run(at);
        self.geometry.swap(at);
        self.run_geometry(at);
    }

    /// The interrupt's bit was cleared; while its cause lasts it comes back.
    pub(crate) fn recheck_geometry(&mut self) {
        if self.geometry.irq_mode != 0 {
            self.run_geometry(self.now[ARM9]);
        }
    }

    /// Whether the FIFO asks for more from a DMA channel.
    pub(crate) fn geometry_wants(&mut self) -> bool {
        self.geometry.run(self.now[ARM9]);
        self.geometry.half_empty()
    }

    /// A channel set to feed the FIFO was turned on, or has moved what it does at a time.
    pub(crate) fn feed_geometry(&mut self) {
        self.run_geometry(self.now[ARM9]);
    }

    /// The registers from 0x4000400 to 0x40006A3.
    pub(crate) fn geometry_read(&mut self, addr: u32) -> u32 {
        let now = self.now[ARM9];
        self.run_geometry(now);
        let geometry = &mut self.geometry;
        let at = (addr & 0x3F) as usize / 4;
        match addr & 0xFFF {
            0x600 => {
                let status = geometry.status(now);
                if geometry.tested {
                    self.shapes();
                }
                status | (self.geometry.box_result as u32) << 1
            }
            0x604 => {
                let list = &self.shapes().making;
                list.polygons.len() as u32 | (list.vertices.len() as u32) << 16
            }
            0x620..=0x62C => self.shapes().position_result[at & 3] as u32,
            0x630 | 0x634 => {
                let [x, y, z] = self.shapes().vector_result.map(|value| value as u32 & 0xFFFF);
                if addr & 4 == 0 { x | y << 16 } else { z }
            }
            0x640..=0x67C => self.shapes().clip_matrix().m[at] as u32,
            0x680..=0x6A0 => self.shapes().direction.m[at / 3 * 4 + at % 3] as u32,
            _ => 0,
        }
    }

    /// A word to GXFIFO.
    #[inline(always)]
    pub(crate) fn geometry_word(&mut self, value: u32) {
        let now = self.now[ARM9];
        self.geometry.feed(now, value);
        self.geometry_fed(now);
    }

    /// The next words of `count` from main memory at `from`, the first `apart` ticks from now and the
    /// others as far apart: as many as come before anything is to be heeded. How many those were.
    pub(crate) fn geometry_words(&mut self, from: usize, count: usize, apart: u64) -> usize {
        let waits = self.event_time(Event::Geometry as usize) != NEVER;
        let most = match self.geometry.irq_mode {
            _ if self.geometry.stalled => 0,
            0 => PIPE + FIFO,
            _ if waits => PIPE + FIFO,
            // The interrupt's cause lasts so long.
            1 if self.geometry_heeded() => PIPE + FIFO / 2 - 1,
            2 if self.geometry_heeded() => PIPE,
            _ => 0,
        };
        let words = &self.main[from..from + count * 4].as_chunks().0;
        let (now, left) = self.geometry.feed_all(self.now[ARM9], apart, words, most);
        self.now[ARM9] = now;
        self.geometry_fed(now);
        count - left
    }

    #[inline(always)]
    fn geometry_fed(&mut self, now: u64) {
        self.pass_if_many();
        let geometry = &mut self.geometry;
        let stalls = geometry.full() && !geometry.stalled;
        if stalls {
            geometry.stalled = true;
            self.stop = true;
        }
        // An event that is set already comes in time: more words only put off what it waits for.
        let waits = self.event_time(Event::Geometry as usize) != NEVER;
        if stalls || self.geometry.irq_mode != 0 && !waits && !self.geometry_heeded() {
            self.heed_geometry(now);
        }
    }

    /// Whether the interrupt's cause lasts and all that calls for has been done.
    #[inline(always)]
    fn geometry_heeded(&self) -> bool {
        self.geometry.calls()
            && !self.geometry.stalled
            && self.irq[ARM9].requested & irq::GEOMETRY != 0
            && self.dma_waiting(dma::When::Geometry) & !self.dma_running[ARM9] == 0
    }

    pub(crate) fn geometry_write(&mut self, addr: u32, value: u32, mask: u32) {
        let now = self.now[ARM9];
        let geometry = &mut self.geometry;
        match addr & 0xFFF {
            0x400..=0x43F => self.geometry_word(value),
            port @ 0x440..=0x5FF => {
                geometry.run(now);
                geometry.begin_from(now);
                let command = (port - 0x400 >> 2) as u8;
                if parameters(command).is_some() {
                    geometry.push(command, value);
                }
                geometry.run(now);
                self.geometry_fed(now);
            }
            0x600 => {
                geometry.run(now);
                if value & mask & 1 << 15 != 0 {
                    geometry.stacks.clear();
                    geometry.queue.put_in(CLEAR_STACKS, 0);
                }
                if mask >> 30 != 0 {
                    geometry.irq_mode = value >> 30;
                }
                self.pass_if_many();
                self.heed_geometry(now);
            }
            0x610 => {
                geometry.run(now);
                geometry.queue.put_in(DOT_DEPTH, value & 0x7FFF | (mask & 0x7FFF) << 16);
                self.pass_if_many();
            }
            _ => {}
        }
    }

    /// DISP3DCNT's bit for the lists having run out of room.
    pub(crate) fn geometry_overflow(&mut self) -> bool {
        self.geometry.run(self.now[ARM9]);
        if self.geometry.shapes.is_none() {
            // Those a painter has had room so far. It need not catch up as long as they would
            // with every corner still to come making the largest polygon.
            let [done, polygons, vertices] = Shapes::made_of(self.painted_shapes());
            let left = self.geometry.corners.wrapping_sub(done) as usize;
            if polygons as usize + left <= POLYGONS && vertices as usize + left * CORNERS <= VERTICES {
                return false;
            }
        }
        self.shapes().overflow
    }

    /// Its acknowledgement.
    pub(crate) fn acknowledge_overflow(&mut self) {
        if self.geometry_overflow() {
            self.shapes().overflow = false;
        }
    }

    /// The geometry engine's shapes, brought up to date.
    fn shapes(&mut self) -> &mut Shapes {
        if self.geometry.shapes.is_none() {
            self.return_shapes();
        }
        self.geometry.settle()
    }

    #[inline(always)]
    fn pass_if_many(&mut self) {
        if self.geometry.queue.start >= AT_ONCE {
            self.pass_commands();
        }
    }

    /// Has the shapes run the commands whose time has been, on the painter's thread where it has
    /// them.
    #[inline(never)]
    fn pass_commands(&mut self) {
        if self.geometry.shapes.is_none() {
            self.paint_shapes();
        } else {
            self.geometry.settle();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn when_the_queue_will_be_down() {
        let mut geometry = Geometry::new();
        // Translations take 22 cycles, and 30 more for both matrices: before the mode changes.
        geometry.mode = 2;
        geometry.free_at = 0;
        let mut add = |command, count| (0..count).for_each(|_| geometry.push(command, 0));
        add(0x1C, 3);
        add(0x10, 1);
        add(0x1C, 6);
        // The first starts at 0, the mode's at 52, and the next ones 1 and 22 after.
        assert_eq!(geometry.down_to(3), Some((52 + 1) * 2));
        assert_eq!(geometry.down_to(0), Some((52 + 1 + 22) * 2));
        // Normals take 9, and one more for each light but the first, until those go off.
        let mut geometry = Geometry::new();
        geometry.attributes = 15;
        geometry.free_at = 0;
        for command in [0x21, 0x29, 0x40, 0x21, 0x21, 0x21] {
            geometry.push(command, 0);
        }
        assert_eq!(geometry.down_to(0), Some((12 + 1 + 1 + 9 + 9) * 2));
    }

    #[test]
    fn states_that_cannot_be() {
        let spoilt = |spoil: fn(&mut Geometry)| {
            let mut geometry = Geometry::new();
            assert!(geometry.sane(0));
            spoil(&mut geometry);
            geometry.sane(0)
        };
        // More corners than a triangle has before its last.
        assert!(!spoilt(|geometry| geometry.shapes.as_mut().unwrap().hold(0, 3)));
        assert!(spoilt(|geometry| geometry.shapes.as_mut().unwrap().hold(1, 3)));
        // A test that is not in the queue.
        assert!(!spoilt(|geometry| geometry.tests = 1));
        assert!(!spoilt(|geometry| geometry.queue.push(0x11, 0)));
        assert!(spoilt(|geometry| geometry.push(0x11, 0)));
    }
}
