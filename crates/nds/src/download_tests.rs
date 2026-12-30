//! A console without a cartridge against a host written from the same pages of GBATEK: no program
//! that offers a game this way can be had for the tests.

use crate::firmware::{self, Settings};
use crate::nds::Dumps;
use crate::party::{Input, Party};
use crate::system::{ARM7, ARM9};
use crate::tests::rom;
use crate::{Nds, Progress};

const IO: u32 = 0x0480_8000;
const RAM: u32 = 0x0480_4000;
/// Its receive buffer.
const BUFFER: (u32, u32) = (0x1000, 0x1F00);

const GAME: u32 = 0x0040_0123;
const STREAM: u16 = 0xBEEF;
const PACKET: usize = 0x1F8;
const TITLE: &str = "Test ゲーム with a long name";
const ENTRIES: [u32; 2] = [0x0200_0000, 0x0380_0000];

/// What each program does: writes a word, then its own again and again.
/// ldr r0, [pc, #8]; ldr r1, [pc, #8]; str r1, [r0]; b .; the address; the value
fn program(to: u32, value: u32, size: usize) -> Vec<u8> {
    let words = [0xE59F_0008, 0xE59F_1008, 0xE580_1000, 0xEAFF_FFFE, to, value];
    let mut bytes: Vec<u8> = words.iter().flat_map(|word: &u32| word.to_le_bytes()).collect();
    bytes.extend((bytes.len()..size).map(|n| (n * 7 + n / 251) as u8));
    bytes
}

fn pieces() -> [Vec<u8>; 3] {
    let header = (0..0x160).map(|n| n as u8 ^ 0x5A).collect();
    [header, program(0x0210_0000, 0x1111, 0x4567), program(0x0210_0004, 0x7777, 0x1234)]
}

/// Where the pieces go at first, and in the end.
const PLACES: [(u32, u32); 3] =
    [(0x027F_FE00, 0x027F_FE00), (0x0200_0000, 0x0200_0000), (0x022C_0000, 0x0380_0000)];

fn plan() -> Vec<u8> {
    let mut words = vec![ENTRIES[ARM9], ENTRIES[ARM7], 0];
    for ((first, to), piece) in PLACES.iter().zip(pieces()) {
        words.extend([*first, *to, piece.len() as u32, 0]);
    }
    let mut plan: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    plan.truncate(0x38);
    plan.resize(0xE4, 0xEE);
    plan
}

fn packets() -> Vec<Vec<u8>> {
    pieces().iter().flat_map(|piece| piece.chunks(PACKET)).map(<[u8]>::to_vec).collect()
}

fn half(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Client {
    Away,
    Authenticated,
    Named,
    Told,
    Has(u16),
    All,
    Left,
}

/// The host's program, which gets to act once a frame.
struct Host {
    clients: Vec<([u8; 6], Client)>,
    /// The parts of the first client's name.
    name: [Option<[u8; 6]>; 5],
    frames: usize,
    next: usize,
    /// Every so many of its commands hold something else than what is wanted.
    odd: usize,
    /// Whether it sends its game, or waits with all joined.
    starts: bool,
    /// Where it tells the ARM7's program to go in the end.
    to: u32,
    /// What it says in place of the plan.
    wrong: bool,
    silent: bool,
}

impl Host {
    fn new(clients: u8) -> Self {
        let client = |n| (address(n), Client::Away);
        Self {
            clients: (1..=clients).map(client).collect(),
            name: [None; 5],
            frames: 0,
            next: 1,
            odd: usize::MAX,
            starts: true,
            to: PLACES[2].1,
            wrong: false,
            silent: false,
        }
    }

    fn act(&mut self, nds: &mut Nds) {
        while let Some(frame) = take(nds) {
            self.hear(nds, &frame);
        }
        if self.silent {
            return;
        }
        self.frames += 1;
        // Beacons all the while, a frame for a command between.
        if self.frames % 3 == 0 {
            let body = self.beacon();
            return send(nds, 0x0A4, 0x400, &frame(0x0080, [0xFF; 6], address(0), &body));
        }
        let joined = |state: &Client| !matches!(state, Client::Away | Client::Left);
        let all: Vec<_> = self.clients.iter().map(|(_, state)| *state).collect();
        let flags = all.iter().enumerate().filter(|(_, state)| joined(state));
        let flags = flags.fold(0u16, |all, (n, _)| all | 2 << n);
        if flags == 0 {
            return;
        }
        let among = |wanted: fn(&Client) -> bool| all.iter().any(wanted);
        let content = if among(|state| *state == Client::Authenticated) {
            vec![1, 0, 0, 0, 0, 0]
        } else if !self.starts || among(|state| *state == Client::Away) {
            vec![0; 6]
        } else if among(|state| *state == Client::Named) {
            let mut plan = plan();
            plan[0x30..0x34].copy_from_slice(&self.to.to_le_bytes());
            [&[if self.wrong { 2 } else { 3 }][..], &plan, &[0; 5]].concat()
        } else if among(|state| matches!(state, Client::Told | Client::Has(_))) {
            let packets = packets();
            let wanted = all.iter().filter_map(|state| match state {
                Client::Told => Some(0),
                Client::Has(next) => Some(*next as usize),
                _ => None,
            });
            // On from the last it sent, unless that was so far off.
            let wanted = wanted.min().unwrap();
            self.next = if self.next < packets.len() { self.next } else { wanted };
            let n = if self.frames % self.odd == 0 { self.next / 2 } else { self.next };
            self.next += (self.frames % self.odd != 1) as usize;
            let mut content = vec![4, 0, 0];
            content.extend((n as u16).to_le_bytes());
            content.extend(&packets[n]);
            content.resize(content.len().next_multiple_of(2), 0);
            content
        } else {
            vec![5, 0, 0, 0, 0, 0]
        };
        let mut body = [0x0106, flags].map(u16::to_le_bytes).concat();
        body.extend([(content.len() / 2) as u8, 0x11]);
        body.extend(content);
        body.extend(flags.to_le_bytes());
        put(nds, 0x118, 3000);
        send(nds, 0x090, 0x800, &frame(0x0228, [3, 9, 0xBF, 0, 0, 0], address(0), &body));
    }

    fn hear(&mut self, nds: &mut Nds, frame: &[u8]) {
        let (control, body) = (half(frame, 0) & 0x3FC, &frame[24..]);
        let from: [u8; 6] = frame[10..16].try_into().unwrap();
        let n = self.clients.iter().position(|(client, _)| *client == from).unwrap();
        let answer = |nds: &mut Nds, control: u16, body: &[u8]| {
            send(nds, 0x0A0, 0x200, &self::frame(control, from, address(0), body));
        };
        match control {
            0x00B0 => answer(nds, 0x00B0, &[0, 0, 2, 0, 0, 0]),
            0x0000 => {
                // The network's name, of the game and the stream.
                assert_eq!(body[4..6], [0, 0x20]);
                assert_eq!((half(body, 6), half(body, 8), half(body, 10)), (0x0123, 0x0040, STREAM));
                self.clients[n].1 = Client::Authenticated;
                answer(nds, 0x0010, &[0x21, 0, 0, 0, n as u8 + 1, 0xC0, 1, 2, 0x82, 0x84]);
            }
            0x00C0 => {
                assert_eq!((half(body, 0), self.clients[n].1), (3, Client::All));
                self.clients[n].1 = Client::Left;
            }
            0x0118 => self.answered(n, body),
            _ => {}
        }
    }

    fn answered(&mut self, n: usize, body: &[u8]) {
        assert_eq!((body.len(), body[0], body[1]), (10, 4, 0x81));
        let state = &mut self.clients[n].1;
        match body[2] {
            7 => {
                if n == 0 {
                    self.name[body[3] as usize] = Some(body[4..].try_into().unwrap());
                }
                if self.name.iter().all(Option::is_some) && *state == Client::Authenticated {
                    *state = Client::Named;
                }
            }
            8 if *state == Client::Named => *state = Client::Told,
            9 => {
                let (next, count) = (half(body, 3), half(body, 5));
                assert!(next <= count && (count as usize) < packets().len());
                *state = Client::Has(next);
            }
            10 => *state = Client::All,
            _ => {}
        }
    }

    fn beacon(&self) -> Vec<u8> {
        let mut description = [0; 0x3E0];
        for (n, unit) in TITLE.encode_utf16().enumerate() {
            description[0x238 + n * 2..][..2].copy_from_slice(&unit.to_le_bytes());
        }
        let part = self.frames / 3 % 9;
        let mut info = vec![0; 0x88];
        info[..4].copy_from_slice(&[0, 9, 0xBF, 0]);
        info[0xC..0x10].copy_from_slice(&GAME.to_le_bytes());
        info[0x10..0x12].copy_from_slice(&STREAM.to_le_bytes());
        info[0x12..0x18].copy_from_slice(&[0x70, 0x0B, 0xFE, 1, 8, 0]);
        info[0x18..0x1C].copy_from_slice(&GAME.to_le_bytes());
        info[0x1F] = part as u8;
        info[0x22] = part as u8;
        info[0x23] = 9;
        let bytes = &description[part * 0x62..][..0x62.min(0x3E0 - part * 0x62)];
        info[0x26..][..bytes.len()].copy_from_slice(bytes);
        let sum: u32 = (0x22..0x88).step_by(2).map(|at| half(&info, at) as u32).sum();
        info[0x20..0x22].copy_from_slice(&(!(sum + (sum >> 16)) as u16).to_le_bytes());
        let mut body = vec![0; 8];
        body.extend([0xCC, 0, 0x21, 0, 1, 2, 0x82, 0x84, 3, 1, 7, 5, 5, 0, 2, 0, 0, 0]);
        body.extend([0xDD, 0x88]);
        body.extend(info);
        body
    }
}

fn address(n: u8) -> [u8; 6] {
    [0, 9, 0xBF, 1, 2, n]
}

fn put(nds: &mut Nds, at: u32, value: u16) {
    nds.system.wifi_write16(IO + at, value);
}

fn put_all(nds: &mut Nds, at: u32, bytes: &[u8]) {
    for (n, pair) in bytes.chunks(2).enumerate() {
        let value = u16::from_le_bytes([pair[0], pair.get(1).copied().unwrap_or(0)]);
        nds.system.wifi_write16(at + n as u32 * 2, value);
    }
}

fn frame(control: u16, to: [u8; 6], from: [u8; 6], body: &[u8]) -> Vec<u8> {
    let mut frame = vec![0; 12];
    frame[8] = 0x14;
    frame[10..12].copy_from_slice(&(24 + body.len() as u16 + 4).to_le_bytes());
    frame.extend(control.to_le_bytes());
    frame.extend([0; 2]);
    frame.extend(to);
    frame.extend(from);
    frame.extend(address(0));
    frame.extend([0; 2]);
    frame.extend(body);
    frame
}

fn send(nds: &mut Nds, register: u32, at: u32, frame: &[u8]) {
    put_all(nds, RAM + at, frame);
    put(nds, register, 0x8000 | at as u16 / 2);
}

fn take(nds: &mut Nds) -> Option<Vec<u8>> {
    let mut at = nds.system.wifi_read16(IO + 0x05A) as u32 * 2;
    if at == nds.system.wifi_read16(IO + 0x054) as u32 * 2 {
        return None;
    }
    let mut next = |nds: &mut Nds| {
        let half = nds.system.wifi_read16(RAM + at);
        at = if at + 2 == BUFFER.1 { BUFFER.0 } else { at + 2 };
        half
    };
    let header: [u16; 6] = std::array::from_fn(|_| next(nds));
    let length = header[4] as usize;
    let halves = length.next_multiple_of(4) / 2;
    let mut bytes: Vec<u8> = (0..halves).flat_map(|_| next(nds).to_le_bytes()).collect();
    bytes.truncate(length);
    put(nds, 0x05A, at as u16 / 2);
    Some(bytes)
}

fn settings(n: u8) -> Settings {
    Settings { name: "ファミオ1234567".into(), colour: 5, address: [1, 2, n], ..Settings::default() }
}

/// The host's console, whose CPUs do nothing.
fn host() -> Nds {
    let mut nds = Nds::new(rom([&[], &[]]), &settings(0), Dumps::default(), 48_000).unwrap();
    let nds_ = &mut nds;
    nds_.system.power[ARM7] |= 2;
    put(nds_, 0x004, 1);
    put(nds_, 0x036, 0);
    put(nds_, 0x040, 0x8000);
    put(nds_, 0x184, 24);
    for at in [0, 3].map(|part| firmware::CHANNELS + 6 * 6 + part) {
        let bytes = nds_.system.spi.flash.data[at..at + 3].to_vec();
        put(nds_, 0x17E, half(&bytes, 0));
        put(nds_, 0x17C, bytes[2] as u16);
    }
    put_all(nds_, IO + 0x018, &address(0));
    put_all(nds_, IO + 0x020, &address(0));
    put(nds_, 0x050, 0x4000 + BUFFER.0 as u16);
    put(nds_, 0x052, 0x4000 + BUFFER.1 as u16);
    put(nds_, 0x056, BUFFER.0 as u16 / 2);
    put(nds_, 0x05A, BUFFER.0 as u16 / 2);
    put(nds_, 0x030, 0x8001);
    put(nds_, 0x0D0, 0x0181);
    put(nds_, 0x0AE, 0xF);
    put(nds_, 0x0E8, 1);
    put(nds_, 0x0EE, 1);
    put(nds_, 0x0C4, 0x0106);
    nds
}

fn client(n: u8) -> Nds {
    Nds::new(Vec::new(), &settings(n), Dumps::default(), 48_000).unwrap()
}

fn party(clients: u8) -> Party {
    Party::new(std::iter::once(host()).chain((1..=clients).map(client)).collect())
}

/// Runs them until `done`, at most `frames` frames.
fn run(party: &mut Party, host: &mut Host, frames: usize, done: impl Fn(&Party, &Host) -> bool) {
    for _ in 0..frames {
        if done(party, host) {
            return;
        }
        host.act(party.nds_mut(0));
        assert!(party.run_frame(0, |_, _| Some(Input::default())));
        assert_eq!(party.late(), 0);
    }
    let progress = (1..party.players()).map(|n| party.nds(n).download()).collect::<Vec<_>>();
    panic!("not done: {:?} {progress:?}", host.clients);
}

fn started(party: &Party, n: usize) -> bool {
    let word = |at: usize| u32::from_le_bytes(party.nds(n).system.main[at..at + 4].try_into().unwrap());
    party.nds(n).download().is_none() && (word(0x10_0000), word(0x10_0004)) == (0x1111, 0x7777)
}

fn check(party: &Party, n: usize) {
    let main = &party.nds(n).system.main;
    let [header, arm9, arm7] = pieces();
    assert_eq!(main[0x3F_FE00..][..0x160], header);
    assert_eq!(main[..arm9.len()], arm9);
    assert_eq!(party.nds(n).system.wram7[..arm7.len()], arm7);
    // Where it came from, and the user's settings.
    assert_eq!((half(&main[..], 0x3F_FC40), main[0x3F_FC46..][..6].to_vec()), (2, address(0).to_vec()));
    assert_eq!((half(&main[..], 0x3F_FC4E), half(&main[..], 0x3F_FC52)), (0x0123, STREAM));
    assert_eq!((main[0x3F_FC78], main[0x3F_FC82]), (7, 5));
    // Its number in the network.
    assert_eq!((party.nds(n).system.wifi.get(0x028), party.nds(n).system.wifi.get(0x02A)), (n as u16, n as u16));
}

#[test]
fn a_game_comes_and_starts() {
    let (mut party, mut host) = (party(1), Host::new(1));
    assert_eq!(party.nds(1).download(), Some(Progress::default()));
    run(&mut party, &mut host, 2000, |party, _| started(party, 1));
    assert_eq!(host.clients[0].1, Client::Left);
    check(&party, 1);
    // Who the user is: the game's number, the colour, and ten letters at most.
    let name: Vec<u8> = host.name.iter().flat_map(|part| part.unwrap()).collect();
    assert_eq!(name[..6], [0x23, 1, 0x40, 0, 5, 10]);
    let letters: Vec<u16> = (0..10).map(|n| half(&name, 6 + n * 2)).collect();
    assert_eq!(String::from_utf16(&letters).unwrap(), "ファミオ123456");
}

#[test]
fn three_get_it_with_packets_in_no_order() {
    let (mut party, mut host) = (party(3), Host::new(3));
    host.odd = 5;
    run(&mut party, &mut host, 3000, |party, _| (1..4).all(|n| started(party, n)));
    (1..4).for_each(|n| check(&party, n));
}

#[test]
fn it_tells_how_far_it_is() {
    let (mut party, mut host) = (party(1), Host::new(1));
    host.starts = false;
    let title = |party: &Party| party.nds(1).download().unwrap().title;
    run(&mut party, &mut host, 1000, |party, host| {
        host.clients[0].1 == Client::Named && title(party) == TITLE
    });
    let progress = party.nds(1).download().unwrap();
    assert_eq!(progress, Progress { joined: true, title: TITLE.into(), got: 0, total: 0 });
    host.starts = true;
    let got = |party: &Party| party.nds(1).download().map_or(0, |progress| progress.got);
    run(&mut party, &mut host, 1000, |party, _| got(party) >= 10);
    assert_eq!(party.nds(1).download().unwrap().total as usize, packets().len());
}

/// It looks again, and finds the host once it is back.
#[test]
fn a_host_that_goes_is_given_up() {
    let (mut party, mut host) = (party(1), Host::new(1));
    let got = |party: &Party| party.nds(1).download().map_or(0, |progress| progress.got);
    run(&mut party, &mut host, 1000, |party, _| got(party) >= 10);
    host.silent = true;
    run(&mut party, &mut host, 400, |party, _| party.nds(1).download() == Some(Progress::default()));
    let mut host = Host::new(1);
    run(&mut party, &mut host, 2000, |party, _| started(party, 1));
    check(&party, 1);
}

/// A state in the middle, in the console it is from and in another.
#[test]
fn a_state_while_it_comes() {
    let mut nds = client(1);
    (0..50).for_each(|_| nds.play(Default::default(), None));
    let mut state = Vec::new();
    nds.save_state(&mut state);
    let mut other = client(1);
    other.load_state(&state).unwrap();
    let (mut party, mut host) = (Party::new(vec![self::host(), other]), Host::new(1));
    let got = |party: &Party| party.nds(1).download().map_or(0, |progress| progress.got);
    run(&mut party, &mut host, 1000, |party, _| got(party) >= 10);
    let nds = party.nds_mut(1);
    state.clear();
    nds.save_state(&mut state);
    nds.load_state(&state).unwrap();
    run(&mut party, &mut host, 2000, |party, _| started(party, 1));
    check(&party, 1);
}

/// What cannot start is not taken at all, nor what the host takes back.
#[test]
fn a_game_with_no_place_does_not_come() {
    for wrong in [false, true] {
        let (mut party, mut host) = (party(1), Host::new(1));
        host.wrong = wrong;
        host.to = if wrong { host.to } else { 0x0600_0000 };
        run(&mut party, &mut host, 1000, |_, host| host.clients[0].1 == Client::Named);
        run(&mut party, &mut host, 10, |party, _| party.nds(1).download() == Some(Progress::default()));
    }
}

/// A state whose receive buffer can never be read to its end.
#[test]
fn a_damaged_state_ends_nowhere() {
    let (mut party, mut host) = (party(1), Host::new(1));
    run(&mut party, &mut host, 1000, |party, _| party.nds(1).download().unwrap().joined);
    let nds = party.nds_mut(1);
    let at = nds.system.wifi_read16(IO + 0x05A);
    put(nds, 0x05A, at + 1);
    let mut state = Vec::new();
    nds.save_state(&mut state);
    nds.load_state(&state).unwrap();
    run(&mut party, &mut host, 3000, |party, _| started(party, 1));
}

/// Its start takes time at the end of a frame, whether the host goes on at once or not.
#[test]
fn a_game_starts_the_same_however_it_is_run() {
    let go = |slices: bool| {
        let (mut party, mut host) = (party(1), Host::new(1));
        let mut hashes = Vec::new();
        while hashes.len() < 20 {
            host.act(party.nds_mut(0));
            // Once with nothing for each frame of each console.
            let mut asked = Vec::new();
            let mut input = |player: usize, frame: u64| {
                let known = !slices || asked.contains(&(player, frame));
                asked.push((player, frame));
                known.then(Input::default)
            };
            while !party.run_frame(0, &mut input) {}
            if party.nds(1).download().is_none() {
                hashes.push([0, 1].map(|n| party.nds_mut(n).check_hash()));
            }
            assert!(party.frames(0) < 3000);
        }
        hashes
    };
    assert_eq!(go(false), go(true));
}
