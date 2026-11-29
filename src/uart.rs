//! The MSM66207 serial port in UART mode, and the line a tester sits on.
//!
//! Sources: MSM66201/207 user's manual chapter 11 (baud rate generators,
//! pp. 116-120) and chapter 12 (serial port, pp. 121-131; pages 132-146 are
//! missing from the scan, and so is the right half of p. 123, which holds the
//! STCON bit table), Table 17-1 (p. 166) for the interrupt bits, and the
//! serial code of the P30-type ROM 230 (docs/SERIAL.md).
//!
//! What is modelled:
//!
//! - **Byte time.** A bit lasts 16 periods of the baud rate generator, one
//!   period being `256 - reload` counts of the selected clock (p. 117: B =
//!   f(TBC) x 1/(256 - D) x 1/16 in UART mode; Table 11-3 gives 9470 bps for
//!   D = DFh at 10 MHz, which is 5 MHz / 33 / 16). The clock select is bits
//!   7..5 of STTMC/SRTMC, in the order of Fig. 11-4: 1/2 CLK (one machine
//!   cycle), TBC0, 1, 2, 3, 5, 7, read as 1, 2, 4, 8, 16, 64 and 256 machine
//!   cycles as for the timers (`bus.rs`, TCON). STTMC bits 1..0 = 01 run the
//!   transmit generator for transmission, 10 for both directions (p. 116);
//!   SRTMC bit 0 = 1 runs the receive generator. Bit 4 starts a generator.
//!   A frame is a start bit, 5 to 8 data bits (bits 3..2 of STCON/SRCON, Fig.
//!   12-3), a parity bit if bit 5 is set, and the stop bits: one on receive;
//!   on transmit STCON bit 4 (STSTB) chooses, and with the STCON table
//!   missing its sense is taken from the later family (ML66517 and MSM66573
//!   user's manuals: STB = 1 is one stop bit, 0 is two). When the generator
//!   cannot be worked out (stopped, external clock, timer mode) a byte takes
//!   `FALLBACK_BYTE_CYCLES`, the stock setting's time.
//! - **Receive.** Bytes the tester sends go on the line one after another,
//!   each taking one receive byte time. When the stop bit is in, the byte is
//!   loaded into SRBUF and the receive-ready interrupt (IRQ bit 1) is
//!   requested, if SRCON bit 7 (SRREN) allows receiving; otherwise the byte
//!   is lost. A byte that arrives before the last one was read sets SRSTAT bit
//!   1 (overrun) and still replaces it (p. 130).
//! - **Transmit.** A write to STBUF goes to the transmission register at once
//!   if it is idle, and the transmit-ready interrupt (IRQ bit 2) is requested
//!   then (pp. 125, 131); otherwise it waits in STBUF and moves over, with its
//!   own transmit-ready request, when the register empties. A byte is on the
//!   line for one transmit byte time.
//! - **Echo.** ROM 230 sends a reply from its receive-ready handler (vector
//!   000Ah), one byte per interrupt, and never enables transmit-ready (its IE
//!   values 2BABh and A9A3h leave bit 2 clear). The reply therefore moves on
//!   only if every byte it sends comes back to its own receiver: a link where
//!   TXD and RXD share one wire, as on a single-line tester connection. The
//!   wiring is not on the Bomarc drawing; it is inferred from the ROM. With
//!   `echo` set, each byte the ECU finishes sending is received as if the
//!   tester had sent it.
//!
//! Not modelled: the generators' counters (STTM, SRTM) and their overflow
//! interrupts (IRQ bits 3 and 14), the synchronous and multiprocessor modes
//! (a multiprocessor frame is timed as an 8-bit one), parity and framing
//! errors, and two senders on the line at once.

use std::collections::VecDeque;

pub const SFR_STTMR: usize = 0x49;
pub const SFR_STTMC: usize = 0x4A;
pub const SFR_SRTMR: usize = 0x4D;
pub const SFR_SRTMC: usize = 0x4E;
pub const SFR_STCON: usize = 0x50;
pub const SFR_SRCON: usize = 0x54;
pub const SFR_SRBUF: usize = 0x55;
pub const SFR_SRSTAT: usize = 0x56;

/// Table 17-1: serial port receiving ready.
pub const IRQ_RX_READY: u16 = 1;
/// Table 17-1: serial port transmission ready.
pub const IRQ_TX_READY: u16 = 2;

/// SRCON bit 7: receiving allowed (Fig. 12-3).
const SRCON_SRREN: u8 = 1 << 7;
/// SRSTAT bit 1: the previous byte was not read (p. 130).
const SRSTAT_OVERRUN: u8 = 1 << 1;

/// A byte's time when the generator cannot be worked out: ten bits at the
/// stock P28 setting (STTMR = DFh on 1/2 CLK, 9470 bps), 1.056 ms.
pub const FALLBACK_BYTE_CYCLES: u32 = 10 * 16 * 33;

/// Machine cycles of one bit from a generator's control and reload values.
fn bit_cycles(control: u8, reload: u8) -> Option<u32> {
    if control & 0x10 == 0 {
        return None;
    }
    let clock = match control >> 5 {
        0 => 1,
        1 => 2,
        2 => 4,
        3 => 8,
        4 => 16,
        5 => 64,
        6 => 256,
        _ => return None,
    };
    Some(16 * (256 - reload as u32) * clock)
}

/// Data bits of a frame from bits 3..2 of STCON or SRCON; 8 outside the
/// normal UART mode (bits 1..0 = 00).
fn data_bits(control: u8) -> u32 {
    if control & 0x03 == 0 { 5 + ((control >> 2) & 0x03) as u32 } else { 8 }
}

/// Machine cycles to send one byte with the SFRs as they are.
pub fn transmit_byte_cycles(sfr: &[u8]) -> u32 {
    let (control, stcon) = (sfr[SFR_STTMC], sfr[SFR_STCON]);
    let bit = match control & 0x03 {
        0b01 | 0b10 => bit_cycles(control, sfr[SFR_STTMR]),
        _ => None,
    };
    let stop = if stcon & 0x10 != 0 { 1 } else { 2 };
    let bits = 1 + data_bits(stcon) + ((stcon >> 5) & 1) as u32 + stop;
    bit.map_or(FALLBACK_BYTE_CYCLES, |b| b * bits)
}

/// Machine cycles to receive one byte with the SFRs as they are.
pub fn receive_byte_cycles(sfr: &[u8]) -> u32 {
    let srcon = sfr[SFR_SRCON];
    let bit = if sfr[SFR_STTMC] & 0x03 == 0b10 {
        bit_cycles(sfr[SFR_STTMC], sfr[SFR_STTMR])
    } else if sfr[SFR_SRTMC] & 0x01 != 0 {
        bit_cycles(sfr[SFR_SRTMC], sfr[SFR_SRTMR])
    } else {
        None
    };
    let bits = 1 + data_bits(srcon) + ((srcon >> 5) & 1) as u32 + 1;
    bit.map_or(FALLBACK_BYTE_CYCLES, |b| b * bits)
}

/// A byte that crossed the line, and when its stop bit ended.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineByte {
    /// `Bus::elapsed_cycles` at the end of the byte.
    pub at: u64,
    pub byte: u8,
    /// Sent by the ECU (true) or by the tester.
    pub from_ecu: bool,
    /// The ECU's receiver took it in (SRREN was set). A byte the ECU sent
    /// counts as taken in only when it came back through the echo.
    pub received: bool,
}

#[derive(Debug, Default)]
pub struct Uart {
    /// Bytes the tester has still to put on the line.
    line: VecDeque<u8>,
    /// Cycles until the tester byte at the head of `line` is in.
    receiving: Option<u32>,
    /// SRBUF holds a byte not read yet.
    unread: bool,
    /// The byte in the transmission register and the cycles it has left.
    shifting: Option<(u8, u32)>,
    /// A byte written to STBUF while the register was busy.
    buffered: Option<u8>,
    /// Every byte that crossed the line, in order.
    pub log: Vec<LineByte>,
    /// TXD and RXD share the line: the ECU hears what it sends.
    pub echo: bool,
}

impl Uart {
    /// Put `bytes` on the line from the tester's side, after any still waiting.
    pub fn send(&mut self, bytes: &[u8]) {
        self.line.extend(bytes);
    }

    /// Nothing is moving on the line.
    pub fn idle(&self) -> bool {
        self.line.is_empty() && self.shifting.is_none()
    }

    /// SRBUF was read by the CPU.
    pub fn srbuf_read(&mut self) {
        self.unread = false;
    }

    /// STBUF was written. Returns the IRQ bits requested.
    pub fn stbuf_written(&mut self, sfr: &[u8], byte: u8) -> u16 {
        if self.shifting.is_none() {
            self.shifting = Some((byte, transmit_byte_cycles(sfr)));
            1 << IRQ_TX_READY
        } else {
            self.buffered = Some(byte);
            0
        }
    }

    /// The receiver takes `byte` in at `at`. Returns the IRQ bits requested.
    fn receive(&mut self, sfr: &mut [u8], byte: u8, at: u64, from_ecu: bool) -> u16 {
        let received = sfr[SFR_SRCON] & SRCON_SRREN != 0;
        if received {
            if self.unread {
                sfr[SFR_SRSTAT] |= SRSTAT_OVERRUN;
            }
            sfr[SFR_SRBUF] = byte;
            self.unread = true;
        }
        if from_ecu {
            if let Some(sent) = self.log.iter_mut().rev().find(|b| b.from_ecu && b.at == at) {
                sent.received = received;
            }
        } else {
            self.log.push(LineByte { at, byte, from_ecu, received });
        }
        if received { 1 << IRQ_RX_READY } else { 0 }
    }

    /// Advance the line by `cycles`, ending at `now`. Returns the IRQ bits
    /// requested.
    pub fn tick(&mut self, sfr: &mut [u8], cycles: u32, now: u64) -> u16 {
        if self.idle() {
            return 0;
        }
        let mut irq = 0;
        // Transmit: a register that empties takes the waiting byte, with the
        // time left over from this step.
        let mut budget = cycles;
        while let Some((byte, left)) = self.shifting {
            if budget < left {
                self.shifting = Some((byte, left - budget));
                break;
            }
            budget -= left;
            let at = now - budget as u64;
            self.log.push(LineByte { at, byte, from_ecu: true, received: false });
            self.shifting = self.buffered.take().map(|next| {
                irq |= 1 << IRQ_TX_READY;
                (next, transmit_byte_cycles(sfr))
            });
            if self.echo {
                irq |= self.receive(sfr, byte, at, true);
            }
        }
        // Receive what the tester sends, back to back.
        let mut budget = cycles;
        while !self.line.is_empty() {
            let left = self.receiving.unwrap_or_else(|| receive_byte_cycles(sfr));
            if budget < left {
                self.receiving = Some(left - budget);
                break;
            }
            budget -= left;
            self.receiving = None;
            if let Some(byte) = self.line.pop_front() {
                irq |= self.receive(sfr, byte, now - budget as u64, false);
            }
        }
        irq
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The SFRs as ROM 230 leaves them in its tester mode (0x2560..0x257F).
    fn stock() -> Vec<u8> {
        let mut sfr = vec![0u8; 0x80];
        sfr[SFR_STTMR] = 0xDF;
        sfr[SFR_STTMC] = 0x12;
        sfr[SFR_STCON] = 0x1C;
        sfr[SFR_SRCON] = 0x8C;
        sfr
    }

    #[test]
    fn the_stock_setting_is_9470_bits_per_second_ten_bits_a_byte() {
        let sfr = stock();
        // 5 MHz / 33 / 16 = 9470 bps (Table 11-3, DFh); 10 bits = 5280 cycles.
        assert_eq!(transmit_byte_cycles(&sfr), 5280);
        assert_eq!(receive_byte_cycles(&sfr), 5280);
        // Two stop bits, a parity bit, 1/4 clock.
        let mut other = stock();
        other[SFR_STCON] = 0x2C;
        other[SFR_STTMC] = 0x52;
        assert_eq!(transmit_byte_cycles(&other), 12 * 16 * 33 * 4);
        // A stopped generator: the fallback.
        other[SFR_STTMC] = 0x02;
        assert_eq!(transmit_byte_cycles(&other), FALLBACK_BYTE_CYCLES);
    }

    #[test]
    fn a_tester_byte_arrives_after_one_byte_time_and_requests_receive_ready() {
        let mut sfr = stock();
        let mut uart = Uart::default();
        uart.send(&[0x20, 0x05]);
        assert_eq!(uart.tick(&mut sfr, 5279, 5279), 0);
        assert_eq!(uart.tick(&mut sfr, 1, 5280), 1 << IRQ_RX_READY);
        assert_eq!(sfr[SFR_SRBUF], 0x20);
        // The second byte follows straight on; unread, it overruns.
        assert_eq!(uart.tick(&mut sfr, 5280, 10560), 1 << IRQ_RX_READY);
        assert_eq!(sfr[SFR_SRBUF], 0x05);
        assert_eq!(sfr[SFR_SRSTAT] & SRSTAT_OVERRUN, SRSTAT_OVERRUN);
        assert_eq!(uart.log.iter().map(|b| (b.at, b.byte)).collect::<Vec<_>>(), vec![(5280, 0x20), (10560, 0x05)]);
        assert!(uart.idle());
    }

    #[test]
    fn a_byte_is_lost_while_receiving_is_not_allowed() {
        let mut sfr = stock();
        sfr[SFR_SRCON] = 0x0C;
        let mut uart = Uart::default();
        uart.send(&[0x33]);
        assert_eq!(uart.tick(&mut sfr, 6000, 6000), 0);
        assert_eq!(sfr[SFR_SRBUF], 0);
        assert!(!uart.log[0].received);
    }

    #[test]
    fn a_sent_byte_takes_one_byte_time_and_comes_back_with_the_echo() {
        let mut sfr = stock();
        let mut uart = Uart { echo: true, ..Default::default() };
        // Transmit-ready at once; a second byte waits in STBUF.
        assert_eq!(uart.stbuf_written(&sfr, 0x00), 1 << IRQ_TX_READY);
        assert_eq!(uart.stbuf_written(&sfr, 0x07), 0);
        assert_eq!(uart.tick(&mut sfr, 5000, 5000), 0);
        // The first is out at 5280: echoed in, and the second moves over.
        assert_eq!(uart.tick(&mut sfr, 300, 5300), (1 << IRQ_RX_READY) | (1 << IRQ_TX_READY));
        assert_eq!(sfr[SFR_SRBUF], 0x00);
        assert_eq!(uart.tick(&mut sfr, 5260, 10560), 1 << IRQ_RX_READY);
        assert_eq!(sfr[SFR_SRBUF], 0x07);
        let sent: Vec<_> = uart.log.iter().map(|b| (b.at, b.byte, b.from_ecu, b.received)).collect();
        assert_eq!(sent, vec![(5280, 0x00, true, true), (10560, 0x07, true, true)]);
        // Without the echo nothing comes back.
        let mut quiet = Uart::default();
        quiet.stbuf_written(&sfr, 0x11);
        assert_eq!(quiet.tick(&mut sfr, 6000, 6000), 0);
    }
}
