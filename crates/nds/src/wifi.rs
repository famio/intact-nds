//! The wireless chip (GBATEK, "DS Wireless Communications"): its registers and 8 KB of memory,
//! its timers, and the frames it sends and hears. A frame another console sends is known here
//! from when its preamble starts, which is at least [`AHEAD`] before anything comes of it, but for
//! [`Wifi::starts`]: that is what lets consoles run one after another (see [`crate::party`]).

use std::collections::VecDeque;

use intact_state::{snapshot, snapshot_enum};

use crate::firmware;
use crate::mem::{Unit, part};
use crate::system::{ARM7, NEVER, Ram, System, irq, ram};

const RAM_SIZE: usize = 0x2000;
/// The clock's ticks in a second.
const HZ: u128 = 67_027_964;
/// Ticks in a microsecond, for what is short.
const US: u64 = 67;
/// The time a frame's data starts after its preamble does, at least.
pub const AHEAD: u64 = SHORT_PREAMBLE * US;

// In microseconds.
const LONG_PREAMBLE: u64 = 192;
const SHORT_PREAMBLE: u64 = 96;
/// Between a frame and the answer to it.
const ANSWER_GAP: u64 = 10;
/// How long the air has to have been free for a new frame.
const FREE_GAP: u64 = 50;
/// What more a sender waits, some number of times.
const BACK_OFF: u64 = 20;
/// How long a sender waits for the acknowledgement of its frame.
const ACK_WAIT: u64 = 400;
/// The time from asking the chip for its power until it has it: a guess.
const WAKE: u64 = 1000;
/// Before a command's first reply, and before each.
const REPLY_GAP: u64 = 16;
const REPLY_SPACE: u64 = 10;

/// The rates, as the headers have them.
const SLOW: u8 = 0x0A;
const FAST: u8 = 0x14;

const FCS: usize = 4;
/// The headers the chip has before a frame, sent or received.
const CHIP_HEADER: usize = 12;
/// An IEEE header.
const HEADER: usize = 24;

// Where a multiplayer exchange's frames go.
const TO_CLIENTS: [u8; 6] = [0x03, 0x09, 0xBF, 0, 0, 0];
const TO_HOST: [u8; 6] = [0x03, 0x09, 0xBF, 0, 0, 0x10];
const ACK_TO_CLIENTS: [u8; 6] = [0x03, 0x09, 0xBF, 0, 0, 0x03];

// Their frame controls.
const CMD: u16 = 0x0228;
const CMD_ACK: u16 = 0x0218;
const REPLY: u16 = 0x0118;
const EMPTY_REPLY: u16 = 0x0158;
/// The acknowledgement of a frame to one console, which no program sees.
const ACK: u16 = 0x00D4;

// W_IF's bits.
const RECEIVED: u16 = 1 << 0;
const SENT: u16 = 1 << 1;
const COUNTED: u16 = 1 << 2;
const SEND_ERROR: u16 = 1 << 3;
const COUNT_HALF: u16 = 1 << 4;
const ERRORS_HALF: u16 = 1 << 5;
const RECEIVING: u16 = 1 << 6;
const SENDING: u16 = 1 << 7;
const WRITES_DONE: u16 = 1 << 8;
const READS_DONE: u16 = 1 << 9;
const AWAKE: u16 = 1 << 11;
const CMD_DONE: u16 = 1 << 12;
const AFTER_BEACON: u16 = 1 << 13;
const BEACON: u16 = 1 << 14;
const BEFORE_BEACON: u16 = 1 << 15;

/// The registers' addresses that are used here by name.
mod reg {
    pub const ID: usize = 0x000;
    pub const MODE_RST: usize = 0x004;
    pub const TXSTATCNT: usize = 0x008;
    pub const IF: usize = 0x010;
    pub const IE: usize = 0x012;
    pub const MACADDR: usize = 0x018;
    pub const BSSID: usize = 0x020;
    pub const AID_LOW: usize = 0x028;
    pub const TX_RETRYLIMIT: usize = 0x02C;
    pub const RXCNT: usize = 0x030;
    pub const POWER_US: usize = 0x036;
    pub const POWER_TX: usize = 0x038;
    pub const POWERSTATE: usize = 0x03C;
    pub const POWERFORCE: usize = 0x040;
    pub const RANDOM: usize = 0x044;
    pub const RXBUF_BEGIN: usize = 0x050;
    pub const RXBUF_END: usize = 0x052;
    pub const RXBUF_WRCSR: usize = 0x054;
    pub const RXBUF_WR_ADDR: usize = 0x056;
    pub const RXBUF_RD_ADDR: usize = 0x058;
    pub const RXBUF_READCSR: usize = 0x05A;
    pub const RXBUF_COUNT: usize = 0x05C;
    pub const RXBUF_RD_DATA: usize = 0x060;
    pub const RXBUF_GAP: usize = 0x062;
    pub const RXBUF_GAPDISP: usize = 0x064;
    pub const TXBUF_WR_ADDR: usize = 0x068;
    pub const TXBUF_COUNT: usize = 0x06C;
    pub const TXBUF_WR_DATA: usize = 0x070;
    pub const TXBUF_GAP: usize = 0x074;
    pub const TXBUF_GAPDISP: usize = 0x076;
    pub const TXBUF_BEACON: usize = 0x080;
    pub const TXBUF_TIM: usize = 0x084;
    pub const LISTENCOUNT: usize = 0x088;
    pub const BEACONINT: usize = 0x08C;
    pub const LISTENINT: usize = 0x08E;
    pub const TXBUF_CMD: usize = 0x090;
    pub const TXBUF_REPLY1: usize = 0x094;
    pub const TXBUF_REPLY2: usize = 0x098;
    pub const TXBUF_LOC1: usize = 0x0A0;
    pub const TXBUF_LOC2: usize = 0x0A4;
    pub const TXBUF_LOC3: usize = 0x0A8;
    pub const TXREQ_RESET: usize = 0x0AC;
    pub const TXREQ_SET: usize = 0x0AE;
    pub const TXREQ_READ: usize = 0x0B0;
    pub const TXBUF_RESET: usize = 0x0B4;
    pub const TXBUSY: usize = 0x0B6;
    pub const TXSTAT: usize = 0x0B8;
    pub const PREAMBLE: usize = 0x0BC;
    pub const CMD_TOTALTIME: usize = 0x0C0;
    pub const CMD_REPLYTIME: usize = 0x0C4;
    pub const RXFILTER: usize = 0x0D0;
    pub const RX_LEN_CROP: usize = 0x0DA;
    pub const US_COUNTCNT: usize = 0x0E8;
    pub const US_COMPARECNT: usize = 0x0EA;
    pub const CMD_COUNTCNT: usize = 0x0EE;
    pub const US_COMPARE: usize = 0x0F0;
    pub const US_COUNT: usize = 0x0F8;
    pub const CONTENTFREE: usize = 0x10C;
    pub const PRE_BEACON: usize = 0x110;
    pub const CMD_COUNT: usize = 0x118;
    pub const BEACON_COUNT: usize = 0x11C;
    pub const POST_BEACON: usize = 0x134;
    pub const BB_CNT: usize = 0x158;
    pub const BB_WRITE: usize = 0x15A;
    pub const BB_READ: usize = 0x15C;
    pub const RF_DATA2: usize = 0x17C;
    pub const RF_DATA1: usize = 0x17E;
    pub const RF_CNT: usize = 0x184;
    pub const TX_HDR_CNT: usize = 0x194;
    pub const RF_PINS: usize = 0x19C;
    pub const RXSTAT_INC_IF: usize = 0x1A8;
    pub const RXSTAT_INC_IE: usize = 0x1AA;
    pub const RXSTAT_OVF_IF: usize = 0x1AC;
    pub const RXSTAT_OVF_IE: usize = 0x1AE;
    pub const RXSTAT: usize = 0x1B0;
    pub const TX_ERR_COUNT: usize = 0x1C0;
    pub const RX_COUNT: usize = 0x1C4;
    pub const CMD_STAT: usize = 0x1D0;
    pub const CMD_STAT_END: usize = 0x1DE;
    pub const TX_SEQNO: usize = 0x210;
    pub const RF_STATUS: usize = 0x214;
    pub const IF_SET: usize = 0x21C;
    pub const RAM_DISABLE: usize = 0x220;
    pub const RXTX_ADDR: usize = 0x268;
}
use reg::*;

/// The registers that keep what is written: the first of a run, the last, the bits that can be
/// written, and what is there at first. All others read as not there, but for those with a
/// meaning of their own.
const REGISTERS: &[(usize, usize, u16, u16)] = &[
    (MODE_RST, MODE_RST, 0x9FFF, 0),
    (0x006, 0x006, 0x007F, 0),
    (TXSTATCNT, 0x00A, 0xFFFF, 0),
    (IE, IE, 0xFFFF, 0),
    (MACADDR, 0x01C, 0xFFFF, 0),
    (BSSID, 0x024, 0xFFFF, 0),
    (AID_LOW, AID_LOW, 0x000F, 0),
    (0x02A, 0x02A, 0x07FF, 0),
    (TX_RETRYLIMIT, TX_RETRYLIMIT, 0xFFFF, 0x0707),
    (0x02E, 0x02E, 0x0001, 0),
    (RXCNT, RXCNT, 0xFF0E, 0),
    (0x032, 0x032, 0xFFFF, 0),
    (0x034, 0x034, 0, 0),
    (POWER_US, POWER_US, 0x0003, 1),
    (POWER_TX, POWER_TX, 0x0007, 3),
    (POWERSTATE, POWERSTATE, 0x0003, 0x0200),
    (POWERFORCE, POWERFORCE, 0x8001, 0),
    (0x048, 0x048, 0x0003, 0),
    (RXBUF_BEGIN, RXBUF_BEGIN, 0xFFFF, 0x4000),
    (RXBUF_END, RXBUF_END, 0xFFFF, 0x4800),
    (RXBUF_WRCSR, RXBUF_WRCSR, 0, 0),
    (RXBUF_WR_ADDR, RXBUF_WR_ADDR, 0x0FFF, 0),
    (RXBUF_RD_ADDR, RXBUF_RD_ADDR, 0x1FFE, 0),
    (RXBUF_READCSR, RXBUF_COUNT, 0x0FFF, 0),
    (RXBUF_RD_DATA, RXBUF_RD_DATA, 0, 0),
    (RXBUF_GAP, RXBUF_GAP, 0x1FFE, 0),
    (RXBUF_GAPDISP, RXBUF_GAPDISP, 0x0FFF, 0),
    (TXBUF_WR_ADDR, TXBUF_WR_ADDR, 0x1FFE, 0),
    (TXBUF_COUNT, TXBUF_COUNT, 0x0FFF, 0),
    (TXBUF_GAP, TXBUF_GAP, 0x1FFE, 0),
    (TXBUF_GAPDISP, TXBUF_GAPDISP, 0x0FFF, 0),
    (TXBUF_BEACON, TXBUF_BEACON, 0xFFFF, 0),
    (TXBUF_TIM, TXBUF_TIM, 0x00FF, 0),
    (LISTENCOUNT, LISTENCOUNT, 0x00FF, 0),
    (BEACONINT, BEACONINT, 0x03FF, 0x0064),
    (LISTENINT, LISTENINT, 0x00FF, 0),
    (TXBUF_CMD, TXBUF_CMD, 0xFFFF, 0),
    (TXBUF_REPLY1, TXBUF_REPLY1, 0xFFFF, 0),
    (TXBUF_REPLY2, TXBUF_REPLY2, 0, 0),
    (0x09C, 0x09C, 0xFFFF, 0x0050),
    (TXBUF_LOC1, TXBUF_LOC1, 0xFFFF, 0),
    (TXBUF_LOC2, TXBUF_LOC2, 0xFFFF, 0),
    (TXBUF_LOC3, TXBUF_LOC3, 0xFFFF, 0),
    (TXREQ_READ, TXREQ_READ, 0, 0x0010),
    (TXBUSY, 0x0BA, 0, 0),
    (PREAMBLE, PREAMBLE, 0x0003, 1),
    (CMD_TOTALTIME, CMD_TOTALTIME, 0xFFFF, 0),
    (CMD_REPLYTIME, CMD_REPLYTIME, 0xFFFF, 0),
    (0x0C8, 0x0C8, 0, 0),
    (RXFILTER, RXFILTER, 0x1FFF, 0x0401),
    (0x0D4, 0x0D4, 0x0003, 1),
    (0x0D8, 0x0D8, 0x0FFF, 4),
    (RX_LEN_CROP, RX_LEN_CROP, 0xFFFF, 0x0602),
    (0x0E0, 0x0E0, 0x000F, 8),
    (US_COUNTCNT, US_COMPARECNT, 0x0001, 0),
    (0x0EC, 0x0EC, 0x3F1F, 0x3F03),
    (CMD_COUNTCNT, CMD_COUNTCNT, 0x0001, 1),
    (US_COMPARE, US_COMPARE, 0xFC00, 0xFC00),
    (0x0F2, 0x0F6, 0xFFFF, 0xFFFF),
    (0x100, 0x106, 0, 0),
    (PRE_BEACON, PRE_BEACON, 0xFFFF, 0),
    (BEACON_COUNT, BEACON_COUNT, 0xFFFF, 0),
    (0x120, 0x120, 0x81FF, 0x0048),
    (0x122, 0x122, 0xFFFF, 0x4840),
    (0x124, 0x124, 0xFFFF, 0),
    (0x126, 0x126, 0, 0x0080),
    (0x128, 0x128, 0xFFFF, 0),
    (0x12A, 0x12A, 0, 0x1000),
    (0x130, 0x130, 0x0FFF, 0x0142),
    (0x132, 0x132, 0x8FFF, 0x8064),
    (POST_BEACON, POST_BEACON, 0xFFFF, 0xFFFF),
    (0x140, 0x140, 0xFFFF, 0),
    (0x142, 0x142, 0xFFFF, 0x2443),
    (0x144, 0x144, 0x00FF, 0x0042),
    (0x146, 0x14A, 0x00FF, 0x0016),
    (0x14C, 0x14C, 0xFFFF, 0x162C),
    (0x150, 0x150, 0xFF3F, 0x0204),
    (0x154, 0x154, 0x7A7F, 0x0058),
    (BB_WRITE, BB_WRITE, 0x00FF, 0),
    (BB_READ, BB_READ, 0, 0x00B5),
    // The chip's two others answer at once here.
    (0x15E, 0x15E, 0, 0),
    (0x160, 0x160, 0x4100, 0x0100),
    (0x168, 0x168, 0x800F, 0x800D),
    (0x16A, 0x16A, 0, 1),
    (0x170, 0x176, 0, 0),
    (RF_DATA2, RF_DATA2, 0xFFFF, 0x0800),
    (RF_DATA1, RF_DATA1, 0xFFFF, 0xC008),
    (0x180, 0x180, 0, 0),
    (RF_CNT, RF_CNT, 0x413F, 0x0018),
    (0x190, 0x190, 0xFFFF, 0),
    (TX_HDR_CNT, TX_HDR_CNT, 0x0007, 0),
    (0x198, 0x198, 0x000F, 0),
    (RF_PINS, RF_PINS, 0, 0x0004),
    (0x1A0, 0x1A0, 0x0933, 0),
    (0x1A2, 0x1A2, 0x0003, 1),
    (0x1A4, 0x1A4, 0xFFFF, 0),
    (RXSTAT_INC_IF, RXSTAT_INC_IF, 0, 0),
    (RXSTAT_INC_IE, RXSTAT_INC_IE, 0xFFFF, 0),
    (RXSTAT_OVF_IE, RXSTAT_OVF_IE, 0xFFFF, 0),
    (RXSTAT, RXSTAT, 0x00FF, 0),
    (0x1B2, 0x1B2, 0xFFFF, 0),
    (0x1B4, 0x1B4, 0x00FF, 0),
    (0x1B6, 0x1B6, 0xFFFF, 0),
    (0x1B8, 0x1BA, 0x00FF, 0),
    (0x1BC, 0x1BE, 0xFFFF, 0),
    (TX_ERR_COUNT, TX_ERR_COUNT, 0x00FF, 0),
    (RX_COUNT, RX_COUNT, 0, 0),
    (CMD_STAT, CMD_STAT, 0xFF00, 0),
    (0x1D2, CMD_STAT_END, 0xFFFF, 0),
    (0x1F0, 0x1F0, 0x0003, 0),
    (0x204, 0x204, 0, 0),
    (0x208, 0x208, 0, 0),
    (TX_SEQNO, TX_SEQNO, 0, 0),
    (RF_STATUS, RF_STATUS, 0, 0),
    (RAM_DISABLE, RAM_DISABLE, 0xFFFF, 0),
    (0x224, 0x224, 0x0003, 3),
    (0x230, 0x230, 0x00FF, 0x0047),
    (0x234, 0x234, 0x0EFF, 0x0EFF),
    (0x238, 0x238, 0xFFFF, 0),
    (0x23C, 0x23C, 0, 0),
    (0x244, 0x244, 0xFFFF, 0),
    (0x248, 0x248, 0xFFFF, 0),
    (0x24C, 0x250, 0, 0),
    (0x258, 0x258, 0, 0),
    (0x25C, 0x25C, 0, 0),
    (0x260, 0x260, 0, 0x0FEF),
    (0x264, 0x264, 0, 0),
    (RXTX_ADDR, RXTX_ADDR, 0, 5),
    (0x270, 0x270, 0, 0),
    (0x274, 0x274, 0, 1),
    (0x278, 0x278, 0xFFFF, 0x000F),
    (0x27C, 0x27C, 0, 0x000A),
    (0x298, 0x298, 0, 0),
    (0x2A0, 0x2A0, 0xFFFF, 0),
    (0x2A2, 0x2A2, 0, 0x7FFF),
    (0x2A4, 0x2A8, 0, 0),
    (0x2AC, 0x2AC, 0, 0x0038),
    (0x2B0, 0x2B0, 0, 0),
    (0x2B4, 0x2B4, 0x0013, 0),
    (0x2B8, 0x2B8, 0, 0),
    (0x2C0, 0x2C0, 0x0001, 0),
    (0x2C4, 0x2C4, 0, 0x000A),
    (0x2C8, 0x2CC, 0, 0),
    (0x2F0, 0x2F6, 0xFFFF, 0),
];
const REGISTER_COUNT: usize = 0x300 / 2;

/// The bits of each register that can be written; `None` where there is none.
const WRITABLE: [Option<u16>; REGISTER_COUNT] = {
    let mut writable = [None; REGISTER_COUNT];
    let mut n = 0;
    while n < REGISTERS.len() {
        let (first, last, mask, _) = REGISTERS[n];
        let mut at = first;
        while at <= last {
            writable[at / 2] = Some(mask);
            at += 2;
        }
        n += 1;
    }
    writable
};

/// What MODE_RST's bit 14 puts back to what it was at first, as runs.
const RESET_BY_14: [(usize, usize); 14] = [
    (0x006, 0x00A),
    (MACADDR, 0x01C),
    (BSSID, 0x024),
    (AID_LOW, 0x02E),
    (RXBUF_BEGIN, RXBUF_END),
    (TXBUF_TIM, TXBUF_TIM),
    (PREAMBLE, PREAMBLE),
    (RXFILTER, 0x0D4),
    (0x0E0, 0x0E0),
    (0x0EC, 0x0EC),
    (TX_HDR_CNT, 0x198),
    (0x1A2, 0x1A2),
    (0x224, 0x224),
    (0x230, 0x230),
];

fn first_value(at: usize) -> u16 {
    let run = REGISTERS.iter().find(|&&(first, last, ..)| (first..=last).contains(&at));
    run.map_or(0, |&(.., value)| value)
}

/// A frame on the air, in the ticks of the console that has it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    /// When its preamble starts, its data, and when it is over.
    pub start: u64,
    pub data: u64,
    pub end: u64,
    /// 1 to 14.
    pub channel: u8,
    rate: u8,
    /// Which client's slot a reply is sent in; 0 for all else.
    client: u8,
    /// From the IEEE header on, without the checksum at the end.
    bytes: Vec<u8>,
}
snapshot!(Frame {
    start: u64,
    data: u64,
    end: u64,
    channel: u8,
    rate: u8,
    client: u8,
    bytes: Vec<u8>,
});

impl Frame {
    pub(crate) fn half(&self, at: usize) -> u16 {
        self.bytes.get(at..at + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
    }

    fn control(&self) -> u16 {
        self.half(0)
    }

    /// One of the three addresses in the header.
    fn address(&self, n: usize) -> [u8; 6] {
        let at = 4 + n * 6;
        self.bytes.get(at..at + 6).map_or([0; 6], |b| b.try_into().unwrap())
    }

    /// 0 for one that manages a network, 1 for one that controls the air, 2 for data.
    fn kind(&self) -> u16 {
        self.control() >> 2 & 3
    }

    fn network(&self) -> [u8; 6] {
        self.address(match (self.kind(), self.control() >> 8 & 3) {
            (2, 1) => 0,
            (2, 2) => 1,
            _ => 2,
        })
    }

    /// A multiplayer frame's control has the same bits in every one of its kind.
    fn is(&self, control: u16) -> bool {
        self.control() & 0x03FC == control
    }

    /// How long the air stays taken after it, in microseconds.
    fn holds(&self) -> u64 {
        let time = self.half(2);
        if time >> 15 == 0 { time as u64 } else { 0 }
    }
}

/// What is sent: by the register that asks for it, or by the chip itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Source {
    #[default]
    Beacon,
    Cmd,
    Loc1,
    Loc2,
    Loc3,
    Reply,
}
snapshot_enum!(Source { Beacon, Cmd, Loc1, Loc2, Loc3, Reply });

impl Source {
    /// The register with its frame's address.
    fn register(self) -> usize {
        match self {
            Source::Beacon => TXBUF_BEACON,
            Source::Cmd => TXBUF_CMD,
            Source::Loc1 => TXBUF_LOC1,
            Source::Loc2 => TXBUF_LOC2,
            Source::Loc3 => TXBUF_LOC3,
            Source::Reply => TXBUF_REPLY2,
        }
    }

    /// Which of LOC1 to LOC3 it is.
    fn loc(self) -> Option<usize> {
        [Source::Loc1, Source::Loc2, Source::Loc3].iter().position(|&source| source == self)
    }

    /// Its bit in TXBUSY and, but for the beacon's, TXREQ.
    fn bit(self) -> u16 {
        match self {
            Source::Loc1 => 1 << 0,
            Source::Cmd => 1 << 1,
            Source::Loc2 => 1 << 2,
            Source::Loc3 => 1 << 3,
            Source::Beacon => 1 << 4,
            Source::Reply => 0,
        }
    }
}

/// What comes next in sending.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Stage {
    /// The preamble, once the air is free.
    #[default]
    Start,
    Data,
    End,
    /// Nobody has acknowledged the frame.
    NoAck,
    /// A command's clients have all had their turns to reply.
    Replied,
    /// The same for the acknowledgement of the replies.
    AckData,
    AckEnd,
}
snapshot_enum!(Stage { Start, Data, End, NoAck, Replied, AckData, AckEnd });

#[derive(Clone, Debug, Default)]
struct Sending {
    source: Source,
    stage: Stage,
    /// When the stage comes.
    due: u64,
    /// Where the chip's header of the frame is in its memory.
    at: u16,
    rate: u8,
    /// Its IEEE header, for what answers it.
    header: [u8; HEADER],
    /// The clients a command asks for a reply, and those who have given none, a bit each.
    clients: u16,
    missing: u16,
    /// Whether it takes a new number of the chip's.
    numbered: bool,
    /// Its register has been written since it started, so that it is not tried again.
    given_up: bool,
}
snapshot!(Sending {
    source: Source,
    stage: Stage,
    due: u64,
    at: u16,
    rate: u8,
    header: [u8; HEADER],
    clients: u16,
    missing: u16,
    numbered: bool,
    given_up: bool,
});

#[derive(Clone)]
pub struct Wifi {
    /// The wireless chip's memory.
    ram: Ram<RAM_SIZE>,
    pub(crate) registers: [u16; REGISTER_COUNT],
    baseband: [u8; 0x69],
    radio: [u32; 0x40],
    /// The channel both are set to, 0 for none.
    channel: u8,
    /// When the chip next does something by itself.
    pub next: u64,
    /// The microsecond counter's value less the console's own microseconds while it runs, and its
    /// value while it stands.
    counter: u64,
    counting: bool,
    /// The counter's milliseconds as far as they have been told of.
    millis: u64,
    /// When CMD_COUNT comes to 0, whether that is still to come, and whether a command has failed
    /// that is to be told of then.
    commands_end: u64,
    commands_open: bool,
    command_failed: bool,
    /// When CONTENTFREE comes to 0.
    contention_end: u64,
    /// The counter's value up to which beacons to come have been told of.
    told: u64,
    /// When the power asked for is there.
    wakes_at: u64,
    /// A beacon is to go out as soon as the air is free.
    beacon_waits: bool,
    /// PREAMBLE's bit 2, which cannot be read.
    short: bool,
    random: u16,
    /// Until when the air is taken.
    taken: u64,
    sending: Option<Sending>,
    /// The numbers of the frames in LOC1 to LOC3 that are to be tried again: they keep them.
    tried: [Option<u16>; 3],
    /// Until when the chip itself sends an acknowledgement.
    acknowledges: u64,
    /// Frames the other consoles sent whose data is still to come, in order.
    pub coming: VecDeque<Frame>,
    /// The one coming in, whether it goes to memory, and whether that had no room for it.
    pub(crate) hearing: Option<Frame>,
    keeps: bool,
    refused: bool,
    /// What this console sent since the last look.
    pub sent: Vec<Frame>,
}
snapshot!(Wifi {
    ram: Ram<RAM_SIZE>,
    registers: [u16; REGISTER_COUNT],
    baseband: [u8; 0x69],
    radio: [u32; 0x40],
    channel: u8,
    next: u64,
    counter: u64,
    counting: bool,
    millis: u64,
    commands_end: u64,
    commands_open: bool,
    command_failed: bool,
    contention_end: u64,
    told: u64,
    wakes_at: u64,
    beacon_waits: bool,
    short: bool,
    random: u16,
    taken: u64,
    sending: Option<Sending>,
    tried: [Option<u16>; 3],
    acknowledges: u64,
    coming: VecDeque<Frame>,
    hearing: Option<Frame>,
    keeps: bool,
    refused: bool,
} skip { sent });

fn micros(ticks: u64) -> u64 {
    (ticks as u128 * 1_000_000 / HZ) as u64
}

/// When the console's microseconds come to `micros`.
fn ticks(micros: u64) -> u64 {
    (micros as u128 * HZ).div_ceil(1_000_000).min(NEVER as u128) as u64
}

impl Wifi {
    pub fn new() -> Self {
        let mut registers = [0; REGISTER_COUNT];
        for (n, value) in registers.iter_mut().enumerate() {
            *value = first_value(n * 2);
        }
        Self {
            ram: ram(),
            registers,
            baseband: [0; 0x69],
            radio: [0; 0x40],
            channel: 0,
            next: NEVER,
            counter: 0,
            counting: false,
            millis: 0,
            commands_end: 0,
            commands_open: false,
            command_failed: false,
            contention_end: 0,
            told: 0,
            wakes_at: NEVER,
            beacon_waits: false,
            short: false,
            random: 1,
            taken: 0,
            sending: None,
            tried: [None; 3],
            acknowledges: 0,
            coming: VecDeque::new(),
            hearing: None,
            keeps: false,
            refused: false,
            sent: Vec::new(),
        }
    }

    /// Whether a state left everything where it can be; `latest` is the later CPU's time.
    pub fn sane(&self, latest: u64) -> bool {
        const FAR: u64 = 1 << 32;
        let near = |time: u64| time == NEVER || time <= latest + FAR;
        // Of what is still to end, or time would be gone through from there.
        let late = |time: u64| time >= latest.saturating_sub(1 << 16);
        let frames = self.coming.iter().chain(&self.hearing);
        near(self.next)
            && self.coming.iter().all(|frame| late(frame.data))
            && self.hearing.iter().all(|frame| late(frame.end))
            && self.get(AID_LOW) <= 0xF
            && near(self.wakes_at)
            && self.commands_end <= latest + FAR
            && self.contention_end <= latest + FAR
            && self.taken <= latest + FAR
            && self.acknowledges <= latest + FAR
            && self.millis <= u64::MAX >> 10
            && self.random < 0x800
            && self.channel <= 14
            && self.coming.len() <= 0x100
            && self.sending.as_ref().is_none_or(|sending| near(sending.due))
            && frames.into_iter().all(|frame| {
                frame.start <= frame.data
                    && frame.data <= frame.end
                    && frame.end <= latest + FAR
                    && frame.bytes.len() <= RAM_SIZE
                    && frame.client <= 15
            })
    }

    pub(crate) fn get(&self, at: usize) -> u16 {
        self.registers[at / 2]
    }

    fn put(&mut self, at: usize, value: u16) {
        self.registers[at / 2] = value;
    }

    fn change(&mut self, at: usize, clear: u16, set: u16) {
        self.put(at, self.get(at) & !clear | set);
    }

    fn address(&self, at: usize) -> [u8; 6] {
        let halves = [0, 2, 4].map(|n| self.get(at + n).to_le_bytes());
        halves.concat().try_into().unwrap()
    }

    /// `at` counts bytes from the memory's start.
    fn half(&self, at: usize) -> u16 {
        u16::get(&self.ram[..], at & (RAM_SIZE - 2))
    }

    fn put_half(&mut self, at: usize, value: u16) {
        value.put(&mut self.ram[..], at & (RAM_SIZE - 2));
    }

    fn byte(&self, at: usize) -> u8 {
        self.ram[at & (RAM_SIZE - 1)]
    }

    fn put_byte(&mut self, at: usize, value: u8) {
        self.ram[at & (RAM_SIZE - 1)] = value;
    }

    /// The microsecond counter at `now`.
    fn count(&self, now: u64) -> u64 {
        if self.counting {
            self.counter.wrapping_add(micros(now))
        } else {
            self.counter
        }
    }

    fn set_count(&mut self, now: u64, value: u64, counting: bool) {
        self.counting = counting;
        self.counter = if counting { value.wrapping_sub(micros(now)) } else { value };
        self.told = value;
        self.millis = value >> 10;
    }

    /// When the counter, which runs, comes to `value`.
    fn time_of(&self, value: u64) -> u64 {
        ticks(value.wrapping_sub(self.counter))
    }

    fn commands_left(&self, now: u64) -> u16 {
        (self.commands_end.saturating_sub(now).div_ceil(10 * US)).min(0xFFFF) as u16
    }

    /// Whether it can send and hear.
    fn on(&self) -> bool {
        self.get(MODE_RST) & 1 != 0 && self.get(POWERSTATE) >> 9 & 1 == 0
    }

    /// Whether something of its own is on the air, so that it hears nothing.
    fn deaf(&self, now: u64) -> bool {
        let stage = self.sending.as_ref().map(|sending| sending.stage);
        matches!(stage, Some(Stage::Data | Stage::End | Stage::AckData | Stage::AckEnd))
            || now < self.acknowledges
    }

    fn random(&mut self, now: u64) -> u16 {
        // Its sequence is 5FDh values long, one a cycle of the 33 MHz clock.
        let mut x = 1u16;
        for _ in 0..(now / 2) % 0x5FD {
            x = (x & 1) ^ (x << 1 | x >> 10) & 0x7FF;
        }
        std::mem::replace(&mut self.random, x)
    }

    /// The channel the radio's settings are the firmware's for.
    fn tune(&mut self, flash: &[u8]) {
        let tuned = |channel: &usize| {
            let n = channel - 1;
            let byte = |at: usize| flash.get(at).copied().unwrap_or(0);
            if byte(firmware::RADIO) == 3 {
                let first = firmware::RADIO_SETTINGS + byte(firmware::RADIO + 2) as usize;
                let basebands = byte(first) as usize;
                let set = |n: usize| (byte(first + 1 + n * 15), byte(first + 1 + n * 15 + channel));
                (0..basebands).all(|n| {
                    let (index, value) = set(n);
                    self.baseband.get(index as usize) == Some(&value)
                }) && (basebands..basebands + byte(firmware::RADIO + 3) as usize).all(|n| {
                    let (index, value) = set(n);
                    self.radio[index as usize & 0x3F] == value as u32
                })
            } else {
                [firmware::CHANNELS + n * 6, firmware::CHANNELS + n * 6 + 3].into_iter().all(|at| {
                    let word = u32::from_le_bytes([byte(at), byte(at + 1), byte(at + 2), 0]);
                    self.radio[(word >> 18) as usize & 0x1F] == word & 0x3_FFFF
                })
            }
        };
        self.channel = (1..=14).find(tuned).unwrap_or(0) as u8;
    }

    fn write_radio(&mut self) {
        let (low, high) = (self.get(RF_DATA1), self.get(RF_DATA2));
        if self.get(RF_CNT) & 0x3F == 24 {
            let index = (high >> 2) as usize & 0x1F;
            if high >> 7 & 1 == 0 {
                self.radio[index] = (high as u32 & 3) << 16 | low as u32;
            } else {
                self.change(RF_DATA2, 3, (self.radio[index] >> 16) as u16);
                self.put(RF_DATA1, self.radio[index] as u16);
            }
        } else {
            let index = (low >> 8) as usize & 0x3F;
            match high & 0xF {
                5 => self.radio[index] = low as u32 & 0xFF,
                6 => self.change(RF_DATA1, 0xFF, self.radio[index] as u16),
                _ => {}
            }
        }
    }

    fn access_baseband(&mut self, control: u16) {
        let index = control as usize & 0xFF;
        match control >> 12 {
            5 if matches!(index, 0x01..=0x0C | 0x13..=0x15 | 0x1B..=0x26 | 0x28..=0x4C
                | 0x4E..=0x5C | 0x62 | 0x63 | 0x65 | 0x67 | 0x68) =>
            {
                self.baseband[index] = self.get(BB_WRITE) as u8;
            }
            6 => {
                let value = match index {
                    0x00 => 0x6D,
                    0x5D => 0x01,
                    0x64 => 0xFF,
                    _ => self.baseband.get(index).copied().unwrap_or(0),
                };
                self.put(BB_READ, value as u16);
            }
            _ => {}
        }
    }

    /// Counts an event of the receiver, by its bit in RXSTAT_INC_IF.
    fn tally(&mut self, bit: u16) -> u16 {
        const PLACES: [usize; 13] = [0, 2, 3, 4, 5, 6, 7, 8, 10, 12, 13, 14, 15];
        let place = PLACES[bit as usize];
        let at = RXSTAT + (place & !1);
        let mut counts = self.get(at).to_le_bytes();
        counts[place & 1] = counts[place & 1].wrapping_add(1);
        let half = counts[place & 1] >> 7 != 0;
        self.put(at, u16::from_le_bytes(counts));
        self.change(RXSTAT_INC_IF, 0, 1 << bit);
        self.change(RXSTAT_OVF_IF, 1 << bit, (half as u16) << bit);
        let enabled = |at: usize| self.get(at) >> bit & 1 != 0;
        (if enabled(RXSTAT_INC_IE) { COUNTED } else { 0 })
            | if half && enabled(RXSTAT_OVF_IE) { COUNT_HALF } else { 0 }
    }

    /// Reads and clears two counters of the receiver.
    fn take_tallies(&mut self, at: usize) -> u16 {
        const BITS: [u16; 8] = [1 << 0, 3 << 1, 3 << 3, 3 << 5, 1 << 7, 1 << 8, 3 << 9, 3 << 11];
        self.change(RXSTAT_OVF_IF, BITS[(at - RXSTAT) / 2], 0);
        std::mem::take(&mut self.registers[at / 2])
    }

    /// The receive buffer's start and end, as bytes from the memory's start.
    fn ring(&self) -> (usize, usize) {
        let bounds = [RXBUF_BEGIN, RXBUF_END].map(|at| self.get(at) as usize & 0x1FFE);
        (bounds[0], bounds[1])
    }

    fn read_ring(&mut self) -> u16 {
        let mut at = self.get(RXBUF_RD_ADDR) as usize;
        let value = self.half(at);
        let (begin, end) = self.ring();
        at = (at + 2) & 0x1FFE;
        if at == end {
            at = begin;
        }
        if at == self.get(RXBUF_GAP) as usize {
            at += self.get(RXBUF_GAPDISP) as usize * 2;
            if at >= end {
                at = (at + begin).wrapping_sub(end);
            }
        }
        self.put(RXBUF_RD_ADDR, at as u16 & 0x1FFE);
        self.put(RXBUF_RD_DATA, value);
        value
    }

    fn write_buffer(&mut self, value: u16) {
        let mut at = self.get(TXBUF_WR_ADDR) as usize;
        self.put_half(at, value);
        at = (at + 2) & 0x1FFE;
        if at == self.get(TXBUF_GAP) as usize {
            at += self.get(TXBUF_GAPDISP) as usize * 2;
        }
        self.put(TXBUF_WR_ADDR, at as u16 & 0x1FFE);
    }

    /// One less in a counter of accesses; whether it came to 0.
    fn count_down(&mut self, at: usize) -> bool {
        let count = self.get(at);
        self.put(at, count.saturating_sub(1));
        count == 1
    }

    fn sleep(&mut self) {
        self.change(POWERSTATE, 0x0100, 0x0200);
        self.put(0x034, 2);
        self.put(RF_PINS, 0x46);
        self.put(RF_STATUS, 9);
        self.wakes_at = NEVER;
    }

    fn wake(&mut self) {
        self.change(POWERSTATE, 0x0302, 0);
        self.put(RF_PINS, 0x84);
        self.put(RF_STATUS, 1);
        self.wakes_at = NEVER;
    }

    /// The next frame to send, if something asks for one.
    fn choose(&self, now: u64) -> Option<Source> {
        let asked = |source: Source| self.get(source.register()) >> 15 != 0;
        if self.beacon_waits && asked(Source::Beacon) {
            return Some(Source::Beacon);
        }
        let requested = self.get(TXREQ_READ);
        [Source::Cmd, Source::Loc3, Source::Loc2, Source::Loc1].into_iter().find(|&source| {
            requested & source.bit() != 0
                && asked(source)
                && (source != Source::Cmd || self.commands_left(now) > 0)
        })
    }

    /// TXBUSY: what is being sent, and what is still to be.
    fn busy(&self) -> u16 {
        let waits = |source: Source| {
            self.get(TXREQ_READ) & source.bit() != 0 && self.get(source.register()) >> 15 != 0
        };
        let commands = [Source::Loc1, Source::Cmd, Source::Loc2, Source::Loc3];
        let asked = commands.into_iter().filter(|&source| waits(source));
        let beacon = self.beacon_waits.then_some(Source::Beacon);
        let going = self.sending.as_ref().map(|sending| sending.source);
        asked.chain(beacon).chain(going).fold(0, |all, source| all | source.bit())
    }

    /// When it next starts a frame if the air is free, which only then it looks at.
    pub fn starts(&self) -> Option<u64> {
        let sending = self.sending.as_ref()?;
        (sending.stage == Stage::Start && sending.source != Source::Reply).then_some(sending.due)
    }

    /// Takes up what there is to send.
    fn seek(&mut self, now: u64) {
        if self.sending.is_some() || !self.on() {
            return;
        }
        if let Some(source) = self.choose(now) {
            let due = self.free_at(now, source);
            self.sending = Some(Sending { source, due, ..Default::default() });
        }
    }

    /// When a new frame may start, as far as is known.
    fn free_at(&mut self, now: u64, source: Source) -> u64 {
        let free = self.taken.max(now) + FREE_GAP * US;
        match source {
            Source::Beacon | Source::Cmd => free,
            _ => free + (self.random(now) as u64 & 7) * BACK_OFF * US,
        }
    }

    /// How long a frame of `length` bytes takes with its checksum, without the preamble.
    fn duration(rate: u8, length: usize) -> u64 {
        (length + FCS) as u64 * if rate == FAST { 4 } else { 8 } * US
    }

    fn emit(&mut self, start: u64, rate: u8, short: bool, client: u8, bytes: Vec<u8>) -> (u64, u64) {
        let short = short && rate == FAST;
        let data = start + if short { SHORT_PREAMBLE } else { LONG_PREAMBLE } * US;
        let end = data + Self::duration(rate, bytes.len());
        self.taken = self.taken.max(end);
        if self.channel != 0 {
            let channel = self.channel;
            self.sent.push(Frame { start, data, end, channel, rate, client, bytes });
        }
        (data, end)
    }

    /// Whether another's frame is on the air at `now`.
    fn hears_carrier(&self, now: u64) -> bool {
        self.hearing.is_some()
            || self
                .coming
                .iter()
                .any(|frame| frame.channel == self.channel && frame.start <= now && now < frame.end)
    }

    /// Starts the frame in hand.
    fn start(&mut self, now: u64, sending: &mut Sending) {
        let register = self.get(sending.source.register());
        sending.at = (register & 0xFFF) * 2;
        let at = sending.at as usize;
        let reply = sending.source == Source::Reply;
        self.put(RF_STATUS, if reply { 8 } else { 3 });
        self.put(RF_PINS, 0x46);
        let register_numbers = register >> 13 & 1 == 0 && self.byte(at + 4) == 0;
        let chip = matches!(sending.source, Source::Beacon | Source::Reply) || register_numbers;
        let numbers = chip && self.get(TX_HDR_CNT) >> 2 & 1 == 0 || reply && register >> 15 == 0;
        // A command goes again as a whole, with a number of its own.
        let tried = sending.source.loc().and_then(|n| self.tried[n]);
        sending.numbered = numbers && tried.is_none();
        sending.given_up = false;
        let sequence = tried.unwrap_or(self.get(TX_SEQNO)) << 4;
        let (rate, mut bytes);
        if reply && register >> 15 == 0 {
            rate = FAST;
            bytes = vec![0; HEADER];
            bytes[..2].copy_from_slice(&EMPTY_REPLY.to_le_bytes());
            bytes[4..10].copy_from_slice(&self.address(BSSID));
            bytes[10..16].copy_from_slice(&self.address(MACADDR));
            bytes[16..22].copy_from_slice(&TO_HOST);
            bytes[22..24].copy_from_slice(&sequence.to_le_bytes());
        } else {
            rate = if self.byte(at + 8) == FAST { FAST } else { SLOW };
            let length = (self.half(at + 0xA) as usize & 0x3FFF).saturating_sub(FCS);
            let length = length.min(RAM_SIZE - CHIP_HEADER);
            let kind = self.half(at + CHIP_HEADER) >> 2 & 3;
            if numbers && kind != 1 && length >= HEADER {
                self.put_half(at + CHIP_HEADER + 22, sequence);
            }
            bytes = (0..length).map(|n| self.byte(at + CHIP_HEADER + n)).collect();
            if let Some(first) = bytes.first_mut() {
                *first &= !3;
            }
            // The chip says how long the air is to stay taken after a frame, for its program may
            // leave anything there, as games do in replies. Only a command's program knows how long
            // the replies take; an acknowledgement comes sooner than anyone else may start.
            let duration = bytes.get_mut(2..4).filter(|_| sending.source != Source::Cmd);
            if let Some(duration) = duration.filter(|_| self.get(TX_HDR_CNT) & 1 == 0) {
                duration.fill(0);
            }
        }
        // How long the preamble is decides where the beacon's time is from.
        let short = self.short || reply;
        if sending.source == Source::Beacon && bytes.len() >= HEADER + 8 {
            let preamble = if short && rate == FAST { SHORT_PREAMBLE } else { LONG_PREAMBLE };
            let time = self.count(now + preamble * US);
            bytes[HEADER..HEADER + 8].copy_from_slice(&time.to_le_bytes());
            // How many beacons are left to the one that lets sleepers know.
            let tim = HEADER + self.get(TXBUF_TIM) as usize;
            if tim > HEADER && tim < bytes.len() {
                bytes[tim] = self.get(LISTENCOUNT) as u8;
            }
        }
        if let Some(header) = bytes.first_chunk() {
            sending.header = *header;
        } else {
            sending.header = [0; HEADER];
        }
        sending.rate = rate;
        if sending.source == Source::Cmd {
            sending.clients = bytes.get(26..28).map_or(0, |b| u16::from_le_bytes([b[0], b[1]])) & !1;
            sending.missing = sending.clients;
        }
        let client = if reply { self.get(AID_LOW) as u8 } else { 0 };
        (sending.due, _) = self.emit(now, rate, short, client, bytes);
        sending.stage = Stage::Data;
        self.put(RXTX_ADDR, sending.at / 2 + 6);
    }

    /// The frame's bytes, as long as its header says.
    fn length_of(&self, sending: &Sending) -> usize {
        if sending.source == Source::Reply && self.get(TXBUF_REPLY2) >> 15 == 0 {
            return HEADER;
        }
        let length = (self.half(sending.at as usize + 0xA) as usize & 0x3FFF).saturating_sub(FCS);
        length.min(RAM_SIZE - CHIP_HEADER)
    }

    /// For when the frame in hand, which was sent, is sent once more.
    fn keep_number(&mut self, sending: &Sending) {
        if let Some(n) = sending.source.loc() {
            self.tried[n] = Some(u16::from_le_bytes([sending.header[22], sending.header[23]]) >> 4);
        }
    }

    /// The program changes what a LOC register asks for.
    fn give_up(&mut self, source: Source) {
        if let Some(n) = source.loc() {
            self.tried[n] = None;
        }
        if let Some(sending) = self.sending.as_mut().filter(|sending| sending.source == source) {
            sending.given_up = true;
        }
    }

    fn number_on(&mut self) {
        self.put(TX_SEQNO, self.get(TX_SEQNO).wrapping_add(1) & 0xFFF);
    }

    /// Listens again after sending.
    fn listen(&mut self) {
        self.put(RF_STATUS, 1);
        self.put(RF_PINS, 0x84);
    }

    /// The frame in hand is through, well or not: its register lets go of it.
    fn finish(&mut self, sending: &Sending, status: u16) {
        self.put_half(sending.at as usize, status);
        if sending.source != Source::Beacon && !sending.given_up {
            self.change(sending.source.register(), 1 << 15, 0);
        }
    }

    fn finish_loc(&mut self, sending: &Sending, failed: bool) {
        let register = self.get(sending.source.register());
        if let Some(n) = sending.source.loc().filter(|_| !sending.given_up) {
            self.tried[n] = None;
        }
        self.finish(sending, if failed { 3 } else { 1 });
        let place = match sending.source {
            Source::Loc2 => 1 << 12,
            Source::Loc3 => 2 << 12,
            _ => 0,
        };
        let marked = if register >> 12 & 1 != 0 { 0x700 } else { 0 };
        self.put(TXSTAT, place | marked | (failed as u16) << 1 | 1);
    }

    /// The time a whole command takes, its replies and their acknowledgement.
    fn exchange(&self, sending: &Sending) -> u64 {
        FREE_GAP * US
            + LONG_PREAMBLE * US
            + Self::duration(sending.rate, self.length_of(sending))
            + self.reply_time(sending)
            + SHORT_PREAMBLE * US
            + Self::duration(FAST, HEADER + 4)
    }

    fn reply_time(&self, sending: &Sending) -> u64 {
        let each = REPLY_SPACE + self.get(CMD_REPLYTIME) as u64;
        (REPLY_GAP + each * sending.clients.count_ones() as u64) * US
    }

    /// Goes on with what is being sent, at the time of its next stage; the interrupts it asks for.
    fn send(&mut self, now: u64) -> u16 {
        let Some(mut sending) = self.sending.take() else { return 0 };
        let mut asks = 0;
        match sending.stage {
            Stage::Start => {
                let reply = sending.source == Source::Reply;
                let stopped = !reply && self.choose(now) != Some(sending.source);
                if stopped || !self.on() {
                    return 0;
                }
                if !reply && (self.hears_carrier(now) || now < self.taken || self.deaf(now)) {
                    let heard = self.coming.iter().chain(&self.hearing);
                    let over = heard.filter(|frame| frame.start <= now).map(|frame| frame.end).max();
                    self.taken = self.taken.max(over.unwrap_or(0));
                    sending.due = self.free_at(now, sending.source);
                } else {
                    if sending.source == Source::Beacon {
                        self.beacon_waits = false;
                    }
                    self.start(now, &mut sending);
                }
            }
            Stage::Data => {
                asks |= SENDING;
                if sending.numbered {
                    self.number_on();
                }
                sending.due = now + Self::duration(sending.rate, self.length_of(&sending));
                sending.stage = Stage::End;
            }
            Stage::End => {
                self.listen();
                let told = self.get(TXSTATCNT);
                match sending.source {
                    Source::Beacon => {
                        self.finish(&sending, 1);
                        if told >> 15 != 0 {
                            self.put(TXSTAT, 0x0301);
                            asks |= SENT;
                        }
                        return asks;
                    }
                    Source::Reply => {
                        if told >> 12 & 1 != 0 && self.get(TXBUF_REPLY2) >> 15 != 0 {
                            self.put(TXSTAT, 0x0401);
                            asks |= SENT;
                        }
                        return asks;
                    }
                    Source::Cmd => {
                        self.put(RF_STATUS, 5);
                        if told >> 14 & 1 != 0 {
                            self.put(TXSTAT, 0x0800);
                            asks |= SENT;
                        }
                        sending.due = now + self.reply_time(&sending);
                        sending.stage = Stage::Replied;
                    }
                    // A group does not acknowledge, and neither does anyone what controls the air.
                    _ if sending.header[4] & 1 != 0 || sending.header[0] >> 2 & 3 == 1 => {
                        self.finish_loc(&sending, false);
                        return SENT;
                    }
                    _ => {
                        sending.due = now + ACK_WAIT * US;
                        sending.stage = Stage::NoAck;
                    }
                }
            }
            Stage::NoAck => {
                let errors = self.get(TX_ERR_COUNT).saturating_add(1).min(0xFF);
                self.put(TX_ERR_COUNT, errors);
                asks |= SENT | SEND_ERROR | if errors > 0x7F { ERRORS_HALF } else { 0 };
                if sending.given_up {
                    return asks;
                }
                let tries = self.get(TX_RETRYLIMIT);
                if tries & 0xFF == 0 {
                    self.finish_loc(&sending, true);
                    return asks;
                }
                self.put(TX_RETRYLIMIT, tries - 1);
                self.put_half(sending.at as usize, 0);
                sending.due = self.free_at(now, sending.source);
                sending.stage = Stage::Start;
                self.keep_number(&sending);
            }
            Stage::Replied => {
                let mut bytes = vec![0; HEADER + 4];
                bytes[..2].copy_from_slice(&CMD_ACK.to_le_bytes());
                bytes[4..10].copy_from_slice(&ACK_TO_CLIENTS);
                bytes[10..22].copy_from_slice(&sending.header[10..22]);
                let sequence = self.get(TX_SEQNO) << 4;
                bytes[22..24].copy_from_slice(&sequence.to_le_bytes());
                bytes[26..28].copy_from_slice(&sending.missing.to_le_bytes());
                self.put(RF_STATUS, 8);
                self.put(RF_PINS, 0x46);
                self.put(RXTX_ADDR, 0x0FC0);
                (sending.due, _) = self.emit(now, FAST, true, 0, bytes);
                sending.stage = Stage::AckData;
            }
            Stage::AckData => {
                asks |= SENDING;
                sending.due = now + Self::duration(FAST, HEADER + 4);
                sending.stage = Stage::AckEnd;
            }
            Stage::AckEnd => {
                self.listen();
                self.number_on();
                if self.get(TXSTATCNT) >> 13 & 1 != 0 {
                    self.put(TXSTAT, 0x0B01);
                    asks |= SENT;
                }
                self.put_half(sending.at as usize + 2, sending.missing);
                if sending.missing == 0 {
                    self.finish(&sending, 1);
                    return asks | CMD_DONE;
                }
                for client in (1..16).filter(|n| sending.missing >> n & 1 != 0) {
                    let at = CMD_STAT + (client & !1);
                    let mut counts = self.get(at).to_le_bytes();
                    counts[client & 1] = counts[client & 1].saturating_add(1);
                    self.put(at, u16::from_le_bytes(counts));
                }
                // Once more as a whole, if there is time for it.
                if now + self.exchange(&sending) < self.commands_end {
                    sending.due = self.free_at(now, Source::Cmd);
                    sending.stage = Stage::Start;
                } else {
                    self.finish(&sending, 5);
                    self.command_failed = now < self.commands_end;
                    return asks | if self.command_failed { 0 } else { CMD_DONE };
                }
            }
        }
        self.sending = Some(sending);
        asks
    }

    /// Whether the program is to have `frame`.
    fn wants(&self, frame: &Frame) -> bool {
        let filter = self.get(RXFILTER);
        if filter == 0 || self.get(RXCNT) >> 15 == 0 || frame.is(ACK) || frame.bytes.len() < 10 {
            return false;
        }
        if frame.kind() == 2 && frame.bytes.len() <= HEADER && filter >> 8 & 1 == 0 {
            return false;
        }
        let to = frame.address(0);
        to == self.address(MACADDR)
            || to[0] & 1 != 0 && (filter & 1 != 0 || frame.network() == self.address(BSSID))
    }

    /// A frame's data starts to come in.
    fn hear(&mut self, now: u64, frame: Frame) -> u16 {
        if frame.channel != self.channel || !self.on() || self.deaf(now) || self.hearing.is_some() {
            return 0;
        }
        self.taken = self.taken.max(frame.end);
        let wanted = self.wants(&frame);
        self.keeps = wanted && self.take_in(&frame);
        self.refused = wanted && !self.keeps;
        let mut asks = 0;
        if self.refused {
            asks |= self.tally(3);
        } else if self.keeps {
            self.put(RF_STATUS, 6);
            self.put(RF_PINS, 0x87);
            asks |= RECEIVING;
        }
        self.hearing = Some(frame);
        asks
    }

    /// Writes `frame` after what the receive buffer has, for the time being past its end; false
    /// if there is no room.
    fn take_in(&mut self, frame: &Frame) -> bool {
        let (begin, end) = self.ring();
        let from = self.get(RXBUF_WRCSR) as usize * 2;
        let read = self.get(RXBUF_READCSR) as usize * 2;
        let size = end.saturating_sub(begin);
        let length = (CHIP_HEADER + frame.bytes.len()).next_multiple_of(4);
        if size == 0 || length >= size {
            return false;
        }
        let left = (read + size).wrapping_sub(from) % size;
        if left != 0 && length >= left {
            return false;
        }
        let step = |at: usize| {
            let at = (at + 2) & 0x1FFE;
            if at == end { begin } else { at }
        };
        let ours = frame.network() == self.address(BSSID);
        let control = frame.control();
        let empty = frame.bytes.len() <= HEADER;
        let kind = match frame.kind() {
            0 if control >> 4 & 0xF == 8 => 1,
            0 => 0,
            1 => 5,
            _ if empty => 0xF,
            _ if frame.is(CMD) => 0xC,
            _ if frame.is(CMD_ACK) => 0xD,
            _ if frame.is(REPLY) => 0xE,
            _ => 8,
        };
        let more = control >> 10 & 1;
        let part = (frame.half(22) & 0xF != 0) as u16 | more;
        let flags = kind | 0x10 | more << 8 | part << 9 | (ours as u16) << 15;
        // As strong as the signal of a console on the same table.
        const STRENGTH: u16 = 0xA0A1;
        let header = [
            Some(flags),
            Some(0x0040),
            None,
            Some(frame.rate as u16),
            Some(frame.bytes.len() as u16),
            Some(STRENGTH),
        ];
        let mut at = from;
        for value in header {
            if let Some(value) = value {
                self.put_half(at, value);
            }
            at = step(at);
        }
        self.put(RXTX_ADDR, (at / 2) as u16 & 0xFFF);
        for pair in frame.bytes.chunks(2) {
            let value = [pair[0], pair.get(1).copied().unwrap_or(0)];
            self.put_half(at, u16::from_le_bytes(value));
            at = step(at);
        }
        true
    }

    /// The frame coming in is over.
    fn heard(&mut self, now: u64) -> u16 {
        let Some(frame) = self.hearing.take() else { return 0 };
        self.taken = self.taken.max(frame.end + frame.holds() * US);
        if self.get(RF_STATUS) == 6 {
            self.listen();
        }
        let mine = frame.address(0) == self.address(MACADDR);
        let mut asks = 0;
        if frame.is(ACK) {
            if mine {
                asks |= self.acknowledged();
            }
            return asks;
        }
        if !self.refused {
            asks |= self.tally(6);
        }
        self.change(RX_COUNT, 0xFF, self.get(RX_COUNT).wrapping_add(1) & 0xFF);
        if self.get(RXCNT) >> 15 == 0 || self.get(RXFILTER) == 0 {
            return asks;
        }
        let ours = frame.network() == self.address(BSSID);
        if self.keeps {
            let (begin, end) = self.ring();
            let length = (CHIP_HEADER + frame.bytes.len()).next_multiple_of(4);
            let mut at = self.get(RXBUF_WRCSR) as usize * 2 + length;
            if at >= end {
                at = at + begin - end;
            }
            self.put(RXBUF_WRCSR, (at / 2) as u16 & 0xFFF);
            asks |= RECEIVED;
            self.note(&frame);
        }
        if (frame.is(REPLY) || frame.is(EMPTY_REPLY)) && frame.kind() == 2 {
            if let Some(sending) = &mut self.sending {
                if mine && sending.stage == Stage::Replied {
                    sending.missing &= !(1 << frame.client);
                }
            }
        } else if mine && frame.kind() != 1 {
            let mut bytes = ACK.to_le_bytes().to_vec();
            bytes.extend([0; 2]);
            bytes.extend(frame.address(1));
            let start = now + ANSWER_GAP * US;
            (_, self.acknowledges) = self.emit(start, frame.rate, self.short, 0, bytes);
        } else if ours && frame.is(CMD) && frame.address(0) == TO_CLIENTS {
            self.reply(now, &frame);
        }
        asks
    }

    /// What the chip writes down of each frame at the end of its memory.
    fn note(&mut self, frame: &Frame) {
        if self.get(RAM_DISABLE) >> 5 & 1 != 0 {
            return;
        }
        let from = frame.address(1);
        for n in 0..3 {
            let value = u16::from_le_bytes([from[n * 2], from[n * 2 + 1]]);
            self.put_half(0x1F70 + n * 2, value);
            self.put(0x24C + n * 2, value);
        }
        let sequence = frame.half(22) & 0xFFF0;
        self.put_half(0x1F6E, 0x0F01);
        self.put_half(0x1F76, sequence);
        if frame.is(CMD) {
            self.put_half(0x1F7E, sequence.wrapping_add(0x10));
        }
    }

    /// The frame in hand was acknowledged.
    fn acknowledged(&mut self) -> u16 {
        match self.sending.take_if(|sending| sending.stage == Stage::NoAck) {
            Some(sending) => {
                self.finish_loc(&sending, false);
                SENT
            }
            None => 0,
        }
    }

    /// A command came: its reply, if this console is among those to give one.
    fn reply(&mut self, now: u64, command: &Frame) {
        let own = self.get(AID_LOW);
        let clients = command.half(HEADER + 2);
        if own == 0 {
            return;
        }
        let old = self.get(TXBUF_REPLY2);
        if old >> 15 != 0 {
            let at = (old as usize & 0xFFF) * 2;
            self.put_byte(at + 1, self.byte(at));
            self.put_byte(at, 1);
        }
        let new = std::mem::take(&mut self.registers[TXBUF_REPLY1 / 2]);
        self.put(TXBUF_REPLY2, new);
        if new >> 15 != 0 {
            let at = (new as usize & 0xFFF) * 2;
            self.put_byte(at + 4, self.byte(at + 4).saturating_add(1));
            self.put_byte(at + 5, 0);
        }
        if clients >> own & 1 == 0 {
            return;
        }
        // What was in hand has not started, or the command would not have been heard, unless it waits
        // for its acknowledgement, which does not come any more. Its register still asks for it.
        let sent = |sending: &Sending| sending.stage == Stage::NoAck && !sending.given_up;
        if let Some(waits) = self.sending.take().filter(sent) {
            self.keep_number(&waits);
        }
        let before = (clients & ((1 << own) - 1) & !1).count_ones() as u64;
        let each = REPLY_SPACE + command.half(HEADER) as u64;
        let due = now + (REPLY_GAP + each * before) * US;
        self.sending = Some(Sending { source: Source::Reply, due, ..Default::default() });
        self.put(RF_STATUS, 5);
    }

    /// A beacon's time: from the counters, or forced.
    fn beacon(&mut self) -> u16 {
        self.put(POST_BEACON, 0xFFFF);
        self.change(TXREQ_READ, 0x000D, 0);
        if self.get(TXBUF_BEACON) >> 15 != 0 {
            self.beacon_waits = true;
        }
        let left = match self.get(LISTENCOUNT) {
            0 => self.get(LISTENINT),
            left => left,
        };
        self.put(LISTENCOUNT, left.saturating_sub(1));
        BEACON
    }

    /// The counter's value when it next tells of a beacon to come.
    fn next_warning(&self) -> Option<u64> {
        let beacon = self.get(BEACON_COUNT) as u64;
        if beacon == 0 || self.get(US_COMPARECNT) & 1 == 0 {
            return None;
        }
        let at = (self.millis + beacon) << 10;
        let before = at.saturating_sub(self.get(PRE_BEACON) as u64);
        (before > self.told).then_some(before)
    }

    /// Another millisecond, as the counter has them, has passed.
    fn millisecond(&mut self, count: u64) -> u16 {
        let mut asks = 0;
        let compared = self.get(US_COMPARECNT) & 1 != 0;
        let after = self.get(POST_BEACON);
        if after != 0 {
            self.put(POST_BEACON, after - 1);
            if after == 1 {
                asks |= AFTER_BEACON;
                if self.get(POWER_TX) >> 1 & 1 == 0 {
                    self.sleep();
                }
            }
        }
        let compare = (0..4).rev().fold(0, |all, n| all << 16 | self.get(US_COMPARE + n * 2) as u64);
        let mut beacon = compared && count & !0x3FF == compare & !0x3FF;
        let left = self.get(BEACON_COUNT);
        self.put(BEACON_COUNT, left.saturating_sub(1));
        // Only with nothing to go on with either does it stand.
        beacon |= left == 1 || left == 0 && self.get(BEACONINT) != 0;
        if beacon {
            self.put(BEACON_COUNT, self.get(BEACONINT));
            if compared {
                asks |= self.beacon();
            }
        }
        asks
    }

    /// Works out when something happens next.
    fn arm(&mut self, now: u64) {
        self.seek(now);
        let mut next = self.wakes_at;
        if self.counting {
            let count = self.count(now);
            next = next.min(self.time_of((count | 0x3FF).wrapping_add(1)));
            if let Some(warning) = self.next_warning() {
                next = next.min(self.time_of(warning));
            }
        }
        if let Some(sending) = &self.sending {
            next = next.min(sending.due);
        }
        if let Some(frame) = &self.hearing {
            next = next.min(frame.end);
        }
        if let Some(frame) = self.coming.front() {
            next = next.min(frame.data);
        }
        if self.commands_open {
            next = next.min(self.commands_end);
        }
        self.next = next;
    }

    /// Does what is due at `now`; the interrupts it asks for.
    fn step(&mut self, now: u64) -> u16 {
        let mut asks = 0;
        if self.wakes_at <= now {
            self.wake();
            asks |= AWAKE;
        }
        if self.hearing.as_ref().is_some_and(|frame| frame.end <= now) {
            asks |= self.heard(now);
        }
        while self.coming.front().is_some_and(|frame| frame.data <= now) {
            let frame = self.coming.pop_front().unwrap();
            asks |= self.hear(now, frame);
        }
        if self.counting {
            let count = self.count(now);
            if let Some(warning) = self.next_warning() {
                if warning <= count {
                    self.told = count;
                    asks |= BEFORE_BEACON;
                    let asleep = self.get(POWERSTATE) >> 9 & 1 != 0 && self.wakes_at == NEVER;
                    if asleep && self.get(POWER_TX) & 1 != 0 && self.get(MODE_RST) & 1 != 0 {
                        self.wake();
                    }
                }
            }
            if count >> 10 != self.millis {
                self.millis = count >> 10;
                asks |= self.millisecond(count);
            }
        }
        if self.sending.as_ref().is_some_and(|sending| sending.due <= now) {
            asks |= self.send(now);
        }
        // A command that did not come off in its time.
        if self.commands_open && self.commands_end <= now {
            self.commands_open = false;
            let going = |sending: &Sending| {
                sending.source == Source::Cmd && sending.stage != Stage::Start
            };
            let waits = self.get(TXBUF_CMD) >> 15 != 0 && !self.sending.as_ref().is_some_and(going);
            if waits || std::mem::take(&mut self.command_failed) {
                self.sending.take_if(|sending| sending.source == Source::Cmd);
                self.change(TXBUF_CMD, 1 << 15, 0);
                asks |= CMD_DONE;
            }
        }
        self.arm(now);
        asks
    }

    /// Another console's frame comes, in this one's ticks.
    pub fn receive(&mut self, frame: Frame) {
        let at = self.coming.partition_point(|other| other.data <= frame.data);
        self.coming.insert(at, frame);
        self.next = self.next.min(self.coming[0].data);
    }

    /// Forgets the frames on their way from consoles that are not there any more.
    pub fn alone(&mut self) {
        self.coming.clear();
        self.sent.clear();
    }
}

impl System {
    fn wifi_asks(&mut self, bits: u16) {
        let wifi = &mut self.wifi;
        let before = wifi.get(IF) & wifi.get(IE);
        wifi.change(IF, 0, bits & !(1 << 10));
        if before == 0 && wifi.get(IF) & wifi.get(IE) != 0 {
            self.raise(ARM7, irq::WIFI);
        }
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn wifi_event(&mut self, now: u64) {
        let asks = self.wifi.step(now);
        self.wifi_asks(asks);
        if self.download.is_some() {
            self.download_hears();
        }
    }

    /// The chip's place on the ARM7's bus: 4800000h to 4FFFFFFh.
    #[cold]
    #[inline(never)]
    pub(crate) fn wifi_read<T: Unit>(&mut self, addr: u32) -> T {
        self.wifi_waits(addr, T::SIZE);
        let low = self.wifi_read16(addr & !(T::SIZE - 1) & !1) as u32;
        if T::SIZE == 4 {
            return T::from_word(low | (self.wifi_read16((addr & !3) + 2) as u32) << 16);
        }
        part(low, addr & 1)
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn wifi_write<T: Unit>(&mut self, addr: u32, value: T) {
        self.wifi_waits(addr, T::SIZE);
        match T::SIZE {
            // Bytes do not go in.
            1 => {}
            2 => self.wifi_write16(addr & !1, value.word() as u16),
            _ => {
                self.wifi_write16(addr & !3, value.word() as u16);
                self.wifi_write16((addr & !3) + 2, (value.word() >> 16) as u16);
            }
        }
    }

    /// The time an access takes past the cycle every one does: the first halfword's, as WIFIWAITCNT
    /// has it, and the second's.
    fn wifi_waits(&mut self, addr: u32, size: u32) {
        let control = self.wifi_wait as usize >> if addr & 0x8000 != 0 { 3 } else { 0 };
        let first = [10, 8, 6, 18][control & 3];
        let second = match (addr & 0x8000 != 0, control >> 2 & 1 != 0) {
            (_, true) => 4,
            (true, false) => 10,
            (false, false) => 6,
        };
        self.now[ARM7] += 2 * (first - 1 + if size == 4 { second } else { 0 });
    }

    /// Does what the chip had to do before the ARM7 looks at it or tells it something: within a run
    /// of instructions, the CPU can be past that.
    fn wifi_catches_up(&mut self) {
        while self.wifi.next <= self.now[ARM7] {
            self.wifi_event(self.wifi.next);
            self.wifi_moved();
        }
    }

    pub(crate) fn wifi_read16(&mut self, addr: u32) -> u16 {
        self.wifi_catches_up();
        if self.power[ARM7] & 2 == 0 || addr >= 0x0481_0000 {
            return 0;
        }
        match addr & 0x7FFF {
            0x2000..0x4000 => 0xFFFF,
            at @ 0x4000..0x6000 => self.wifi.half(at as usize & 0x1FFF),
            at => self.wifi_register(at as usize & 0xFFF, at < 0x1000),
        }
    }

    /// Reads a register; one of its mirrors does not move the receive buffer on.
    fn wifi_register(&mut self, at: usize, itself: bool) -> u16 {
        let now = self.now[ARM7];
        let wifi = &mut self.wifi;
        match at {
            ID => 0x1440,
            IF | IF_SET => wifi.get(IF),
            RANDOM => wifi.random(now),
            RXBUF_RD_DATA if itself => {
                let value = wifi.read_ring();
                if wifi.count_down(RXBUF_COUNT) {
                    self.wifi_asks(READS_DONE);
                }
                value
            }
            TXBUF_WR_DATA => wifi.get(RXBUF_RD_DATA),
            0x078 => wifi.get(TXBUF_WR_ADDR),
            TXREQ_RESET | TXREQ_SET | 0x20C => wifi.get(0x09C),
            TXBUSY | TXBUF_RESET => wifi.busy(),
            0x0F8..=0x0FE => (wifi.count(now) >> ((at - US_COUNT) * 8)) as u16,
            CONTENTFREE => (wifi.contention_end.saturating_sub(now).div_ceil(US)) as u16,
            CMD_COUNT => wifi.commands_left(now),
            BB_CNT => wifi.get(BB_READ),
            0x178 => wifi.get(RF_DATA2),
            0x1B0..=0x1BE => wifi.take_tallies(at),
            TX_ERR_COUNT | RX_COUNT | 0x1D0..=0x1DE => std::mem::take(&mut wifi.registers[at / 2]),
            RXSTAT_OVF_IF => wifi.registers[at / 2],
            0x228 => 0,
            RXTX_ADDR => wifi.rxtx_address(now),
            _ => match WRITABLE.get(at / 2) {
                Some(Some(_)) => wifi.get(at),
                _ => 0xFFFF,
            },
        }
    }

    pub(crate) fn wifi_write16(&mut self, addr: u32, value: u16) {
        self.wifi_catches_up();
        if self.power[ARM7] & 2 == 0 || addr >= 0x0481_0000 {
            return;
        }
        match addr & 0x7FFF {
            0x2000..0x4000 => {}
            at @ 0x4000..0x6000 => self.wifi.put_half(at as usize & 0x1FFF, value),
            at => self.set_wifi_register(at as usize & 0xFFF, value),
        }
    }

    fn set_wifi_register(&mut self, at: usize, value: u16) {
        let now = self.now[ARM7];
        let wifi = &mut self.wifi;
        let old = WRITABLE.get(at / 2).map(|_| wifi.get(at)).unwrap_or(0);
        if let Some(Some(mask)) = WRITABLE.get(at / 2) {
            wifi.change(at, *mask, value & mask);
        }
        match at {
            MODE_RST => wifi.set_mode(old, value),
            IF => {
                wifi.change(IF, value, 0);
                // While the counters are over their halves, these stay.
                let half = wifi.get(RXSTAT_OVF_IF) & wifi.get(RXSTAT_OVF_IE) != 0;
                let errors = wifi.get(TX_ERR_COUNT) > 0x7F;
                let stay = if half { COUNT_HALF } else { 0 } | if errors { ERRORS_HALF } else { 0 };
                wifi.change(IF, 0, old & stay);
                return;
            }
            IE => {
                let asked = wifi.get(IF);
                if asked & old == 0 && asked & value != 0 {
                    self.raise(ARM7, irq::WIFI);
                }
                return;
            }
            IF_SET => return self.wifi_asks(value),
            RXCNT => {
                if value & 1 != 0 {
                    wifi.put(RXBUF_WRCSR, wifi.get(RXBUF_WR_ADDR));
                }
                if value >> 7 & 1 != 0 {
                    let reply = std::mem::take(&mut wifi.registers[TXBUF_REPLY1 / 2]);
                    wifi.put(TXBUF_REPLY2, reply);
                }
            }
            POWER_US | US_COUNTCNT => {
                let counting = wifi.get(US_COUNTCNT) & 1 != 0 && wifi.get(POWER_US) & 1 == 0;
                if counting != wifi.counting {
                    let count = wifi.count(now);
                    wifi.set_count(now, count, counting);
                }
            }
            POWERSTATE => {
                let asleep = wifi.get(POWERSTATE) >> 9 & 1 != 0;
                let can = wifi.get(MODE_RST) & 1 != 0 && wifi.get(POWER_US) & 1 == 0;
                if value >> 1 & 1 != 0 && asleep && can && wifi.wakes_at == NEVER {
                    wifi.change(POWERSTATE, 0, 0x0100);
                    wifi.wakes_at = now + WAKE * US;
                }
            }
            POWERFORCE if value >> 15 != 0 => {
                if value & 1 != 0 {
                    wifi.sleep();
                    wifi.put(TXREQ_READ, 0);
                } else if wifi.get(POWERSTATE) >> 9 & 1 != 0 {
                    wifi.wake();
                }
            }
            RXBUF_RD_DATA => {
                if wifi.count_down(RXBUF_COUNT) {
                    self.wifi_asks(READS_DONE);
                }
                return;
            }
            TXBUF_WR_DATA => {
                wifi.write_buffer(value);
                if wifi.count_down(TXBUF_COUNT) {
                    self.wifi_asks(WRITES_DONE);
                }
                return;
            }
            // Only while there is time for commands.
            TXBUF_CMD if value >> 15 != 0 && wifi.commands_left(now) == 0 => {
                wifi.change(TXBUF_CMD, 1 << 15, 0);
            }
            TXBUF_BEACON if value >> 15 == 0 => wifi.beacon_waits = false,
            TXBUF_LOC1 => wifi.give_up(Source::Loc1),
            TXBUF_LOC2 => wifi.give_up(Source::Loc2),
            TXBUF_LOC3 => wifi.give_up(Source::Loc3),
            TXBUF_CMD if value >> 15 != 0 => wifi.command_failed = false,
            TXREQ_SET => wifi.change(TXREQ_READ, 0, value & 0xF),
            TXREQ_RESET => wifi.change(TXREQ_READ, value & 0xF, 0),
            TXBUF_RESET => {
                let registers = [
                    (0, TXBUF_LOC1),
                    (1, TXBUF_CMD),
                    (2, TXBUF_LOC2),
                    (3, TXBUF_LOC3),
                    (6, TXBUF_REPLY2),
                    (7, TXBUF_REPLY1),
                ];
                for (bit, register) in registers {
                    if value >> bit & 1 != 0 {
                        wifi.change(register, 1 << 15, 0);
                    }
                }
                for (bit, source) in [(0, Source::Loc1), (2, Source::Loc2), (3, Source::Loc3)] {
                    if value >> bit & 1 != 0 {
                        wifi.give_up(source);
                    }
                }
            }
            PREAMBLE => wifi.short = value >> 2 & 1 != 0,
            US_COMPARECNT => {
                wifi.told = wifi.count(now);
                if value >> 1 & 1 != 0 {
                    let asks = wifi.beacon();
                    self.wifi_asks(asks);
                }
            }
            CMD_COUNTCNT if old & 1 != value & 1 => {
                // Stopped, it is taken to have run out, without a word.
                (wifi.commands_end, wifi.commands_open) = (0, false);
            }
            BEACON_COUNT | PRE_BEACON => wifi.told = wifi.count(now),
            0x0F8..=0x0FE => {
                let shift = (at - US_COUNT) * 8;
                let count = wifi.count(now) & !(0xFFFF << shift) | (value as u64) << shift;
                wifi.set_count(now, count, wifi.counting);
            }
            CONTENTFREE => wifi.contention_end = now + value as u64 * US,
            CMD_COUNT => {
                let counts = wifi.get(CMD_COUNTCNT) & 1 != 0;
                wifi.commands_end = if counts { now + value as u64 * 10 * US } else { 0 };
                wifi.commands_open = counts && (value != 0 || wifi.commands_open);
                // What failed before is told of now or not at all.
                wifi.command_failed &= value == 0;
            }
            BB_CNT => {
                wifi.access_baseband(value);
                wifi.tune(&self.spi.flash.data);
            }
            RF_DATA2 => {
                wifi.write_radio();
                wifi.tune(&self.spi.flash.data);
            }
            _ => {}
        }
        self.wifi.arm(now);
        self.wifi_moved();
    }

    /// The chip's next event may be another now.
    pub(crate) fn wifi_moved(&mut self) {
        self.next_event = self.next_event().min(self.wifi.next);
        self.stop = true;
    }
}

impl Wifi {
    fn set_mode(&mut self, old: u16, value: u16) {
        match (old & 1, value & 1) {
            (0, 1) => {
                self.put(0x034, 2);
                self.put(RF_PINS, 0x46);
                self.put(RF_STATUS, 9);
                self.put(0x27C, 5);
            }
            (1, 0) => {
                self.put(0x27C, 0xA);
                self.sending = None;
                self.beacon_waits = false;
            }
            _ => {}
        }
        if value >> 13 & 1 != 0 {
            for at in [RXBUF_WR_ADDR, CMD_TOTALTIME, CMD_REPLYTIME, 0x1A4, 0x278] {
                self.put(at, first_value(at));
            }
        }
        if value >> 14 & 1 != 0 {
            for (first, last) in RESET_BY_14 {
                (first..=last).step_by(2).for_each(|at| self.put(at, first_value(at)));
            }
            self.short = false;
        }
    }

    /// Where in memory the chip reads or writes at `now`.
    fn rxtx_address(&self, now: u64) -> u16 {
        let Some(frame) = self.hearing.as_ref().filter(|_| self.keeps) else {
            return self.get(RXTX_ADDR);
        };
        let each = if frame.rate == FAST { 8 } else { 16 } * US;
        let done = (now.saturating_sub(frame.data) / each).min(frame.bytes.len() as u64 / 2);
        let (begin, end) = self.ring();
        let at = self.get(RXTX_ADDR) as usize + done as usize;
        (if at >= end / 2 { at + begin / 2 - end / 2 } else { at }) as u16
    }
}
