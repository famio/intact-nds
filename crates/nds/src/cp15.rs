//! The ARM946E-S's system coprocessor: the TCMs' places, the protection regions as far as they
//! say what is cached, and the caches.
//!
//! The caches only take time: they hold which lines they have, not the lines' bytes, so memory
//! is always up to date. No program is known that relies on seeing old data in one. The regions'
//! access rights aren't checked either.

use intact_state::snapshot;

/// What can be done with memory at an address.
pub const CODE_CACHED: u8 = 1 << 0;
pub const DATA_CACHED: u8 = 1 << 1;
pub const BUFFERED: u8 = 1 << 2;

const CONTROL_PROTECT: u32 = 1 << 0;
const CONTROL_DATA_CACHE: u32 = 1 << 2;
const CONTROL_CODE_CACHE: u32 = 1 << 12;
const CONTROL_HIGH_VECTORS: u32 = 1 << 13;
const CONTROL_ROUND_ROBIN: u32 = 1 << 14;
const CONTROL_OLD_LOADS: u32 = 1 << 15;
const CONTROL_DTCM: u32 = 1 << 16;
const CONTROL_DTCM_LOAD: u32 = 1 << 17;
const CONTROL_ITCM: u32 = 1 << 18;
const CONTROL_ITCM_LOAD: u32 = 1 << 19;
/// The control register's bits that can be written, and those always set.
const CONTROL_WRITABLE: u32 = 0x000F_F085;
const CONTROL_SET: u32 = 0x78;

const VALID: u32 = 1;
const DIRTY: u32 = 2;

/// A 4-way cache of `SETS` times four 32-byte lines: the address of each, with flags below.
#[derive(Clone, Debug)]
pub struct Cache<const SETS: usize> {
    lines: [[u32; 4]; SETS],
    /// The way to replace next, in turn, and the state of the pseudo-random choice.
    turn: [u8; SETS],
    random: u32,
    round_robin: bool,
    /// The ways below this one are locked.
    locked: u8,
    /// Lines of main memory that are there and may be cached as things stand, each where `place`
    /// says, for `knows`; and those that a write has changed besides, for `changed`. `nothing`
    /// where there is none.
    known: [u32; KNOWN],
    written: [u32; KNOWN],
}

/// Enough for lines that are used together to seldom share a place.
const KNOWN: usize = 512;

#[inline(always)]
fn place(addr: u32) -> usize {
    addr as usize >> 5 & (KNOWN - 1)
}

/// A line that belongs elsewhere, so that no address that is looked for here is in it.
fn nothing(at: usize) -> u32 {
    !((at as u32) << 5)
}

type CodeCache = Cache<64>;
snapshot!(CodeCache {
    lines: [[u32; 4]; 64],
    turn: [u8; 64],
    random: u32,
    round_robin: bool,
    locked: u8,
} skip { known, written });
type DataCache = Cache<32>;
snapshot!(DataCache {
    lines: [[u32; 4]; 32],
    turn: [u8; 32],
    random: u32,
    round_robin: bool,
    locked: u8,
} skip { known, written });

impl<const SETS: usize> Cache<SETS> {
    fn new() -> Self {
        Self {
            lines: [[0; 4]; SETS],
            turn: [0; SETS],
            random: 1,
            round_robin: false,
            locked: 0,
            known: std::array::from_fn(nothing),
            written: std::array::from_fn(nothing),
        }
    }

    /// Has `knows` and `changed` found out again.
    fn forget(&mut self) {
        self.known = std::array::from_fn(nothing);
        self.written = std::array::from_fn(nothing);
    }

    /// The same for the line at `addr`, which is no longer there or no longer changed.
    fn forget_line(&mut self, addr: u32) {
        for lines in [&mut self.known, &mut self.written] {
            if lines[place(addr)] ^ addr < 32 {
                lines[place(addr)] = nothing(place(addr));
            }
        }
    }

    /// Whether `addr` is surely one of main memory whose line is there. It takes no look at
    /// whether it is in a TCM or may be cached: `has` is only asked where that holds.
    #[inline(always)]
    pub fn knows(&self, addr: u32) -> bool {
        self.known[place(addr)] ^ addr < 32
    }

    /// The same for a write, that its line has been changed before.
    #[inline(always)]
    pub fn changed(&self, addr: u32) -> bool {
        self.written[place(addr)] ^ addr < 32
    }

    #[inline(always)]
    fn find(&mut self, addr: u32) -> Option<&mut u32> {
        let set = addr as usize >> 5 & (SETS - 1);
        self.lines[set]
            .iter_mut()
            .find(|line| **line & !DIRTY == addr & !31 | VALID)
    }

    /// Asked for a fetch or a read of memory that may be cached.
    #[inline(always)]
    pub fn has(&mut self, addr: u32) -> bool {
        let there = self.find(addr).is_some();
        if there && addr >> 24 == 2 {
            self.known[place(addr)] = addr & !31;
        }
        there
    }

    /// For a write: whether the line is there, and marks it changed for a write-back.
    #[inline(always)]
    pub fn write(&mut self, addr: u32, back: bool) -> bool {
        match self.find(addr) {
            Some(line) => {
                if back {
                    *line |= DIRTY;
                    if addr >> 24 == 2 {
                        self.written[place(addr)] = addr & !31;
                    }
                }
                true
            }
            None => false,
        }
    }

    /// `fill` for a fetch or a read of memory that may be cached.
    #[inline(always)]
    pub fn miss(&mut self, addr: u32) -> bool {
        let written = self.fill(addr);
        if addr >> 24 == 2 {
            self.known[place(addr)] = addr & !31;
        }
        written
    }

    /// Takes the line at `addr` in; true when a changed one has to be written back for it.
    pub fn fill(&mut self, addr: u32) -> bool {
        let set = addr as usize >> 5 & (SETS - 1);
        let ways = &self.lines[set];
        let full = ways.iter().fold(VALID, |all, way| all & way) != 0;
        let free = if full { None } else { (self.locked as usize..4).find(|&way| ways[way] & VALID == 0) };
        let way = free.unwrap_or_else(|| {
            let open = 4 - self.locked as u32;
            // The same without a division.
            let turned = |by: u32| if open == 4 { by & 3 } else { by % open };
            if self.round_robin {
                let turn = &mut self.turn[set];
                *turn = turn.wrapping_add(1);
                self.locked as usize + turned(*turn as u32) as usize
            } else {
                // Which way the real one picks is not known.
                self.random = self.random >> 1 ^ if self.random & 1 != 0 { 0xB8 } else { 0 };
                self.locked as usize + turned(self.random) as usize
            }
        });
        let old = std::mem::replace(&mut self.lines[set][way], addr & !31 | VALID);
        self.forget_line(old);
        old & (VALID | DIRTY) == VALID | DIRTY
    }

    fn drop_all(&mut self) {
        self.lines = [[0; 4]; SETS];
        self.forget();
    }

    fn drop_line(&mut self, addr: u32) {
        self.forget_line(addr);
        if let Some(line) = self.find(addr) {
            *line = 0;
        }
    }

    /// Writes a line back, true when it had to be.
    fn clean(&mut self, line: Option<(usize, usize)>, drop: bool) -> bool {
        let Some((set, way)) = line else {
            return false;
        };
        self.forget_line(self.lines[set][way]);
        let line = &mut self.lines[set][way];
        let dirty = *line & (VALID | DIRTY) == VALID | DIRTY;
        *line = if drop { 0 } else { *line & !DIRTY };
        dirty
    }

    fn place(&self, addr: u32) -> Option<(usize, usize)> {
        let set = addr as usize >> 5 & (SETS - 1);
        let way = self.lines[set]
            .iter()
            .position(|&line| line & !DIRTY == addr & !31 | VALID)?;
        Some((set, way))
    }
}

/// The TCM checks an access makes, worked out when a register changes.
#[derive(Clone, Copy, Debug, Default)]
pub struct Tcm {
    /// The ITCM answers below this; 0 while it is off.
    pub itcm_end: u32,
    /// The DTCM answers where `addr & dtcm_mask == dtcm_base`.
    pub dtcm_mask: u32,
    pub dtcm_base: u32,
}

/// 4 KB pages of the 16 MB around main memory, whose attributes are worked out ahead.
const PAGES: usize = 0x1000;

#[derive(Clone, Debug)]
pub struct Cp15 {
    pub control: u32,
    /// C2: the regions whose data, and code, is cached.
    cached: [u32; 2],
    /// C3.
    buffered: u32,
    /// C5: data and code.
    rights: [u32; 2],
    /// C6.
    regions: [u32; 8],
    /// C9,C0.
    lockdown: [u32; 2],
    /// C9,C1: DTCM and ITCM.
    tcm: [u32; 2],
    /// C13: the process, which only a debugger looks at.
    process: u32,
    pub reads: Tcm,
    pub writes: Tcm,
    main: Box<[u8; PAGES]>,
    pub bios: u8,
    pub code: CodeCache,
    pub data: DataCache,
    /// The line the last cached opcode came from.
    pub code_line: u32,
}
snapshot!(Cp15 {
    control: u32,
    cached: [u32; 2],
    buffered: u32,
    rights: [u32; 2],
    regions: [u32; 8],
    lockdown: [u32; 2],
    tcm: [u32; 2],
    process: u32,
    code: CodeCache,
    data: DataCache,
    code_line: u32,
} skip { reads, writes, main, bios });

/// What an MCR asks the rest of the ARM9 to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    None,
    Halt,
    DrainBuffer,
    /// A changed line goes out to memory.
    WriteBack,
    Unknown,
}

pub const NO_LINE: u32 = 1;

impl Cp15 {
    pub fn new() -> Self {
        let mut cp15 = Self {
            control: CONTROL_SET | CONTROL_HIGH_VECTORS,
            cached: [0; 2],
            buffered: 0,
            rights: [0; 2],
            regions: [0; 8],
            lockdown: [0; 2],
            tcm: [0; 2],
            process: 0,
            reads: Tcm::default(),
            writes: Tcm::default(),
            main: Box::new([0; PAGES]),
            bios: 0,
            code: Cache::new(),
            data: Cache::new(),
            code_line: NO_LINE,
        };
        cp15.update();
        cp15
    }

    /// Sets the registers the BIOS leaves for a cartridge.
    pub fn after_boot(&mut self) {
        self.control = 0x1_2078;
        self.tcm = [0x0080_000A, 0x20];
        self.update();
    }

    pub fn vectors(&self) -> u32 {
        if self.control & CONTROL_HIGH_VECTORS != 0 {
            0xFFFF_0000
        } else {
            0
        }
    }

    pub fn loads_switch(&self) -> bool {
        self.control & CONTROL_OLD_LOADS == 0
    }

    /// Whether a state left it as it can be.
    pub(crate) fn sane(&self) -> bool {
        self.code.locked.max(self.data.locked) < 4
    }

    /// Works out again what follows from the registers, after a state brought them.
    pub(crate) fn loaded(&mut self) {
        let line = self.code_line;
        self.update();
        self.code_line = line;
    }

    fn update(&mut self) {
        let size = |tcm: u32| 0x200u64 << (tcm >> 1 & 31);
        let itcm_end = size(self.tcm[1]).min(u32::MAX as u64) as u32;
        let dtcm_mask = (size(self.tcm[0]) as u32).wrapping_neg();
        let set = |on: bool, dtcm_on: bool| Tcm {
            itcm_end: if on { itcm_end } else { 0 },
            dtcm_mask: if dtcm_on { dtcm_mask } else { 0 },
            // With no mask, no address is this.
            dtcm_base: if dtcm_on {
                self.tcm[0] & 0xFFFF_F000 & dtcm_mask
            } else {
                1
            },
        };
        let itcm = self.control & CONTROL_ITCM != 0;
        let dtcm = self.control & CONTROL_DTCM != 0;
        self.writes = set(itcm, dtcm);
        self.reads = set(
            itcm && self.control & CONTROL_ITCM_LOAD == 0,
            dtcm && self.control & CONTROL_DTCM_LOAD == 0,
        );
        self.code.round_robin = self.control & CONTROL_ROUND_ROBIN != 0;
        self.data.round_robin = self.code.round_robin;
        self.code.forget();
        self.data.forget();
        for page in 0..PAGES {
            self.main[page] = self.work_out(0x0200_0000 | (page as u32) << 12);
        }
        self.bios = self.work_out(0xFFFF_0000);
        self.code_line = NO_LINE;
    }

    /// The attributes of the 4 KB at `addr`, from the highest region it is in.
    fn work_out(&self, addr: u32) -> u8 {
        if self.control & CONTROL_PROTECT == 0 {
            return 0;
        }
        let region = (0..8).rev().find(|&n| {
            let region = self.regions[n];
            let size = 2u64 << (region >> 1 & 31);
            let mask = (size as u32).wrapping_neg();
            region & 1 != 0 && (addr ^ region) & 0xFFFF_F000 & mask == 0
        });
        let Some(n) = region else {
            return 0;
        };
        let mut attributes = 0;
        if self.control & CONTROL_CODE_CACHE != 0 && self.cached[1] >> n & 1 != 0 {
            attributes |= CODE_CACHED;
        }
        if self.control & CONTROL_DATA_CACHE != 0 && self.cached[0] >> n & 1 != 0 {
            attributes |= DATA_CACHED;
        }
        if self.buffered >> n & 1 != 0 {
            attributes |= BUFFERED;
        }
        attributes
    }

    /// Of an address in main memory.
    #[inline(always)]
    pub fn main_attributes(&self, addr: u32) -> u8 {
        self.main[addr as usize >> 12 & (PAGES - 1)]
    }

    /// The register an MRC names: `None` for one that is not there.
    pub fn read(&self, op: u32) -> Option<u32> {
        let (n, m, second) = (op >> 16 & 15, op & 15, op >> 5 & 7);
        if op >> 21 & 7 != 0 {
            return None;
        }
        Some(match (n, m, second) {
            (0, 0, 1) => 0x0F0D_2112,
            (0, 0, 2) => 0x0014_0180,
            (0, 0, _) => 0x4105_9461,
            (1, 0, 0) => self.control,
            (2, 0, 0 | 1) => self.cached[second as usize],
            (3, 0, 0) => self.buffered,
            // The older form has two bits a region where the other has four.
            (5, 0, 0 | 1) => (0..8).fold(0, |all, region| {
                all | (self.rights[second as usize] >> (region * 4) & 3) << (region * 2)
            }),
            (5, 0, 2 | 3) => self.rights[second as usize - 2],
            (6, 0..=7, 0 | 1) => self.regions[m as usize],
            (9, 0, 0 | 1) => self.lockdown[second as usize],
            (9, 1, 0 | 1) => self.tcm[second as usize],
            (13, 0 | 1, 1) => self.process,
            _ => 0,
        })
    }

    pub fn write(&mut self, op: u32, value: u32) -> Request {
        let (n, m, second) = (op >> 16 & 15, op & 15, op >> 5 & 7);
        if op >> 21 & 7 != 0 {
            return Request::Unknown;
        }
        match (n, m, second) {
            (1, 0, 0) => self.control = value & CONTROL_WRITABLE | CONTROL_SET,
            (2, 0, 0 | 1) => self.cached[second as usize] = value & 0xFF,
            (3, 0, 0) => self.buffered = value & 0xFF,
            (5, 0, 0 | 1) => {
                self.rights[second as usize] = (0..8).fold(0, |all, region| {
                    all | (value >> (region * 2) & 3) << (region * 4)
                });
                return Request::None;
            }
            (5, 0, 2 | 3) => {
                self.rights[second as usize - 2] = value;
                return Request::None;
            }
            (6, 0..=7, 0 | 1) => self.regions[m as usize] = value & 0xFFFF_F03F,
            (7, _, _) => return self.cache_command(m, second, value),
            (9, 0, 0) => {
                self.lockdown[0] = value & 0x8000_0003;
                self.data.locked = (value & 3) as u8;
                return Request::None;
            }
            (9, 0, 1) => {
                self.lockdown[1] = value & 0x8000_0003;
                self.code.locked = (value & 3) as u8;
                return Request::None;
            }
            (9, 1, 0) => self.tcm[0] = value & 0xFFFF_F03E,
            // The ITCM stays at 0.
            (9, 1, 1) => self.tcm[1] = value & 0x3E,
            (13, 0 | 1, 1) => {
                self.process = value;
                return Request::None;
            }
            _ => return Request::None,
        }
        self.update();
        Request::None
    }

    fn cache_command(&mut self, m: u32, second: u32, value: u32) -> Request {
        // A set and way, for the commands that name a line so.
        let way = (value >> 30) as usize;
        let line = Some((value as usize >> 5 & 31, way));
        let written = match (m, second) {
            (0, 4) | (8, 2) => return Request::Halt,
            (10, 4) => return Request::DrainBuffer,
            (5, 0) => {
                self.code.drop_all();
                self.code_line = NO_LINE;
                false
            }
            (5, 1) => {
                self.code.drop_line(value);
                self.code_line = NO_LINE;
                false
            }
            (6, 0) => {
                self.data.drop_all();
                false
            }
            (6, 1) => {
                self.data.drop_line(value);
                false
            }
            (10, 1) => self.data.clean(self.data.place(value), false),
            (10, 2) => self.data.clean(line, false),
            (14, 1) => self.data.clean(self.data.place(value), true),
            (14, 2) => self.data.clean(line, true),
            (13, 1) => {
                self.code.fill(value);
                false
            }
            _ => false,
        };
        if written {
            Request::WriteBack
        } else {
            Request::None
        }
    }
}
