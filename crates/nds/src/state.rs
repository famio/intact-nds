//! States of the whole console.

use intact_arm::cpu::Cpu;
use intact_state::{Format, Header, StateError};

use crate::{Nds, firmware};
use crate::system::{ARM7, System};

const FORMAT: Format = Format::new(*b"INTACTDS", 2);

impl Nds {
    /// A state of the whole console, sealed against damage, for a file. The picture is left out:
    /// the next frame brings it.
    pub fn save_state(&self, out: &mut Vec<u8>) {
        self.save(out, true);
    }

    /// The same without the seal: for a state the host keeps in memory and gives back to
    /// [`Nds::load_snapshot`] alone.
    pub fn save_snapshot(&self, out: &mut Vec<u8>) {
        self.save(out, false);
    }

    fn save(&self, out: &mut Vec<u8>, sealed: bool) {
        debug_assert!(!self.system.painter.running);
        let header = Header {
            model: self.dumps,
            game: self.identity,
        };
        FORMAT.save(out, header, sealed, ((&self.arm9, &self.arm7), &self.system));
    }

    /// Returns to a state of this game, which has to run on the same BIOS as when it was taken.
    /// The clock is then at the state's time, until the host lets it catch up.
    pub fn load_state(&mut self, state: &[u8]) -> Result<(), StateError> {
        self.load(state, true)
    }

    /// Returns to a state [`Nds::save_snapshot`] wrote.
    pub fn load_snapshot(&mut self, state: &[u8]) -> Result<(), StateError> {
        self.load(state, false)
    }

    fn load(&mut self, state: &[u8], sealed: bool) -> Result<(), StateError> {
        let state = FORMAT.open(state, sealed)?;
        let header = state.header();
        if header.game != self.identity {
            return Err(StateError::OtherGame);
        }
        if header.model != self.dumps {
            return Err(StateError::Incompatible);
        }
        self.system.finish_painting();
        let old = &self.system;
        let firmware = old.spi.flash.data.clone();
        let mut system = System::new(old.cart.fresh(), firmware, Vec::new(), Vec::new());
        let (mut arm9, mut arm7) = (Cpu::new(), Cpu::new());
        state.load(((&mut arm9, &mut arm7), &mut system))?;
        if !system.sane() {
            return Err(StateError::Corrupt);
        }
        system.loaded(&mut self.system);
        self.arm9 = arm9;
        self.quick.forget();
        self.arm7 = arm7;
        self.system = system;
        Ok(())
    }
}

impl System {
    /// Puts back what a state leaves out, from the console it is loaded into.
    fn loaded(&mut self, old: &mut Self) {
        std::mem::swap(&mut self.bios9, &mut old.bios9);
        std::mem::swap(&mut self.bios7, &mut old.bios7);
        std::mem::swap(&mut self.cart.rom, &mut old.cart.rom);
        std::mem::swap(&mut self.lcd.canvas.picture, &mut old.lcd.canvas.picture);
        self.lcd.watched = old.lcd.watched;
        // A host that draws finer pictures goes on with what comes from now on.
        self.lcd.canvas.fine = std::mem::take(&mut old.lcd.canvas.fine);
        self.lcd.canvas.fine.forget();
        self.raster.easel.set_fine(self.lcd.canvas.fine.0.is_some());
        self.cart.follow(&old.cart);
        // A frame begins here, as far as the microphone goes.
        self.spi.microphone.since = self.now[ARM7];
        // What it is on the air is the console's own, not the state's.
        firmware::keep_wifi(&old.spi.flash.data, &mut self.spi.flash.data);
        self.keys = old.keys;
        self.spi.touch = old.spi.touch;
        // The lid is as the host has it now, and a game asleep under a closed one wakes.
        self.set_closed(old.closed);
        self.rtc.keep_speed(&old.rtc);
        self.sound.out = std::mem::take(&mut old.sound.out);
        self.cp15.loaded();
        self.vram.place_all();
        self.painter.inherit(&mut old.painter);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::Keys;

    /// A console with both CPUs counting in memory, and timers, sound, the clock's interrupts
    /// and a DMA going.
    fn busy() -> Nds {
        // ldr r1, [r0]; add r1, r1, #1; str r1, [r0]; b -3
        let count = [0xE590_1000, 0xE281_1001, 0xE580_1000, 0xEAFF_FFFB];
        let mut nds = crate::tests::console([&count, &count]);
        nds.arm9.r[0] = 0x0210_0000;
        nds.arm7.r[0] = 0x0210_0004;
        for (addr, value) in [
            (0x0400_0000, 0x0001_0100u32),
            (0x0400_0100, 0x00C0_FF00),
            (0x0400_00B0, 0x0210_0000),
            (0x0400_00B4, 0x0500_0000),
            // A word at every H-blank, again and again.
            (0x0400_00B8, 0x9640_0001),
        ] {
            nds.system.write9(addr, value);
        }
        for (addr, value) in [
            (0x0400_0500, 0x807Fu32),
            (0x0400_0480, 0xE340_007F),
            (0x0400_0488, 0xF800),
            (0x0400_04E8, 0xF000),
            (0x0400_04E0, 0xE040_0040),
            (0x0400_0510, 0x0211_0000),
            (0x0400_0514, 0x40),
            (0x0400_0418, 0xFE00),
            (0x0400_0508, 0x80),
        ] {
            nds.system.write7(addr, value);
        }
        nds.catch_up_clock(1_798_329_598_250, 0);
        nds.load_battery_save(&[7; 0x2000]).unwrap();
        nds
    }

    fn state(nds: &Nds) -> Vec<u8> {
        let mut out = Vec::new();
        nds.save_state(&mut out);
        out
    }

    #[test]
    fn goes_on_as_if_never_left() {
        let mut nds = busy();
        let run = |nds: &mut Nds, frames: usize| {
            (0..frames).for_each(|n| nds.play(Keys(n as u16 & 3), Some((n as u8, 5))));
        };
        run(&mut nds, 3);
        let begun = state(&nds);
        let mut sound = Vec::new();
        nds.drain_audio(&mut sound);
        run(&mut nds, 3);
        let ended = state(&nds);
        assert!(begun != ended);
        nds.load_state(&begun).unwrap();
        assert!(state(&nds) == begun);
        run(&mut nds, 3);
        assert!(state(&nds) == ended);
        // In another console, which was elsewhere.
        let mut other = busy();
        run(&mut other, 1);
        let mut unsealed = Vec::new();
        nds.load_state(&begun).unwrap();
        nds.save_snapshot(&mut unsealed);
        other.load_snapshot(&unsealed).unwrap();
        run(&mut other, 3);
        assert!(state(&other) == ended);
        assert!(other.system.lcd.picture() == nds.system.lcd.picture());
        assert_eq!(other.battery_save(), Some(&[7; 0x2000][..]));
    }

    #[test]
    fn a_save_a_state_brings_back_is_told_of() {
        let mut nds = busy();
        let write = |nds: &mut Nds, value: u8| {
            for (n, byte) in [6, 2, 0, 0, value].into_iter().enumerate() {
                nds.system.cart.save.transfer(byte, (n == 4) as u32);
                if n == 0 || n == 4 {
                    nds.system.cart.save.deselect();
                }
            }
        };
        let begun = state(&nds);
        write(&mut nds, 1);
        let written = nds.save_generation();
        nds.load_state(&begun).unwrap();
        assert_ne!(nds.save_generation(), written);
        let back = nds.save_generation();
        nds.load_state(&begun).unwrap();
        assert_eq!(nds.save_generation(), back);
        write(&mut nds, 2);
        assert!(![written, back].contains(&nds.save_generation()));
    }

    #[test]
    fn turns_away_what_is_not_its_own() {
        let mut nds = busy();
        nds.play(Keys::default(), None);
        let mut good = state(&nds);
        let mut other = crate::tests::console([&[1], &[]]);
        assert_eq!(other.load_state(&good), Err(StateError::OtherGame));
        assert_eq!(nds.load_state(b"INTACTGA"), Err(StateError::NotAState));
        assert!(nds.load_state(&good[..good.len() / 2]).is_err());
        nds.dumps = 1;
        assert_eq!(nds.load_state(&good), Err(StateError::Incompatible));
        nds.dumps = 0;
        let middle = good.len() / 2;
        good[middle] ^= 1;
        assert_eq!(nds.load_state(&good), Err(StateError::Corrupt));
        assert!(state(&nds) != good);
        // Where time could not go on.
        nds.system.lcd.since += 1 << 40;
        let mut odd = Vec::new();
        nds.save_snapshot(&mut odd);
        assert_eq!(nds.load_snapshot(&odd), Err(StateError::Corrupt));
    }

    /// Values no console comes to.
    #[test]
    fn turns_away_what_cannot_be() {
        let refuses = |damage: fn(&mut Nds)| {
            let mut nds = busy();
            nds.play(Keys::default(), None);
            damage(&mut nds);
            let mut state = Vec::new();
            nds.save_snapshot(&mut state);
            assert_eq!(nds.load_snapshot(&state), Err(StateError::Corrupt));
        };
        refuses(|nds| nds.system.spi.power[3] = 32);
        refuses(|nds| nds.system.wifi.registers[0x28 / 2] = 0x20);
        refuses(|nds| nds.system.lcd.frames = u64::MAX);
        // One heard long ago.
        refuses(|nds| nds.system.wifi.hearing = Some(Default::default()));
    }
}
