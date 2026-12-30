//! Two to four consoles within reach of each other's wireless chips, run together. However the
//! host slices the running, all come out the same, so that a device which runs its own console
//! and copies of the others', given the same buttons, keeps in step with the other devices doing
//! the same. A copy of a party goes on just as it would have, which is how a host that has run on
//! with a guess at another's input comes back from it.

use crate::mem::cloned;
use crate::system::NEVER;
use crate::wifi::{AHEAD, Frame};
use crate::{Buttons, Nds};

/// The most a console runs ahead of the others: what they send later comes to it after that,
/// with something to spare for what a CPU has in hand.
const REACH: u64 = AHEAD - SPARE;
/// At least what a CPU has in hand, and at most as long as a console takes to notice that another
/// has started to send.
const SPARE: u64 = 512;

/// What a console is given at the start of each frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Input {
    /// The buttons held.
    pub buttons: Buttons,
    /// Where the pen is: see [`Nds::set_touch`].
    pub touch: Option<(u8, u8)>,
    /// Whether the lid is closed.
    pub closed: bool,
    /// What its microphone hears over the frame, at any rate.
    pub sound: Vec<i16>,
}

/// The most consoles that play together.
pub const MOST_PLAYERS: usize = 4;

/// How often the consoles' states are hashed, in frames.
pub const CHECK_EVERY: u64 = 120;

/// One to four consoles within reach of each other.
///
/// Where a method takes a `player`, it panics unless that is less than [`Party::players`].
pub struct Party {
    consoles: Vec<Member>,
    /// Each console's `check_hash` at the end of every `CHECK_EVERY`th frame, as (player, frame,
    /// hash), until taken.
    checks: Vec<(usize, u64, u64)>,
    watched: Option<(usize, u64)>,
    /// Frames that came to a console in its past, which must not be.
    late: u64,
}
impl std::fmt::Debug for Party {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Party").field("players", &self.players()).finish_non_exhaustive()
    }
}
cloned!(Party { consoles, checks, watched, late });

struct Member {
    nds: Nds,
    /// Its time when they came together, which the others count from. Less than none, wrapping,
    /// after a state from before.
    base: u64,
    /// `reached` when it last ran.
    stood: u64,
    /// Frames finished since then.
    frames: u64,
    /// Whether it stands at the start of a frame it has had no input for.
    fresh: bool,
}
cloned!(Member { nds, base, stood, frames, fresh });

impl Member {
    fn reached(&self) -> u64 {
        self.nds.reached().wrapping_sub(self.base)
    }

    /// Has it go on from where it stood among the others, though a state loaded has another time.
    fn stay(&mut self) {
        self.base = self.nds.reached().wrapping_sub(self.stood);
    }
}

impl Party {
    /// Brings consoles together, each between frames. Those with the address of one before them, as
    /// two on the same firmware dump have, get one of their own.
    ///
    /// # Panics
    ///
    /// With none, or more than [`MOST_PLAYERS`].
    pub fn new(mut consoles: Vec<Nds>) -> Self {
        let players = consoles.len();
        assert!((1..=MOST_PLAYERS).contains(&players), "{players} consoles");
        for n in 1..consoles.len() {
            let mut address = consoles[n].address();
            while consoles[..n].iter().any(|other| other.address() == address) {
                address[5] = address[5].wrapping_add(1);
            }
            if address != consoles[n].address() {
                consoles[n].set_address(address);
            }
        }
        let consoles = consoles.into_iter().map(|mut nds| {
            nds.system.wifi.alone();
            Member { base: nds.reached(), stood: 0, nds, frames: 0, fresh: true }
        });
        Self { consoles: consoles.collect(), checks: Vec::new(), watched: None, late: 0 }
    }

    /// Takes them apart, each where it stands, and drawing its pictures.
    pub fn split(self) -> Vec<Nds> {
        let alone = |mut member: Member| {
            member.nds.system.wifi.alone();
            member.nds.set_watched(true);
            member.nds
        };
        self.consoles.into_iter().map(alone).collect()
    }

    /// How many consoles there are.
    pub fn players(&self) -> usize {
        self.consoles.len()
    }

    /// `player`'s console.
    pub fn nds(&self, player: usize) -> &Nds {
        &self.consoles[player].nds
    }

    /// The same to change: its sound, its cheats, its picture. Not to run it on its own, and what
    /// the game can tell has to be changed on every device's copy at the same frame. A state is only
    /// to be loaded between its frames, and the others don't go back with it.
    pub fn nds_mut(&mut self, player: usize) -> &mut Nds {
        &mut self.consoles[player].nds
    }

    /// Tells that only `player`'s screens are looked at, and those from its frame `from` on, the
    /// first being 0. The other pictures are not drawn; see [`Nds::set_watched`].
    pub fn watch(&mut self, player: usize, from: u64) {
        assert!(player < self.players(), "no player {player}");
        self.watched = Some((player, from));
    }

    /// Tells that all screens are looked at, as at the start.
    pub fn watch_all(&mut self) {
        self.watched = None;
    }

    /// Goes on from a copy with what `old`, which stops here, has beside its consoles' state:
    /// its memory and threads, which a copy would have to make again, and keep.
    pub fn inherit(&mut self, old: &mut Self) {
        for (member, old) in self.consoles.iter_mut().zip(&mut old.consoles) {
            member.nds.quick.inherit(&mut old.nds.quick);
            member.nds.system.painter.inherit(&mut old.nds.system.painter);
        }
    }

    /// Frames `player`'s console has finished since they came together.
    pub fn frames(&self, player: usize) -> u64 {
        self.consoles[player].frames
    }

    /// Whether `player`'s console stands between frames.
    pub fn between_frames(&self, player: usize) -> bool {
        self.consoles[player].fresh
    }

    /// Each console's [`Nds::check_hash`] at the end of every [`CHECK_EVERY`]th frame since the last
    /// call, as (player, frame, hash), for devices to see that they are in step.
    pub fn take_checks(&mut self) -> Vec<(usize, u64, u64)> {
        std::mem::take(&mut self.checks)
    }

    /// What one console sent that came to another too late: 0 unless something is wrong in this crate.
    pub fn late(&self) -> u64 {
        self.late
    }

    /// Runs them all until `player`'s console finishes a frame: false, short of that, when one of
    /// them stands at the start of a frame `input` has nothing for yet, asked as (player, frame
    /// number).
    pub fn run_frame(
        &mut self,
        player: usize,
        input: impl FnMut(usize, u64) -> Option<Input>,
    ) -> bool {
        let there = self.run_until(player, input);
        // The others may be in the middle of a frame, and are whole for whoever looks at them.
        self.consoles.iter_mut().for_each(|member| member.nds.system.finish_painting());
        there
    }

    fn run_until(
        &mut self,
        player: usize,
        mut input: impl FnMut(usize, u64) -> Option<Input>,
    ) -> bool {
        self.consoles.iter_mut().for_each(Member::stay);
        let target = self.consoles[player].frames + 1;
        while self.consoles[player].frames < target {
            // The furthest behind runs next, until it could miss something of the others'.
            let reached: Vec<u64> = self.consoles.iter().map(Member::reached).collect();
            let next = (0..reached.len()).min_by_key(|&n| (reached[n], n)).expect("consoles");
            let others = reached.iter().enumerate().filter(|&(n, _)| n != next).map(|(_, &at)| at);
            let others = others.min().unwrap_or(reached[next]);
            let member = &mut self.consoles[next];
            if member.fresh {
                let Some(given) = input(next, member.frames) else { return false };
                member.nds.set_watched(self.watched.is_none_or(|(n, from)| n == next && member.frames >= from));
                member.nds.set_lid(given.closed);
                member.nds.hear(&given.sound);
                member.nds.begin_frame(given.buttons.keys(), given.touch);
                member.fresh = false;
            }
            let others = others.wrapping_add(member.base);
            loop {
                // It looks whether the air is free only once all the others have got there.
                let starts = member.nds.system.wifi.starts().filter(|&at| at > others + SPARE);
                let limit = starts.map_or(NEVER, |at| at - SPARE).min(others + REACH);
                if member.nds.reached() >= limit || member.nds.frame_over() {
                    break;
                }
                member.nds.turn(limit);
            }
            if member.nds.frame_over() {
                member.nds.end_frame();
                member.frames += 1;
                member.fresh = true;
                if member.frames % CHECK_EVERY == 0 {
                    self.checks.push((next, member.frames, member.nds.check_hash()));
                }
            }
            // Not before the frame's end, which can take time as well.
            member.stood = member.reached();
            let sent = std::mem::take(&mut member.nds.system.wifi.sent);
            self.pass_on(next, sent);
        }
        true
    }

    fn pass_on(&mut self, from: usize, sent: Vec<Frame>) {
        let base = self.consoles[from].base;
        for frame in sent {
            for (_, member) in self.consoles.iter_mut().enumerate().filter(|&(n, _)| n != from) {
                let mut frame = frame.clone();
                for time in [&mut frame.start, &mut frame.data, &mut frame.end] {
                    *time = time.wrapping_sub(base).wrapping_add(member.base);
                }
                self.late += (frame.data < member.nds.reached()) as u64;
                member.nds.system.wifi.receive(frame);
                member.nds.system.wifi_moved();
            }
        }
    }
}
