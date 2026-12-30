//! The drawing, on a thread of its own while the console goes on.
//!
//! What is drawn with goes there and comes back when the last line is done, before anybody can
//! look. All that is drawn from is sent in the order it changes in: the painter has copies of the
//! video memories, and each line comes after what was written before it. So what is drawn doesn't
//! depend on how fast either is.
//!
//! The geometry engine's sums are done there too, and the 3D picture is begun before it is due,
//! which counts only if nothing it is drawn from changes until then. At the end of a picture the
//! console draws engine B's last lines itself until it meets the thread.

use std::panic::resume_unwind;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::hint::spin_loop;
use std::time::{Duration, Instant};
use std::thread::{Builder, JoinHandle, available_parallelism};

use crate::{HEIGHT, WIDTH};
use crate::engine::{Engine, Scratch};
use crate::fine::Fine;
use crate::geometry::{List, Run};
use crate::lcd::{Canvas, Kept, Line, Memories};
use crate::raster::{Easel, Polygons, Registers};
use crate::shapes::Shapes;
use crate::system::{Ram, System, VIDEO_SIZE, ram};
use crate::vram::{Told, Update, Vram};

/// So many lines are sent at once: a thread that sleeps takes long to wake. Fewer are towards the
/// end, when the console is about to wait for them.
const LINES_AT_ONCE: usize = 16;
/// How long something is watched for before the thread sleeps: longer than orders are apart while a
/// picture is drawn, as to be woken takes longer than most of them do.
const WATCH: Duration = Duration::from_micros(200);

/// For how many pictures something isn't tried after it was in vain.
const DOUBT: u8 = 60;

static AT_FIRST: OnceLock<fn()> = OnceLock::new();

/// Has every thread that draws do that first. The console waits for them, so a host that puts its
/// threads in order can be told here that they are as urgent as the console's. Only the first call
/// counts.
pub fn begin_threads_with(first: fn()) {
    let _ = AT_FIRST.set(first);
}

enum Order {
    Vram(Update),
    Video(Box<[[u8; VIDEO_SIZE]; 2]>),
    Polygons(Registers),
    /// The same in advance.
    Early(Registers),
    /// Commands for the geometry engine's shapes.
    Shapes(Run),
    /// Those go back.
    Return,
    Line {
        line: Line,
        engines: [Engine; 2],
        /// The display FIFO's, for an engine that shows it.
        fifo: Option<Box<[u16; WIDTH]>>,
        /// Whether the console may draw engine B's instead.
        helped: bool,
    },
}

/// What orders were in once they are followed, for others to come: threads that allocate at once
/// wait for each other.
#[derive(Default)]
struct Emptied {
    runs: Vec<Run>,
    updates: Vec<Update>,
    videos: Vec<Box<[[u8; VIDEO_SIZE]; 2]>>,
}

impl Emptied {
    fn append(&mut self, more: &mut Self) {
        self.runs.append(&mut more.runs);
        self.updates.append(&mut more.updates);
        self.videos.append(&mut more.videos);
    }
}

/// What goes to the thread and comes back: what is the console's own, and the painter's.
struct Tools {
    canvas: Canvas,
    picture: Vec<u32>,
    easel: Easel,
    list: List,
    swaps: u64,
    shapes: Option<Box<Shapes>>,
    scratch: Scratch,
    vram: Vram,
    palette: Ram<VIDEO_SIZE>,
    oam: Ram<VIDEO_SIZE>,
}

impl Tools {
    fn new() -> Self {
        Self {
            canvas: Canvas::default(),
            picture: Vec::new(),
            easel: Easel::default(),
            list: List::default(),
            swaps: 0,
            shapes: None,
            scratch: Scratch::new(),
            vram: Vram::new(),
            palette: ram(),
            oam: ram(),
        }
    }

    /// Does what is ordered. Engine B's lines are left in `later` until the memories change, so
    /// that the console has some to help with.
    fn follow(
        &mut self,
        order: Order,
        later: &mut Vec<Order>,
        emptied: &mut Emptied,
        desk: &Desk,
        back: &Sender<Box<Shapes>>,
    ) {
        if matches!(order, Order::Vram(_) | Order::Video(_)) {
            self.draw_b(later, &desk.taken);
        }
        match order {
            Order::Vram(update) => {
                self.vram.update(&update);
                emptied.updates.push(update);
            }
            Order::Video(memories) => {
                [*self.palette, *self.oam] = *memories;
                emptied.videos.push(memories);
            }
            Order::Polygons(registers) => {
                let picture = &mut self.picture;
                self.easel.draw(picture, registers, &self.list, self.swaps, &self.vram, true);
            }
            Order::Early(registers) => {
                // There is one yet if the program has set the line back.
                if self.picture.is_empty() {
                    self.easel.begin(registers, &self.list, self.swaps, &self.vram);
                }
            }
            Order::Shapes(run) => {
                if let Some(shapes) = &mut self.shapes {
                    shapes.run(&run.commands, &run.parameters);
                    desk.made.store(shapes.made(), Relaxed);
                }
                emptied.runs.push(run);
            }
            Order::Return => {
                if let Some(shapes) = self.shapes.take() {
                    let _ = back.send(shapes);
                }
            }
            Order::Line { helped, .. } => {
                if !helped {
                    self.draw_b(later, &desk.taken);
                }
                self.draw(&order, 0);
                if helped {
                    later.push(order);
                } else {
                    self.draw(&order, 1);
                }
            }
        }
    }

    fn draw_b(&mut self, later: &mut Vec<Order>, taken: &Taken) {
        for order in later.drain(..) {
            if let Order::Line { line, .. } = &order
                && taken.take(line.line)
            {
                self.draw(&order, 1);
            }
        }
    }

    fn draw(&mut self, order: &Order, engine: usize) {
        let Order::Line { line, engines, fifo, .. } = order else { return };
        let memories = Memories { vram: &self.vram, palette: &self.palette, oam: &self.oam };
        let fifo = fifo.as_deref().unwrap_or(&[0; WIDTH]);
        let from = (Polygons { picture: &self.picture, easel: &self.easel }, memories);
        self.canvas.draw(from, &mut self.scratch, line, engines, engine, fifo);
    }
}

/// Engine B's lines of a picture that somebody draws, a bit each.
#[derive(Default)]
struct Taken([AtomicU64; HEIGHT / 64]);

impl Taken {
    /// Whether nobody had it before.
    fn take(&self, line: usize) -> bool {
        self.0[line / 64].fetch_or(1 << (line % 64), Relaxed) >> (line % 64) & 1 == 0
    }

    fn clear(&self) {
        self.0.iter().for_each(|lines| lines.store(0, Relaxed));
    }
}

/// What the console itself draws lines with while it waits.
struct Help {
    canvas: Canvas,
    easel: Easel,
    on: bool,
    /// The first line not ordered yet.
    next: usize,
    /// The lines ordered since the memories changed.
    lines: Vec<(Line, [Engine; 2])>,
}

impl Help {
    fn new() -> Self {
        let canvas = Canvas {
            picture: vec![0; WIDTH * HEIGHT * 2].into(),
            kept: Kept::new(),
            fine: Fine::default(),
        };
        Self { canvas, easel: Easel::default(), on: false, next: 0, lines: Vec::new() }
    }
}

/// The thread, which sleeps between pictures and ends when this is dropped.
struct Thread {
    desk: Arc<Desk>,
    /// Gives back what is drawn with at the end of a picture.
    done: Receiver<Box<Tools>>,
    /// And the geometry engine's shapes before, where they are asked for.
    shapes: Receiver<Box<Shapes>>,
    handle: Option<JoinHandle<()>>,
}

impl Thread {
    fn new() -> Option<Self> {
        let desk = Arc::<Desk>::default();
        let (give, done) = channel();
        let (back, shapes) = channel();
        let from = Arc::clone(&desk);
        let handle = Builder::new().spawn(move || from.work(&give, &back)).ok();
        handle.is_some().then_some(Self { desk, done, shapes, handle })
    }
}

impl Drop for Thread {
    fn drop(&mut self) {
        if let Ok(mut left) = self.desk.left.lock() {
            left.over = true;
        }
        self.desk.more.notify_one();
    }
}

/// Where orders are left for the thread.
#[derive(Default)]
struct Desk {
    left: Mutex<Left>,
    more: Condvar,
    /// Whether there is something in `left`, to be watched without its lock.
    there: AtomicBool,
    taken: Taken,
    /// `Shapes::made` of those the thread has.
    made: AtomicU64,
}

#[derive(Default)]
struct Left {
    /// What to draw the next picture with.
    tools: Option<Box<Tools>>,
    orders: Vec<Order>,
    emptied: Emptied,
    /// None come after these.
    all: bool,
    /// Whether the thread is to be woken.
    asleep: bool,
    /// Nor another picture.
    over: bool,
}

/// Looks for a while whether something is there, for when that is quicker than to be woken.
fn watch<T>(mut look: impl FnMut() -> Option<T>) -> Option<T> {
    let since = Instant::now();
    loop {
        let there = look();
        if there.is_some() || since.elapsed() > WATCH {
            return there;
        }
        spin_loop();
    }
}

impl Desk {
    fn leave(&self, orders: &mut Vec<Order>, emptied: &mut Emptied, all: bool) {
        // The thread is never lost with the lock in hand.
        let mut left = self.left.lock().unwrap();
        left.orders.append(orders);
        emptied.append(&mut left.emptied);
        left.all = all;
        self.there.store(true, Relaxed);
        let asleep = left.asleep;
        drop(left);
        if asleep {
            self.more.notify_one();
        }
    }

    /// Takes all there are into `orders`, which is empty, and gives `emptied` for them; whether they
    /// are the last. `soon` is whether they are likely to come soon.
    fn take(&self, orders: &mut Vec<Order>, emptied: &mut Emptied, soon: bool) -> bool {
        let none = |left: &mut Left| left.orders.is_empty() && !left.all && !left.over;
        if soon {
            watch(|| self.there.load(Relaxed).then_some(()));
        }
        let mut left = self.left.lock().unwrap();
        while none(&mut left) {
            left.asleep = true;
            left = self.more.wait(left).unwrap();
        }
        left.asleep = false;
        self.there.store(false, Relaxed);
        std::mem::swap(&mut left.orders, orders);
        left.emptied.append(emptied);
        std::mem::take(&mut left.all) || left.over
    }

    fn work(&self, give: &Sender<Box<Tools>>, back: &Sender<Box<Shapes>>) {
        begin_thread();
        let mut orders = Vec::new();
        let mut tools = None;
        let mut soon = false;
        let mut later = Vec::new();
        let mut emptied = Emptied::default();
        loop {
            let last = self.take(&mut orders, &mut emptied, soon);
            soon = !last;
            if tools.is_none() {
                tools = self.left.lock().unwrap().tools.take();
            }
            let Some(at_hand) = &mut tools else { return };
            for order in orders.drain(..) {
                at_hand.follow(order, &mut later, &mut emptied, self, back);
            }
            at_hand.draw_b(&mut later, &self.taken);
            if last && give.send(tools.take().unwrap()).is_err() {
                return;
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct Painter {
    thread: Option<Thread>,
    /// Whether the thread has what is drawn with: without it the console is not whole.
    pub running: bool,
    /// Orders not sent yet.
    next: Vec<Order>,
    emptied: Emptied,
    /// The last picture's, whose memories need only be told of what has changed since `told`.
    spare: Option<Box<Tools>>,
    told: Option<Told>,
    /// What a picture begun in advance is drawn from, and for how many the game is not trusted to
    /// leave that as it is.
    early: Option<(Registers, u64)>,
    doubt: u8,
    /// For how many pictures the console keeps the geometry engine's shapes, after the game wanted to
    /// know something of them in a V-blank: the thread gives them back only after the 3D picture.
    asked: u8,
    help: Option<Box<Help>>,
    /// All is to be drawn at once by the console itself.
    pub alone: bool,
}

impl Clone for Painter {
    fn clone(&self) -> Self {
        debug_assert!(!self.running);
        Self { alone: self.alone, ..Self::default() }
    }

    fn clone_from(&mut self, other: &Self) {
        debug_assert!(!self.running && !other.running);
        self.told = None;
        self.help = None;
        self.alone = other.alone;
    }
}

impl Painter {
    /// Takes over another console's thread and memory.
    pub fn inherit(&mut self, old: &mut Self) {
        debug_assert!(!old.running);
        *self = Self {
            thread: old.thread.take(),
            spare: old.spare.take(),
            alone: old.alone,
            asked: old.asked,
            ..Self::default()
        };
    }
}

/// How many cores there are.
pub(crate) fn cores() -> usize {
    static CORES: OnceLock<usize> = OnceLock::new();
    *CORES.get_or_init(|| available_parallelism().map_or(1, usize::from))
}

/// What a thread that draws does first.
pub(crate) fn begin_thread() {
    if let Some(first) = AT_FIRST.get() {
        first();
    }
}

impl System {
    /// Has the painter draw the 3D engine's picture, if there is one.
    pub(crate) fn paint_polygons(&mut self) -> bool {
        if !self.begin_painting() {
            return false;
        }
        let registers = self.raster.registers();
        if let Some(early) = self.painter.early.take()
            && early != (registers, self.vram.changes.textures)
        {
            self.painter.doubt = DOUBT;
        }
        self.order(Order::Polygons(registers), 1);
        true
    }

    /// The same in advance, if that is likely to be worth it.
    pub(crate) fn paint_early(&mut self) {
        self.painter.early = None;
        self.painter.doubt = self.painter.doubt.saturating_sub(1);
        if self.painter.doubt == 0 && self.begin_painting() {
            let registers = self.raster.registers();
            self.painter.early = Some((registers, self.vram.changes.textures));
            self.order(Order::Early(registers), 1);
        }
    }

    /// The same for the line of both engines.
    pub(crate) fn paint_line(&mut self, line: &Line) -> bool {
        if !self.begin_painting() {
            return false;
        }
        let shown = self.engines.iter().any(|engine| engine.display() >> 16 & 3 == 3);
        let fifo = shown.then(|| self.lcd.fifo.line.into());
        let enough = LINES_AT_ONCE.min((HEIGHT - line.line) / 2 + 1);
        let shown = self.engines[1].display() >> 16 & 3 == 3;
        // A finer picture is left to the thread, and all from a line on that comes again, as the
        // program can have it: `Taken` tells only one of each.
        let helped = self.painter.help.as_mut().is_some_and(|help| {
            if line.line < help.next {
                help.on = false;
                help.lines.clear();
            }
            help.next = line.line + 1;
            help.on && !shown
        });
        self.order(Order::Line { line: *line, engines: self.engines.clone(), fifo, helped }, enough);
        if helped && let Some(help) = &mut self.painter.help {
            help.lines.push((*line, self.engines.clone()));
        }
        true
    }

    /// Has the painter, which is at it and has the geometry engine's shapes, run the commands whose
    /// time has been.
    pub(crate) fn paint_shapes(&mut self) {
        let Painter { thread, next, emptied, .. } = &mut self.painter;
        next.push(Order::Shapes(self.geometry.take_run(emptied.runs.pop())));
        thread.as_ref().unwrap().desk.leave(next, emptied, false);
    }

    /// How far it is with them, as `Shapes::made` has it.
    pub(crate) fn painted_shapes(&self) -> u64 {
        self.painter.thread.as_ref().map_or(0, |thread| thread.desk.made.load(Relaxed))
    }

    /// Has the geometry engine's shapes back from the painter once it has run those, and goes on
    /// with the rest.
    pub(crate) fn return_shapes(&mut self) {
        // Later the 3D picture is done as a rule, or nearly.
        if self.lcd.line >= HEIGHT as u16 {
            self.painter.asked = DOUBT;
        }
        let Painter { thread, next, emptied, .. } = &mut self.painter;
        let thread = thread.as_ref().unwrap();
        let run = self.geometry.take_run(emptied.runs.pop());
        next.extend([Order::Shapes(run), Order::Return]);
        thread.desk.leave(next, emptied, false);
        let back = &thread.shapes;
        match watch(|| back.try_recv().ok()).or_else(|| back.recv().ok()) {
            Some(shapes) => self.geometry.shapes = Some(shapes),
            // It is lost, which that tells.
            None => self.finish_painting(),
        }
    }

    /// Adds an order after what has changed in memory, and sends all there are if those are `enough`.
    fn order(&mut self, order: Order, enough: usize) {
        self.tell();
        let Painter { thread, next, emptied, .. } = &mut self.painter;
        next.push(order);
        if next.len() >= enough && let Some(thread) = thread {
            thread.desk.leave(next, emptied, false);
        }
    }

    /// Orders the memories to be as they are now.
    fn tell(&mut self) {
        let Painter { next, told, help, emptied, .. } = &mut self.painter;
        if let Some(update) = self.vram.take_update(told, &mut emptied.updates) {
            next.push(Order::Vram(update));
            let memories = [*self.palette, *self.oam];
            let mut video = emptied.videos.pop().unwrap_or_else(|| memories.into());
            *video = memories;
            next.push(Order::Video(video));
            if let Some(help) = help {
                help.lines.clear();
            }
        }
    }

    /// Draws engine B's last lines until it meets the thread; which it has drawn.
    fn help(&mut self) -> Vec<(usize, usize)> {
        let Painter { thread: Some(thread), help: Some(help), .. } = &mut self.painter else {
            return Vec::new();
        };
        let memories = Memories { vram: &self.vram, palette: &self.palette, oam: &self.oam };
        let from = (Polygons { picture: &Vec::new(), easel: &help.easel }, memories);
        let mut drawn = Vec::new();
        while let Some((line, engines)) = help.lines.pop() {
            if !thread.desk.taken.take(line.line) {
                break;
            }
            help.canvas.draw(from, &mut self.lcd.scratch, &line, &engines, 1, &[0; WIDTH]);
            drawn.push((line.upper_a as usize, line.line));
        }
        help.lines.clear();
        drawn
    }

    /// Hands all that is drawn with to the thread, unless it has it already; whether it has.
    fn begin_painting(&mut self) -> bool {
        if self.painter.running {
            return true;
        }
        if self.painter.alone || cores() < 2 {
            return false;
        }
        if self.painter.thread.is_none() {
            self.painter.thread = Thread::new();
        }
        let Some(thread) = &self.painter.thread else {
            self.painter.alone = true;
            return false;
        };
        let mut tools = self.painter.spare.take().unwrap_or_else(|| {
            self.painter.told = None;
            Tools::new().into()
        });
        tools.canvas = std::mem::take(&mut self.lcd.canvas);
        tools.easel = std::mem::take(&mut self.raster.easel);
        tools.swaps = self.geometry.swaps;
        tools.picture = std::mem::take(&mut self.raster.picture);
        tools.list = std::mem::take(&mut self.geometry.drawn);
        thread.desk.taken.clear();
        let asked = self.painter.asked;
        self.painter.asked = asked.saturating_sub(1);
        tools.shapes = self.geometry.shapes.take_if(|shapes| asked == 0 && !shapes.overflow);
        if let Some(shapes) = &tools.shapes {
            thread.desk.made.store(shapes.made(), Relaxed);
        }
        let fine = tools.canvas.fine.0.is_some();
        let help = self.painter.help.get_or_insert_with(|| Help::new().into());
        (help.on, help.next) = (!fine, 0);
        thread.desk.left.lock().unwrap().tools = Some(tools);
        self.painter.running = true;
        true
    }

    /// Waits until everything ordered is drawn, and has all back.
    pub(crate) fn finish_painting(&mut self) {
        if !std::mem::take(&mut self.painter.running) {
            return;
        }
        self.tell();
        let Painter { thread, next, emptied, .. } = &mut self.painter;
        thread.as_ref().unwrap().desk.leave(next, emptied, true);
        let drawn = self.help();
        let Painter { thread: place, help, .. } = &mut self.painter;
        let thread = place.as_mut().unwrap();
        // It is at the last line, as a rule.
        let done = &thread.done;
        let Some(mut tools) = watch(|| done.try_recv().ok()).or_else(|| done.recv().ok()) else {
            let handle = thread.handle.take().unwrap();
            *place = None;
            resume_unwind(handle.join().unwrap_err());
        };
        if let Some(help) = help {
            for (screen, line) in drawn {
                tools.canvas.take_line(&help.canvas, screen * HEIGHT + line);
            }
        }
        self.lcd.canvas = std::mem::take(&mut tools.canvas);
        self.raster.easel = std::mem::take(&mut tools.easel);
        self.raster.picture = std::mem::take(&mut tools.picture);
        self.geometry.drawn = std::mem::take(&mut tools.list);
        if let Some(shapes) = tools.shapes.take() {
            self.geometry.shapes = Some(shapes);
        }
        self.painter.spare = Some(tools);
    }
}
