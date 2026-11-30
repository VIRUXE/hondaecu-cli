//! The device side of an Ostrich 2.0: what the emulator itself answers.
//!
//! `hondaecu-cli serve` puts this on a serial port or a TCP socket so a tuning
//! program that talks to an Ostrich talks to the emulated ECU instead. The
//! frames are the ones the client in this module sends (`emulator.rs`,
//! `identify.rs`, `vendor.rs`) and the Ostrich 2.0 page of the Moates
//! hardware protocol sheet describes. See docs/MOATES.md, "Emulated Ostrich".
//!
//! Memory is the Ostrich's 512 KiB, eight banks of 64 KiB. A 28-pin socket
//! sees the top half of the emulation bank: the ECU's 32 KiB ROM is
//! `bank * 0x10000 + 0x8000 ..= bank * 0x10000 + 0xFFFF`, which is where the
//! sheet says a 32 KiB file goes and where `burn write` puts one on a 64 KiB
//! chip. Every write that lands there is reported as a [`RomPatch`] so the
//! caller can put the bytes into the image the CPU reads.

use super::emulator::{MAX_BANK, PAGE, SIZE};
use super::frame::checksum;
use super::transport::{FALLBACK_BAUD, NATIVE_BAUD};

/// One bank: what the address bytes of `R`, `W`, `ZR` and `ZW` reach.
pub const BANK_SIZE: usize = 0x1_0000;

/// The ECU's ROM, 27C256 sized.
pub const ROM_SIZE: usize = 0x8000;

/// Where the ROM sits inside a bank: the top 32 KiB.
pub const ROM_IN_BANK: usize = BANK_SIZE - ROM_SIZE;

/// `VV` reply: Ostrich 2.0 (major 20), minor 4, id `O`.
pub const VERSION: [u8; 3] = [20, 4, b'O'];

/// The eight serial bytes `NS` reports. They spell what the device is.
pub const SERIAL: [u8; 8] = *b"EMULATED";

/// The reply to a frame the device did not accept.
pub const REFUSED: u8 = b'?';

const OK: u8 = b'O';

/// Bytes the ECU's ROM image must change: `offset` is from the start of the
/// 32 KiB image, as the CPU addresses code space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RomPatch {
    pub offset: usize,
    pub bytes: Vec<u8>,
}

/// What a frame did besides its reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The image the ECU reads changed here.
    Rom(RomPatch),
    /// Memory the ECU does not read changed: `length` bytes from emulator
    /// address `start` (of the first byte written there).
    Elsewhere { start: usize, length: usize },
    /// From the next byte on, the line runs at this baud. The reply to the
    /// speed-up frame itself went at the old one.
    Baud(u32),
}

/// What one call to [`Ostrich::feed`] produced.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Output {
    pub reply: Vec<u8>,
    pub events: Vec<Event>,
}

/// How a frame begins.
enum Frame {
    /// Not all of it has arrived.
    Partial,
    /// The first `n` buffered bytes are one frame.
    Whole(usize),
    /// No frame starts like this.
    Unknown,
}

/// The emulator's state: its memory, its three banks, its vendor id and serial,
/// its baud, and the bytes of a frame that has not finished arriving.
pub struct Ostrich {
    memory: Vec<u8>,
    io_bank: u8,
    emulation_bank: u8,
    saved_bank: u8,
    vendor: u8,
    baud: u32,
    pending: Vec<u8>,
    /// Frames answered, and how many of them were writes.
    pub frames: u64,
    pub writes: u64,
}

impl Ostrich {
    /// Memory all `FFh` (an erased chip), every bank 0, vendor 0, at 921600.
    /// `rom` (32 KiB) is placed where bank 0 shows it to the ECU.
    pub fn new(rom: &[u8]) -> Ostrich {
        assert_eq!(rom.len(), ROM_SIZE, "the ECU image is 32 KiB");
        let mut memory = vec![0xFF; SIZE];
        memory[ROM_IN_BANK..BANK_SIZE].copy_from_slice(rom);
        Ostrich {
            memory,
            io_bank: 0,
            emulation_bank: 0,
            saved_bank: 0,
            vendor: 0,
            baud: NATIVE_BAUD,
            pending: Vec::new(),
            frames: 0,
            writes: 0,
        }
    }

    /// A device that has not been asked to speed up: it listens at 115200.
    pub fn cold(rom: &[u8]) -> Ostrich {
        Ostrich { baud: FALLBACK_BAUD, ..Ostrich::new(rom) }
    }

    pub fn baud(&self) -> u32 {
        self.baud
    }

    pub fn memory(&self) -> &[u8] {
        &self.memory
    }

    /// I/O, emulation and saved emulation bank.
    pub fn banks(&self) -> (u8, u8, u8) {
        (self.io_bank, self.emulation_bank, self.saved_bank)
    }

    /// Where the ECU's 32 KiB start in memory. Banks 0 to 7 are their top
    /// half. Bank 8 presents the whole 4 Mbit; a 28-pin socket has no A16 to
    /// A18, so it reads them low and sees bank 0's.
    pub fn rom_base(&self) -> usize {
        let bank = if self.emulation_bank == MAX_BANK { 0 } else { self.emulation_bank as usize };
        bank * BANK_SIZE + ROM_IN_BANK
    }

    /// The 32 KiB the ECU reads now.
    pub fn rom(&self) -> &[u8] {
        let base = self.rom_base();
        &self.memory[base..base + ROM_SIZE]
    }

    /// Throw away a frame that stopped arriving part way. The caller does
    /// this after a silence on the line.
    pub fn drop_partial(&mut self) -> bool {
        let had = !self.pending.is_empty();
        self.pending.clear();
        had
    }

    /// Take bytes from the line. Every frame they complete is answered, in order.
    pub fn feed(&mut self, input: &[u8]) -> Output {
        self.pending.extend_from_slice(input);
        let mut out = Output::default();
        loop {
            match frame_length(&self.pending) {
                Frame::Partial => break,
                Frame::Unknown => {
                    // Nothing says how long an unknown command is, so the
                    // rest of what came with it goes too.
                    self.pending.clear();
                    out.reply.push(REFUSED);
                    break;
                }
                Frame::Whole(length) => {
                    let frame: Vec<u8> = self.pending.drain(..length).collect();
                    self.frames += 1;
                    self.answer(&frame, &mut out);
                }
            }
        }
        out
    }

    fn answer(&mut self, frame: &[u8], out: &mut Output) {
        if frame == b"VV" {
            out.reply.extend_from_slice(&VERSION);
            return;
        }
        let (body, sum) = frame.split_at(frame.len() - 1);
        if checksum(body) != sum[0] {
            out.reply.push(REFUSED);
            return;
        }
        match body {
            [b'S', 0] => self.speed(NATIVE_BAUD, out),
            [b'S', 7] => self.speed(FALLBACK_BAUD, out),
            [b'B', b'R', b'R'] => out.reply.push(self.io_bank),
            [b'B', b'E', b'R'] => out.reply.push(self.emulation_bank),
            [b'B', b'E', b'S'] => out.reply.push(self.saved_bank),
            [b'B', which, bank] if *bank <= MAX_BANK => {
                match which {
                    b'R' => self.io_bank = *bank,
                    b'S' => self.saved_bank = *bank,
                    _ => {
                        let before = self.rom_base();
                        self.emulation_bank = *bank;
                        if self.rom_base() != before {
                            out.events.push(Event::Rom(RomPatch { offset: 0, bytes: self.rom().to_vec() }));
                        }
                    }
                }
                out.reply.push(OK);
            }
            [b'R', count, msb, lsb] => {
                let at = u16::from_be_bytes([*msb, *lsb]) as usize;
                let data = self.read(0, at, byte_count(*count));
                out.reply.extend_from_slice(&data);
                out.reply.push(checksum(&data));
            }
            [b'W', count, msb, lsb, data @ ..] if data.len() == byte_count(*count) => {
                let at = u16::from_be_bytes([*msb, *lsb]) as usize;
                self.write(0, at, data, out);
                out.reply.push(OK);
            }
            [b'Z', b'R', count, mmsb, msb] => {
                let data = self.read(*mmsb, (*msb as usize) << 8, page_count(*count) * PAGE);
                out.reply.extend_from_slice(&data);
                out.reply.push(checksum(&data));
            }
            [b'Z', b'W', count, mmsb, msb, data @ ..] if data.len() == page_count(*count) * PAGE => {
                self.write(*mmsb, (*msb as usize) << 8, data, out);
                out.reply.push(OK);
            }
            [b'N', b'S'] => {
                let mut record = vec![self.vendor];
                record.extend_from_slice(&SERIAL);
                let sum = checksum(&record);
                out.reply.extend_from_slice(&record);
                out.reply.push(sum);
            }
            // A vendor change names the current serial; the device refuses
            // one that does not match.
            [b'N', vendor, serial @ ..] if serial == SERIAL => {
                self.vendor = *vendor;
                out.reply.push(OK);
            }
            _ => out.reply.push(REFUSED),
        }
    }

    fn speed(&mut self, baud: u32, out: &mut Output) {
        out.reply.push(OK);
        if baud != self.baud {
            self.baud = baud;
            out.events.push(Event::Baud(baud));
        }
    }

    /// Memory index of byte `index` of a transfer starting at `offset` in the
    /// I/O bank. The `ZR`/`ZW` high address byte counts only while the I/O
    /// bank is 8; otherwise a transfer stays inside its 64 KiB bank.
    fn index(&self, mmsb: u8, offset: usize, index: usize) -> usize {
        if self.io_bank == MAX_BANK {
            ((((mmsb & 0x07) as usize) << 16) + offset + index) % SIZE
        } else {
            self.io_bank as usize * BANK_SIZE + (offset + index) % BANK_SIZE
        }
    }

    fn read(&self, mmsb: u8, offset: usize, length: usize) -> Vec<u8> {
        (0..length).map(|i| self.memory[self.index(mmsb, offset, i)]).collect()
    }

    fn write(&mut self, mmsb: u8, offset: usize, data: &[u8], out: &mut Output) {
        self.writes += 1;
        let base = self.rom_base();
        let mut patch: Option<RomPatch> = None;
        let mut elsewhere: Option<(usize, usize)> = None;
        for (i, &byte) in data.iter().enumerate() {
            let at = self.index(mmsb, offset, i);
            self.memory[at] = byte;
            if !(base..base + ROM_SIZE).contains(&at) {
                let run = elsewhere.get_or_insert((at, 0));
                run.1 += 1;
                continue;
            }
            let rom_offset = at - base;
            match patch.as_mut() {
                Some(run) if run.offset + run.bytes.len() == rom_offset => run.bytes.push(byte),
                _ => {
                    if let Some(done) = patch.take() {
                        out.events.push(Event::Rom(done));
                    }
                    patch = Some(RomPatch { offset: rom_offset, bytes: vec![byte] });
                }
            }
        }
        if let Some(done) = patch {
            out.events.push(Event::Rom(done));
        }
        if let Some((start, length)) = elsewhere {
            out.events.push(Event::Elsewhere { start, length });
        }
    }
}

/// `R`/`W` count byte: bytes, 0 meaning 256.
fn byte_count(count: u8) -> usize {
    if count == 0 { 256 } else { count as usize }
}

/// `ZR`/`ZW` count byte: 256-byte pages, 0 meaning 256 pages (64 KiB).
fn page_count(count: u8) -> usize {
    if count == 0 { 256 } else { count as usize }
}

fn frame_length(buf: &[u8]) -> Frame {
    let need = |length: usize| if buf.len() >= length { Frame::Whole(length) } else { Frame::Partial };
    let Some(&first) = buf.first() else {
        return Frame::Partial;
    };
    let second = buf.get(1).copied();
    match (first, second) {
        (_, None) if b"VSBRWZN".contains(&first) => Frame::Partial,
        (b'V', Some(b'V')) => Frame::Whole(2),
        (b'S', _) => need(3),
        (b'B', Some(b'R' | b'E' | b'S')) => need(4),
        (b'R', _) => need(5),
        (b'W', Some(count)) => need(4 + byte_count(count) + 1),
        (b'Z', Some(b'R')) => need(6),
        (b'Z', Some(b'W')) => match buf.get(2) {
            None => Frame::Partial,
            Some(&count) => need(5 + page_count(count) * PAGE + 1),
        },
        (b'N', Some(b'S')) => need(3),
        (b'N', Some(_)) => need(11),
        _ => Frame::Unknown,
    }
}

#[cfg(test)]
pub mod loopback {
    //! A [`Port`] whose far end is an [`Ostrich`]: the client's frames go
    //! into the device and the device's replies come back, with nothing in
    //! between. Bytes sent at a baud the device is not on are lost, as on a
    //! wire.

    use std::collections::VecDeque;
    use std::io;
    use std::time::Duration;

    use super::{Event, Ostrich, RomPatch};
    use crate::moates::transport::Port;

    pub struct DevicePort {
        pub device: Ostrich,
        pub baud: u32,
        pub patches: Vec<RomPatch>,
        replies: VecDeque<u8>,
    }

    impl DevicePort {
        pub fn new(device: Ostrich) -> DevicePort {
            DevicePort { device, baud: 0, patches: Vec::new(), replies: VecDeque::new() }
        }

        /// Bytes that go straight to the device, as a program other than the
        /// client in this crate might send them. Returns the reply.
        pub fn raw(&mut self, bytes: &[u8]) -> Vec<u8> {
            let out = self.device.feed(bytes);
            self.take_events(out.events);
            out.reply
        }

        fn take_events(&mut self, events: Vec<Event>) {
            for event in events {
                if let Event::Rom(patch) = event {
                    self.patches.push(patch);
                }
            }
        }
    }

    impl Port for DevicePort {
        fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
            if self.baud == self.device.baud() {
                let reply = self.raw(buf);
                self.replies.extend(reply);
            }
            Ok(())
        }

        fn read_exact(&mut self, buf: &mut [u8]) -> io::Result<()> {
            if self.replies.len() < buf.len() {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "the device sent nothing more"));
            }
            for byte in buf.iter_mut() {
                *byte = self.replies.pop_front().unwrap_or_default();
            }
            Ok(())
        }

        fn set_baud(&mut self, baud: u32) -> io::Result<()> {
            self.baud = baud;
            Ok(())
        }

        fn set_timeout(&mut self, _timeout: Duration) -> io::Result<()> {
            Ok(())
        }

        fn discard_input(&mut self) -> io::Result<()> {
            self.replies.clear();
            Ok(())
        }
    }
}
