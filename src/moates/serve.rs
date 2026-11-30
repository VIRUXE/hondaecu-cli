//! The line side of the emulated Ostrich 2.0 that `hondaecu-cli serve` puts
//! in front of the running ECU (`--ostrich`, `--ostrich-tcp`).
//!
//! One thread owns the line (a serial port or a TCP socket) and the
//! [`Ostrich`]; it answers every frame. The ECU runs on another thread
//! (`crate::serve`). A write that lands in the 32 KiB the ECU reads is handed
//! over as a [`RomPatch`] and put into the CPU's ROM image between two
//! instructions, so the next instruction already reads it.

use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use super::device::{Event, Ostrich, RomPatch};
use super::error::{Error, Result};
use super::transport::NATIVE_BAUD;

/// A frame that stops arriving for this long is dropped.
const FRAME_SILENCE: Duration = Duration::from_millis(500);

/// How long one read of the line waits.
const POLL: Duration = Duration::from_millis(2);

/// Patches on their way from the line to the CPU.
#[derive(Default)]
pub struct LiveRom {
    waiting: AtomicBool,
    patches: Mutex<Vec<RomPatch>>,
}

impl LiveRom {
    pub fn push(&self, patch: RomPatch) {
        self.patches.lock().unwrap_or_else(|e| e.into_inner()).push(patch);
        self.waiting.store(true, Ordering::Release);
    }

    /// Cheap enough to ask after every instruction.
    pub fn waiting(&self) -> bool {
        self.waiting.load(Ordering::Acquire)
    }

    /// Put every waiting patch into `rom`. Returns how many bytes changed.
    pub fn apply(&self, rom: &mut [u8]) -> usize {
        let patches = std::mem::take(&mut *self.patches.lock().unwrap_or_else(|e| e.into_inner()));
        self.waiting.store(false, Ordering::Release);
        let mut changed = 0;
        for patch in patches {
            let end = patch.offset + patch.bytes.len();
            for (old, new) in rom[patch.offset..end].iter_mut().zip(&patch.bytes) {
                changed += usize::from(*old != *new);
                *old = *new;
            }
        }
        changed
    }
}

/// The far end of the line.
pub enum Link {
    Serial(Box<dyn serialport::SerialPort>),
    Tcp(TcpStream),
}

impl Link {
    /// `Ok(None)`: nothing yet. `Ok(Some(0))`: the other side went away.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<Option<usize>> {
        let got = match self {
            Link::Serial(port) => match port.read(buf) {
                Ok(0) => return Ok(None),
                other => other,
            },
            Link::Tcp(stream) => stream.read(buf),
        };
        match got {
            Ok(n) => Ok(Some(n)),
            Err(e) if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        match self {
            Link::Serial(port) => {
                port.write_all(bytes)?;
                port.flush()
            }
            Link::Tcp(stream) => {
                stream.write_all(bytes)?;
                stream.flush()
            }
        }
    }

    fn set_baud(&mut self, baud: u32) -> io::Result<()> {
        match self {
            Link::Serial(port) => port.set_baud_rate(baud).map_err(|e| io::Error::other(e.to_string())),
            Link::Tcp(_) => Ok(()),
        }
    }
}

/// Answer frames on `link` until the other side closes it, the line fails,
/// or `quit` is set.
pub fn answer(link: &mut Link, device: &mut Ostrich, live: &LiveRom, quit: &AtomicBool, say: &dyn Fn(String)) -> io::Result<()> {
    let mut buf = [0u8; 8192];
    let mut last_byte = Instant::now();
    while !quit.load(Ordering::Relaxed) {
        let n = match link.read(&mut buf)? {
            None => {
                if last_byte.elapsed() > FRAME_SILENCE && device.drop_partial() {
                    say("dropped a frame that stopped arriving".to_string());
                }
                continue;
            }
            Some(0) => return Ok(()),
            Some(n) => n,
        };
        last_byte = Instant::now();
        let out = device.feed(&buf[..n]);
        if !out.reply.is_empty() {
            link.write_all(&out.reply)?;
        }
        for event in out.events {
            match event {
                Event::Rom(patch) => {
                    say(describe_patch(&patch));
                    live.push(patch);
                }
                Event::Elsewhere { start, length } => {
                    say(format!("memory {start:#07X} ({length} bytes) written, not the ECU's ROM"));
                }
                Event::Baud(baud) => {
                    say(format!("line now at {baud} baud"));
                    link.set_baud(baud)?;
                }
            }
        }
    }
    Ok(())
}

fn describe_patch(patch: &RomPatch) -> String {
    let last = patch.offset + patch.bytes.len() - 1;
    if patch.bytes.len() == 1 {
        format!("ROM {:#06X} = {:02X}", patch.offset, patch.bytes[0])
    } else {
        format!("ROM {:#06X}..{last:#06X} written ({} bytes)", patch.offset, patch.bytes.len())
    }
}

/// `127.0.0.1:N` for a bare port number, else the address as given.
pub fn tcp_address(text: &str) -> String {
    if text.chars().all(|c| c.is_ascii_digit()) { format!("127.0.0.1:{text}") } else { text.to_string() }
}

/// Open the serial port a program reaches the emulated Ostrich on. Returns
/// how to name the line and the line.
pub fn open_serial(name: &str) -> Result<(String, Link)> {
    let port = serialport::new(name, NATIVE_BAUD)
        .data_bits(serialport::DataBits::Eight)
        .parity(serialport::Parity::None)
        .stop_bits(serialport::StopBits::One)
        .timeout(POLL)
        .open()
        .map_err(|e| Error::Serial(format!("{name}: {e}")))?;
    Ok((format!("{name} at {NATIVE_BAUD} 8N1"), Link::Serial(port)))
}

/// Take one program at a time on `listener` and answer its frames, until
/// `quit` is set.
pub fn serve_tcp(listener: &TcpListener, device: &mut Ostrich, live: &LiveRom, quit: &AtomicBool, say: &dyn Fn(String)) -> io::Result<()> {
    listener.set_nonblocking(true)?;
    while !quit.load(Ordering::Relaxed) {
        let (stream, peer) = match listener.accept() {
            Ok(accepted) => accepted,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(20));
                continue;
            }
            Err(e) => return Err(e),
        };
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(POLL))?;
        stream.set_nodelay(true)?;
        say(format!("client connected from {peer}"));
        let mut link = Link::Tcp(stream);
        match answer(&mut link, device, live, quit, say) {
            Ok(()) => say(format!("client {peer} closed the connection")),
            Err(e) => say(format!("client {peer}: {e}")),
        }
    }
    Ok(())
}
