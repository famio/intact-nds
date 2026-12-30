//! The I/O registers, as aligned words: reads give a word, writes a word and the mask of the
//! bits written. What only holds its value for now is marked so.

use crate::mem::{merge, merge16};
use crate::system::{ARM7, ARM9, System, irq};

/// RDLINES_COUNT: the lines drawn ahead of the screen, which are never fewer here.
const LINES_AHEAD: u32 = 46;

impl System {
    /// The registers both CPUs have, each its own.
    fn io_read_both(&mut self, cpu: usize, addr: u32) -> Option<u32> {
        Some(match addr & 0xFF_FFFF {
            0x004 => self.display_status(cpu),
            0x0B0..=0x0DC => {
                let at = (addr & 0xFF) - 0xB0;
                self.dma_read(cpu, at as usize / 12, at % 12 / 4)
            }
            0x100..=0x10C => self.timer_read(cpu, (addr >> 2 & 3) as usize),
            0x130 => {
                let up = !(self.keys.0 as u32) & 0x3FF;
                up | (self.key_control[cpu] as u32) << 16
            }
            0x180 => self.ipc_sync(cpu),
            0x184 => self.fifo_control(cpu),
            0x1A0..=0x1BC => self.cart_read(cpu, addr),
            0x208 => self.irq[cpu].master as u32,
            0x210 => self.irq[cpu].enabled,
            0x214 => self.irq[cpu].requested,
            0x10_0000 => self.fifo_receive(cpu),
            0x10_0010 => self.cart_data(cpu),
            _ => return None,
        })
    }

    fn io_write_both(&mut self, cpu: usize, addr: u32, value: u32, mask: u32) -> bool {
        match addr & 0xFF_FFFF {
            0x004 => self.set_display_status(cpu, value, mask),
            0x0B0..=0x0DC => {
                let at = (addr & 0xFF) - 0xB0;
                self.dma_write(cpu, at as usize / 12, at % 12 / 4, value, mask);
            }
            0x100..=0x10C => self.timer_write(cpu, (addr >> 2 & 3) as usize, value, mask),
            0x130 => {
                if mask >> 16 != 0 {
                    merge16(&mut self.key_control[cpu], value >> 16, mask >> 16, 0xC3FF);
                    self.check_keys(cpu);
                }
            }
            0x180 => self.set_ipc_sync(cpu, value, mask),
            0x184 => self.set_fifo_control(cpu, value, mask),
            0x188 => self.fifo_send(cpu, value),
            0x1A0..=0x1BC => self.cart_write(cpu, addr, value, mask),
            0x10_0010 if mask == !0 => self.cart_take(cpu, value),
            0x208 => {
                if mask & 1 != 0 {
                    self.irq[cpu].master = value & 1 != 0;
                }
                self.stop = true;
            }
            0x210 => {
                let known = if cpu == ARM9 { 0x003F_3F7F } else { 0x01DF_3FFF };
                merge(&mut self.irq[cpu].enabled, value, mask);
                self.irq[cpu].enabled &= known;
                self.stop = true;
            }
            0x214 => {
                self.irq[cpu].requested &= !(value & mask);
                if cpu == ARM9 && value & mask & irq::GEOMETRY != 0 {
                    self.recheck_geometry();
                }
            }
            _ => return false,
        }
        true
    }

    pub(crate) fn io_read9(&mut self, addr: u32) -> u32 {
        if let Some(value) = self.io_read_both(ARM9, addr) {
            return value;
        }
        match addr & 0xFF_FFFF {
            0x060 => self.raster_control(),
            0x000..=0x06C => self.engines[0].read(0, addr & 0x7C),
            0x1000..=0x106C => self.engines[1].read(1, addr & 0x7C),
            0x0E0..=0x0EC => self.dma_fill[addr as usize >> 2 & 3],
            0x204 => self.ext_memory[ARM9] as u32,
            0x240 | 0x248 => self.vram.controls(addr as usize >> 2 & 2),
            0x244 => self.vram.controls(1) & 0xFF_FFFF | (self.wram_control as u32) << 24,
            0x280..=0x2BC => self.maths.read(addr, self.now[ARM9]),
            0x300 => self.post_flag[ARM9] as u32,
            0x304 => self.power[ARM9] as u32,
            0x320 => LINES_AHEAD,
            0x600..=0x6A0 => self.geometry_read(addr),
            _ => 0,
        }
    }

    pub(crate) fn io_write9(&mut self, addr: u32, value: u32, mask: u32) {
        if self.io_write_both(ARM9, addr, value, mask) {
            return;
        }
        let bytes = || (0..4).filter(move |n| mask >> (n * 8) & 0xFF != 0);
        match addr & 0xFF_FFFF {
            // Only whole words are known to go in.
            0x068 if mask == !0 => self.lcd.fifo.push(value),
            0x060 => self.set_raster_control(value, mask),
            0x000..=0x06C => {
                if self.power9(1) || !(0x08..0x60).contains(&(addr & 0xFF)) {
                    self.engines[0].write(0, addr & 0x7C, value, mask);
                }
            }
            0x1000..=0x106C => {
                if self.power9(9) || !(0x08..0x60).contains(&(addr & 0xFF)) {
                    self.engines[1].write(1, addr & 0x7C, value, mask);
                }
            }
            0x0E0..=0x0EC => merge(&mut self.dma_fill[addr as usize >> 2 & 3], value, mask),
            0x204 => {
                merge16(&mut self.ext_memory[ARM9], value, mask, 0x88FF);
                self.ext_memory[ARM9] |= 0x6000;
                let shared = self.ext_memory[ARM9] & 0xFF80;
                self.ext_memory[ARM7] = self.ext_memory[ARM7] & 0x7F | shared;
                self.meet();
            }
            0x240 | 0x244 | 0x248 => {
                for n in bytes() {
                    let value = (value >> (n * 8)) as u8;
                    match addr & 0xF | n {
                        7 => self.wram_control = value & 3,
                        bank @ 0..=6 => self.vram.control(bank as usize, value),
                        bank @ 8..=9 => self.vram.control(bank as usize - 1, value),
                        _ => {}
                    }
                }
                self.meet();
            }
            0x280..=0x2BC => {
                let now = self.now[ARM9];
                self.maths.write(addr, value, mask, now);
            }
            0x300 => {
                if mask & 0xFF != 0 {
                    // Bit 0 stays set once it is.
                    self.post_flag[ARM9] = self.post_flag[ARM9] & 1 | value as u8 & 3;
                }
            }
            0x304 => merge16(&mut self.power[ARM9], value, mask, 0x820F),
            0x330..=0x3BC if self.power9(2) => self.raster.set(addr, value, mask),
            0x400..=0x610 if self.power9(3) => self.geometry_write(addr, value, mask),
            _ => {}
        }
    }

    pub(crate) fn io_read7(&mut self, addr: u32) -> u32 {
        if let Some(value) = self.io_read_both(ARM7, addr) {
            return value;
        }
        match addr & 0xFF_FFFF {
            // RCNT, and EXTKEYIN: X and Y; no debug button; the pen; the lid.
            0x134 => {
                let up = !(self.keys.0 as u32 >> 10) & 3;
                let pen = (self.spi.touch.is_none() as u32) << 6;
                self.serial_lines() | (up | 0x3C | pen | (self.closed as u32) << 7) << 16
            }
            0x138 => self.rtc_read(),
            0x1C0 => self.spi_read(),
            0x204 => {
                let wifi = if self.power[ARM7] & 2 != 0 {
                    self.wifi_wait
                } else {
                    0
                };
                self.ext_memory[ARM7] as u32 | (wifi as u32) << 16
            }
            0x240 => self.vram.arm7_status() | (self.wram_control as u32) << 8,
            0x300 => self.post_flag[ARM7] as u32,
            0x304 => self.power[ARM7] as u32,
            0x308 => self.bios_protect,
            0x400..=0x51C => self.sound_read(addr),
            _ => 0,
        }
    }

    pub(crate) fn io_write7(&mut self, addr: u32, value: u32, mask: u32) {
        if self.io_write_both(ARM7, addr, value, mask) {
            return;
        }
        match addr & 0xFF_FFFF {
            0x134 => self.set_serial_lines(value, mask),
            0x138 => self.rtc_write(value, mask),
            0x1C0 => self.spi_write(value, mask),
            0x204 => {
                merge16(&mut self.ext_memory[ARM7], value, mask & 0x7F, 0xFFFF);
                if self.power[ARM7] & 2 != 0 {
                    merge16(&mut self.wifi_wait, value >> 16, mask >> 16, 0x3F);
                }
            }
            0x300 => {
                // Only the BIOS sets the flag.
                if mask & 0xFF != 0 && self.pc7 < 0x4000 {
                    self.post_flag[ARM7] |= value as u8 & 1;
                }
                if mask & 0xFF00 != 0 {
                    match value >> 14 & 3 {
                        // Sleep ends on fewer interrupts than a halt; here they are the same.
                        2 | 3 => self.halt(ARM7),
                        _ => {}
                    }
                }
            }
            0x304 => {
                self.run_sound(self.now[ARM7]);
                merge16(&mut self.power[ARM7], value, mask, 3);
            }
            0x308 => {
                if self.bios_protect == 0 {
                    merge(&mut self.bios_protect, value & 0x3FFE, mask);
                }
            }
            0x400..=0x51C => self.sound_write(addr, value, mask),
            _ => {}
        }
    }
}
