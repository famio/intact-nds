//! The ARM7's serial bus: the power chip, the firmware's flash and the touch screen.

use intact_state::{snapshot, snapshot_enum};

use crate::chip::Chip;
use crate::firmware;
use crate::lcd::{LINE, LINES};
use crate::system::{ARM7, Event, System, irq};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Device {
    Power,
    Firmware,
    Touch,
    None,
}
snapshot_enum!(Device {
    Power,
    Firmware,
    Touch,
    None
});

#[derive(Clone, Debug)]
pub struct Spi {
    control: u16,
    data: u8,
    busy: bool,
    /// The bytes sent since the chip was selected.
    sent: u32,
    selected: Device,
    command: u8,
    pub flash: Chip,
    pub(crate) power: [u8; 4],
    /// The touch converter's answer still to be shifted out, its next bit highest.
    reading: u16,
    pub touch: Option<(u8, u8)>,
    pub(crate) microphone: Microphone,
}
snapshot!(Spi {
    control: u16,
    data: u8,
    busy: bool,
    sent: u32,
    selected: Device,
    command: u8,
    flash: Chip,
    power: [u8; 4],
    reading: u16,
} skip { touch, microphone });

/// What the microphone hears over a frame.
#[derive(Clone, Debug, Default)]
pub(crate) struct Microphone {
    /// Samples, spread evenly over the frame; none are silence.
    pub sound: Vec<i16>,
    /// When the frame began.
    pub since: u64,
}

impl Microphone {
    fn at(&self, now: u64) -> i32 {
        let past = now.saturating_sub(self.since);
        let n = past * self.sound.len() as u64 / (LINES as u64 * LINE);
        self.sound.get(n as usize).copied().unwrap_or(0) as i32
    }
}

const HOLD: u16 = 1 << 11;
const ENABLE: u16 = 1 << 15;

impl Spi {
    pub fn new(flash: Vec<u8>) -> Self {
        Self {
            control: 0,
            data: 0,
            busy: false,
            sent: 0,
            selected: Device::None,
            command: 0,
            flash: Chip::firmware(flash),
            // The sound amplifier and both backlights on.
            power: [0x0D, 0, 0, 0],
            reading: 0,
            touch: None,
            microphone: Microphone::default(),
        }
    }

    /// Whether the power chip lets the sound out: its amplifier on, and not muted. (An old DS
    /// with the amplifier off is said to be very quiet rather than silent.)
    pub(crate) fn speakers_on(&self) -> bool {
        self.power[0] & 3 == 1
    }

    fn device(&self) -> Device {
        match self.control >> 8 & 3 {
            0 => Device::Power,
            1 => Device::Firmware,
            2 => Device::Touch,
            _ => Device::None,
        }
    }

    fn transfer(&mut self, byte: u8, now: u64) -> u8 {
        let device = self.device();
        if self.sent == 0 || self.selected != device {
            self.deselect();
            self.selected = device;
        }
        let answer = match device {
            Device::Power => self.power_chip(byte),
            Device::Firmware => self.flash.transfer(byte, 0),
            Device::Touch => self.converter(byte, now),
            Device::None => 0,
        };
        self.sent = self.sent.saturating_add(1);
        if self.control & HOLD == 0 {
            self.deselect();
        }
        answer
    }

    /// The end of a command, on which the flash does its writes.
    fn deselect(&mut self) {
        self.flash.deselect();
        self.sent = 0;
        self.selected = Device::None;
    }

    fn power_chip(&mut self, byte: u8) -> u8 {
        if self.sent == 0 {
            self.command = byte;
            return 0;
        }
        // An old DS repeats its four registers.
        let register = (self.command & 3) as usize;
        if self.command & 0x80 != 0 {
            return self.power[register];
        }
        let writable = [0x7F, 0, 1, 3][register];
        self.power[register] = byte & writable;
        0
    }

    fn converter(&mut self, byte: u8, now: u64) -> u8 {
        // One dummy bit, the 12 bits of the reading, then zeros.
        let answer = (self.reading >> 8) as u8;
        self.reading <<= 8;
        if byte & 0x80 != 0 {
            let pressed = self.touch.is_some();
            let position = |side: usize| {
                let read = |(x, y)| firmware::touch_reading(&self.flash.data, x, y)[side];
                self.touch.map(read)
            };
            // How hard the pen presses is made up: middling.
            let value = match byte >> 4 & 7 {
                1 => position(1).unwrap_or(0xFFF),
                5 => position(0).unwrap_or(0),
                3 => if pressed { 0x300 } else { 0 },
                4 => if pressed { 0x380 } else { 0xFFF },
                6 => self.heard(now),
                _ => 0,
            };
            self.reading = value << 3;
            if byte & 8 != 0 {
                self.reading &= 0x7F80;
            }
        }
        answer
    }

    pub fn listens(&self) -> bool {
        self.power[2] & 1 != 0
    }

    /// The microphone's level, 800h when quiet. Each of the amplifier's four gains is
    /// twice the one before; that the host's loudest is all there is at the second is made up.
    fn heard(&self, now: u64) -> u16 {
        if !self.listens() {
            return 0x800;
        }
        let level = self.microphone.at(now) << self.power[3] >> 5;
        (0x800 + level).clamp(0, 0xFFF) as u16
    }
}

impl Spi {
    pub(crate) fn sane(&self) -> bool {
        self.flash.sane() && self.power[3] <= 3
    }
}

impl System {
    pub(crate) fn spi_read(&self) -> u32 {
        let spi = &self.spi;
        spi.control as u32 | (spi.busy as u32) << 7 | (spi.data as u32) << 16
    }

    pub(crate) fn spi_write(&mut self, value: u32, mask: u32) {
        let now = self.now[ARM7];
        let spi = &mut self.spi;
        crate::mem::merge16(&mut spi.control, value, mask, 0xCF03);
        if mask >> 16 & 0xFF == 0 || spi.control & ENABLE == 0 || spi.busy {
            return;
        }
        if spi.device() == Device::Power {
            // Up to here with the amplifier as it was.
            self.run_sound(now);
        }
        let spi = &mut self.spi;
        spi.data = spi.transfer((value >> 16) as u8, now);
        spi.busy = true;
        // 8 bits at 4 MHz, or slower.
        let byte = (8 * 8 * 2) << (spi.control & 3);
        self.schedule(Event::Spi as usize, now + byte);
    }

    pub(crate) fn spi_event(&mut self) {
        self.spi.busy = false;
        if self.spi.control & 1 << 14 != 0 {
            self.raise(ARM7, irq::SPI);
        }
    }
}
