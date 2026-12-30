//! The sound: sixteen channels, the mixer and the two captures (GBATEK, "DS Sound").
//!
//! It runs behind the CPUs: up to now before each access of its registers, and by an event of
//! its own while something plays or records, since both read or write memory.

use intact_state::{snapshot, snapshot_enum};

use crate::mem::{Unit, merge};
use crate::system::{ARM7, Event, NEVER, System};
use crate::system::{MAIN_SIZE, WRAM7_SIZE, shared7};
use crate::vram::Vram;

/// Ticks in a step of the channels' timers, half the bus's clock.
const STEP: u64 = 4;
/// Steps from one sample for the speakers to the next, at about 32.7 kHz.
const SAMPLE: u64 = 512;
/// The most samples between two events while channels play, which is well under a block.
const PLAYING: u64 = 4;

const START: u32 = 1 << 31;
const HOLD: u32 = 1 << 15;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    #[default]
    Off,
    On,
    /// In the last sample of a one-shot sound: no longer busy, still heard.
    Last,
}
snapshot_enum!(State { Off, On, Last });

#[derive(Clone, Copy, Debug)]
struct Channel {
    control: u32,
    source: u32,
    timer: u16,
    /// The loop's start and the length after it, in words.
    start: u32,
    length: u32,

    state: State,
    /// Steps until the next sample.
    left: u32,
    /// Samples to go before the first one.
    delay: u8,
    /// The next sample, counted from the source; an ADPCM header counts as eight.
    at: u32,
    /// The level now, before the volume.
    level: i16,
    /// The four words read last, and the first one's number.
    block: [u32; 4],
    block_at: u32,
    /// ADPCM's value and table index, now and at the loop's start.
    value: i16,
    index: u8,
    loop_value: i16,
    loop_index: u8,
    noise: u16,
}
snapshot!(Channel {
    control: u32,
    source: u32,
    timer: u16,
    start: u32,
    length: u32,
    state: State,
    left: u32,
    delay: u8,
    at: u32,
    level: i16,
    block: [u32; 4],
    block_at: u32,
    value: i16,
    index: u8,
    loop_value: i16,
    loop_index: u8,
    noise: u16,
});

const NO_BLOCK: u32 = !0;

impl Default for Channel {
    fn default() -> Self {
        Self {
            control: 0,
            source: 0,
            timer: 0,
            start: 0,
            length: 0,
            state: State::Off,
            left: 0,
            delay: 0,
            at: 0,
            level: 0,
            block: [0; 4],
            block_at: NO_BLOCK,
            value: 0,
            index: 0,
            loop_value: 0,
            loop_index: 0,
            noise: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Capture {
    control: u8,
    target: u32,
    length: u16,
    left: u32,
    /// Bytes recorded since the buffer's start.
    at: u32,
    /// Where the buffer is, taken at each start.
    to: u32,
    block: [u32; 4],
}
snapshot!(Capture {
    control: u8,
    target: u32,
    length: u16,
    left: u32,
    at: u32,
    to: u32,
    block: [u32; 4],
});

#[derive(Clone, Debug)]
pub struct Sound {
    channels: [Channel; 16],
    captures: [Capture; 2],
    control: u16,
    bias: u16,
    /// Steps done.
    time: u64,
    /// The samples since they were last taken, left and right, from -1 to 1.
    pub(crate) out: Vec<[f32; 2]>,
    /// `due`, once found out since it last ran: that goes by nothing but what is above.
    pub(crate) due: Option<u64>,
}
snapshot!(Sound {
    channels: [Channel; 16],
    captures: [Capture; 2],
    control: u16,
    bias: u16,
    time: u64,
} skip { out, due });

/// The memory the channels and captures reach: the ARM7's.
struct Memory<'a> {
    main: &'a mut [u8],
    shared: &'a mut [u8],
    wram7: &'a mut [u8],
    vram: &'a mut Vram,
    wram_control: u8,
}

impl Memory<'_> {
    fn read(&self, addr: u32) -> u32 {
        let at = addr as usize;
        match addr >> 24 & 7 {
            2 => u32::get(self.main, at & (MAIN_SIZE - 1)),
            3 => match shared7(self.wram_control, addr) {
                Some(at) if addr & 0x80_0000 == 0 => u32::get(self.shared, at),
                _ => u32::get(self.wram7, at & (WRAM7_SIZE - 1)),
            },
            6 => self.vram.read7(addr),
            _ => 0,
        }
    }

    fn write(&mut self, addr: u32, value: u32) {
        let at = addr as usize;
        match addr >> 24 & 7 {
            2 => value.put(self.main, at & (MAIN_SIZE - 1)),
            3 => match shared7(self.wram_control, addr) {
                Some(at) if addr & 0x80_0000 == 0 => value.put(self.shared, at),
                _ => value.put(self.wram7, at & (WRAM7_SIZE - 1)),
            },
            6 => self.vram.write7(addr, value),
            _ => {}
        }
    }
}

/// ADPCM's steps, by the sum GBATEK gives for them.
/// 0 past the 89, where only a header can lead.
const STEPS: [u16; 128] = {
    let mut steps = [0; 128];
    let mut x = 0x0007_76D2u32;
    let mut n = 0;
    while n < 89 {
        steps[n] = (x >> 16) as u16;
        x += x / 10;
        n += 1;
    }
    // The sum is one short in two places, and past the end in the last.
    steps[3] = 0x000A;
    steps[4] = 0x000B;
    steps[88] = 0x7FFF;
    steps
};

/// One ADPCM value on: the new level and index.
fn decode(value: i16, index: u8, code: u32) -> (i16, u8) {
    let step = STEPS[index as usize] as i32;
    let mut change = step / 8;
    for (bit, part) in [(1, step / 4), (2, step / 2), (4, step)] {
        if code & bit != 0 {
            change += part;
        }
    }
    let value = if code & 8 == 0 {
        (value as i32 + change).min(0x7FFF)
    } else {
        (value as i32 - change).max(-0x7FFF)
    };
    let index = match code & 7 {
        0..=3 => index.saturating_sub(1).min(88),
        code => (index + 2 * (code as u8 - 3)).min(88),
    };
    (value as i16, index)
}

/// A 7-bit factor: 127 counts as 128.
fn factor(n: u32) -> i64 {
    let n = n & 0x7F;
    (n + (n == 127) as u32) as i64
}

/// Drops the `bits` lowest as the captures do: down, or up for a negative value whose dropped
/// part is a half or more.
fn round(value: i64, bits: u32) -> i64 {
    let up = value < 0 && value >> (bits - 1) & 1 != 0;
    (value >> bits) + up as i64
}

impl Channel {
    fn format(&self) -> u32 {
        self.control >> 29 & 3
    }

    fn left_or_one(&self) -> u32 {
        if self.state == State::Off { 1 } else { self.left }
    }

    fn period(&self) -> u32 {
        0x1_0000 - self.timer as u32
    }

    fn set_control(&mut self, value: u32, mask: u32) {
        let before = self.control;
        merge(&mut self.control, value, mask);
        self.control &= 0xFF7F_837F;
        if before & START == 0 && self.control & START != 0 {
            self.state = State::On;
            self.left = self.period();
            self.delay = if self.format() == 3 { 1 } else { 3 };
            self.at = 0;
            self.block_at = NO_BLOCK;
            self.noise = 0x7FFF;
            if self.control & HOLD == 0 {
                self.level = 0;
            }
        } else if before & START != 0 && self.control & START == 0 {
            self.state = State::Off;
        }
        if self.state == State::Off && self.control & HOLD == 0 {
            self.level = 0;
        }
    }

    /// Runs `steps` on, channel number `n`.
    #[inline(always)]
    fn run(&mut self, n: usize, steps: u32, memory: &Memory) {
        if self.state == State::Off {
        } else if steps < self.left {
            self.left -= steps;
        } else {
            self.run_on(n, steps, memory);
        }
    }

    fn run_on(&mut self, n: usize, mut steps: u32, memory: &Memory) {
        // Never to be heard, but still busy: a format the channel has not, or a sound too
        // short.
        let mute = if self.format() == 3 { n < 8 } else { self.start + self.length < 4 };
        if mute && self.state == State::On && self.delay == 0 && steps >= self.left {
            self.level = 0;
            let period = self.period();
            let past = steps - self.left;
            self.left = period - past % period;
            if self.format() == 3 {
                // As `next` counts them, for a format set later.
                self.at = self.at.wrapping_add(1 + past / period);
            }
            return;
        }
        while self.state != State::Off {
            if steps < self.left {
                self.left -= steps;
                return;
            }
            steps -= self.left;
            self.left = self.period();
            self.next(n, memory);
        }
    }

    /// How many steps it runs until it reads memory or ends, or fewer; `None` if it does neither.
    fn to_read(&self) -> Option<u64> {
        if self.state == State::Last {
            return Some(self.left as u64);
        }
        let words = self.start + self.length;
        if self.state != State::On || self.format() == 3 || words < 4 {
            return None;
        }
        let shift = [2, 1, 3][self.format() as usize];
        let samples = if self.at >> shift & !3 == self.block_at {
            let end = (self.block_at + 4 << shift).wrapping_sub(self.at);
            // There one that goes round reads anew, and one that doesn't is over.
            let ends = self.control >> 27 & 3 != 0;
            if ends { end.min((words << shift).saturating_sub(self.at)) } else { end }
        } else {
            0
        };
        let samples = samples + (self.delay as u32).saturating_sub(1);
        Some(self.left as u64 + samples as u64 * self.period() as u64)
    }

    /// Goes to the next sample.
    fn next(&mut self, n: usize, memory: &Memory) {
        if self.state == State::Last {
            self.state = State::Off;
            if self.control & HOLD == 0 {
                self.level = 0;
            }
            return;
        }
        if self.delay > 0 {
            self.delay -= 1;
            if self.delay > 0 {
                // What a sound before left goes after the first of them.
                self.level = 0;
                return;
            }
        }
        if self.format() == 3 {
            self.level = match n {
                8..=13 => {
                    let duty = self.control >> 24 & 7;
                    let high = duty != 7 && self.at & 7 >= 7 - duty;
                    if high { 0x7FFF } else { -0x7FFF }
                }
                14 | 15 => {
                    let carry = self.noise & 1 != 0;
                    self.noise >>= 1;
                    if carry {
                        self.noise ^= 0x6000;
                        -0x7FFF
                    } else {
                        0x7FFF
                    }
                }
                _ => 0,
            };
            self.at = self.at.wrapping_add(1);
            return;
        }

        let words = self.start + self.length;
        if words < 4 {
            // Hangs: busy, with nothing heard.
            self.level = 0;
            return;
        }
        // Samples in a word: 4, 2 or 8.
        let shift = [2, 1, 3][self.format() as usize];
        let end = words << shift;
        let repeat = self.control >> 27 & 3;
        if self.at >= end && repeat & 1 != 0 {
            self.at = self.start << shift;
            self.block_at = NO_BLOCK;
            self.value = self.loop_value;
            self.index = self.loop_index;
        }
        let word = self.word(self.at >> shift, memory);
        match self.format() {
            0 => self.level = ((word >> ((self.at & 3) * 8)) as u8 as i16) << 8,
            1 => self.level = (word >> ((self.at & 1) * 16)) as i16,
            _ => {
                if self.at == 0 {
                    self.value = word as i16;
                    self.index = (word >> 16 & 0x7F) as u8;
                }
                if self.at == self.start << shift {
                    self.loop_value = self.value;
                    self.loop_index = self.index;
                }
                if self.at >= 8 {
                    let code = word >> ((self.at & 7) * 4) & 0xF;
                    (self.value, self.index) = decode(self.value, self.index, code);
                    self.level = self.value;
                }
            }
        }
        self.at = self.at.wrapping_add(1);
        if self.at >= end && repeat == 2 {
            self.state = State::Last;
            self.control &= !START;
        }
    }

    fn word(&mut self, n: u32, memory: &Memory) -> u32 {
        if n & !3 != self.block_at {
            self.block_at = n & !3;
            let from = self.source.wrapping_add(self.block_at.wrapping_mul(4));
            for (n, word) in self.block.iter_mut().enumerate() {
                *word = memory.read(from.wrapping_add(n as u32 * 4) & 0x07FF_FFFF);
            }
        }
        self.block[n as usize & 3]
    }

    /// The level after the volume, with 11 bits of fraction.
    fn loud(&self) -> i64 {
        let divide = [0, 1, 2, 4][self.control as usize >> 8 & 3];
        ((self.level as i64) << 4 >> divide) * factor(self.control)
    }

    /// `loud` on each side, with 8 bits of fraction.
    fn pan(&self, loud: i64) -> [i64; 2] {
        let right = factor(self.control >> 16);
        [loud * (128 - right) >> 10, loud * right >> 10]
    }
}

impl Capture {
    fn busy(&self) -> bool {
        self.control & 0x80 != 0
    }

    /// Whether the channel after its own is added to that one.
    fn adds(&self) -> bool {
        self.control & 0x81 == 0x81
    }

    fn set_control(&mut self, value: u8, period: u32) {
        let before = self.busy();
        self.control = value & 0x8F;
        if self.busy() && !before {
            self.at = 0;
            self.to = self.target;
            self.left = period;
        }
    }

    /// How many samples it records until it writes to memory.
    fn to_write(&self) -> u32 {
        let size = if self.control & 8 != 0 { 1 } else { 2 };
        let at = self.at & !(size - 1);
        let end = self.length.max(1) as u32 * 4;
        ((16 - (at & 0xF)) / size).min(end.saturating_sub(at).div_ceil(size)).max(1)
    }

    /// Records one sample, 16 bits.
    fn record(&mut self, sample: u16, memory: &mut Memory) {
        let size = if self.control & 8 != 0 { 1 } else { 2 };
        // Changing the format on the way leaves no half behind.
        let at = self.at & !(size - 1);
        let word = &mut self.block[at as usize >> 2 & 3];
        let (value, mask) = if size == 1 {
            (sample as u32 & 0xFF, 0xFF)
        } else {
            (sample as u32, 0xFFFF)
        };
        let shift = (at & 3) * 8;
        merge(word, value << shift, mask << shift);
        self.at = at + size;
        let end = self.at >= self.length.max(1) as u32 * 4;
        if !end && self.at & 0xF != 0 {
            return;
        }
        let first = at & !0xF;
        for n in 0..(self.at - first) / 4 {
            let to = self.to.wrapping_add(first + n * 4) & 0x07FF_FFFF;
            memory.write(to, self.block[n as usize]);
        }
        if end {
            self.at = 0;
            self.to = self.target;
            if self.control & 4 != 0 {
                self.control &= !0x80;
            }
        }
    }
}

/// The most times at which the mixer is asked in a stretch that each channel runs by itself.
const AT_ONCE: usize = 16;

/// Both sides of the mixer, and of channels 1 and 3 on their own, with 8 bits of fraction.
type Mixed = ([i64; 2], [[i64; 2]; 2]);

/// What the channels give at one of those times.
#[derive(Clone, Copy, Default)]
struct Given {
    /// `loud` of channels 0 to 3, and whether they are on.
    first: [(i64, bool); 4],
    /// Both sides of the others.
    others: [i64; 2],
}

impl Sound {
    pub fn new() -> Self {
        Self {
            channels: Default::default(),
            captures: Default::default(),
            control: 0,
            bias: 0,
            time: 0,
            out: Vec::new(),
            due: None,
        }
    }

    /// Whether a state left it as it can be at the step `now`.
    pub(crate) fn sane(&self, now: u64) -> bool {
        // It is brought up to now with every frame at the least.
        let near = self.time <= now && now - self.time < SAMPLE * 0x1000;
        near && self.channels.iter().all(|c| {
            let words = c.length <= 0x3F_FFFF && c.start <= 0xFFFF;
            words && (1..=0x1_0000).contains(&c.left_or_one()) && c.index.max(c.loop_index) <= 0x7F
        }) && self.captures.iter().all(|c| !c.busy() || (1..=0x1_0000).contains(&c.left))
            && self.captures.iter().all(|c| c.at < 0x4_0000)
    }

    /// Samples between two events, if there are to be any.
    fn pace(&self) -> Option<u64> {
        if self.captures.iter().any(Capture::busy) {
            Some(1)
        } else if self.channels.iter().any(|c| c.state != State::Off) {
            Some(PLAYING)
        } else {
            None
        }
    }

    /// The step from which on an event has anything to do: something has been recorded that is to
    /// be in memory, or it is time for a channel to read on there or to end.
    fn due(&self) -> u64 {
        let read = self.channels.iter().filter_map(Channel::to_read).min().unwrap_or(NEVER);
        let read = self.time.saturating_add(read);
        (0..2).filter(|&n| self.captures[n].busy()).map(|n| self.written(n)).fold(read, u64::min)
    }

    fn known_due(&mut self) -> u64 {
        let due = self.due.unwrap_or_else(|| self.due());
        self.due = Some(due);
        due
    }

    /// The step at which capture `n`, which is busy, next writes to memory.
    fn written(&self, n: usize) -> u64 {
        let Capture { left, .. } = self.captures[n];
        let period = self.channels[n * 2 + 1].period() as u64;
        self.time + left as u64 + (self.captures[n].to_write() as u64 - 1) * period
    }

    fn read(&self, addr: u32) -> u32 {
        let at = addr & 0xFC;
        match addr >> 8 & 1 {
            0 if at & 0xF == 0 => self.channels[at as usize >> 4].control,
            0 => 0,
            _ => match at {
                0x00 => self.control as u32,
                0x04 => self.bias as u32,
                0x08 => self.captures[0].control as u32 | (self.captures[1].control as u32) << 8,
                0x10 | 0x18 => self.captures[at as usize >> 3 & 1].target,
                _ => 0,
            },
        }
    }

    pub(crate) fn write(&mut self, addr: u32, value: u32, mask: u32) {
        let at = addr & 0xFC;
        if addr & 0x100 == 0 {
            let channel = &mut self.channels[at as usize >> 4];
            match at & 0xF {
                0 => channel.set_control(value, mask),
                4 => merge(&mut channel.source, value & 0x07FF_FFFC, mask),
                8 => {
                    let mut both = channel.timer as u32 | channel.start << 16;
                    merge(&mut both, value, mask);
                    channel.timer = both as u16;
                    channel.start = both >> 16;
                }
                _ => merge(&mut channel.length, value & 0x3F_FFFF, mask),
            }
            return;
        }
        match at {
            0x00 => crate::mem::merge16(&mut self.control, value, mask, 0xBF7F),
            0x04 => crate::mem::merge16(&mut self.bias, value, mask, 0x3FF),
            0x08 => {
                for (n, capture) in self.captures.iter_mut().enumerate() {
                    if mask >> (n * 8) & 0xFF != 0 {
                        let period = self.channels[n * 2 + 1].period();
                        capture.set_control((value >> (n * 8)) as u8, period);
                    }
                }
            }
            0x10 | 0x18 => {
                let capture = &mut self.captures[at as usize >> 3 & 1];
                merge(&mut capture.target, value & 0x07FF_FFFC, mask);
            }
            0x14 | 0x1C => {
                let capture = &mut self.captures[at as usize >> 3 & 1];
                crate::mem::merge16(&mut capture.length, value, mask, 0xFFFF);
            }
            _ => {}
        }
    }

    /// Runs up to `until`, in steps.
    fn run(&mut self, until: u64, memory: &mut Memory, heard: bool) {
        self.due = None;
        let heard = heard && self.control & 1 << 15 != 0;
        while self.time < until {
            self.run_stretch(until, memory, heard);
        }
    }

    /// Runs up to `until` or to where a capture writes to memory, or for `AT_ONCE` times to mix: what
    /// a channel does is no matter of any other's then, so each runs on by itself.
    fn run_stretch(&mut self, until: u64, memory: &mut Memory, heard: bool) {
        let periods = [1, 3].map(|n| self.channels[n].period());
        let busy = self.captures.each_ref().map(Capture::busy);
        let mut records = [0, 1].map(|n| if busy[n] { self.time + self.captures[n].left as u64 } else { NEVER });
        let until = (0..2).filter(|&n| busy[n]).map(|n| self.written(n)).fold(until, u64::min);

        // The steps from one time to the next, and whether a sample for the speakers ends there.
        let mut times = [(0, false); AT_ONCE];
        let mut count = 0;
        while count < AT_ONCE && self.time < until {
            let sample = self.time / SAMPLE * SAMPLE + SAMPLE;
            let to = until.min(sample).min(records[0]).min(records[1]);
            for (at, period) in records.iter_mut().zip(periods) {
                if *at == to {
                    *at += period as u64;
                }
            }
            times[count] = ((to - self.time) as u32, to == sample);
            self.time = to;
            count += 1;
        }
        let times = &times[..count];

        let mut given = [Given::default(); AT_ONCE];
        let mixes = heard || busy != [false; 2];
        for (n, channel) in self.channels.iter_mut().enumerate() {
            if channel.state == State::Off && channel.level == 0 {
                continue;
            }
            let sides = |channel: &Channel| channel.pan(channel.loud());
            let mut level = channel.level;
            let mut out = sides(channel);
            for (&(steps, _), given) in times.iter().zip(&mut given) {
                channel.run(n, steps, memory);
                if !mixes {
                    continue;
                }
                if n < 4 {
                    given.first[n] = (channel.loud(), channel.state != State::Off);
                    continue;
                }
                if channel.level != level {
                    level = channel.level;
                    out = sides(channel);
                }
                given.others[0] += out[0];
                given.others[1] += out[1];
            }
        }

        for (&(steps, sample), given) in times.iter().zip(&given) {
            // What `mix` gives, until something of that changes.
            let mut mixed = None;
            for n in 0..2 {
                if !self.captures[n].busy() {
                    continue;
                }
                self.captures[n].left -= steps;
                if self.captures[n].left == 0 {
                    self.captures[n].left = periods[n];
                    let level = self.recorded(n, given, &mut mixed);
                    self.captures[n].record(level, memory);
                    if !self.captures[n].busy() {
                        mixed = None;
                    }
                }
            }
            if sample {
                let out = if heard {
                    let (mixer, alone) = *mixed.get_or_insert_with(|| self.mix(given));
                    self.speakers(mixer, alone)
                } else {
                    [0.0; 2]
                };
                self.out.push(out);
            }
        }
    }

    fn mix(&self, given: &Given) -> Mixed {
        let mut mixer = given.others;
        let mut alone = [[0; 2]; 2];
        let mut add = |out: [i64; 2]| {
            mixer[0] += out[0];
            mixer[1] += out[1];
        };
        for n in 0..2 {
            let [a, b] = [n * 2, n * 2 + 1];
            let muted = self.control & 1 << (12 + n) != 0;
            let ((mut first, on), (second, _)) = (given.first[a], given.first[b]);
            if self.captures[n].adds() {
                if !muted && on {
                    first += second;
                }
            } else {
                alone[n] = self.channels[b].pan(second);
                if !muted {
                    add(alone[n]);
                }
            }
            add(self.channels[a].pan(first));
        }
        (mixer, alone)
    }

    /// What capture `n` takes of that.
    fn recorded(&self, n: usize, given: &Given, mixed: &mut Option<Mixed>) -> u16 {
        let capture = &self.captures[n];
        let value = if capture.control & 2 == 0 {
            let (mixer, _) = mixed.get_or_insert_with(|| self.mix(given));
            mixer[n].clamp(-0x8000 << 8, (0x8000 << 8) - 1)
        } else {
            let (a, b) = (given.first[n * 2].0, given.first[n * 2 + 1].0);
            // Both as the console gets them wrong: the sum loses its sign, and without the sum
            // two negative levels give the lowest.
            if capture.adds() {
                ((a + b) >> 3) << 40 >> 40
            } else if a < 0 && b < 0 {
                -0x8000 << 8
            } else {
                a >> 3
            }
        };
        if capture.control & 8 != 0 {
            round(value, 16) as u16
        } else {
            round(value, 8) as u16
        }
    }

    /// The two speakers' levels for what `mix` gives, from -1 to 1. The console's 10 bits are only their range here:
    /// the finer part is kept.
    fn speakers(&self, mixer: [i64; 2], alone: [[i64; 2]; 2]) -> [f32; 2] {
        let master = factor(self.control as u32);
        let bias = self.bias as f32;
        let mut out = [0.0; 2];
        for (side, out) in out.iter_mut().enumerate() {
            let value = match self.control >> (8 + side * 2) & 3 {
                0 => mixer[side],
                1 => alone[0][side],
                2 => alone[1][side],
                _ => alone[0][side] + alone[1][side],
            };
            let level = (value * master) as f32 / (1 << 21) as f32;
            // The bias itself is no sound; it only moves where the level is cut off.
            *out = ((level + bias).clamp(0.0, 1023.0) - bias) / 512.0;
        }
        out
    }
}

impl System {
    /// Runs the sound up to `now`.
    pub(crate) fn run_sound(&mut self, now: u64) {
        let heard = self.power[ARM7] & 1 != 0 && self.spi.speakers_on();
        let mut memory = Memory {
            main: &mut self.main[..],
            shared: &mut self.shared[..],
            wram7: &mut self.wram7[..],
            vram: &mut self.vram,
            wram_control: self.wram_control,
        };
        self.sound.run(now / STEP, &mut memory, heard);
    }

    pub(crate) fn sound_read(&mut self, addr: u32) -> u32 {
        self.run_sound(self.now[ARM7]);
        self.sound.read(addr)
    }

    pub(crate) fn sound_write(&mut self, addr: u32, value: u32, mask: u32) {
        self.run_sound(self.now[ARM7]);
        self.sound.write(addr, value, mask);
        self.schedule_sound(self.now[ARM7]);
    }

    fn schedule_sound(&mut self, now: u64) {
        let next = match self.sound.pace() {
            Some(samples) => (now / STEP / SAMPLE + samples) * SAMPLE * STEP,
            None => NEVER,
        };
        // Writing registers often is no reason to put it off.
        let event = Event::Sound as usize;
        if next == NEVER || next < self.event_time(event) {
            self.schedule(event, next);
        }
    }

    /// When the next of the events comes that does more than to schedule another.
    pub(crate) fn sound_acts(&mut self) -> u64 {
        let next = self.event_time(Event::Sound as usize);
        let due = self.sound.known_due().saturating_mul(STEP);
        if next == NEVER || due <= next {
            next
        } else {
            due.checked_next_multiple_of(SAMPLE * STEP).unwrap_or(NEVER)
        }
    }

    pub(crate) fn sound_event(&mut self, at: u64) {
        if at / STEP >= self.sound.known_due() {
            self.run_sound(at);
        }
        self.schedule_sound(at);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Nds;
    use crate::reuse_tests::Random;

    const PCM8: u32 = 0;
    const PCM16: u32 = 1 << 29;
    const ADPCM: u32 = 2 << 29;
    const TONE: u32 = 3 << 29;
    const LOOP: u32 = 1 << 27;
    const ONCE: u32 = 2 << 27;
    /// All the way to the left at full volume.
    const FULL: u32 = 127;
    /// Steps in a sample of the channels below.
    const RATE: u32 = 256;
    const DATA: u32 = 0x0210_0000;

    /// A console whose CPUs do nothing, with time in the test's hands.
    struct Bench(Nds);

    impl Bench {
        fn new(data: &[u32]) -> Self {
            let mut nds = crate::tests::console([&[], &[]]);
            for (n, &word) in data.iter().enumerate() {
                nds.system.write7(DATA + n as u32 * 4, word);
            }
            nds.system.write7(0x0400_0500, 0x807Fu32);
            Self(nds)
        }

        fn write(&mut self, reg: u32, value: u32) {
            self.0.system.write7(0x0400_0000 + reg, value);
        }

        fn read(&mut self, reg: u32) -> u32 {
            self.0.system.read7(0x0400_0000 + reg)
        }

        fn start(&mut self, n: u32, control: u32, start: u32, length: u32) {
            let at = 0x400 + n * 16;
            self.write(at + 4, DATA);
            self.write(at + 8, 0x1_0000 - RATE | start << 16);
            self.write(at + 12, length);
            self.write(at, control | START);
        }

        fn run(&mut self, steps: u32) {
            let system = &mut self.0.system;
            system.now = system.now.map(|now| now + steps as u64 * STEP);
            system.run_events(system.now[ARM7]);
            system.run_sound(system.now[ARM7]);
        }

        fn channel(&self, n: usize) -> &Channel {
            &self.0.system.sound.channels[n]
        }

        /// The levels of the next `count` samples of channel `n`, the one now left out.
        fn levels(&mut self, n: usize, count: usize) -> Vec<i32> {
            (0..count)
                .map(|_| {
                    self.run(RATE);
                    self.channel(n).level as i32
                })
                .collect()
        }

        fn busy(&mut self, n: u32) -> bool {
            self.read(0x400 + n * 16) & START != 0
        }
    }

    #[test]
    fn adpcm_steps() {
        // Some of GBATEK's table, its corners among them.
        let known = [
            (0, 0x7),
            (3, 0xA),
            (4, 0xB),
            (8, 0x10),
            (24, 0x49),
            (48, 0x2D4),
            (63, 0xBD0),
            (87, 0x7462),
            (88, 0x7FFF),
        ];
        for (n, step) in known {
            assert_eq!(STEPS[n], step, "{n}");
        }
    }

    #[test]
    fn pcm_starts_after_three_samples() {
        let mut bench = Bench::new(&[0x8003_7F01, 5, 6, 7]);
        bench.start(0, FULL | PCM8 | ONCE, 0, 4);
        let levels = bench.levels(0, 7);
        assert_eq!(levels, [0, 0, 0x100, 0x7F00, 0x300, -0x8000, 0x500]);
        bench.write(0x410 + 4, DATA);
        bench.start(1, FULL | PCM16 | ONCE, 0, 4);
        assert_eq!(bench.levels(1, 5), [0, 0, 0x7F01, -0x7FFD, 5]);
    }

    #[test]
    fn a_one_shot_ends_a_sample_early_and_hold_keeps_it() {
        for hold in [0, HOLD] {
            let mut bench = Bench::new(&[1, 2, 3, 0x0005_0004]);
            bench.start(0, FULL | PCM16 | ONCE | hold, 1, 3);
            assert_eq!(bench.levels(0, 9), [0, 0, 1, 0, 2, 0, 3, 0, 4]);
            assert!(bench.busy(0));
            assert_eq!(bench.levels(0, 1), [5]);
            assert!(!bench.busy(0));
            bench.run(RATE - 1);
            assert_eq!(bench.channel(0).level, 5);
            bench.run(1);
            let left = if hold != 0 { 5 } else { 0 };
            assert_eq!(bench.channel(0).level, left);
            // The next sound: what is held stays for its first sample.
            bench.start(0, FULL | PCM16 | ONCE | hold, 0, 4);
            assert_eq!(bench.channel(0).level, left);
            assert_eq!(bench.levels(0, 3), [0, 0, 1]);
        }
    }

    #[test]
    fn a_loop_goes_back_to_its_start() {
        let mut bench = Bench::new(&[1, 2, 3, 4, 5]);
        bench.start(0, FULL | PCM16 | LOOP, 3, 2);
        let levels = bench.levels(0, 2 + 10 + 8);
        let heard: Vec<i32> = levels[2..].iter().step_by(2).copied().collect();
        assert_eq!(heard, [1, 2, 3, 4, 5, 4, 5, 4, 5]);
        assert!(bench.busy(0));
    }

    #[test]
    fn under_four_words_hang() {
        let mut bench = Bench::new(&[0x7FFF_7FFF; 4]);
        bench.start(0, FULL | PCM16 | ONCE, 1, 2);
        assert_eq!(bench.levels(0, 40), [0; 40]);
        assert!(bench.busy(0));
    }

    #[test]
    fn adpcm_goes_back_to_its_loops_state() {
        // From 100h at index 0: 7 (+7*15/8 in parts: 0+7+3+1=11, index 8), then
        // 0 (10h/8=2, index 7), F (-(1+14+7+3), index 15).
        let mut bench = Bench::new(&[0x0000_0100, 0x0000_0F07, 0x0000_0007, 0, 0]);
        bench.start(0, FULL | ADPCM | LOOP, 2, 3);
        let levels = bench.levels(0, 10 + 8 + 24 + 1);
        assert_eq!(levels[..10], [0; 10]);
        assert_eq!(levels[10..13], [0x10B, 0x10D, 0x10D - 25]);
        let first = levels[18];
        assert_ne!(first, levels[17]);
        assert_eq!(levels[18 + 24], first);
    }

    #[test]
    fn adpcm_clips_as_the_console_does() {
        assert_eq!(decode(0x7FF0, 88, 7), (0x7FFF, 88));
        assert_eq!(decode(-0x7FF0, 88, 15), (-0x7FFF, 88));
        // -8000h is only let be on the way up.
        assert_eq!(decode(-0x8000, 0, 8).0, -0x7FFF);
        assert_eq!(decode(-0x8000, 0, 0).0, -0x8000);
        // 32h: 6 + 12 + 25 + 50.
        assert_eq!(decode(0, 20, 7), (93, 28));
        // An index only a header can have.
        assert_eq!(decode(5, 100, 7), (5, 88));
        assert_eq!(decode(5, 100, 0), (5, 88));
    }

    #[test]
    fn square_waves_start_low() {
        for (duty, wave) in [(0, "_______-"), (3, "____----"), (6, "_-------"), (7, "________")] {
            let mut bench = Bench::new(&[]);
            bench.start(8, FULL | TONE | duty << 24, 0, 0);
            let shown: String = bench
                .levels(8, 16)
                .iter()
                .map(|&level| if level == 0x7FFF { '-' } else { '_' })
                .collect();
            assert_eq!(shown, wave.repeat(2));
            assert_eq!(bench.channel(8).level.abs(), 0x7FFF);
        }
        // Only on channels 8 to 13.
        let mut bench = Bench::new(&[]);
        bench.start(7, FULL | TONE, 0, 0);
        assert_eq!(bench.levels(7, 16), [0; 16]);
    }

    #[test]
    fn noise() {
        let mut bench = Bench::new(&[]);
        bench.start(14, FULL | TONE, 0, 0);
        let mut x = 0x7FFFu32;
        for level in bench.levels(14, 100) {
            let low = x & 1 != 0;
            x = x >> 1 ^ if low { 0x6000 } else { 0 };
            assert_eq!(level, if low { -0x7FFF } else { 0x7FFF });
        }
    }

    #[test]
    fn registers_read_back_what_they_hold() {
        let mut bench = Bench::new(&[]);
        for (reg, value) in [
            (0x400, 0x7F7F_837F),
            (0x404, 0),
            (0x408, 0),
            (0x40C, 0),
            (0x500, 0xBF7F),
            (0x504, 0x3FF),
            (0x508, 0x0F0F),
            (0x510, 0x07FF_FFFC),
            (0x514, 0),
            (0x518, 0x07FF_FFFC),
        ] {
            bench.write(reg, if matches!(reg, 0x400 | 0x508) { 0x7FFF_7F7F | value } else { !0 });
            assert_eq!(bench.read(reg), value, "{reg:X}");
        }
    }

    fn last(bench: &mut Bench) -> [f32; 2] {
        bench.run(SAMPLE as u32);
        *bench.0.system.sound.out.last().unwrap()
    }

    #[test]
    fn volume_and_panning() {
        // 4000h, a quarter of the way from the bottom to the top at full volume.
        let mut bench = Bench::new(&[0x4000_4000; 4]);
        bench.start(0, FULL | PCM16 | LOOP, 0, 4);
        bench.run(RATE * 4);
        assert_eq!(last(&mut bench), [0.5, 0.0]);
        for (control, left, right) in [
            (FULL | 127 << 16, 0.0, 0.5),
            (FULL | 64 << 16, 0.25, 0.25),
            (64 | 1 << 8, 0.125, 0.0),
            (FULL | 2 << 8, 0.125, 0.0),
            (FULL | 3 << 8, 0.03125, 0.0),
        ] {
            bench.write(0x400, control | PCM16 | LOOP | START);
            assert_eq!(last(&mut bench), [left, right], "{control:X}");
        }
        bench.write(0x400, FULL | PCM16 | LOOP | START);
        bench.write(0x500, 0x8040);
        assert_eq!(last(&mut bench), [0.25, 0.0]);
        bench.write(0x500, 0x007F);
        assert_eq!(last(&mut bench), [0.0; 2]);
        // Three of them are more than the range.
        bench.write(0x500, 0x807F);
        bench.start(1, FULL | PCM16 | LOOP, 0, 4);
        bench.start(2, FULL | PCM16 | LOOP, 0, 4);
        bench.run(RATE * 4);
        assert_eq!(last(&mut bench), [511.0 / 512.0, 0.0]);
        // The amplifier's power.
        bench.write(0x304, 0);
        assert_eq!(last(&mut bench), [0.0; 2]);
    }

    #[test]
    fn channels_one_and_three_can_leave_the_mixer() {
        let mut bench = Bench::new(&[0x1000_1000; 4]);
        for (n, level) in [(0, 0x10), (1, 0x20), (3, 0x40)] {
            bench.start(n, level | PCM16 | LOOP, 0, 4);
        }
        bench.run(RATE * 4);
        let unit = 1.0 / 64.0;
        for (control, level) in [
            (0, 7.0),
            (1 << 12, 5.0),
            (1 << 13, 3.0),
            (1 << 8, 2.0),
            (2 << 8, 4.0),
            (3 << 8 | 3 << 12, 6.0),
        ] {
            bench.write(0x500, 0x807F | control);
            assert_eq!(last(&mut bench)[0], level * unit, "{control:X}");
        }
        // Channel 1 added to channel 0, and so nothing on its own; not without channel 0.
        bench.write(0x500, 0x807F | 1 << 13);
        bench.write(0x510, DATA + 0x1000);
        bench.write(0x514, 0x100);
        bench.write(0x508, 0x81);
        assert_eq!(last(&mut bench)[0], 3.0 * unit);
        bench.write(0x500, 0x807F | 1 << 8);
        assert_eq!(last(&mut bench)[0], 0.0);
        bench.write(0x500, 0x807F | 1 << 13);
        bench.write(0x400, 0);
        assert_eq!(last(&mut bench)[0], 0.0);
    }

    /// Records eight samples from channels at the levels `a` and `b`, or the mixer.
    fn record(a: i16, b: i16, control: u32) -> u32 {
        let word = |level: i16| level as u16 as u32 * 0x1_0001;
        let mut bench = Bench::new(&[word(a), word(a), word(a), word(a)]);
        for n in 0..4 {
            bench.0.system.write7(DATA + 0x100 + n * 4, word(b));
        }
        bench.start(0, FULL | PCM16 | LOOP, 0, 4);
        bench.start(1, FULL | PCM16 | LOOP, 0, 4);
        bench.write(0x410, 0);
        bench.write(0x414, DATA + 0x100);
        bench.write(0x410, FULL | PCM16 | LOOP | START);
        bench.run(RATE * 4);
        bench.write(0x510, DATA + 0x1000);
        bench.write(0x514, 4);
        bench.write(0x508, control | 0x84);
        bench.run(RATE * 16);
        assert_eq!(bench.read(0x508), control | 4);
        bench.0.system.read7(DATA + 0x100C)
    }

    #[test]
    fn captures() {
        assert_eq!(record(0x1234, 0x1000, 0), 0x2234_2234);
        assert_eq!(record(0x7000, 0x7000, 0), 0x7FFF_7FFF);
        assert_eq!(record(-0x7000, -0x7000, 0), 0x8000_8000);
        assert_eq!(record(0x1234, 0x1000, 2), 0x1234_1234);
        assert_eq!(record(-0x1234, 0x1000, 2), 0xEDCC_EDCC);
        assert_eq!(record(-0x1234, -0x1000, 2), 0x8000_8000);
        assert_eq!(record(0x7000, 0x7000, 3), 0xE000_E000);
        // 8 bits: down when positive, and up when negative and half way or more.
        assert_eq!(record(0x12FF, 0, 8), 0x1212_1212);
        assert_eq!(record(-0x1280, 0, 8), 0xEEEE_EEEE);
        assert_eq!(record(-0x1281, 0, 8), 0xEDED_EDED);
    }

    #[test]
    fn a_captured_loop_is_heard_a_round_later() {
        let ramp: Vec<u32> = (0..64).map(|n| (n * 2 + 2) << 16 | (n * 2 + 1)).collect();
        let mut bench = Bench::new(&ramp);
        let buffer = DATA + 0x1000;
        bench.write(0x510, buffer);
        bench.write(0x514, 8);
        bench.write(0x414, buffer);
        bench.write(0x418, 0x1_0000 - RATE);
        bench.write(0x41C, 8);
        bench.start(0, FULL | PCM16 | LOOP, 0, 64);
        bench.write(0x410, FULL | 127 << 16 | PCM16 | LOOP | START);
        bench.write(0x508, 0x80);
        let levels = bench.levels(1, 64);
        assert_eq!(levels[..20], [0; 20]);
        let expected: Vec<i32> = (1..=43).collect();
        assert_eq!(levels[20..63], expected);
    }

    /// Two of the same with channels of every kind and the captures on, at random; what they play is
    /// in part what those record.
    fn pair(random: &mut Random) -> [Bench; 2] {
        let words: Vec<_> = (0..64).map(|_| random.below(!0)).collect();
        let mut benches = [Bench::new(&words), Bench::new(&words)];
        act(random, &mut benches, 24);
        benches
    }

    /// Writes some registers of all of them.
    fn act(random: &mut Random, benches: &mut [Bench], count: u32) {
        for _ in 0..count {
            let n = random.below(16);
            let at = 0x400 + n * 16;
            let control = random.below(!0);
            let mut words = vec![
                (at + 4, DATA + random.below(16) * 4),
                (at + 8, 0x1_0000 - 40 - random.below(900) | random.below(6) << 16),
                (at + 12, random.below(16)),
                (at, control | (random.below(4) != 0) as u32 * START),
            ];
            if random.below(3) == 0 {
                let to = random.of([DATA, 0x0380_4000]);
                words.extend([
                    (0x510, to + random.below(16) * 4),
                    (0x514, random.below(9)),
                    (0x518, to + 64 + random.below(16) * 4),
                    (0x51C, random.below(9)),
                    (0x508, random.below(!0) & 0x8F8F),
                    (0x500, 0x8000 | random.below(0x4000)),
                ]);
            }
            for (reg, value) in words {
                benches.iter_mut().for_each(|bench| bench.write(reg, value));
            }
        }
    }

    /// However many steps it runs at once, all comes out as step by step.
    #[test]
    fn stretches() {
        for seed in 1..=if cfg!(debug_assertions) { 4 } else { 40 } {
            let mut random = Random(seed * 0x9E37_79B9);
            let mut benches = pair(&mut random);
            for _ in 0..20 {
                let most = random.of([60, 700, 9000]);
                let steps = 1 + random.below(most);
                (0..steps).for_each(|_| benches[0].run(1));
                benches[1].run(steps);
                let [one_by_one, at_once] = &mut benches;
                let sounds = [one_by_one, at_once].map(|bench| {
                    let system = &mut bench.0.system;
                    system.sound.due = None;
                    (format!("{:?}", system.sound), &system.main, &system.wram7)
                });
                assert!(sounds[0] == sounds[1], "{seed}");
                let count = random.below(3);
                act(&mut random, &mut benches, count);
            }
        }
    }

    /// A sound that is over takes its events with it, for one begun again to have its own.
    #[test]
    fn begun_again_after_its_end() {
        // Neither ends where a block does, and one has an event in between.
        for words in [5, 6] {
            let mut bench = Bench::new(&[0x1000_1000; 8]);
            let to = |bench: &mut Bench, half: u64| {
                let now = half * SAMPLE * STEP / 2;
                bench.0.system.now = [now; 2];
                bench.0.system.run_events(now);
            };
            let next = |bench: &Bench| bench.0.system.event_time(Event::Sound as usize);
            bench.0.system.now = [0; 2];
            bench.write(0x404, DATA);
            bench.write(0x408, 0x1_0000 - 512);
            bench.write(0x40C, words);
            let control = FULL | PCM16 | ONCE | START;
            bench.write(0x400, control);
            (1..=34).for_each(|half| to(&mut bench, half));
            assert_eq!(next(&bench), NEVER, "{words}");
            bench.write(0x400, control);
            assert_eq!(next(&bench), 21 * SAMPLE * STEP);
            (35..=41).for_each(|half| to(&mut bench, half));
            for n in 0..8 {
                bench.0.system.write7(DATA + n * 4, 0x7000_7000_u32);
            }
            (42..=45).for_each(|half| to(&mut bench, half));
            bench.0.system.run_sound(45 * SAMPLE * STEP / 2);
            assert_eq!(bench.channel(0).level, 0x7000);
        }
    }

    /// What is recorded is in memory by each event, and what is played as it was there at each,
    /// though most of them leave all to a later one.
    #[test]
    fn events_that_are_put_off() {
        let mut wrote = 0;
        for seed in 1..=if cfg!(debug_assertions) { 4 } else { 40 } {
            let mut random = Random(seed * 0x9E37_79B9);
            let mut benches = pair(&mut random);
            let memory = |bench: &Bench| {
                let system = &bench.0.system;
                let at = DATA as usize & (MAIN_SIZE - 1);
                (system.main[at..at + 0x200].to_vec(), system.wram7[0x4000..0x4200].to_vec())
            };
            for n in 0..800 {
                let before = memory(&benches[0]);
                let next = benches[0].0.system.event_time(Event::Sound as usize);
                let reads = random.below(4) == 0;
                for (all, bench) in [true, false].into_iter().zip(&mut benches) {
                    let system = &mut bench.0.system;
                    let now = (system.now[ARM7] / (SAMPLE * STEP) + 1) * SAMPLE * STEP;
                    system.now = [now; 2];
                    system.run_events(now);
                    if all && now == next || reads {
                        system.run_sound(now);
                    }
                }
                assert!(memory(&benches[0]) == memory(&benches[1]), "{seed}, {n}");
                let [all, few] = benches.each_ref().map(|b| b.0.system.event_time(Event::Sound as usize));
                assert_eq!(all, few, "{seed}, {n}");
                wrote += (memory(&benches[0]) != before) as u32;
                let (at, value) = (DATA as usize + random.below(0x80) as usize * 4, random.below(!0));
                for bench in &mut benches {
                    value.put(&mut bench.0.system.main[..], at & (MAIN_SIZE - 1));
                }
                if n % 50 == 0 {
                    act(&mut random, &mut benches, 1);
                    benches.iter_mut().for_each(|bench| bench.0.system.sound.due = None);
                    let [all, few] = benches.each_ref().map(|bench| format!("{:?}", bench.0.system.sound));
                    assert!(all == few, "{seed}, {n}");
                }
            }
        }
        assert!(wrote > 100, "{wrote}");
    }
}
