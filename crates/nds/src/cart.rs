//! The DS cartridge slot: the ROM's commands, and the save memory's bus.

use std::sync::Arc;

use intact_state::snapshot;

use crate::mem::cloned;
use crate::chip::{Chip, SaveError, SaveKind};
use crate::dma::When;
use crate::mem::{merge, merge16};
use crate::nand::Nand;
use crate::system::{ARM7, ARM9, Event, System, irq};

/// Where the ROM is read from: memory, or a file read piece by piece. A `Vec` is copied with the
/// console; an `Arc` is shared.
pub trait Rom: Send {
    /// The image's length in bytes.
    fn size(&self) -> u32;
    /// Fills `out` from `at` on; bytes past the end are 0xFF.
    fn read(&mut self, at: u32, out: &mut [u8]);
    /// The same image for a copy of the console.
    fn share(&self) -> Box<dyn Rom>;
}

impl Clone for Box<dyn Rom> {
    fn clone(&self) -> Self {
        (**self).share()
    }
}

impl Rom for Vec<u8> {
    fn size(&self) -> u32 {
        self.len().min(u32::MAX as usize) as u32
    }

    fn read(&mut self, at: u32, out: &mut [u8]) {
        copy(self, at, out);
    }

    fn share(&self) -> Box<dyn Rom> {
        Box::new(self.clone())
    }
}

impl Rom for Arc<[u8]> {
    fn size(&self) -> u32 {
        self.len().min(u32::MAX as usize) as u32
    }

    fn read(&mut self, at: u32, out: &mut [u8]) {
        copy(self, at, out);
    }

    fn share(&self) -> Box<dyn Rom> {
        Box::new(self.clone())
    }
}

impl Rom for Box<dyn Rom> {
    fn size(&self) -> u32 {
        (**self).size()
    }

    fn read(&mut self, at: u32, out: &mut [u8]) {
        (**self).read(at, out);
    }

    fn share(&self) -> Box<dyn Rom> {
        (**self).share()
    }
}

/// Fills `out` from `at` in `rom` on, with 0xFF past its end.
fn copy(rom: &[u8], at: u32, out: &mut [u8]) {
    let rest = rom.get(at as usize..).unwrap_or(&[]);
    let (there, past) = out.split_at_mut(rest.len().min(out.len()));
    there.copy_from_slice(&rest[..there.len()]);
    past.fill(0xFF);
}

/// A cartridge's save memory as it was at some time, whatever chip it is: see
/// [`Nds::save_memory`](crate::Nds::save_memory).
#[derive(Clone)]
pub struct SaveMemory(Memory);

impl std::fmt::Debug for SaveMemory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SaveMemory").finish_non_exhaustive()
    }
}

#[derive(Clone)]
enum Memory {
    Chip(Chip),
    Nand(Nand),
}

pub struct Cart {
    pub(crate) rom: Box<dyn Rom>,
    /// Whether the ROM is one a real cartridge could hold, which does not show its first 32 KB
    /// again after the start.
    hides_start: bool,
    /// AUXSPICNT and ROMCTRL, without their status bits.
    spi_control: u16,
    control: u32,
    command: [u32; 2],
    spi_data: u8,
    spi_busy: bool,
    /// The byte in `spi_data` is still to go to the chip.
    pub(crate) sending: bool,
    pub(crate) save: Chip,
    /// The ROM's chip, where it is one the game can write to.
    pub nand: Nand,
    /// Whether an infrared chip stands before the save memory, and what it was last asked,
    /// `None` between two selections.
    infrared: bool,
    asked: Option<u8>,
    /// The answer to the command under way, and how far it has been read; or what the program
    /// sends with it, and how far.
    answer: Vec<u8>,
    at: usize,
    writing: bool,
    busy: bool,
    /// Whether the word at `at` has arrived.
    ready: bool,
    /// When the last word arrived.
    arrived: u64,
}
cloned!(Cart {
    rom, hides_start, spi_control, control, command, spi_data, spi_busy, sending, save, nand,
    infrared, asked, answer, at, writing, busy, ready, arrived,
});
snapshot!(Cart {
    spi_control: u16,
    control: u32,
    command: [u32; 2],
    spi_data: u8,
    spi_busy: bool,
    sending: bool,
    save: Chip,
    nand: Nand,
    asked: Option<u8>,
    answer: Vec<u8>,
    at: usize,
    writing: bool,
    busy: bool,
    ready: bool,
    arrived: u64,
} skip { rom, hides_start, infrared });

const START: u32 = 1 << 31;
const RELEASED: u32 = 1 << 29;
/// The data goes to the cartridge.
const WRITE: u32 = 1 << 30;
const APPLY_SEED: u32 = 1 << 15;
const READY: u32 = 1 << 23;

impl Cart {
    pub fn new(mut rom: Box<dyn Rom>) -> Self {
        let mut word = |at: u32| {
            let mut bytes = [0; 4];
            rom.read(at, &mut bytes);
            u32::from_le_bytes(bytes)
        };
        let infrared = word(0xC) & 0xFF == b'I' as u32;
        let mut save = Chip::save();
        // Rune Factory's way of saving shows nothing; GBATEK says to take 64 KB.
        if word(0xC) & 0xFF_FFFF == u32::from_le_bytes(*b"ARF\0") {
            let _ = save.load(&[0xFF; 0x1_0000]);
        }
        let homebrew = word(0x30) < 0x8000 && word(0x3C) > 0;
        let mut header = [0; 0x98];
        rom.read(0, &mut header);
        let nand = Nand::new(&header, |at, out| rom.read(at, out));
        Self {
            rom,
            nand,
            hides_start: !homebrew,
            spi_control: 0,
            control: 0,
            command: [0; 2],
            spi_data: 0,
            spi_busy: false,
            sending: false,
            save,
            infrared,
            asked: None,
            answer: Vec::new(),
            at: 0,
            writing: false,
            busy: false,
            ready: false,
            arrived: 0,
        }
    }

    /// The chip's answer to the commands that ask what it is: Macronix, and the size; Samsung's
    /// 128 MB where it can be written to.
    pub fn chip_id(&self) -> u32 {
        if self.rom.size() == 0 {
            return !0;
        }
        if self.nand.is_there() {
            return 0xEC | 0x7F << 8 | self.nand.flags() << 16;
        }
        let megabytes = self.rom.size().div_ceil(1 << 20).max(1).next_power_of_two();
        let size = if megabytes <= 128 {
            megabytes - 1
        } else {
            0x100 - megabytes / 256
        };
        0xC2 | size << 8
    }

    /// The same cartridge as it is put in, with no ROM yet and an empty save memory.
    pub(crate) fn fresh(&self) -> Self {
        let mut cart = Self::new(Box::new(vec![0; 0x200]));
        cart.hides_start = self.hides_start;
        cart.infrared = self.infrared;
        cart.nand = self.nand.fresh();
        cart
    }

    /// What the save memory holds; `None` until the game has saved once.
    pub(crate) fn battery_save(&self) -> Option<&[u8]> {
        if self.nand.is_there() {
            return self.nand.save();
        }
        (self.save.kind() != SaveKind::None).then_some(&self.save.data[..])
    }

    pub(crate) fn load_save(&mut self, save: &[u8]) -> Result<(), SaveError> {
        if self.nand.is_there() {
            return self.nand.load(save);
        }
        self.save.load(save)
    }

    /// Changes whenever the save memory does.
    pub(crate) fn save_generation(&self) -> u64 {
        self.save.generation() + self.nand.generation()
    }

    pub(crate) fn save_memory(&self) -> Option<SaveMemory> {
        self.battery_save()?;
        Some(SaveMemory(if self.nand.is_there() {
            Memory::Nand(self.nand.clone())
        } else {
            Memory::Chip(self.save.clone())
        }))
    }

    /// Not one of another game's cartridge, that this one could not hold.
    pub(crate) fn hold_save(&mut self, save: &SaveMemory) {
        match &save.0 {
            Memory::Chip(save) if !self.nand.is_there() => self.save.hold(save),
            Memory::Nand(nand) if self.nand.is_like(nand) => self.nand.hold(nand),
            _ => {}
        }
    }

    /// Goes on from `old`, whose place a state has given it.
    pub(crate) fn follow(&mut self, old: &Self) {
        self.save.follow(&old.save);
        self.nand.follow(&old.nand);
    }

    pub(crate) fn sane(&self, now: u64) -> bool {
        let fits = self.at % 4 == 0 && self.answer.len() % 4 == 0 && self.answer.len() <= 0x4000;
        fits && self.at <= self.answer.len()
            // A word is only ready where there is one.
            && !(self.ready && self.at == self.answer.len())
            && !self.sending
            && self.arrived <= now
            && self.save.sane()
            && self.nand.sane()
            && !(self.writing && self.answer.len() != 0x200)
    }

    fn send(&mut self, byte: u8, from: u32) -> u8 {
        if self.nand.is_there() {
            return 0xFF;
        }
        if !self.infrared {
            return self.save.transfer(byte, from);
        }
        match self.asked {
            // What follows is the save memory's.
            Some(0) => self.save.transfer(byte, from),
            // The chip's version. Nothing is ever received.
            Some(8) => 0xAA,
            Some(_) => 0,
            None => {
                self.asked = Some(byte);
                0
            }
        }
    }

    fn deselect(&mut self) {
        self.save.deselect();
        self.asked = None;
    }

    /// Ticks a byte takes on the bus.
    fn byte(&self) -> u64 {
        if self.control & 1 << 27 != 0 {
            8 * 2
        } else {
            5 * 2
        }
    }

    fn length(&self) -> usize {
        match self.control >> 24 & 7 {
            0 => 0,
            7 => 4,
            n => 0x100 << n,
        }
    }

    fn run_command(&mut self) {
        let length = self.length();
        self.answer.clear();
        self.answer.resize(length, 0);
        self.at = 0;
        // The command goes out from the lowest address on, its first byte telling what it is.
        let command = self.command.map(u32::swap_bytes);
        let address = command[0] << 8 | command[1] >> 24;
        let op = command[0] >> 24;
        self.writing = false;
        if self.nand.is_there() {
            if op == 0x81 && length == 0x200 && self.control & WRITE != 0 {
                self.writing = true;
                self.nand.begin(address);
                return;
            }
            if self.nand.command(op as u8, address, &mut self.answer) {
                return;
            }
        }
        match op {
            0xB7 => {
                let address = if address < 0x8000 && self.hides_start {
                    0x8000 | address & 0x1FF
                } else {
                    address
                };
                self.fill(address);
            }
            0x00 => self.fill(address & 0xFFF),
            0xB8 | 0x90 => {
                let id = self.chip_id().to_le_bytes();
                for (n, byte) in self.answer.iter_mut().enumerate() {
                    *byte = id[n % 4];
                }
            }
            0x9F => self.answer.fill(0xFF),
            _ => {}
        }
    }

    /// Hands over what the program sent with the command that is over.
    fn sent(&mut self) {
        if std::mem::take(&mut self.writing) {
            self.nand.take(&self.answer);
        }
    }

    /// Fills the answer from the ROM; the chip goes round within 4 KB.
    fn fill(&mut self, address: u32) {
        let page = address & !0xFFF;
        let mut within = (address & 0xFFF) as usize;
        let mut done = 0;
        while done < self.answer.len() {
            let length = (self.answer.len() - done).min(0x1000 - within);
            let out = &mut self.answer[done..done + length];
            self.rom.read(page | within as u32, out);
            done += length;
            within = 0;
        }
    }
}

impl System {
    /// Whether the slot is `cpu`'s.
    fn has_cart(&self, cpu: usize) -> bool {
        (self.ext_memory[ARM9] >> 11 & 1) as usize == cpu
    }

    pub(crate) fn cart_ready(&self, cpu: usize) -> bool {
        self.has_cart(cpu) && self.cart.ready
    }

    /// The word at 0x40001A0 to 0x40001BC.
    pub(crate) fn cart_read(&self, cpu: usize, addr: u32) -> u32 {
        if !self.has_cart(cpu) {
            return 0;
        }
        let cart = &self.cart;
        match addr & 0xFF {
            0xA0 => {
                cart.spi_control as u32
                    | (cart.spi_busy as u32) << 7
                    | (cart.spi_data as u32) << 16
            }
            0xA4 => {
                cart.control
                    | if cart.busy { START } else { 0 }
                    | if cart.ready { READY } else { 0 }
            }
            _ => 0,
        }
    }

    pub(crate) fn cart_write(&mut self, cpu: usize, addr: u32, value: u32, mask: u32) {
        if !self.has_cart(cpu) {
            return;
        }
        let now = self.now[cpu];
        let cart = &mut self.cart;
        match addr & 0xFF {
            0xA0 => {
                let on = cart.spi_control & 0xA000 == 0xA000;
                merge16(&mut cart.spi_control, value, mask, 0xE043);
                if on && cart.spi_control & 0xA000 != 0xA000 {
                    cart.deselect();
                }
                if mask >> 16 & 0xFF != 0 && cart.spi_control & 0xA000 == 0xA000 && !cart.spi_busy {
                    // It goes once the instruction is over: where that is tells something.
                    cart.spi_data = (value >> 16) as u8;
                    cart.sending = true;
                    cart.spi_busy = true;
                    let byte = 8 * 8 << (cart.spi_control & 3);
                    self.schedule(Event::CartSpi as usize, now + byte * 2);
                }
            }
            0xA4 => {
                let released = cart.control & RELEASED;
                merge(&mut cart.control, value, mask);
                cart.control = cart.control & !(START | READY | APPLY_SEED) | released;
                if value & mask & START == 0 || cart.busy || cart.spi_control & 1 << 15 == 0 {
                    return;
                }
                cart.run_command();
                cart.busy = true;
                cart.ready = false;
                // The command's 8 bytes and the gap, then the first word, which a program that
                // writes has yet to send.
                let gap = (cart.control & 0x1FFF) as u64 * cart.byte();
                let word = if cart.answer.is_empty() || cart.writing { 0 } else { 4 };
                let at = now + (8 + word) * cart.byte() + gap;
                self.schedule(Event::CartWord as usize, at);
            }
            0xA8 => merge(&mut cart.command[0], value, mask),
            0xAC => merge(&mut cart.command[1], value, mask),
            // The encryption of the bus is not seen from here, and neither are its seeds.
            _ => {}
        }
    }

    /// A word has arrived, or a command without an answer is over.
    pub(crate) fn cart_event(&mut self, at: u64) {
        let cpu = if self.has_cart(ARM9) { ARM9 } else { ARM7 };
        if self.cart.at >= self.cart.answer.len() {
            self.cart.sent();
            self.end_cart(cpu);
            return;
        }
        self.cart.ready = true;
        self.cart.arrived = at;
        self.trigger_dma(cpu, When::Cart, at);
        self.stop = true;
    }

    fn end_cart(&mut self, cpu: usize) {
        self.cart.busy = false;
        self.cart.ready = false;
        if self.cart.spi_control & 1 << 14 != 0 {
            self.raise(cpu, irq::CART);
        }
    }

    /// A read of the data port, which lets the next word come.
    pub(crate) fn cart_data(&mut self, cpu: usize) -> u32 {
        if !self.cart_ready(cpu) || self.cart.writing {
            return 0;
        }
        let cart = &mut self.cart;
        let word = u32::from_le_bytes(cart.answer[cart.at..cart.at + 4].try_into().unwrap());
        cart.at += 4;
        cart.ready = false;
        if cart.at >= cart.answer.len() {
            self.end_cart(cpu);
            return word;
        }
        self.next_word(cpu);
        word
    }

    /// A write to the data port, which the cartridge takes when it was told of one.
    pub(crate) fn cart_take(&mut self, cpu: usize, word: u32) {
        if !self.cart_ready(cpu) || !self.cart.writing {
            return;
        }
        let cart = &mut self.cart;
        cart.answer[cart.at..cart.at + 4].copy_from_slice(&word.to_le_bytes());
        cart.at += 4;
        cart.ready = false;
        self.next_word(cpu);
    }

    /// The next word comes, or is wanted, once this one has had its time.
    fn next_word(&mut self, cpu: usize) {
        let cart = &mut self.cart;
        let mut next = cart.arrived + 4 * cart.byte();
        if cart.at % 0x200 == 0 {
            next += (cart.control >> 16 & 0x3F) as u64 * cart.byte();
        }
        let next = next.max(self.now[cpu]);
        self.schedule(Event::CartWord as usize, next);
    }

    /// The program at `from` wrote a byte for the save memory.
    pub(crate) fn cart_sent(&mut self, from: u32) {
        let cart = &mut self.cart;
        cart.sending = false;
        cart.spi_data = cart.send(cart.spi_data, from);
        // Deselected after a byte sent without the hold bit.
        if cart.spi_control & 1 << 6 == 0 {
            cart.deselect();
        }
    }

    pub(crate) fn cart_spi_event(&mut self) {
        self.cart.spi_busy = false;
    }
}
