//! The console's clock, a Seiko S-35180 on three lines of the ARM7's (GBATEK, "DS Real-Time
//! Clock"), and the SI line its interrupts come in on.

use intact_state::{snapshot, snapshot_enum};

use crate::mem::merge16;
use crate::system::{ARM7, Event, NEVER, System, irq};

const SIO: u16 = 1;
const SCK: u16 = 2;
const CS: u16 = 4;

/// Parts of a tick: every fast-forward speed up to 8 divides them.
const PARTS: u64 = 840;
const TICKS_PER_SECOND: u64 = 2 * 33_513_982;
const SECOND: u64 = TICKS_PER_SECOND * PARTS;
/// The interrupts change at most this often in a second.
const BEATS: u64 = 128;

/// Further ahead of the host's clock than this, that one was put back.
const AHEAD_MS: u64 = 60_000;
/// The host's clock is taken to say no later than this: some thousand years.
const LAST_MS: u64 = 1 << 46;
const DAYS_1970_TO_2000: i64 = 10_957;
const SECONDS_PER_DAY: i64 = 86_400;
/// In minutes.
const WEEK: i64 = 7 * 24 * 60;

/// Status 1.
const RESET: u8 = 1;
const HOURS_24: u8 = 2;
const STATUS_WRITABLE: u8 = 0x0E;
const INT1: u8 = 0x10;
const INT2: u8 = 0x20;
/// The compare flag of an alarm's three registers.
const COMPARE: u8 = 0x80;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    Command,
    Send,
    Receive,
}
snapshot_enum!(Phase {
    Idle,
    Command,
    Send,
    Receive
});

#[derive(Clone, Debug)]
pub struct Rtc {
    /// The port, 0x4000138, and the serial unit's lines, 0x4000134.
    port: u16,
    lines: u16,

    phase: Phase,
    /// The register a transfer is of, as the command counts them.
    register: u8,
    bytes: [u8; 7],
    length: u8,
    /// Bits gone either way since the phase began.
    bits: u8,
    out: bool,

    /// Seconds since 2000-01-01, and how far into the next.
    seconds: i64,
    part: u64,
    /// The day of the week is only a count, which a program may start anywhere.
    weekday_shift: u8,
    /// The host's local time in ms that the clock last kept to, and the time since then.
    host_ms: Option<u64>,
    since: u64,
    /// The tick all this is of, and how many times faster than time the console runs.
    tick: u64,
    speed: u32,

    status: [u8; 2],
    alarms: [[u8; 3]; 2],
    adjustment: u8,
    free: u8,
    /// Which of the two interrupts holds the line low, for those that keep it so.
    held: [bool; 2],
    low: bool,
}
snapshot!(Rtc {
    port: u16,
    lines: u16,
    phase: Phase,
    register: u8,
    bytes: [u8; 7],
    length: u8,
    bits: u8,
    out: bool,
    seconds: i64,
    part: u64,
    weekday_shift: u8,
    host_ms: Option<u64>,
    since: u64,
    tick: u64,
    status: [u8; 2],
    alarms: [[u8; 3]; 2],
    adjustment: u8,
    free: u8,
    held: [bool; 2],
    low: bool,
} skip { speed });

impl Rtc {
    pub fn new() -> Self {
        Self {
            port: 0,
            // General purpose, as the firmware leaves it.
            lines: 0x8000,
            phase: Phase::Idle,
            register: 0,
            bytes: [0; 7],
            length: 0,
            bits: 0,
            out: false,
            seconds: 0,
            part: 0,
            weekday_shift: 0,
            host_ms: None,
            since: 0,
            tick: 0,
            speed: 1,
            status: [HOURS_24, 0],
            alarms: [[0; 3]; 2],
            adjustment: 0,
            free: 0,
            held: [false; 2],
            low: false,
        }
    }

    /// Whether a state left it as it can be at the tick `now`.
    pub(crate) fn sane(&self, now: u64) -> bool {
        self.tick <= now
            // It is settled at the end of each frame.
            && now - self.tick < TICKS_PER_SECOND
            && self.part < SECOND
            && self.seconds.unsigned_abs() < 1 << 40
            && self.host_ms.is_none_or(|ms| ms <= LAST_MS)
            && self.length <= 7
            && match self.phase {
                Phase::Idle => true,
                Phase::Command => self.bits < 8,
                Phase::Send => self.bits <= self.length * 8,
                Phase::Receive => self.bits < self.length * 8,
            }
    }

    pub(crate) fn keep_speed(&mut self, old: &Self) {
        self.speed = old.speed;
    }

    fn read_port(&self) -> u32 {
        let written = self.port & 1 << 4 != 0;
        let bit = if written { self.port & SIO } else { self.out as u16 };
        (self.port & !SIO | bit) as u32
    }

    /// The console drove the lines from `before` to what the port has now.
    fn clock_lines(&mut self, before: u16) {
        let now = self.port;
        if now & CS == 0 {
            self.phase = Phase::Idle;
            return;
        }
        if before & CS == 0 {
            self.phase = Phase::Command;
            self.bits = 0;
            self.bytes = [0; 7];
            return;
        }
        let at = self.bits;
        let (byte, bit) = (at as usize / 8, at % 8);
        let rises = before & SCK == 0 && now & SCK != 0;
        let falls = before & SCK != 0 && now & SCK == 0;
        match self.phase {
            Phase::Command | Phase::Receive if rises => {
                self.bytes[byte] |= ((now & SIO != 0) as u8) << bit;
                self.bits += 1;
                if self.phase == Phase::Command && self.bits == 8 {
                    self.command(self.bytes[0]);
                } else if self.phase == Phase::Receive && self.bits == self.length * 8 {
                    self.phase = Phase::Idle;
                    self.store();
                }
            }
            Phase::Send if falls => {
                if at < self.length * 8 {
                    self.out = self.bytes[byte] >> bit & 1 != 0;
                    self.bits += 1;
                }
            }
            _ => {}
        }
    }

    /// A command is `0110`, the register's number and 1 to read, the lowest bit first; Seiko's
    /// own way is the other way round.
    fn command(&mut self, command: u8) {
        self.phase = Phase::Idle;
        let command = match (command & 0xF, command >> 4) {
            (6, _) => command,
            (_, 6) => command.reverse_bits(),
            _ => return,
        };
        self.register = command >> 4 & 7;
        self.bits = 0;
        self.bytes = [0; 7];
        self.length = match self.register {
            2 => 7,
            6 => 3,
            5 => 3,
            1 if self.status[1] & 4 != 0 => 3,
            _ => 1,
        };
        self.phase = Phase::Receive;
        if command & 0x80 != 0 {
            self.phase = Phase::Send;
            self.load();
        }
    }

    fn load(&mut self) {
        match self.register {
            0 => {
                self.bytes[0] = self.status[0];
                self.status[0] &= 0xF;
            }
            4 => self.bytes[0] = self.status[1],
            2 => self.bytes = self.date_time(),
            6 => {
                let now = self.date_time();
                self.bytes[..3].copy_from_slice(&now[4..]);
            }
            // The frequency's register is the alarm's minute.
            1 if self.length == 1 => self.bytes[0] = self.alarms[0][2],
            1 => self.bytes[..3].copy_from_slice(&self.alarms[0]),
            5 => self.bytes[..3].copy_from_slice(&self.alarms[1]),
            3 => self.bytes[0] = self.adjustment,
            _ => self.bytes[0] = self.free,
        }
    }

    fn store(&mut self) {
        let bytes = self.bytes;
        let alarm = [bytes[0] & 0x87, bytes[1], bytes[2]];
        match self.register {
            0 => {
                if bytes[0] & RESET != 0 {
                    self.seconds = 0;
                    self.part = 0;
                    self.weekday_shift = 1;
                    self.status = [0; 2];
                    self.alarms = [[0; 3]; 2];
                    self.adjustment = 0;
                    self.free = 0;
                    self.held = [false; 2];
                }
                self.status[0] = self.status[0] & !STATUS_WRITABLE | bytes[0] & STATUS_WRITABLE;
            }
            4 => {
                // An interrupt lets go of the line once it is switched off or over.
                if (self.status[1] ^ bytes[0]) & 0xF != 0 {
                    self.held[0] = false;
                }
                if bytes[0] & 0x40 == 0 {
                    self.held[1] = false;
                }
                self.status[1] = bytes[0];
            }
            2 => {
                let days = days_from_civil(
                    2000 + bcd(bytes[0]),
                    bcd(bytes[1] & 0x1F).clamp(1, 12),
                    bcd(bytes[2] & 0x3F).clamp(1, 31),
                ) - DAYS_1970_TO_2000;
                let shift = (bytes[3] & 7) as i64 - (days + 6);
                self.weekday_shift = shift.rem_euclid(7) as u8;
                self.set_seconds(days * SECONDS_PER_DAY + self.time_of_day(&bytes[4..]));
            }
            6 => {
                let days = self.seconds.div_euclid(SECONDS_PER_DAY);
                self.set_seconds(days * SECONDS_PER_DAY + self.time_of_day(&bytes));
            }
            1 if self.length == 1 => self.alarms[0][2] = bytes[0],
            1 => self.alarms[0] = alarm,
            5 => self.alarms[1] = alarm,
            3 => self.adjustment = bytes[0],
            _ => self.free = bytes[0],
        }
    }

    fn set_seconds(&mut self, seconds: i64) {
        self.seconds = seconds;
        self.part = 0;
    }

    fn time_of_day(&self, bytes: &[u8]) -> i64 {
        let hour = bcd(bytes[0] & 0x3F);
        let hour = if self.status[0] & HOURS_24 != 0 {
            hour
        } else {
            hour % 12 + if bytes[0] & 0x40 != 0 { 12 } else { 0 }
        };
        (hour.min(23) * 60 + bcd(bytes[1] & 0x7F).min(59)) * 60 + bcd(bytes[2] & 0x7F).min(59)
    }

    /// Year, month, day, day of the week, hour, minute and second, in BCD.
    fn date_time(&self) -> [u8; 7] {
        self.date_time_at(self.seconds)
    }

    fn date_time_at(&self, seconds: i64) -> [u8; 7] {
        let days = seconds.div_euclid(SECONDS_PER_DAY);
        let time = seconds.rem_euclid(SECONDS_PER_DAY);
        let (year, month, day) = civil_from_days(days + DAYS_1970_TO_2000);
        // 2000-01-01 was a Saturday, and Sunday is 0 as Nintendo sets it.
        let weekday = (days + 6 + self.weekday_shift as i64).rem_euclid(7);
        let hour = time / 3600;
        let shown = if self.status[0] & HOURS_24 != 0 {
            hour
        } else {
            hour % 12
        };
        let afternoon = if hour >= 12 { 0x40 } else { 0 };
        [
            to_bcd(year.rem_euclid(100)),
            to_bcd(month),
            to_bcd(day),
            weekday as u8,
            to_bcd(shown) | afternoon,
            to_bcd(time / 60 % 60),
            to_bcd(time % 60),
        ]
    }

    // Time.

    /// Runs on to `tick`, a beat at a time while an interrupt may come; whether the line fell.
    fn run(&mut self, tick: u64) -> bool {
        let mut parts = tick.saturating_sub(self.tick) * (PARTS / self.speed as u64);
        self.tick = self.tick.max(tick);
        self.since = self.since.saturating_add(parts);
        let mut fell = false;
        while self.interrupts() {
            let next = self.beat();
            if parts < next {
                break;
            }
            parts -= next;
            fell |= self.pass(next);
        }
        // Without interrupts there is nothing to see on the way.
        fell | self.pass(parts)
    }

    /// Lets less than a beat, or any time without interrupts, go by.
    fn pass(&mut self, parts: u64) -> bool {
        let minute = self.seconds.div_euclid(60);
        self.part += parts;
        self.seconds += (self.part / SECOND) as i64;
        self.part %= SECOND;
        if self.seconds.div_euclid(60) != minute {
            self.new_minutes(minute);
        }
        self.update_line()
    }

    /// Minutes have begun since the one numbered `last`, mostly one.
    fn new_minutes(&mut self, last: i64) {
        let now = self.seconds.div_euclid(60);
        // The clock may have been put on past an alarm, though more than a week of them only
        // comes round again; put back, only the minute it is now counts.
        let first = if last < now { (last + 1).max(now - WEEK) } else { now };
        let mode = self.status[1] & 0xF;
        let due = |alarm: &[u8; 3]| {
            (first..=now).any(|minute| {
                let time = self.date_time_at(minute * 60);
                let time = [time[3], time[4], time[5]];
                (0..3).all(|n| alarm[n] & COMPARE == 0 || alarm[n] & 0x7F == time[n])
            })
        };
        let first = match mode {
            2 | 6 => true,
            4 => due(&self.alarms[0]),
            _ => false,
        };
        let second = self.status[1] & 0x40 != 0 && due(&self.alarms[1]);
        for (n, (due, flag)) in [(first, INT1), (second, INT2)].into_iter().enumerate() {
            if due {
                self.held[n] = true;
                self.status[0] |= flag;
            }
        }
    }

    fn interrupts(&self) -> bool {
        self.status[1] & 0x47 != 0
    }

    /// Takes the line where the two interrupts have it; whether it fell.
    fn update_line(&mut self) -> bool {
        let second = self.seconds.rem_euclid(60);
        let steady = match self.status[1] & 0xF {
            // Low while any of the frequencies chosen is, each first in its turn.
            1 | 5 => (0..5).any(|n| {
                self.alarms[0][2] >> n & 1 != 0 && (self.part * 2 << n) / SECOND & 1 == 0
            }),
            3 => second < 30,
            7 => second == 0 && self.part < SECOND.div_ceil(BEATS),
            // The 32 kHz output is left out.
            _ => false,
        };
        let before = self.low;
        self.low = steady || self.held[0] || self.held[1];
        self.low && !before
    }

    /// How far it is to the next beat, one of which is the next second.
    fn beat(&self) -> u64 {
        let beat = SECOND.div_ceil(BEATS);
        (beat - self.part % beat).min(SECOND - self.part)
    }

    /// The next time the line may change.
    fn next(&self) -> u64 {
        if !self.interrupts() {
            return NEVER;
        }
        self.tick + self.beat().div_ceil(PARTS / self.speed as u64)
    }

    fn host_moment(&self) -> Option<u64> {
        let since = self.since as u128 * 1000 / SECOND as u128;
        self.host_ms.map(|ms| ms + since as u64)
    }

    fn catch_up(&mut self, now_ms: u64, at_least_ms: u64) -> bool {
        let moved = match self.host_moment() {
            None => {
                self.seconds = (now_ms / 1000) as i64 - DAYS_1970_TO_2000 * SECONDS_PER_DAY;
                self.part = now_ms % 1000 * SECOND / 1000;
                false
            }
            Some(moment) => {
                let behind = now_ms as i64 - moment as i64;
                if behind < at_least_ms as i64 && behind >= -(AHEAD_MS as i64) {
                    return false;
                }
                // What a program set the clock to stays as far from the host's.
                let part = self.part as i64 + behind.rem_euclid(1000) * (SECOND / 1000) as i64;
                let minute = self.seconds.div_euclid(60);
                self.seconds += behind.div_euclid(1000) + part / SECOND as i64;
                self.part = part as u64 % SECOND;
                if self.seconds.div_euclid(60) != minute {
                    self.new_minutes(minute);
                }
                true
            }
        };
        self.host_ms = Some(now_ms);
        self.since = 0;
        moved
    }
}

fn bcd(value: u8) -> i64 {
    (value >> 4) as i64 * 10 + (value & 0xF) as i64
}

fn to_bcd(value: i64) -> u8 {
    (value / 10 * 16 + value % 10) as u8
}

// Howard Hinnant's days_from_civil and civil_from_days, which he gave to the public domain,
// counted from 1970-01-01.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 {
        shifted + 3
    } else {
        shifted - 9
    };
    let year = year_of_era + era * 400 + if month <= 2 { 1 } else { 0 };
    (year, month, day)
}

impl System {
    pub(crate) fn rtc_read(&self) -> u32 {
        self.rtc.read_port()
    }

    pub(crate) fn rtc_write(&mut self, value: u32, mask: u32) {
        self.run_rtc(self.now[ARM7]);
        let before = self.rtc.port;
        merge16(&mut self.rtc.port, value, mask, 0xFFFF);
        self.rtc.clock_lines(before);
        let fell = self.rtc.update_line();
        self.rtc_fell(fell);
        self.schedule_rtc();
    }

    /// The serial unit's four lines, of which only SI goes anywhere: to the clock. With nothing
    /// on them the others are high.
    pub(crate) fn serial_lines(&self) -> u32 {
        let lines = self.rtc.lines as u32;
        let inputs = !(lines >> 4) & 0xF;
        let levels = if self.rtc.low { 0xB } else { 0xF };
        lines & !inputs | levels & inputs
    }

    pub(crate) fn set_serial_lines(&mut self, value: u32, mask: u32) {
        self.run_rtc(self.now[ARM7]);
        merge16(&mut self.rtc.lines, value, mask, 0xC1FF);
    }

    fn run_rtc(&mut self, now: u64) {
        let fell = self.rtc.run(now);
        self.rtc_fell(fell);
    }

    fn rtc_fell(&mut self, fell: bool) {
        // General purpose, with the interrupt on.
        if fell && self.rtc.lines & 0xC100 == 0x8100 {
            self.raise(ARM7, irq::SERIAL);
        }
    }

    fn schedule_rtc(&mut self) {
        let next = self.rtc.next();
        let event = Event::Rtc as usize;
        if next != self.event_time(event) {
            self.schedule(event, next);
        }
    }

    pub(crate) fn rtc_event(&mut self, at: u64) {
        self.run_rtc(at);
        self.schedule_rtc();
    }

    /// Runs the clock up to the host's local time `now_ms`, in ms since 1970, when it is
    /// `at_least_ms` or more behind, or back to it when far ahead; whether it did. A clock that
    /// never knew the time takes it.
    pub(crate) fn catch_up_clock(&mut self, now_ms: u64, at_least_ms: u64) -> bool {
        self.run_rtc(self.now[ARM7].min(self.now[0]));
        let moved = self.rtc.catch_up(now_ms.min(LAST_MS), at_least_ms.min(LAST_MS));
        let fell = self.rtc.update_line();
        self.rtc_fell(fell);
        self.schedule_rtc();
        moved
    }

    /// Runs the clock up to where both CPUs are.
    pub(crate) fn settle_rtc(&mut self) {
        self.run_rtc(self.now[ARM7].min(self.now[0]));
    }

    /// Tells the clock that the console runs `speed` times as fast as time does.
    pub(crate) fn set_clock_speed(&mut self, speed: u32) {
        let speed = speed.clamp(1, 8);
        if speed != self.rtc.speed {
            self.settle_rtc();
            self.rtc.speed = speed;
            self.schedule_rtc();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Nds;

    /// Data, clock and select all put out.
    const OUT: u32 = 0x70;

    fn console() -> Nds {
        let mut nds = crate::tests::console([&[], &[]]);
        nds.system.write7(0x0400_0134, 0x8100u16);
        nds
    }

    fn port(nds: &mut Nds, value: u32) {
        nds.system.write7(0x0400_0138, value as u16);
    }

    fn send(nds: &mut Nds, byte: u8) {
        for n in 0..8 {
            let bit = (byte >> n & 1) as u32;
            port(nds, OUT | 4 | bit);
            port(nds, OUT | 6 | bit);
        }
    }

    fn begin(nds: &mut Nds, command: u8) {
        port(nds, OUT | 2);
        port(nds, OUT | 6);
        send(nds, command);
    }

    fn write(nds: &mut Nds, command: u8, bytes: &[u8]) {
        begin(nds, command);
        bytes.iter().for_each(|&byte| send(nds, byte));
        port(nds, OUT | 2);
    }

    fn read(nds: &mut Nds, command: u8, count: usize) -> Vec<u8> {
        begin(nds, command);
        let bytes = (0..count)
            .map(|_| {
                (0..8).fold(0, |byte, n| {
                    port(nds, 0x64);
                    port(nds, 0x66);
                    byte | (nds.system.read7::<u8>(0x0400_0138) & 1) << n
                })
            })
            .collect();
        port(nds, OUT | 2);
        bytes
    }

    fn wait(nds: &mut Nds, ticks: u64) {
        let system = &mut nds.system;
        system.now = system.now.map(|now| now + ticks);
        system.run_events(system.now[ARM7]);
    }

    /// Whether the serial interrupt came since the last look.
    fn asked(nds: &mut Nds) -> bool {
        let bits = nds.system.irq[ARM7].requested & irq::SERIAL;
        nds.system.irq[ARM7].requested = 0;
        bits != 0
    }

    #[test]
    fn keeps_the_hosts_time() {
        let mut nds = console();
        // 2026-12-26 23:59:58.250, a Saturday.
        assert!(!nds.system.catch_up_clock(1_798_329_598_250, 1000));
        let time = [0x26, 0x12, 0x26, 6, 0x63, 0x59, 0x58];
        assert_eq!(read(&mut nds, 0xA6, 7), time);
        // The command the other way round.
        assert_eq!(read(&mut nds, 0xA6u8.reverse_bits(), 7), time);
        wait(&mut nds, TICKS_PER_SECOND * 2);
        assert_eq!(read(&mut nds, 0xA6, 7), [0x26, 0x12, 0x27, 0, 0, 0, 0]);
        assert_eq!(read(&mut nds, 0xE6, 3), [0, 0, 0]);
        // Slept for an hour, and then found itself an hour ahead.
        assert!(!nds.system.catch_up_clock(1_798_329_600_900, 1000));
        assert!(nds.system.catch_up_clock(1_798_333_200_250, 1000));
        assert_eq!(read(&mut nds, 0xE6, 3), [1, 0, 0]);
        assert!(nds.system.catch_up_clock(1_798_329_600_250, 1000));
        assert_eq!(read(&mut nds, 0xE6, 3), [0, 0, 0]);
    }

    #[test]
    fn runs_with_time_in_fast_forward() {
        let mut nds = console();
        nds.system.set_clock_speed(4);
        wait(&mut nds, TICKS_PER_SECOND * 4 - 4);
        assert_eq!(read(&mut nds, 0xE6, 3), [0, 0, 0]);
        wait(&mut nds, 4);
        assert_eq!(read(&mut nds, 0xE6, 3), [0, 0, 1]);
    }

    #[test]
    fn can_be_set() {
        let mut nds = console();
        nds.system.catch_up_clock(1_798_329_598_250, 1000);
        write(&mut nds, 0x26, &[0x04, 0x02, 0x28, 3, 0x23, 0x59, 0x59]);
        wait(&mut nds, TICKS_PER_SECOND);
        assert_eq!(read(&mut nds, 0xA6, 7), [0x04, 0x02, 0x29, 4, 0, 0, 0]);
        // Still a time of its own when the host's goes on.
        assert!(nds.system.catch_up_clock(1_798_329_599_250 + 61_000, 1000));
        assert_eq!(read(&mut nds, 0xE6, 3), [0, 1, 1]);
        // With twelve hours, noon is 0 in the afternoon.
        write(&mut nds, 0x06, &[0]);
        write(&mut nds, 0x66, &[0x40, 0x30, 0x15]);
        assert_eq!(read(&mut nds, 0xE6, 3), [0x40, 0x30, 0x15]);
        write(&mut nds, 0x06, &[2]);
        assert_eq!(read(&mut nds, 0xE6, 3), [0x52, 0x30, 0x15]);
        assert_eq!(read(&mut nds, 0xA6, 3), [0x04, 0x02, 0x29]);
        // A reset.
        write(&mut nds, 0x76, &[0x5A]);
        assert_eq!(read(&mut nds, 0xF6, 1), [0x5A]);
        write(&mut nds, 0x06, &[1]);
        assert_eq!(read(&mut nds, 0xA6, 7), [0, 1, 1, 0, 0, 0, 0]);
        assert_eq!(read(&mut nds, 0xF6, 1), [0]);
    }

    #[test]
    fn alarms_interrupt() {
        let mut nds = console();
        write(&mut nds, 0x66, &[0x07, 0x29, 0x59]);
        // Every day at 7:30, on both.
        write(&mut nds, 0x46, &[0x44]);
        write(&mut nds, 0x16, &[0, 0x87, 0xB0]);
        write(&mut nds, 0x56, &[0, 0x87, 0xB0]);
        assert_eq!(read(&mut nds, 0x96, 3), [0, 0x87, 0xB0]);
        wait(&mut nds, TICKS_PER_SECOND - 200);
        assert!(!asked(&mut nds));
        assert_eq!(nds.system.read7::<u16>(0x0400_0134), 0x810F);
        wait(&mut nds, 200);
        assert!(asked(&mut nds));
        assert_eq!(nds.system.read7::<u16>(0x0400_0134), 0x810B);
        assert_eq!(read(&mut nds, 0x86, 1), [0x32]);
        assert_eq!(read(&mut nds, 0x86, 1), [0x02]);
        // Low until both are off, and then again a day later.
        write(&mut nds, 0x46, &[0x40]);
        assert_eq!(nds.system.read7::<u16>(0x0400_0134), 0x810B);
        write(&mut nds, 0x46, &[0x00]);
        assert_eq!(nds.system.read7::<u16>(0x0400_0134), 0x810F);
        write(&mut nds, 0x46, &[0x04]);
        write(&mut nds, 0x66, &[0x07, 0x59, 0x59]);
        wait(&mut nds, TICKS_PER_SECOND);
        assert!(!asked(&mut nds));
        write(&mut nds, 0x66, &[0x07, 0x29, 0x59]);
        wait(&mut nds, TICKS_PER_SECOND);
        assert!(asked(&mut nds));
        // Not heard with the unit in another mode.
        write(&mut nds, 0x46, &[0]);
        write(&mut nds, 0x46, &[4]);
        nds.system.write7(0x0400_0134, 0x0100u16);
        write(&mut nds, 0x66, &[0x07, 0x29, 0x59]);
        wait(&mut nds, TICKS_PER_SECOND);
        assert!(!asked(&mut nds));
    }

    #[test]
    fn alarms_when_the_clock_is_put_on() {
        let mut nds = console();
        let start = 1_798_329_600_000 + 7 * 3_600_000 + 29 * 60_000;
        nds.system.catch_up_clock(start, 0);
        let set = |nds: &mut Nds| {
            write(nds, 0x46, &[0]);
            write(nds, 0x46, &[4]);
            write(nds, 0x16, &[0, 0x87, 0xB0]);
        };
        set(&mut nds);
        // To 7:29:50, 7:30:10 and 7:30:30: once.
        for (after, rings) in [(50, false), (70, true), (90, false)] {
            assert!(nds.system.catch_up_clock(start + after * 1000, 1000));
            assert_eq!(asked(&mut nds), rings, "{after}");
            set(&mut nds);
        }
        // Past it, a day or a month later.
        for hours in [30, 24 * 40] {
            assert!(nds.system.catch_up_clock(start + hours * 3_600_000, 1000));
            assert!(asked(&mut nds));
            set(&mut nds);
        }
        assert!(nds.system.catch_up_clock(start + 24 * 40 * 3_600_000 + 30_000, 1000));
        assert!(!asked(&mut nds));
    }

    #[test]
    fn steady_interrupts() {
        let count = |mode: u8, frequency: u8, seconds: u64| {
            let mut nds = console();
            write(&mut nds, 0x66, &[0, 0, 0x01]);
            write(&mut nds, 0x16, &[frequency]);
            write(&mut nds, 0x46, &[mode]);
            asked(&mut nds);
            (0..seconds * 256)
                .filter(|_| {
                    wait(&mut nds, TICKS_PER_SECOND.div_ceil(256));
                    asked(&mut nds)
                })
                .count()
        };
        assert_eq!(count(1, 1, 4), 4);
        assert_eq!(count(1, 0x10, 2), 32);
        assert_eq!(count(1, 0, 2), 0);
        assert_eq!(count(3, 0, 121), 2);
        assert_eq!(count(7, 0, 121), 2);
        // Held from the first minute on.
        assert_eq!(count(2, 0, 121), 1);
        assert_eq!(count(0, 0, 61), 0);
    }

    #[test]
    fn days_round_trip() {
        for days in [-1, 0, 59, 60, 365, 10_957, 36_524, 47_482] {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }
        assert_eq!(civil_from_days(DAYS_1970_TO_2000), (2000, 1, 1));
    }
}
