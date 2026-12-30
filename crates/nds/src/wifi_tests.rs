use crate::Buttons;
use crate::firmware::{self, Settings};
use crate::lcd::{LINE, LINES};
use crate::nds::Dumps;
use crate::party::{Input, Party};
use crate::system::{ARM7, irq};
use crate::tests::rom;
use crate::wifi::AHEAD;
use crate::system::Keys;
use crate::Nds;

const IO: u32 = 0x0480_8000;
const RAM: u32 = 0x0480_4000;

const MODE: u32 = 0x004;
const IF: u32 = 0x010;
const IE: u32 = 0x012;
const RETRIES: u32 = 0x02C;
const REPLY1: u32 = 0x094;
const REPLY2: u32 = 0x098;
const LOC1: u32 = 0x0A0;
const CMD: u32 = 0x090;
const TXSTAT: u32 = 0x0B8;
const WRITTEN: u32 = 0x054;
const READ: u32 = 0x05A;
const COMMANDS: u32 = 0x118;

/// The receive buffer, and where the tests have what they send.
const BUFFER: (u32, u32) = (0x0C00, 0x1400);
const FRAME: u32 = 0x100;

fn get(nds: &mut Nds, at: u32) -> u16 {
    nds.system.wifi_read(IO + at)
}

fn put(nds: &mut Nds, at: u32, value: u16) {
    nds.system.wifi_write(IO + at, value);
}

fn memory(nds: &mut Nds, at: u32) -> u16 {
    nds.system.wifi_read(RAM + at)
}

fn address(n: u8) -> [u8; 6] {
    [0, 9, 0xBF, 1, 2, n]
}

fn halves(bytes: &[u8]) -> impl Iterator<Item = u16> + '_ {
    bytes.chunks(2).map(|pair| u16::from_le_bytes([pair[0], pair.get(1).copied().unwrap_or(0)]))
}

fn put_all(nds: &mut Nds, at: u32, bytes: &[u8]) {
    for (n, half) in halves(bytes).enumerate() {
        nds.system.wifi_write(at + n as u32 * 2, half);
    }
}

/// A console whose CPUs do nothing, with its wireless chip off.
fn idle(n: u8) -> Nds {
    let settings = Settings { address: [1, 2, n], ..Settings::default() };
    let mut nds = Nds::new(rom([&[], &[]]), &settings, Dumps::default(), 48_000).unwrap();
    nds.system.power[ARM7] |= 2;
    nds
}

fn tune(nds: &mut Nds, channel: usize) {
    put(nds, 0x184, 24);
    for at in [0, 3].map(|part| firmware::CHANNELS + (channel - 1) * 6 + part) {
        let word: Vec<u16> = halves(&nds.system.spi.flash.data[at..at + 3]).collect();
        put(nds, 0x17E, word[0]);
        put(nds, 0x17C, word[1]);
    }
}

/// One that listens, in console 0's network: 0 as its host, others as its clients.
fn console(n: u8) -> Nds {
    let mut nds = idle(n);
    put(&mut nds, MODE, 1);
    put(&mut nds, 0x036, 0);
    put(&mut nds, 0x040, 0x8000);
    tune(&mut nds, 6);
    put_all(&mut nds, IO + 0x018, &address(n));
    put_all(&mut nds, IO + 0x020, &address(0));
    put(&mut nds, 0x028, n as u16);
    put(&mut nds, 0x050, 0x4000 + BUFFER.0 as u16);
    put(&mut nds, 0x052, 0x4000 + BUFFER.1 as u16);
    put(&mut nds, 0x056, BUFFER.0 as u16 / 2);
    put(&mut nds, READ, BUFFER.0 as u16 / 2);
    put(&mut nds, 0x030, 0x8001);
    put(&mut nds, 0x0D0, 0x0181);
    put(&mut nds, 0x0AE, 0xF);
    put(&mut nds, 0x008, 0xF000);
    put(&mut nds, IE, 0xFFFF);
    nds
}

fn party(players: u8) -> Party {
    Party::new((0..players).map(console).collect())
}

fn run(party: &mut Party) {
    assert!(party.run_frame(0, |_, _| Some(Input::default())));
    assert_eq!(party.late(), 0);
}

/// An IEEE frame with the chip's header before it.
fn frame(control: u16, to: [u8; 6], from: u8, last: [u8; 6], body: &[u8]) -> Vec<u8> {
    let mut frame = vec![0; 12];
    frame[8] = 0x14;
    frame[10..12].copy_from_slice(&(24 + body.len() as u16 + 4).to_le_bytes());
    frame.extend(control.to_le_bytes());
    frame.extend([0; 2]);
    frame.extend(to);
    frame.extend(address(from));
    frame.extend(last);
    frame.extend([0; 2]);
    frame.extend(body);
    frame
}

/// A frame of data from the host.
fn data(to: [u8; 6], body: &[u8]) -> Vec<u8> {
    // The network is the second address.
    frame(0x0208, to, 0, address(0), body)
}

fn send(nds: &mut Nds, register: u32, frame: &[u8]) {
    put_all(nds, RAM + FRAME, frame);
    put(nds, register, 0x8000 | FRAME as u16 / 2);
}

fn command(clients: u16, reply_time: u16, body: &[u8]) -> Vec<u8> {
    let mut whole = [reply_time.to_le_bytes(), clients.to_le_bytes()].concat();
    whole.extend(body);
    frame(0x0228, [3, 9, 0xBF, 0, 0, 0], 0, address(0), &whole)
}

/// Takes the next frame out of the receive buffer: the chip's header and the frame.
fn take(nds: &mut Nds) -> Option<Vec<u8>> {
    let mut at = get(nds, READ) as u32 * 2;
    if at == get(nds, WRITTEN) as u32 * 2 {
        return None;
    }
    let mut next = |nds: &mut Nds| {
        let half = memory(nds, at);
        at += 2;
        if at == BUFFER.1 {
            at = BUFFER.0;
        }
        half.to_le_bytes()
    };
    let mut bytes: Vec<u8> = (0..6).flat_map(|_| next(nds)).collect();
    let length = u16::from_le_bytes([bytes[8], bytes[9]]) as usize;
    bytes.extend((0..length.next_multiple_of(4) / 2).flat_map(|_| next(nds)));
    bytes.truncate(12 + length);
    put(nds, READ, at as u16 / 2);
    Some(bytes)
}

fn asked(nds: &mut Nds) -> u16 {
    let asked = get(nds, IF);
    put(nds, IF, asked);
    asked
}

#[test]
fn registers() {
    let mut nds = idle(0);
    let nds = &mut nds;
    assert_eq!(get(nds, 0x000), 0x1440);
    // Not there, and there with some of its bits.
    assert_eq!(get(nds, 0x002), 0xFFFF);
    put(nds, 0x006, 0xFFFF);
    assert_eq!(get(nds, 0x006), 0x007F);
    put(nds, 0x006, 0);
    // By words, not by bytes, and in each of its places.
    nds.system.wifi_write(IO + 0x018, 0x1234_5678u32);
    nds.system.wifi_write(IO + 0x018, 0xFFu8);
    assert_eq!((get(nds, 0x018), get(nds, 0x01A)), (0x5678, 0x1234));
    assert_eq!(nds.system.wifi_read::<u32>(0x0480_0018), 0x1234_5678);
    assert_eq!(nds.system.wifi_read::<u8>(IO + 0x01B), 0x12);
    assert_eq!(nds.system.wifi_read::<u16>(0x0480_2000), 0xFFFF);
    nds.system.wifi_write(RAM + 0x1FFE, 0xABCDu16);
    assert_eq!(nds.system.wifi_read::<u16>(RAM + 0x1FFE), 0xABCD);
    assert_eq!(nds.system.wifi_read::<u16>(0x0480_C000 + 0x1FFE), 0xABCD);
    // The reset by bit 14.
    put(nds, RETRIES, 3);
    put(nds, MODE, 0x4000);
    assert_eq!((get(nds, 0x018), get(nds, RETRIES)), (0, 0x0707));
    // Without its power there is nothing.
    nds.system.power[ARM7] &= !2;
    assert_eq!((get(nds, 0x000), memory(nds, 0x1FFE)), (0, 0));
}

#[test]
fn the_buffers_ports_skip_their_gaps() {
    let mut nds = idle(0);
    let nds = &mut nds;
    put(nds, IE, 0xFFFF);
    put(nds, 0x068, 0x200);
    put(nds, 0x074, 0x204);
    put(nds, 0x076, 2);
    put(nds, 0x06C, 3);
    for value in [1, 2, 3] {
        assert_eq!(asked(nds), 0);
        put(nds, 0x070, value);
    }
    assert_eq!(asked(nds), 1 << 8);
    assert_eq!([0x200, 0x202, 0x204, 0x208].map(|at| memory(nds, at)), [1, 2, 0, 3]);

    put(nds, 0x050, 0x4100);
    put(nds, 0x052, 0x4210);
    for n in 0..8 {
        nds.system.wifi_write(RAM + 0x200 + n * 2, n as u16);
        nds.system.wifi_write(RAM + 0x100 + n * 2, 0x10 + n as u16);
    }
    put(nds, 0x058, 0x208);
    put(nds, 0x062, 0x20C);
    // Past the gap it is at the buffer's start again.
    put(nds, 0x064, 3);
    put(nds, 0x05C, 4);
    let read: Vec<u16> = (0..4).map(|_| get(nds, 0x060)).collect();
    assert_eq!(read, [4, 5, 0x11, 0x12]);
    assert_eq!(asked(nds), 1 << 9);
}

#[test]
fn an_interrupt_only_when_the_first_is_asked_for() {
    let mut nds = idle(0);
    let nds = &mut nds;
    let raised = |nds: &mut Nds| {
        let requested = &mut nds.system.irq[ARM7].requested;
        let raised = *requested & irq::WIFI != 0;
        *requested &= !irq::WIFI;
        raised
    };
    put(nds, 0x21C, 1);
    assert!(!raised(nds));
    put(nds, IE, 3);
    assert!(raised(nds));
    put(nds, 0x21C, 2);
    assert!(!raised(nds));
    put(nds, IF, 1);
    put(nds, 0x21C, 1);
    assert!(!raised(nds));
    put(nds, IF, 3);
    put(nds, 0x21C, 1);
    assert!(raised(nds));
}

#[test]
fn random_numbers_come_round_once_in_their_sequence() {
    let mut nds = idle(0);
    let mut all = std::collections::BTreeSet::new();
    let mut now = 0;
    get(&mut nds, 0x044);
    for _ in 0..0x5FD * 2 {
        now += 2;
        nds.system.now[ARM7] = now;
        let value = get(&mut nds, 0x044);
        assert!((1..0x800).contains(&value));
        all.insert(value);
    }
    assert!(all.len() > 0x400, "{}", all.len());
}

/// Microseconds, and beacons in time with them.
#[test]
fn the_counter_and_its_beacons() {
    let mut nds = console(0);
    put(&mut nds, IE, 0);
    put(&mut nds, 0x08C, 10);
    put(&mut nds, 0x11C, 10);
    put(&mut nds, 0x110, 0x200);
    put(&mut nds, 0x134, 0xFFFF);
    put(&mut nds, 0x0EA, 1);
    put(&mut nds, 0x0E8, 1);
    let count = |nds: &mut Nds| get(nds, 0x0F8) as u32 | (get(nds, 0x0FA) as u32) << 16;
    let start = count(&mut nds);
    let mut told = [Vec::new(), Vec::new()];
    let from = nds.reached();
    while nds.reached() < from + 40 * 1024 * 67 {
        nds.turn(nds.reached() + 64);
        let bits = asked(&mut nds);
        let now = count(&mut nds);
        for (n, bit) in [14, 15].into_iter().enumerate() {
            if bits >> bit & 1 != 0 {
                told[n].push(now);
            }
        }
    }
    let passed = (nds.reached() - from) as f64 / 67.027964;
    let counted = (count(&mut nds) - start) as f64;
    assert!((counted - passed).abs() < 8.0, "{counted} for {passed}");
    let near = |times: &[u32], wanted: [u32; 3]| {
        assert!(times.len() >= 3, "{times:?}");
        for (time, wanted) in times.iter().zip(wanted) {
            assert!(time.abs_diff(wanted) < 8, "{times:?}");
        }
    };
    near(&told[0], [10, 20, 30].map(|n| n * 1024));
    near(&told[1], [10, 20, 30].map(|n| n * 1024 - 0x200));
}

#[test]
fn a_beacon_has_its_time_and_goes_to_all() {
    let mut party = party(3);
    let host = party.nds_mut(0);
    let mut body = [0; 20];
    body[14] = 0x77;
    let beacon = frame(0x0080, [0xFF; 6], 0, address(0), &body);
    put(host, 0x084, 14);
    put(host, 0x088, 2);
    send(host, 0x080, &beacon);
    put(host, 0x08C, 4);
    put(host, 0x11C, 4);
    put(host, 0x0EA, 1);
    put(host, 0x0E8, 1);
    run(&mut party);
    assert_ne!(asked(party.nds_mut(0)) & (1 << 1), 0);
    for player in 1..3 {
        let nds = party.nds_mut(player);
        let first = take(nds).unwrap();
        // Of the network, a beacon.
        assert_eq!(first[..2], [0x11, 0x80]);
        let time = u64::from_le_bytes(first[36..44].try_into().unwrap());
        assert!((4096..4096 + 500).contains(&time), "{time}");
        assert_eq!(first[36 + 14], 1);
        let second = take(nds).unwrap();
        assert_eq!(second[36 + 14], 0);
        // Numbered by the chip.
        assert_eq!((first[34], second[34]), (0, 0x10));
    }
}

#[test]
fn a_frame_to_one_console_is_acknowledged() {
    let mut party = party(3);
    let body = [1, 2, 3, 4, 5];
    let sent = data(address(1), &body);
    send(party.nds_mut(0), LOC1, &sent);
    run(&mut party);
    let host = party.nds_mut(0);
    assert_eq!(get(host, LOC1) >> 15, 0);
    assert_eq!((get(host, TXSTAT), memory(host, FRAME)), (1, 1));
    assert_eq!(asked(host), 1 << 1 | 1 << 7);
    assert_eq!(get(host, RETRIES), 0x0707);
    assert_eq!(take(host), None);
    let one = party.nds_mut(1);
    let heard = take(one).unwrap();
    assert_eq!(heard[..2], [0x18, 0x80]);
    assert_eq!(heard[8..10], [29, 0]);
    assert_eq!(heard[12..], sent[12..]);
    assert_eq!(take(one), None);
    assert_eq!(asked(one), 1 << 0 | 1 << 6);
    let other = party.nds_mut(2);
    assert_eq!((take(other), asked(other)), (None, 0));
}

#[test]
fn a_frame_nobody_acknowledges_is_tried_again_and_given_up() {
    let mut party = party(2);
    send(party.nds_mut(0), LOC1, &data(address(9), &[0; 8]));
    run(&mut party);
    let host = party.nds_mut(0);
    assert_eq!((get(host, TXSTAT), memory(host, FRAME)), (3, 3));
    assert_eq!(asked(host), 1 << 1 | 1 << 3 | 1 << 7);
    assert_eq!(get(host, RETRIES), 0x0700);
    // One time more than it tries again; reading clears it.
    assert_eq!((get(host, 0x1C0), get(host, 0x1C0)), (8, 0));
}

#[test]
fn other_channels_and_consoles_that_are_off_hear_nothing() {
    let mut party = party(4);
    tune(party.nds_mut(1), 7);
    put(party.nds_mut(2), 0x040, 0x8001);
    put(party.nds_mut(3), MODE, 0);
    send(party.nds_mut(0), LOC1, &data([0xFF; 6], &[1, 2]));
    run(&mut party);
    // A frame to all wants no answer.
    assert_eq!(get(party.nds_mut(0), TXSTAT), 1);
    for player in 1..4 {
        let nds = party.nds_mut(player);
        assert_eq!((take(nds), asked(nds)), (None, 0), "{player}");
    }
}

#[test]
fn a_command_and_its_replies() {
    let mut party = party(4);
    for player in [1, 2] {
        let reply = frame(0x0118, address(0), player, [3, 9, 0xBF, 0, 0, 0x10], &[player; 6]);
        send(party.nds_mut(player as usize), REPLY1, &reply);
    }
    // 1 and 3 reply, 3 with nothing; 2 is not asked.
    let host = party.nds_mut(0);
    put(host, 0x0C4, 300);
    put(host, COMMANDS, 1000);
    send(host, CMD, &command(0b1010, 300, &[7; 10]));
    run(&mut party);
    let host = party.nds_mut(0);
    assert_eq!((get(host, CMD) >> 15, memory(host, FRAME)), (0, 1));
    assert_eq!(asked(host), 1 << 0 | 1 << 1 | 1 << 6 | 1 << 7 | 1 << 12);
    assert_eq!(get(host, TXSTAT), 0x0B01);
    let replies = [take(host).unwrap(), take(host).unwrap()];
    assert_eq!((replies[0][0], &replies[0][36..]), (0x1E, &[1; 6][..]));
    assert_eq!((replies[1][0], replies[1].len()), (0x1F, 36));
    assert_eq!(replies[1][22..28], address(3));
    assert_eq!(take(host), None);
    for player in 1..4 {
        let nds = party.nds_mut(player);
        let heard = [take(nds).unwrap(), take(nds).unwrap()];
        assert_eq!((heard[0][0], &heard[0][40..]), (0x1C, &[7; 10][..]), "{player}");
        assert_eq!((heard[1][0], &heard[1][36..]), (0x1D, &[0; 4][..]), "{player}");
        assert_eq!(take(nds), None);
        // The reply made ready is the one of the next command, for all.
        assert_eq!(get(nds, REPLY1), 0);
        assert_eq!(get(nds, REPLY2) >> 15 != 0, player != 3);
    }
}

/// Games leave what was in the memory where a reply says how long the air stays taken.
#[test]
fn a_reply_does_not_keep_the_host_waiting() {
    let mut party = party(2);
    let mut reply = frame(0x0118, address(0), 1, [3, 9, 0xBF, 0, 0, 0x10], &[1; 6]);
    reply[14..16].copy_from_slice(&[0x5A; 2]);
    for _ in 0..2 {
        send(party.nds_mut(1), REPLY1, &reply);
        let host = party.nds_mut(0);
        put(host, 0x0C4, 300);
        put(host, COMMANDS, 150);
        send(host, CMD, &command(0b10, 300, &[]));
        run(&mut party);
        let host = party.nds_mut(0);
        assert_eq!((get(host, CMD) >> 15, memory(host, FRAME)), (0, 1));
        assert_eq!(take(host).unwrap()[14..16], [0; 2]);
    }
}

#[test]
fn a_client_that_does_not_reply_is_told_of() {
    let mut party = party(2);
    let host = party.nds_mut(0);
    put(host, 0x0C4, 300);
    // Time for three.
    put(host, COMMANDS, 400);
    send(host, CMD, &command(0b0110, 300, &[7; 10]));
    run(&mut party);
    let host = party.nds_mut(0);
    let tries = std::iter::from_fn(|| take(host)).count();
    assert!((2..=4).contains(&tries), "{tries}");
    assert_eq!((get(host, CMD) >> 15, memory(host, FRAME)), (0, 5));
    assert_eq!(memory(host, FRAME + 2), 0b0100);
    assert_ne!(asked(host) & 1 << 12, 0);
    // Its errors, and none of client 1's.
    assert_eq!((get(host, 0x1D0) >> 8, get(host, 0x1D2)), (0, tries as u16));
    let acknowledgement = std::iter::from_fn(|| take(party.nds_mut(1))).nth(1).unwrap();
    assert_eq!(acknowledgement[36..], [0, 0, 0b0100, 0]);
}

#[test]
fn a_command_without_time_for_it() {
    let mut party = party(2);
    let host = party.nds_mut(0);
    send(host, CMD, &command(0b10, 300, &[]));
    assert_eq!(get(host, CMD) >> 15, 0);
    // Asked for, but not to be sent.
    put(host, COMMANDS, 100);
    put(host, 0x0AC, 2);
    send(host, CMD, &command(0b10, 300, &[]));
    run(&mut party);
    let host = party.nds_mut(0);
    assert_eq!((get(host, CMD) >> 15, asked(host)), (0, 1 << 12));
    assert_eq!(take(party.nds_mut(1)), None);
}

/// The receive buffer goes round, and takes nothing it has no room for.
#[test]
fn a_full_buffer() {
    let mut party = party(2);
    let body = [9; 400];
    let mut heard = 0;
    for round in 0..12 {
        send(party.nds_mut(0), LOC1, &data(address(1), &body));
        run(&mut party);
        run(&mut party);
        // It is acknowledged all the same.
        assert_eq!(get(party.nds_mut(0), TXSTAT), 1);
        if round >= 6 {
            let frame = take(party.nds_mut(1)).unwrap();
            assert_eq!((frame.len(), &frame[36..]), (436, &body[..]));
            heard += 1;
        }
    }
    let one = party.nds_mut(1);
    // Of 800h bytes, each takes 436; with one always free there is room for four.
    assert_eq!(heard + std::iter::from_fn(|| take(one)).count(), 4 + 5);
    // Three found none, and that is counted.
    assert_eq!(get(one, 0x1B4) & 0xFF, 3);
    assert_eq!(get(one, 0x1B6) >> 8, 9);
}

fn state(nds: &mut Nds) -> Vec<u8> {
    let mut state = Vec::new();
    nds.system.finish_painting();
    nds.save_state(&mut state);
    state
}

/// A party in which everyone has something to send, whenever the host asks.
fn busy() -> Party {
    let mut party = party(3);
    for player in 0..3u8 {
        let nds = party.nds_mut(player as usize);
        send(nds, LOC1, &data(address((player + 1) % 3), &[player; 200]));
    }
    let host = party.nds_mut(0);
    put(host, 0x0C4, 300);
    put(host, COMMANDS, 3000);
    put_all(host, RAM + 0x600, &command(0b110, 300, &[7; 100]));
    put(host, CMD, 0x8300);
    party
}

/// The same comes of it whoever's frames the host waits for, and however late it has the input.
#[test]
fn it_comes_out_the_same_however_it_is_run() {
    const FRAMES: u64 = 5;
    let input = |player: usize, frame: u64| {
        let keys = Keys((player as u16 + 1) << (frame % 4));
        (frame < FRAMES).then(|| Input { buttons: Buttons::held(keys), ..Input::default() })
    };
    let finish = |mut party: Party| {
        while party.run_frame(0, input) {}
        assert_eq!(party.late(), 0);
        party.split().iter_mut().map(state).collect::<Vec<_>>()
    };
    let first = finish(busy());
    let mut other = busy();
    for turn in 0..40 {
        let mut asked = 0;
        other.run_frame(turn % 3, |player, frame| {
            asked += 1;
            input(player, frame).filter(|_| asked % 3 != 0)
        });
    }
    assert!(first == finish(other));
}

/// Consoles that came together at different times of their own.
#[test]
fn consoles_need_not_have_started_together() {
    let mut consoles = [console(0), console(1)];
    for _ in 0..7 {
        consoles[1].play(Keys::default(), None);
    }
    let mut party = Party::new(consoles.into());
    send(party.nds_mut(0), LOC1, &data(address(1), &[5; 9]));
    run(&mut party);
    assert_eq!(get(party.nds_mut(0), TXSTAT), 1);
    assert_eq!(take(party.nds_mut(1)).unwrap()[36..], [5; 9]);
}

#[test]
fn a_state_in_the_middle_of_sending() {
    let mut nds = console(0);
    put(&mut nds, COMMANDS, 3000);
    put(&mut nds, 0x0E8, 1);
    send(&mut nds, CMD, &command(0b10, 300, &[1; 50]));
    let from = nds.reached();
    // In its preamble, its data, and waiting for replies.
    for after in [60, 200, 600] {
        while nds.reached() < from + after * 67 {
            nds.turn(from + after * 67);
        }
        let saved = state(&mut nds);
        let mut other = idle(0);
        other.load_state(&saved).unwrap();
        assert!(state(&mut other) == saved);
        let end = nds.reached() + LINES as u64 * LINE;
        let ends = [nds, other].map(|mut nds| {
            while nds.reached() < end {
                nds.turn(end);
            }
            state(&mut nds)
        });
        assert!(ends[0] == ends[1]);
        nds = idle(0);
        nds.load_state(&saved).unwrap();
    }
}

/// Those from before there was a wireless chip.
#[test]
fn a_state_without_the_chip() {
    let nds = idle(0);
    let mut saved = Vec::new();
    nds.save_snapshot(&mut saved);
    let at = (0..saved.len() - 5)
        .position(|at| saved[at..].starts_with(b"wifi") && saved[at + 4] != b'_')
        .unwrap();
    saved[at..at + 4].copy_from_slice(b"wixi");
    let mut other = console(1);
    other.load_snapshot(&saved).unwrap();
    (0..3).for_each(|_| other.play(Keys::default(), None));
}

/// What a console learns of another's frame has to come before anything follows from it.
#[test]
fn a_frame_is_known_before_its_data() {
    assert!(AHEAD > 6000);
    let mut nds = console(0);
    put(&mut nds, 0x0BC, 4);
    send(&mut nds, LOC1, &data([0xFF; 6], &[1]));
    while nds.system.wifi.sent.is_empty() {
        nds.turn(nds.reached() + 64);
    }
    let frame = &nds.system.wifi.sent[0];
    assert_eq!((frame.data - frame.start, frame.channel), (AHEAD, 6));
    assert!(nds.reached() < frame.start + 512);
    // The preamble, then 25 bytes and 4 of a checksum at 4 microseconds each.
    assert_eq!(frame.end - frame.data, 29 * 4 * 67);
}

/// The CPU gets past what the chip has to do while it is busy with it: nothing is lost by that.
#[test]
fn a_program_that_never_leaves_the_chip_alone() {
    // strh r1, [r0]; b -2
    let code = [0xE1C0_10B0, 0xEAFF_FFFD];
    for time in 1..60 {
        let mut nds = console(0);
        put(&mut nds, 0x134, 0);
        put(&mut nds, 0x08C, 1000);
        put(&mut nds, 0x11C, 1000);
        put(&mut nds, 0x0E8, 1);
        put(&mut nds, 0x0AC, 2);
        put(&mut nds, COMMANDS, time);
        send(&mut nds, CMD, &command(0b10, 300, &[]));
        put_code(&mut nds, &code, &[IO + 0x0D0, 0x0181]);
        let mut asked = 0;
        for _ in 0..3 {
            nds.play(Keys::default(), None);
            asked |= get(&mut nds, IF);
        }
        assert_ne!(asked & 1 << 12, 0, "{time}");
        let millis = get(&mut nds, 0x0F8) as u32 | (get(&mut nds, 0x0FA) as u32) << 16;
        assert_eq!(1000 - get(&mut nds, 0x11C) as u32, millis >> 10);
    }
}

/// Has the ARM7 run `code` with `registers` in r0 on.
fn put_code(nds: &mut Nds, code: &[u32], registers: &[u32]) {
    const AT: u32 = 0x0381_0000;
    for (n, &op) in code.iter().enumerate() {
        nds.system.write7(AT + n as u32 * 4, op);
    }
    nds.arm7.r[..registers.len()].copy_from_slice(registers);
    nds.arm7.r[15] = AT;
    nds.arm7.flush(&mut crate::bus7::Bus7(&mut nds.system));
}

/// Two who want to send at nearly the same time: the later one waits.
#[test]
fn the_air_is_looked_at_as_it_is() {
    for gap in [12, 20, 40, 60, 80, 100] {
        for order in [[0, 1], [1, 0]] {
            let mut party = party(3);
            for (player, start) in [(order[0], 0), (order[1], gap)] {
                let nds = party.nds_mut(player);
                let body = [player as u8; 16];
                let beacon = frame(0x0080, [0xFF; 6], player as u8, address(0), &body);
                send(nds, 0x080, &beacon);
                put(nds, 0x0EA, 1);
                put(nds, 0x08C, 500);
                put(nds, 0x11C, 1);
                put(nds, 0x0F8, 1000 - start);
                put(nds, 0x0E8, 1);
            }
            run(&mut party);
            let nds = party.nds_mut(2);
            let heard: Vec<u8> = std::iter::from_fn(|| take(nds)).map(|frame| frame[45]).collect();
            assert_eq!(heard, order.map(|player| player as u8), "{gap}");
        }
    }
}

/// The numbers of the frames `nds` sends until it has nothing more to send.
fn numbers(nds: &mut Nds) -> Vec<u16> {
    numbers_for(nds, 16_000)
}

#[test]
fn the_number_in_a_frame() {
    let mut nds = console(0);
    let nds = &mut nds;
    let mut lost = data(address(9), &[]);
    lost[34..36].copy_from_slice(&[0x50, 0x55]);
    // Once more is the same frame.
    send(nds, LOC1, &lost);
    assert_eq!(numbers(nds), [0; 8]);
    assert_eq!(get(nds, 0x210), 1);
    // By the register's bit, by the header's byte and by TX_HDR_CNT it is the program's own.
    put(nds, RETRIES, 0);
    put_all(nds, RAM + FRAME, &lost);
    put(nds, LOC1, 0xA000 | FRAME as u16 / 2);
    assert_eq!(numbers(nds), [0x5550]);
    lost[4] = 1;
    send(nds, LOC1, &lost);
    assert_eq!(numbers(nds), [0x5550]);
    lost[4] = 0;
    put(nds, 0x194, 6);
    send(nds, LOC1, &lost);
    assert_eq!(numbers(nds), [0x5550]);
    assert_eq!(get(nds, 0x210), 1);
    put(nds, 0x194, 0);
    send(nds, LOC1, &lost);
    assert_eq!(numbers(nds), [0x10]);
}

/// `nds` for a while; the numbers of what it sends.
fn numbers_for(nds: &mut Nds, micros: u64) -> Vec<u16> {
    let end = nds.reached() + micros * 67;
    while nds.reached() < end {
        nds.turn(end);
    }
    let sent = std::mem::take(&mut nds.system.wifi.sent);
    sent.iter().map(|frame| frame.half(22)).collect()
}

/// Another frame asked for in place of one that has not come through is not that one again.
#[test]
fn a_frame_given_up_does_not_leave_its_number() {
    for (after, reset) in [(450, true), (450, false), (1000, true), (1000, false)] {
        let mut nds = console(0);
        send(&mut nds, LOC1, &data(address(9), &[]));
        let first = numbers_for(&mut nds, after);
        assert!(!first.is_empty() && first.iter().all(|&number| number == 0));
        if reset {
            put(&mut nds, 0x0B4, 1);
        }
        send(&mut nds, LOC1, &data([0xFF; 6], &[]));
        assert_eq!(numbers(&mut nds), [0x10], "{after} {reset}");
        assert_eq!((get(&mut nds, 0x210), get(&mut nds, 0x0B6)), (2, 0));
    }
}

/// One that others get ahead of before it is tried again keeps it.
#[test]
fn a_number_is_kept_while_others_go_first() {
    let mut nds = console(0);
    send(&mut nds, LOC1, &data(address(9), &[]));
    let mut all = numbers_for(&mut nds, 500);
    put_all(&mut nds, RAM + 0x300, &data([0xFF; 6], &[]));
    put(&mut nds, 0x0A8, 0x8180);
    all.extend(numbers(&mut nds));
    assert_eq!(all.iter().filter(|&&number| number == 0x10).count(), 1, "{all:?}");
    assert_eq!(all.iter().filter(|&&number| number == 0).count(), 8, "{all:?}");

    // A command that comes while it waits for its acknowledgement, and the reply to it.
    let mut host = console(0);
    numbers(&mut host);
    put(&mut host, COMMANDS, 3000);
    send(&mut host, CMD, &command(0b10, 300, &[]));
    while host.system.wifi.sent.is_empty() {
        host.turn(host.reached() + 64);
    }
    let command = host.system.wifi.sent[0].clone();
    let mut nds = console(1);
    while nds.reached() < command.data - 400 * 67 {
        nds.turn(command.data - 400 * 67);
    }
    send(&mut nds, LOC1, &data(address(9), &[]));
    nds.system.wifi.receive(command);
    nds.system.wifi_moved();
    // The try cut short does not count.
    assert_eq!(numbers(&mut nds), [0, 0x10, 0, 0, 0, 0, 0, 0, 0, 0]);
}

#[test]
fn a_beacon_turned_off_is_not_waited_for() {
    let mut nds = console(0);
    let beacon = frame(0x0080, [0xFF; 6], 0, address(0), &[0; 16]);
    send(&mut nds, 0x080, &beacon);
    put(&mut nds, 0x0EA, 3);
    assert_eq!(get(&mut nds, 0x0B6), 0x10);
    put(&mut nds, 0x080, 0);
    assert_eq!(numbers(&mut nds), [0; 0]);
    assert_eq!(get(&mut nds, 0x0B6), 0);
    put(&mut nds, 0x080, 0x8000 | FRAME as u16 / 2);
    assert_eq!(numbers(&mut nds), [0; 0]);
}

#[test]
fn all_that_is_still_to_send_is_busy() {
    let mut nds = console(0);
    for (n, register) in [LOC1, 0x0A4, 0x0A8].into_iter().enumerate() {
        put_all(&mut nds, RAM + 0x100 + n as u32 * 0x40, &data([0xFF; 6], &[n as u8]));
        put(&mut nds, register, 0x8080 + n as u16 * 0x20);
    }
    let mut busy = vec![get(&mut nds, 0x0B6)];
    while busy.last() != Some(&0) {
        nds.turn(nds.reached() + 64);
        busy.push(get(&mut nds, 0x0B6));
    }
    busy.dedup();
    assert_eq!(busy, [0xD, 5, 1, 0]);
}

#[test]
fn a_command_s_end_is_told_of_once() {
    let wait = |nds: &mut Nds, micros: u64| {
        let end = nds.reached() + micros * 67;
        while nds.reached() < end {
            nds.turn(end);
        }
        asked(nds) >> 12 & 1
    };
    let mut nds = console(0);
    let nds = &mut nds;
    // One that fails with time left, and another right after it that has nobody to wait for.
    put(nds, 0x0C4, 300);
    put(nds, COMMANDS, 150);
    send(nds, CMD, &command(0b10, 300, &[]));
    assert_eq!(wait(nds, 1200), 0);
    assert_eq!(get(nds, CMD) >> 15, 0);
    put(nds, COMMANDS, 200);
    send(nds, CMD, &command(0, 300, &[]));
    assert_eq!((wait(nds, 1000), wait(nds, 2000)), (1, 0));
    // The time taken away from one that waits.
    put(nds, 0x0AC, 2);
    put(nds, COMMANDS, 1000);
    send(nds, CMD, &command(0, 300, &[]));
    assert_eq!(wait(nds, 100), 0);
    put(nds, COMMANDS, 0);
    assert_eq!((wait(nds, 100), get(nds, CMD) >> 15), (1, 0));
}

#[test]
fn a_reset_makes_preambles_long_again() {
    let mut nds = console(0);
    put(&mut nds, 0x0BC, 4);
    put(&mut nds, MODE, 0x4001);
    send(&mut nds, LOC1, &data([0xFF; 6], &[]));
    while nds.system.wifi.sent.is_empty() {
        nds.turn(nds.reached() + 64);
    }
    let frame = &nds.system.wifi.sent[0];
    assert_eq!(frame.data - frame.start, 192 * 67);
}

/// A beacon to come wakes the chip, but not one that is about to wake.
#[test]
fn waking_that_was_asked_for_is_told_of() {
    let mut nds = console(0);
    put(&mut nds, 0x040, 0x8001);
    put(&mut nds, 0x040, 0);
    put(&mut nds, 0x110, 800);
    put(&mut nds, 0x11C, 1);
    put(&mut nds, 0x0EA, 1);
    put(&mut nds, 0x0E8, 1);
    put(&mut nds, 0x03C, 2);
    asked(&mut nds);
    nds.play(Keys::default(), None);
    assert_eq!(asked(&mut nds) & (1 << 11 | 1 << 15), 1 << 11 | 1 << 15);
    assert_eq!(get(&mut nds, 0x03C) >> 8, 0);
}

#[test]
fn a_state_while_a_frame_comes_in() {
    let mut host = console(0);
    send(&mut host, LOC1, &data(address(1), &[3; 100]));
    while host.system.wifi.sent.is_empty() {
        host.turn(host.reached() + 64);
    }
    let frame = host.system.wifi.sent[0].clone();
    // In its preamble, and its data.
    for at in [frame.start + 500, frame.data + 5000] {
        let mut nds = console(1);
        nds.system.wifi.receive(frame.clone());
        nds.system.wifi_moved();
        while nds.reached() < at {
            nds.turn(at);
        }
        let mut other = idle(1);
        other.load_state(&state(&mut nds)).unwrap();
        for nds in [&mut nds, &mut other] {
            while nds.reached() < frame.end + 1000 {
                nds.turn(frame.end + 1000);
            }
        }
        assert!(state(&mut nds) == state(&mut other));
        assert_eq!(take(&mut other).unwrap()[36..], [3; 100]);
    }
}

/// A copy taken in the middle of a frame goes on as the first does, whatever that has done since.
#[test]
fn a_copy_of_a_party_goes_the_same_way() {
    let input = |guess: u16| {
        move |player: usize, frame: u64| {
            let keys = Keys(player as u16 + 1 + frame as u16 % 3 * 4 + guess);
            Some(Input { buttons: Buttons::held(keys), sound: vec![frame as i16 * 99; 50], ..Input::default() })
        }
    };
    let mut party = busy();
    // Stops where player 1's input for its third frame is still to come.
    let some = |player, frame| input(0)(player, frame).filter(|_| player == 0 || frame < 2);
    while party.run_frame(0, some) {}
    let kept = party.clone();
    (0..3).for_each(|_| _ = party.run_frame(0, input(0x100)));
    let mut again = kept.clone();
    (0..125).for_each(|_| _ = again.run_frame(0, input(0)));
    let mut left = std::mem::replace(&mut party, kept);
    party.inherit(&mut left);
    (0..125).for_each(|_| _ = party.run_frame(0, input(0)));
    let checks = party.take_checks();
    assert_eq!(checks.len(), 3);
    assert_eq!(checks, again.take_checks());
    assert_eq!(party.late(), 0);
}

/// A party that has drawn since it was copied takes over what another has all the same.
#[test]
fn inherits_at_any_time() {
    let mut party = busy();
    let run = |party: &mut Party| assert!(party.run_frame(0, |_, _| Some(Input::default())));
    let system = &mut party.nds_mut(0).system;
    // Bank A as it is on engine A's screen.
    system.write9(0x0400_0304, 0x820F_u16);
    system.write9(0x0400_0240, 0x80_u8);
    system.write9(0x0400_0000, 2_u32 << 16);
    let mut other = party.clone();
    run(&mut other);
    (0..0x6000).for_each(|n| party.nds_mut(0).system.write9(0x0680_0000 + n * 4, 0x1234_5678_u32));
    (0..2).for_each(|_| run(&mut party));
    let before = party.nds(0).system.lcd.picture().to_vec();
    party.inherit(&mut other);
    party.nds_mut(0).system.write9(0x0680_0000, 0x1234_1234_u32);
    (0..2).for_each(|_| run(&mut party));
    let after = party.nds(0).system.lcd.picture();
    let changed = before.iter().zip(after).filter(|(a, b)| a != b).count();
    assert!((1..=2).contains(&changed), "{changed}");
}

#[test]
fn every_console_has_an_address_of_its_own() {
    let mut party = Party::new((0..4).map(|n| console(n / 2)).collect());
    let all: std::collections::BTreeSet<_> = (0..4).map(|n| party.nds(n).address()).collect();
    assert_eq!(all.len(), 4);
    assert_eq!(party.nds(0).address(), address(0));
    let flash = party.nds(1).firmware();
    let crc = firmware::crc16(0, &flash[0x2C..0x2C + 0x138]);
    assert_eq!(flash[0x2A..0x2C], crc.to_le_bytes());
    // A state from another console leaves it.
    let mut nds = idle(5);
    nds.load_state(&state(party.nds_mut(1))).unwrap();
    assert_eq!(nds.address(), address(5));
}

/// Consoles nobody looks at go the same way, and the one somebody does shows the same.
#[test]
fn unwatched_consoles_go_the_same_way() {
    let mut parties = [busy(), busy()];
    parties[1].watch(1, 3);
    let input = |_, frame| Some(Input { buttons: Buttons::held(Keys(frame as u16 % 7)), ..Input::default() });
    for _ in 0..4 {
        parties.iter_mut().for_each(|party| _ = party.run_frame(1, input));
    }
    for player in 0..3 {
        let [a, b] = parties.each_mut().map(|party| party.nds_mut(player).check_hash());
        assert_eq!(a, b);
    }
    let [a, b] = parties.each_ref().map(|party| party.nds(1).system.lcd.picture());
    assert!(a == b && a.iter().any(|&pixel| pixel != 0));
    assert!(parties[1].nds(0).system.lcd.picture().iter().all(|&pixel| pixel == 0));
}

/// A state brings another time with it, and its console stays with the others all the same.
#[test]
fn goes_on_with_a_state_from_before() {
    let mut old = Vec::new();
    let mut late = console(1);
    late.save_snapshot(&mut old);
    (0..5).for_each(|_| late.play(Default::default(), None));
    let mut party = Party::new(vec![console(0), late]);
    run(&mut party);
    party.nds_mut(1).load_snapshot(&old).unwrap();
    run(&mut party);
    assert!(party.frames(1) <= 3);
    send(party.nds_mut(0), LOC1, &data([0xFF; 6], &[1, 2]));
    run(&mut party);
    assert!(take(party.nds_mut(1)).is_some());
}
