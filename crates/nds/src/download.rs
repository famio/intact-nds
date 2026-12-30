//! What the firmware's DS Download Play does, for a console with no cartridge: it looks for a
//! console that offers a game, joins it, takes the game and starts it (GBATEK, "DS Wifi Nintendo
//! Beacons" and "DS Wifi Nintendo DS Download Play"). It does so by the wireless chip's registers,
//! in place of a program on the ARM7, while both CPUs sleep. The first offer found is taken, and
//! nobody checks who signed the game.

use intact_state::{snapshot, snapshot_enum};

use crate::firmware;
use crate::nds::fits;
use crate::system::{ARM7, System};
use crate::wifi::Wifi;

const IO: u32 = 0x0480_8000;
const RAM: u32 = 0x0480_4000;

// The registers.
const MODE_RST: u32 = 0x004;
const IF: u32 = 0x010;
const MACADDR: u32 = 0x018;
const BSSID: u32 = 0x020;
const AID_LOW: u32 = 0x028;
const AID_FULL: u32 = 0x02A;
const RXCNT: u32 = 0x030;
const POWER_US: u32 = 0x036;
const POWERFORCE: u32 = 0x040;
const RXBUF_BEGIN: u32 = 0x050;
const RXBUF_END: u32 = 0x052;
const RXBUF_WRCSR: u32 = 0x054;
const RXBUF_WR_ADDR: u32 = 0x056;
const RXBUF_READCSR: u32 = 0x05A;
const TXBUF_REPLY1: u32 = 0x094;
const TXBUF_LOC1: u32 = 0x0A0;
const TXREQ_SET: u32 = 0x0AE;
const RXFILTER: u32 = 0x0D0;
const BB_CNT: u32 = 0x158;
const BB_WRITE: u32 = 0x15A;
const RF_DATA2: u32 = 0x17C;
const RF_DATA1: u32 = 0x17E;
const RF_CNT: u32 = 0x184;

// Where in the chip's memory things are: what is received, a frame of our own, and two replies by
// turns, as one is being sent while the next is written.
const RECEIVED: (u32, u32) = (0x0600, 0x1F00);
const OWN: u32 = 0x0000;
const REPLIES: u32 = 0x0200;

/// The chip's header before a frame, and an IEEE header.
const CHIP_HEADER: usize = 12;
const HEADER: usize = 24;
/// Where clients send their replies to.
const TO_HOST: [u8; 6] = [0x03, 0x09, 0xBF, 0, 0, 0x10];

// Frame controls, without the bits that vary.
const ASSOCIATION_REQUEST: u16 = 0x0000;
const ASSOCIATION: u16 = 0x0010;
const BEACON: u16 = 0x0080;
const DISASSOCIATION: u16 = 0x00A0;
const AUTHENTICATION: u16 = 0x00B0;
const DEAUTHENTICATION: u16 = 0x00C0;
const COMMAND: u16 = 0x0228;
const REPLY: u16 = 0x0118;

/// The channels the consoles use among themselves.
const CHANNELS: [u8; 3] = [1, 7, 13];
/// How long each is listened to in turn, in frames: a host's beacons are some 200 ms apart.
const LISTENED: u32 = 20;
/// Beacons after which a host that has not answered is given up.
const TRIES: u32 = 8;
/// Frames after which a host that is silent is gone.
const SILENCE: u32 = 300;
/// Frames the end takes at most from when the host said so, where it sends nothing more.
const LEAVES: u32 = 30;

/// The description of the game is in this many parts of 98 bytes.
const PARTS: usize = 9;
const PART: usize = 0x62;
/// Its header, and the most either program can have: the main memory.
const GAME_HEADER: u32 = 0x160;
const MOST: u32 = 0x40_0000;
/// The frame that tells where the game goes, as far as it matters here.
const PLAN: usize = 0x38;

/// What the host tells to do.
mod command {
    pub const NAME: u8 = 1;
    /// The host has another game than the one asked for.
    pub const WRONG: u8 = 2;
    pub const PLAN: u8 = 3;
    pub const DATA: u8 = 4;
    pub const DONE: u8 = 5;
}

/// What is answered.
mod answer {
    pub const NOTHING: u8 = 0;
    pub const NAME: u8 = 7;
    pub const PLAN: u8 = 8;
    pub const DATA: u8 = 9;
    pub const ALL: u8 = 10;
    pub const DONE: u8 = 11;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Stage {
    #[default]
    Off,
    Looking,
    Authenticating,
    Associating,
    Joined,
    /// Everything is here and the host has said that is all.
    Leaving,
    /// The game can start.
    Done,
}
snapshot_enum!(Stage { Off, Looking, Authenticating, Associating, Joined, Leaving, Done });

/// The host, as its beacon has it.
#[derive(Clone, Debug, Default, PartialEq)]
struct Host {
    address: [u8; 6],
    game: u32,
    stream: u16,
    interval: u16,
    capability: u16,
    /// How much of the game is in a packet.
    packet: u32,
}
snapshot!(Host {
    address: [u8; 6],
    game: u32,
    stream: u16,
    interval: u16,
    capability: u16,
    packet: u32,
});

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Download {
    stage: Stage,
    channel: u8,
    /// Frames since the host was last heard, or in this stage.
    waited: u32,
    tries: u32,
    host: Host,
    /// The parts of the game's description, and which have come.
    description: Vec<u8>,
    described: u16,
    /// Which part of the user's name is next.
    name_part: u8,
    reply: Vec<u8>,
    second: bool,
    /// Where the game goes, once told, and which of its packets have come.
    plan: Vec<u8>,
    got: Vec<bool>,
    left: u32,
}
snapshot!(Download {
    stage: Stage,
    channel: u8,
    waited: u32,
    tries: u32,
    host: Host,
    description: Vec<u8>,
    described: u16,
    name_part: u8,
    reply: Vec<u8>,
    second: bool,
    plan: Vec<u8>,
    got: Vec<bool>,
    left: u32,
});

/// What a console without a cartridge is at, for the host to show.
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct Progress {
    /// Another console has been found, and joined.
    pub joined: bool,
    /// The game's name, once known.
    pub title: String,
    /// Its packets that have come, of how many; none before it starts to come.
    pub got: u32,
    /// All its packets.
    pub total: u32,
}

/// One of the game's three pieces: where it goes at first and in the end, and its size.
struct Piece {
    at_first: u32,
    to: u32,
    size: u32,
}

/// The game as it is once it has come: its header, and each CPU's program with where it starts and
/// goes.
pub(crate) struct Game {
    pub header: Vec<u8>,
    pub codes: [(u32, u32, Vec<u8>); 2],
}

fn half(bytes: &[u8], at: usize) -> u16 {
    bytes.get(at..at + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
}

fn word(bytes: &[u8], at: usize) -> u32 {
    half(bytes, at) as u32 | (half(bytes, at + 2) as u32) << 16
}

/// The element `tag` of a management frame, from where its elements start.
fn element(mut bytes: &[u8], tag: u8) -> Option<&[u8]> {
    while let [this, length, rest @ ..] = bytes {
        let content = rest.get(..*length as usize)?;
        if *this == tag {
            return Some(content);
        }
        bytes = &rest[*length as usize..];
    }
    None
}

impl Download {
    /// Whether a state left everything as it can be.
    pub fn sane(&self) -> bool {
        self.host.packet <= 0x800
            && self.description.len() <= PARTS * PART
            && self.reply.len() <= 0x20
            && self.name_part < 5
            && (self.got.is_empty() || self.plan_fits() && self.got.len() as u32 == self.packets())
            && self.left as usize == self.got.iter().filter(|&&got| !got).count()
            && (!matches!(self.stage, Stage::Leaving | Stage::Done)
                || !self.got.is_empty() && self.left == 0)
    }

    pub fn progress(&self) -> Progress {
        // It is in two of the parts.
        let title = if self.described >> 5 & 3 == 3 {
            let units = (0..48).map(|n| half(&self.description, 0x238 + n * 2));
            let units: Vec<u16> = units.take_while(|&unit| unit != 0).collect();
            String::from_utf16_lossy(&units).trim().replace('\n', " ")
        } else {
            String::new()
        };
        let total = self.got.len() as u32;
        let joined = matches!(self.stage, Stage::Joined | Stage::Leaving | Stage::Done);
        Progress { joined, title, got: total - self.left, total }
    }

    fn piece(&self, n: usize) -> Piece {
        let at = 0xC + n * 0x10;
        let word = |more: usize| word(&self.plan, at + more);
        Piece { at_first: word(0), to: word(4), size: word(8) }
    }

    /// Whether each piece has a place in main memory to come to, and the programs where they go.
    fn plan_fits(&self) -> bool {
        self.plan.len() == PLAN
            && self.host.packet > 0
            && self.piece(0).size == GAME_HEADER
            && (0..3).map(|n| self.piece(n)).all(|piece| {
                let end = piece.at_first as u64 + piece.size as u64;
                piece.size <= MOST && piece.at_first >= 0x0200_0000 && end <= 0x0280_0000
            })
            && [1, 2].map(|n| self.piece(n)).iter().all(|piece| fits(piece.to, piece.size))
            && self.packets() <= 0xFFFF
    }

    fn packets(&self) -> u32 {
        (0..3).map(|n| self.piece(n).size.div_ceil(self.host.packet)).sum()
    }

    /// Where packet `n` goes, and how much is in it.
    fn place(&self, mut n: u32) -> Option<(u32, u32)> {
        for piece in (0..3).map(|n| self.piece(n)) {
            let packets = piece.size.div_ceil(self.host.packet);
            if n < packets {
                let at = n * self.host.packet;
                return Some((piece.at_first + at, (piece.size - at).min(self.host.packet)));
            }
            n -= packets;
        }
        None
    }

    fn look(&mut self) {
        let channel = self.channel;
        *self = Self { stage: Stage::Looking, channel, ..Self::default() };
    }

    /// Once a frame.
    fn tick(&mut self, system: &mut System) {
        self.waited = self.waited.saturating_add(1);
        match self.stage {
            Stage::Off => {
                self.start(system);
                self.look();
            }
            Stage::Looking if self.waited > LISTENED => {
                self.waited = 0;
                let now = CHANNELS.iter().position(|&channel| channel == self.channel);
                self.tune(system, CHANNELS[now.map_or(0, |n| (n + 1) % 3)]);
            }
            Stage::Authenticating | Stage::Associating | Stage::Joined if self.waited > SILENCE => {
                self.leave_network(system);
            }
            Stage::Leaving if self.waited > LEAVES => {
                self.stage = Stage::Done;
            }
            _ => {}
        }
    }

    /// Turns the chip on, listening to all there is.
    fn start(&mut self, system: &mut System) {
        put(system, MODE_RST, 1);
        put(system, POWER_US, 0);
        put(system, POWERFORCE, 0x8000);
        let flash = &system.spi.flash.data;
        let basebands = flash[0x64..0x64 + 0x69].to_vec();
        let address = firmware::address(flash);
        put(system, RF_CNT, flash_byte(system, firmware::RADIO + 1) as u16);
        for (n, value) in basebands.into_iter().enumerate() {
            baseband(system, n as u8, value);
        }
        put_all(system, IO + MACADDR, &address);
        put(system, RXBUF_BEGIN, 0x4000 + RECEIVED.0 as u16);
        put(system, RXBUF_END, 0x4000 + RECEIVED.1 as u16);
        put(system, RXBUF_WR_ADDR, RECEIVED.0 as u16 / 2);
        put(system, RXBUF_READCSR, RECEIVED.0 as u16 / 2);
        put(system, RXCNT, 0x8001);
        put(system, TXREQ_SET, 0xF);
        self.tune(system, CHANNELS[0]);
        self.listen_to_all(system);
    }

    fn listen_to_all(&self, system: &mut System) {
        put(system, AID_LOW, 0);
        put(system, AID_FULL, 0);
        put_all(system, IO + BSSID, &[0; 6]);
        put(system, RXFILTER, 0x0181);
    }

    fn leave_network(&mut self, system: &mut System) {
        put(system, TXBUF_REPLY1, 0);
        self.look();
        self.listen_to_all(system);
    }

    /// Goes to `channel` by the firmware's settings for this radio.
    fn tune(&mut self, system: &mut System, channel: u8) {
        self.channel = channel;
        let at = channel as usize;
        if flash_byte(system, firmware::RADIO) == 3 {
            let first = firmware::RADIO_SETTINGS + flash_byte(system, firmware::RADIO + 2) as usize;
            let basebands = flash_byte(system, first) as usize;
            let radios = flash_byte(system, firmware::RADIO + 3) as usize;
            for n in 0..basebands + radios {
                let index = flash_byte(system, first + 1 + n * 15);
                let value = flash_byte(system, first + 1 + n * 15 + at);
                if n < basebands {
                    baseband(system, index, value);
                } else {
                    put(system, RF_DATA1, u16::from_le_bytes([value, index]));
                    put(system, RF_DATA2, 5);
                }
            }
        } else {
            for at in [0, 3].map(|part| firmware::CHANNELS + (at - 1) * 6 + part) {
                let [low, middle, high] = [0, 1, 2].map(|n| flash_byte(system, at + n));
                put(system, RF_DATA1, u16::from_le_bytes([low, middle]));
                put(system, RF_DATA2, high as u16);
            }
        }
    }

    /// Takes what has come out of the receive buffer.
    fn receive(&mut self, system: &mut System) {
        let mut read = 0;
        while !matches!(self.stage, Stage::Off | Stage::Done) {
            let mut at = get(system, RXBUF_READCSR) as u32 * 2;
            let end = get(system, RXBUF_WRCSR);
            if at == end as u32 * 2 {
                break;
            }
            // Only a damaged state has them where they do not meet.
            if read >= RECEIVED.1 - RECEIVED.0 {
                put(system, RXBUF_READCSR, end);
                break;
            }
            let mut next = |system: &mut System| {
                let half = system.wifi_read16(RAM + at);
                at += 2;
                if at >= RECEIVED.1 {
                    at = RECEIVED.0;
                }
                half
            };
            let header: [u16; CHIP_HEADER / 2] = std::array::from_fn(|_| next(system));
            let length = header[4] as usize;
            let halves = length.next_multiple_of(4) / 2;
            read += (CHIP_HEADER + halves * 2) as u32;
            let mut frame: Vec<u8> = (0..halves).flat_map(|_| next(system).to_le_bytes()).collect();
            frame.truncate(length);
            put(system, RXBUF_READCSR, at as u16 / 2);
            if frame.len() >= HEADER {
                self.hear(system, &frame);
            }
        }
    }

    fn hear(&mut self, system: &mut System, frame: &[u8]) {
        let (kind, from, body) = (half(frame, 0) & 0x03FC, &frame[10..16], &frame[HEADER..]);
        if kind == BEACON {
            return self.hear_beacon(system, frame);
        }
        if self.stage == Stage::Looking || from != self.host.address {
            return;
        }
        match (kind, self.stage) {
            // The host's yes to the first request, and to the second, with our number.
            (AUTHENTICATION, Stage::Authenticating) => {
                if half(body, 2) == 2 && half(body, 4) == 0 {
                    (self.stage, self.tries, self.waited) = (Stage::Associating, 0, 0);
                    self.associate(system);
                }
            }
            (ASSOCIATION, Stage::Associating) => {
                let number = half(body, 4) & 0x3FFF;
                if half(body, 2) == 0 && (1..16).contains(&number) {
                    put(system, AID_LOW, number);
                    put(system, AID_FULL, number);
                    (self.stage, self.waited) = (Stage::Joined, 0);
                    self.answer(system, answer::NOTHING, &[]);
                }
            }
            (DEAUTHENTICATION | DISASSOCIATION, Stage::Leaving) => self.stage = Stage::Done,
            (DEAUTHENTICATION | DISASSOCIATION, _) => self.leave_network(system),
            (COMMAND, Stage::Joined | Stage::Leaving) => {
                self.waited = 0;
                self.obey(system, body);
            }
            _ => {}
        }
    }

    fn hear_beacon(&mut self, system: &mut System, frame: &[u8]) {
        let body = &frame[HEADER..];
        let from: [u8; 6] = frame[10..16].try_into().unwrap();
        let nintendo = |info: &&[u8]| info.len() >= 0x18 && info[..4] == [0, 9, 0xBF, 0];
        // Behind the time, the interval and what the network can do.
        let Some(info) = body.get(12..).and_then(|b| element(b, 0xDD)).filter(nintendo) else {
            return;
        };
        let offered = info[0x13] == 0x0B;
        let host = Host {
            address: from,
            game: word(info, 0xC),
            stream: half(info, 0x10),
            interval: half(body, 8),
            capability: half(body, 10),
            packet: (half(info, 0x14) as u32).saturating_sub(6).min(0x800),
        };
        if self.stage == Stage::Looking {
            if !offered || host.packet == 0 {
                return;
            }
            put_all(system, IO + BSSID, &from);
            put(system, RXFILTER, 0x0180);
            self.host = host;
            (self.stage, self.waited, self.tries) = (Stage::Authenticating, 0, 0);
        } else if from != self.host.address {
            return;
        } else if (host.game, host.stream) != (self.host.game, self.host.stream) {
            // It has gone on to something else.
            if self.stage != Stage::Leaving {
                self.leave_network(system);
            }
            return;
        }
        if offered {
            self.describe(info);
        }
        match self.stage {
            Stage::Authenticating | Stage::Associating if self.tries >= TRIES => {
                self.leave_network(system);
            }
            // Hosts listen for these for a while after each beacon.
            Stage::Authenticating => {
                self.tries += 1;
                self.manage(system, AUTHENTICATION, &[0, 0, 1, 0, 0, 0]);
            }
            Stage::Associating => {
                self.tries += 1;
                self.associate(system);
            }
            Stage::Joined => self.waited = 0,
            _ => {}
        }
    }

    /// Takes the part of the game's description a beacon has.
    fn describe(&mut self, info: &[u8]) {
        let (Some(part), Some(bytes)) = (info.get(0x1F), info.get(0x26..0x26 + PART)) else {
            return;
        };
        let part = *part as usize;
        let sum = (0x22..0x88).step_by(2).map(|at| half(info, at) as u32).sum::<u32>();
        let sum = !(sum + (sum >> 16)) as u16;
        if part < PARTS && sum == half(info, 0x20) {
            self.description.resize(PARTS * PART, 0);
            self.description[part * PART..][..PART].copy_from_slice(bytes);
            self.described |= 1 << part;
        }
    }

    fn associate(&mut self, system: &mut System) {
        let mut body = vec![0x21, 0, 1, 0, 0, 0x20];
        body.extend(self.host.game.to_le_bytes());
        body.extend(self.host.stream.to_le_bytes());
        body.extend([0; 0x1A]);
        body.extend([1, 2, 0x82, 0x84]);
        self.manage(system, ASSOCIATION_REQUEST, &body);
    }

    /// Sends the host a management frame.
    fn manage(&mut self, system: &mut System, control: u16, body: &[u8]) {
        let bytes = self.frame(system, control, self.host.address, body);
        put_all(system, RAM + OWN, &bytes);
        put(system, TXBUF_LOC1, 0x8000 | OWN as u16 / 2);
    }

    /// A frame to the host with the chip's header before it; the chip numbers it.
    fn frame(&self, system: &System, control: u16, last: [u8; 6], body: &[u8]) -> Vec<u8> {
        let mut frame = vec![0; CHIP_HEADER];
        // 2 Mbit/s, and the length with the checksum.
        frame[8] = 0x14;
        frame[10..12].copy_from_slice(&((HEADER + body.len() + 4) as u16).to_le_bytes());
        frame.extend(control.to_le_bytes());
        frame.extend([0; 2]);
        frame.extend(self.host.address);
        frame.extend(firmware::address(&system.spi.flash.data));
        frame.extend(last);
        frame.extend([0; 2]);
        frame.extend(body);
        frame
    }

    /// Has `kind` answered to the commands from the next on.
    fn answer(&mut self, system: &mut System, kind: u8, more: &[u8]) {
        // Its size in halfwords.
        let mut reply = vec![4, 0x81, kind];
        reply.extend(more);
        reply.resize(10, 0);
        self.reply = reply;
        self.reply(system);
    }

    fn reply(&mut self, system: &mut System) {
        self.second = !self.second;
        let at = REPLIES + self.second as u32 * 0x100;
        let bytes = self.frame(system, REPLY, TO_HOST, &self.reply);
        put_all(system, RAM + at, &bytes);
        put(system, TXBUF_REPLY1, 0x8000 | at as u16 / 2);
    }

    /// Does what a command says, and has the answer ready for the next.
    fn obey(&mut self, system: &mut System, body: &[u8]) {
        let own = 1 << (get(system, AID_LOW) & 0xF);
        if half(body, 2) & own == 0 {
            // It wasn't answered either.
            return;
        }
        if self.stage == Stage::Leaving {
            // The last answer went out with this one.
            self.manage(system, DEAUTHENTICATION, &[3, 0]);
            // The frames it takes to go out.
            self.waited = LEAVES - 1;
            return;
        }
        let size = body.get(4).map_or(0, |&halves| halves as usize * 2);
        let content = body.get(6..6 + size).unwrap_or(&[]);
        let addressed = body.get(5).is_some_and(|flags| flags & 0x10 != 0);
        let to = half(body, 6 + size);
        let others = addressed && to != 0 && to & own == 0;
        let Some((&kind, data)) = content.split_first().filter(|_| !others) else {
            return self.reply(system);
        };
        match kind {
            command::NAME if self.got.is_empty() => {
                let part = self.name_part;
                self.name_part = (part + 1) % 5;
                let more = [&[part][..], &self.name(system, part)].concat();
                self.answer(system, answer::NAME, &more);
            }
            command::WRONG => self.leave_network(system),
            command::PLAN if data.len() >= PLAN => {
                if self.plan != data[..PLAN] {
                    self.plan = data[..PLAN].to_vec();
                    self.got = Vec::new();
                    if self.plan_fits() {
                        self.got = vec![false; self.packets() as usize];
                    }
                    self.left = self.got.len() as u32;
                }
                if self.got.is_empty() {
                    return self.leave_network(system);
                }
                self.answer(system, answer::PLAN, &[]);
            }
            command::DATA if !self.got.is_empty() => {
                self.take(system, half(data, 2), data.get(4..).unwrap_or(&[]));
                if self.left == 0 {
                    return self.answer(system, answer::ALL, &[]);
                }
                let total = self.got.len();
                let wanted = self.got.iter().position(|&got| !got).unwrap_or(total) as u16;
                let count = total as u16 - self.left as u16;
                let more = [wanted.to_le_bytes(), count.to_le_bytes()].concat();
                self.answer(system, answer::DATA, &more);
            }
            command::DONE if !self.got.is_empty() && self.left == 0 => {
                (self.stage, self.waited) = (Stage::Leaving, 0);
                self.answer(system, answer::DONE, &[]);
            }
            _ => self.reply(system),
        }
    }

    fn take(&mut self, system: &mut System, n: u16, bytes: &[u8]) {
        let Some((at, size)) = self.place(n as u32) else { return };
        let Some(bytes) = bytes.get(..size as usize) else { return };
        if !std::mem::replace(&mut self.got[n as usize], true) {
            self.left -= 1;
            for (n, &byte) in bytes.iter().enumerate() {
                system.poke(at + n as u32, byte);
            }
        }
    }

    /// Part `part` of who this console's user is: six bytes.
    fn name(&self, system: &System, part: u8) -> [u8; 6] {
        let settings = firmware::settings(&system.spi.flash.data).map_or(&[][..], |(_, user)| user);
        let letters = (half(settings, 0x1A) as usize).min(10);
        let letter = |n: usize| if n < letters { half(settings, 6 + n * 2) } else { 0 };
        let mut out = [0; 6];
        if part == 0 {
            out[..4].copy_from_slice(&self.host.game.to_le_bytes());
            out[4] = settings.get(2).copied().unwrap_or(0) & 0xF;
            out[5] = letters as u8;
            return out;
        }
        let first = (part as usize - 1) * 3;
        let halves = match part {
            4 => [letter(first), 1, 0],
            _ => [0, 1, 2].map(|n| letter(first + n)),
        };
        for (to, half) in out.chunks_mut(2).zip(halves) {
            to.copy_from_slice(&half.to_le_bytes());
        }
        out
    }

    /// The game, once it can start.
    pub fn game(&self, system: &System) -> Option<Game> {
        if self.stage != Stage::Done {
            return None;
        }
        let piece = |n: usize| {
            let Piece { at_first, to, size } = self.piece(n);
            let byte = |at: u32| system.main[(at_first + at) as usize & (system.main.len() - 1)];
            (to, (0..size).map(byte).collect::<Vec<u8>>())
        };
        let code = |n: usize| {
            let (to, bytes) = piece(n + 1);
            (word(&self.plan, n * 4), to, bytes)
        };
        Some(Game { header: piece(0).1, codes: [code(0), code(1)] })
    }

    /// Turns the chip off, but for the console's number in the network, by which a game may know
    /// its player.
    pub fn end(system: &mut System) {
        let numbers = [AID_LOW, AID_FULL].map(|at| (at, get(system, at)));
        system.wifi = Wifi::new();
        numbers.into_iter().for_each(|(at, number)| put(system, at, number));
        system.wifi_moved();
    }

    /// What the firmware leaves of the host for the game, from 27FFC40h on.
    pub fn origin(&self) -> [u8; 0x40] {
        let mut out = [0; 0x40];
        let mut put = |at: usize, bytes: &[u8]| out[at..at + bytes.len()].copy_from_slice(bytes);
        put(0, &2u16.to_le_bytes());
        put(2, &0x60u16.to_le_bytes());
        put(4, &0x82u16.to_le_bytes());
        put(6, &self.host.address);
        put(0xC, &0x20u16.to_le_bytes());
        put(0xE, &self.host.game.to_le_bytes());
        put(0x12, &self.host.stream.to_le_bytes());
        put(0x2E, &self.host.capability.to_le_bytes());
        put(0x30, &3u16.to_le_bytes());
        put(0x32, &3u16.to_le_bytes());
        put(0x34, &self.host.interval.to_le_bytes());
        put(0x36, &2u16.to_le_bytes());
        put(0x38, &(self.channel as u16).to_le_bytes());
        out
    }
}

fn flash_byte(system: &System, at: usize) -> u8 {
    system.spi.flash.data.get(at).copied().unwrap_or(0)
}

fn get(system: &mut System, at: u32) -> u16 {
    system.wifi_read16(IO + at)
}

fn put(system: &mut System, at: u32, value: u16) {
    system.wifi_write16(IO + at, value);
}

fn put_all(system: &mut System, at: u32, bytes: &[u8]) {
    for (n, pair) in bytes.chunks(2).enumerate() {
        let value = u16::from_le_bytes([pair[0], pair.get(1).copied().unwrap_or(0)]);
        system.wifi_write16(at + n as u32 * 2, value);
    }
}

fn baseband(system: &mut System, index: u8, value: u8) {
    put(system, BB_WRITE, value as u16);
    put(system, BB_CNT, 0x5000 | index as u16);
}

impl System {
    /// The chip may have something for a console without a cartridge.
    #[cold]
    #[inline(never)]
    pub(crate) fn download_hears(&mut self) {
        if let Some(mut download) = self.download.take() {
            let asked = get(self, IF);
            put(self, IF, asked);
            download.receive(self);
            self.download = Some(download);
        }
    }

    /// A frame is over.
    #[cold]
    #[inline(never)]
    pub(crate) fn download_ticks(&mut self) {
        if let Some(mut download) = self.download.take() {
            self.power[ARM7] |= 2;
            download.tick(self);
            self.download = Some(download);
        }
    }
}
