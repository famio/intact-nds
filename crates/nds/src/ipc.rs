//! What the two CPUs tell each other: IPCSYNC and the two FIFOs.

use intact_state::snapshot;

use std::collections::VecDeque;

use crate::mem::merge16;
use crate::system::{ARM7, ARM9, System, irq};

/// One CPU's side.
#[derive(Clone, Debug, Default)]
pub struct Side {
    /// What it shows the other in IPCSYNC, bits 8-11, and its interrupt enable, bit 14.
    sync: u16,
    /// IPCFIFOCNT's enables, bits 2, 10 and 15, and the error flag, bit 14.
    control: u16,
    /// What it has sent and the other has not read.
    sent: VecDeque<u32>,
    /// The word it read last, which an empty FIFO goes on giving.
    last: u32,
}
snapshot!(Side {
    sync: u16,
    control: u16,
    sent: VecDeque<u32>,
    last: u32,
});

impl Side {
    pub(crate) fn sane(&self) -> bool {
        self.sent.len() <= DEPTH
    }
}

const DEPTH: usize = 16;
const SEND_EMPTY_IRQ: u16 = 1 << 2;
const RECV_IRQ: u16 = 1 << 10;
const ERROR: u16 = 1 << 14;
const ENABLE: u16 = 1 << 15;

const fn other(cpu: usize) -> usize {
    ARM9 + ARM7 - cpu
}

impl System {
    pub(crate) fn ipc_sync(&self, cpu: usize) -> u32 {
        (self.ipc[cpu].sync | self.ipc[other(cpu)].sync >> 8 & 15) as u32
    }

    pub(crate) fn set_ipc_sync(&mut self, cpu: usize, value: u32, mask: u32) {
        merge16(&mut self.ipc[cpu].sync, value, mask, 0x4F00);
        if value & mask & 1 << 13 != 0 && self.ipc[other(cpu)].sync & 1 << 14 != 0 {
            self.raise(other(cpu), irq::IPC_SYNC);
        }
        self.meet();
    }

    pub(crate) fn fifo_control(&self, cpu: usize) -> u32 {
        let flags = |fifo: &VecDeque<u32>| {
            fifo.is_empty() as u32 | ((fifo.len() == DEPTH) as u32) << 1
        };
        self.ipc[cpu].control as u32
            | flags(&self.ipc[cpu].sent)
            | flags(&self.ipc[other(cpu)].sent) << 8
    }

    /// Runs `change` on the FIFOs, raising the interrupts whose condition it makes true.
    fn fifo_change(&mut self, change: impl FnOnce(&mut [Side; 2])) {
        let lines = |ipc: &[Side; 2]| {
            [ARM9, ARM7].map(|cpu| {
                let control = ipc[cpu].control;
                [
                    control & SEND_EMPTY_IRQ != 0 && ipc[cpu].sent.is_empty(),
                    control & RECV_IRQ != 0 && !ipc[other(cpu)].sent.is_empty(),
                ]
            })
        };
        let before = lines(&self.ipc);
        change(&mut self.ipc);
        let after = lines(&self.ipc);
        for cpu in [ARM9, ARM7] {
            for (n, irq) in [irq::IPC_SEND_EMPTY, irq::IPC_RECV].into_iter().enumerate() {
                if after[cpu][n] && !before[cpu][n] {
                    self.raise(cpu, irq);
                }
            }
        }
        self.meet();
    }

    pub(crate) fn set_fifo_control(&mut self, cpu: usize, value: u32, mask: u32) {
        let written = (value & mask) as u16;
        self.fifo_change(|ipc| {
            let side = &mut ipc[cpu];
            let error = side.control & ERROR & !written;
            merge16(
                &mut side.control,
                value,
                mask,
                SEND_EMPTY_IRQ | RECV_IRQ | ENABLE,
            );
            side.control |= error;
            if written & 1 << 3 != 0 {
                side.sent.clear();
                // The reader of a cleared FIFO gets 0.
                ipc[other(cpu)].last = 0;
            }
        });
    }

    pub(crate) fn fifo_send(&mut self, cpu: usize, value: u32) {
        if self.ipc[cpu].control & ENABLE == 0 {
            return;
        }
        if self.ipc[cpu].sent.len() == DEPTH {
            self.ipc[cpu].control |= ERROR;
            return;
        }
        self.fifo_change(|ipc| ipc[cpu].sent.push_back(value));
    }

    pub(crate) fn fifo_receive(&mut self, cpu: usize) -> u32 {
        let enabled = self.ipc[cpu].control & ENABLE != 0;
        let Some(&word) = self.ipc[other(cpu)].sent.front() else {
            if enabled {
                self.ipc[cpu].control |= ERROR;
            }
            return self.ipc[cpu].last;
        };
        if enabled {
            self.fifo_change(|ipc| {
                ipc[other(cpu)].sent.pop_front();
                ipc[cpu].last = word;
            });
        }
        word
    }
}
