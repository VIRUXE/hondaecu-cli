//! Serial port and the in-memory port the tests drive.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::time::Duration;

use super::error::{Error, Result, io_to_error};
use super::frame;

/// FTDI USB vendor id. Ostrich, Demon, and Burn1/Burn2 enumerate as this.
pub const FTDI_VID: u16 = 0x0403;

/// Baud the devices use once they have been asked to leave 115200.
pub const NATIVE_BAUD: u32 = 921_600;

/// Baud a cold Ostrich 2.0 or Burner may still be on.
pub const FALLBACK_BAUD: u32 = 115_200;

/// How long `VV` and the speed-up reply may take.
pub const IDENTIFY_TIMEOUT: Duration = Duration::from_millis(400);

/// How long a memory or burn transfer may take.
pub const TRANSFER_TIMEOUT: Duration = Duration::from_secs(2);

/// Byte pipe used by every command.
///
/// The methods stay on `io::Result` so a test double can return `TimedOut`
/// without knowing about [`Error`].
pub trait Port {
    fn write_all(&mut self, buf: &[u8]) -> io::Result<()>;
    fn read_exact(&mut self, buf: &mut [u8]) -> io::Result<()>;
    fn set_baud(&mut self, baud: u32) -> io::Result<()>;
    fn set_timeout(&mut self, timeout: Duration) -> io::Result<()>;
    fn discard_input(&mut self) -> io::Result<()>;
}

pub(crate) fn write_all(port: &mut dyn Port, bytes: &[u8]) -> Result<()> {
    port.write_all(bytes).map_err(io_to_error)
}

pub(crate) fn read_exact(port: &mut dyn Port, len: usize) -> Result<Vec<u8>> {
    let mut buf = vec![0; len];
    port.read_exact(&mut buf).map_err(io_to_error)?;
    Ok(buf)
}

pub(crate) fn expect_ok(port: &mut dyn Port) -> Result<()> {
    let reply = read_exact(port, 1)?;
    if reply[0] == frame::OK {
        Ok(())
    } else {
        Err(Error::NotOk { reply: reply[0] })
    }
}

struct SerialPort {
    inner: Box<dyn serialport::SerialPort>,
}

impl Port for SerialPort {
    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        self.inner.write_all(buf)?;
        self.inner.flush()?;
        Ok(())
    }

    fn read_exact(&mut self, buf: &mut [u8]) -> io::Result<()> {
        self.inner.read_exact(buf)
    }

    fn set_baud(&mut self, baud: u32) -> io::Result<()> {
        self.inner.set_baud_rate(baud).map_err(serial_to_io)
    }

    fn set_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        self.inner.set_timeout(timeout).map_err(serial_to_io)
    }

    fn discard_input(&mut self) -> io::Result<()> {
        self.inner
            .clear(serialport::ClearBuffer::Input)
            .map_err(serial_to_io)
    }
}

fn serial_to_io(error: serialport::Error) -> io::Error {
    let kind = match error.kind() {
        serialport::ErrorKind::Io(kind) => kind,
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, error.to_string())
}

/// Open `name` at 921600 8N1. The caller identifies the device and may drop the baud.
pub fn open_serial(name: &str) -> Result<Box<dyn Port>> {
    let port = serialport::new(name, NATIVE_BAUD)
        .data_bits(serialport::DataBits::Eight)
        .parity(serialport::Parity::None)
        .stop_bits(serialport::StopBits::One)
        .timeout(IDENTIFY_TIMEOUT)
        .open()
        .map_err(|error| Error::Serial(error.to_string()))?;
    Ok(Box::new(SerialPort { inner: port }))
}

/// A device reached over TCP, such as `hondaecu-cli moates serve --tcp`.
/// Baud changes have nothing to change; the bytes are the serial line's.
struct TcpPort {
    stream: std::net::TcpStream,
}

impl Port for TcpPort {
    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        self.stream.write_all(buf)?;
        self.stream.flush()
    }

    fn read_exact(&mut self, buf: &mut [u8]) -> io::Result<()> {
        self.stream.read_exact(buf).map_err(|error| match error.kind() {
            io::ErrorKind::WouldBlock => io::Error::new(io::ErrorKind::TimedOut, error.to_string()),
            _ => error,
        })
    }

    fn set_baud(&mut self, _baud: u32) -> io::Result<()> {
        Ok(())
    }

    fn set_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        self.stream.set_read_timeout(Some(timeout.max(Duration::from_millis(1))))
    }

    fn discard_input(&mut self) -> io::Result<()> {
        self.stream.set_nonblocking(true)?;
        let mut sink = [0u8; 4096];
        let drained = loop {
            match self.stream.read(&mut sink) {
                Ok(0) => break Ok(()),
                Ok(_) => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break Ok(()),
                Err(error) => break Err(error),
            }
        };
        self.stream.set_nonblocking(false)?;
        drained
    }
}

/// Connect to `address` (`host:port`, or a bare port on this computer).
pub fn open_tcp(address: &str) -> Result<Box<dyn Port>> {
    let address = super::serve::tcp_address(address);
    let stream = std::net::TcpStream::connect(&address)
        .map_err(|error| Error::usage(format!("cannot connect to {address}: {error}")))?;
    stream.set_nodelay(true).map_err(io_to_error)?;
    stream.set_read_timeout(Some(IDENTIFY_TIMEOUT)).map_err(io_to_error)?;
    Ok(Box::new(TcpPort { stream }))
}

/// One FTDI serial device, as `list` prints it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedPort {
    pub name: String,
    pub detail: String,
}

/// FTDI devices currently enumerated. Does not open them.
pub fn ftdi_ports() -> Result<Vec<ListedPort>> {
    let ports = serialport::available_ports().map_err(|error| Error::Serial(error.to_string()))?;
    let mut found = Vec::new();
    for port in ports {
        let serialport::SerialPortType::UsbPort(info) = &port.port_type else {
            continue;
        };
        if info.vid != FTDI_VID {
            continue;
        }
        found.push(ListedPort {
            name: port.port_name,
            detail: describe_usb(info),
        });
    }
    found.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(found)
}

fn describe_usb(info: &serialport::UsbPortInfo) -> String {
    let mut detail = format!("FTDI {:04x}:{:04x}", info.vid, info.pid);
    if let Some(product) = info.product.as_deref() {
        detail.push(' ');
        detail.push_str(product);
    }
    if let Some(serial) = info.serial_number.as_deref() {
        detail.push(' ');
        detail.push_str(serial);
    }
    detail
}

/// Port that records writes and returns queued reads. Baud and timeout are stored.
#[derive(Debug)]
pub struct MemoryPort {
    pub log: Vec<Vec<u8>>,
    pub bauds: Vec<u32>,
    pub baud: u32,
    pub timeout: Duration,
    reads: VecDeque<io::Result<Vec<u8>>>,
}

impl MemoryPort {
    pub fn new() -> Self {
        Self {
            log: Vec::new(),
            bauds: Vec::new(),
            baud: 0,
            timeout: Duration::ZERO,
            reads: VecDeque::new(),
        }
    }

    pub fn push_read(&mut self, bytes: impl Into<Vec<u8>>) {
        self.reads.push_back(Ok(bytes.into()));
    }

    pub fn push_timeout(&mut self) {
        self.reads
            .push_back(Err(io::Error::new(io::ErrorKind::TimedOut, "timed out")));
    }
}

impl Default for MemoryPort {
    fn default() -> Self {
        Self::new()
    }
}

impl Port for MemoryPort {
    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        self.log.push(buf.to_vec());
        Ok(())
    }

    fn read_exact(&mut self, buf: &mut [u8]) -> io::Result<()> {
        let next = self
            .reads
            .pop_front()
            .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "no queued read"))?;
        let data = next?;
        if data.len() != buf.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("queued {} bytes, read asked for {}", data.len(), buf.len()),
            ));
        }
        buf.copy_from_slice(&data);
        Ok(())
    }

    fn set_baud(&mut self, baud: u32) -> io::Result<()> {
        self.baud = baud;
        self.bauds.push(baud);
        Ok(())
    }

    fn set_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        self.timeout = timeout;
        Ok(())
    }

    fn discard_input(&mut self) -> io::Result<()> {
        Ok(())
    }
}
