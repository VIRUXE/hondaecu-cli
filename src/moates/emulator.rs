//! Ostrich and Demon memory and bank commands.
//!
//! Ostrich 1.0, Ostrich 2.0, and both Demons share this framing. Pages are 256
//! bytes. One frame carries at most 16 pages (4096 bytes).

use super::error::{Error, Result};
use super::frame::{checksum, with_checksum};
use super::transport::{self, Port};

/// Emulation memory, in bytes. 4 Mbit.
pub const SIZE: usize = 0x8_0000;

/// Smallest transfer. Address and length are multiples of this.
pub const PAGE: usize = 0x100;

/// Largest transfer in one `ZR` or `ZW` frame.
pub const CHUNK: usize = 0x1000;

/// Highest bank. 0 is the 28-pin socket view. 8 is the full 4 Mbit image.
pub const MAX_BANK: u8 = 8;

/// I/O bank, live emulation bank, and the emulation bank restored at power-on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Banks {
    pub io: u8,
    pub emulation: u8,
    pub saved: u8,
}

pub fn check_span(address: u32, len: usize) -> Result<()> {
    if len == 0 {
        return Err(Error::usage("length must be greater than 0"));
    }
    if !address.is_multiple_of(PAGE as u32) || !len.is_multiple_of(PAGE) {
        return Err(Error::usage("address and length must be multiples of 256"));
    }
    if address as u64 + len as u64 > SIZE as u64 {
        return Err(Error::usage(
            "address plus length is past the end of the 512 KiB emulator",
        ));
    }
    Ok(())
}

pub fn check_bank(bank: u8) -> Result<()> {
    if bank > MAX_BANK {
        Err(Error::usage("bank must be 0 through 8"))
    } else {
        Ok(())
    }
}

fn header(op: u8, address: u32, len: usize) -> Vec<u8> {
    vec![
        b'Z',
        op,
        (len >> 8) as u8,
        ((address >> 16) & 0x07) as u8,
        (address >> 8) as u8,
    ]
}

/// `ZR` request, including its checksum. `len` is one page through one chunk.
pub fn read_frame(address: u32, len: usize) -> Result<Vec<u8>> {
    check_chunk(address, len)?;
    Ok(with_checksum(header(b'R', address, len)))
}

/// `ZW` request. The checksum covers the header and the payload. The device answers `O`.
pub fn write_frame(address: u32, data: &[u8]) -> Result<Vec<u8>> {
    check_chunk(address, data.len())?;
    let mut message = header(b'W', address, data.len());
    message.extend_from_slice(data);
    Ok(with_checksum(message))
}

fn check_chunk(address: u32, len: usize) -> Result<()> {
    check_span(address, len)?;
    if len > CHUNK {
        return Err(Error::usage("an emulator frame is at most 4096 bytes"));
    }
    Ok(())
}

pub fn read(port: &mut dyn Port, address: u32, len: usize) -> Result<Vec<u8>> {
    check_span(address, len)?;
    let mut out = Vec::with_capacity(len);
    let mut done = 0;
    while done < len {
        let chunk = (len - done).min(CHUNK);
        let at = address + done as u32;
        transport::write_all(port, &read_frame(at, chunk)?)?;
        let reply = transport::read_exact(port, chunk + 1)?;
        let expected = checksum(&reply[..chunk]);
        if reply[chunk] != expected {
            return Err(Error::Checksum {
                got: reply[chunk],
                expected,
            });
        }
        out.extend_from_slice(&reply[..chunk]);
        done += chunk;
    }
    Ok(out)
}

pub fn write(port: &mut dyn Port, address: u32, data: &[u8]) -> Result<()> {
    check_span(address, data.len())?;
    let mut done = 0;
    while done < data.len() {
        let chunk = (data.len() - done).min(CHUNK);
        let at = address + done as u32;
        transport::write_all(port, &write_frame(at, &data[done..done + chunk])?)?;
        transport::expect_ok(port)?;
        done += chunk;
    }
    Ok(())
}

pub fn verify(port: &mut dyn Port, address: u32, image: &[u8]) -> Result<()> {
    let got = read(port, address, image.len())?;
    compare_at(address, &got, image)
}

pub(crate) fn compare_at(address: u32, device: &[u8], file: &[u8]) -> Result<()> {
    for (index, (got, expected)) in device.iter().zip(file).enumerate() {
        if got != expected {
            let at = address as usize + index;
            return Err(Error::usage(format!(
                "mismatch at {at:#x}: device {got:#04x}, file {expected:#04x}"
            )));
        }
    }
    Ok(())
}

pub fn io_set_frame(bank: u8) -> Vec<u8> {
    with_checksum(vec![b'B', b'R', bank])
}

pub fn io_get_frame() -> Vec<u8> {
    with_checksum(b"BRR".to_vec())
}

pub fn emulation_set_frame(bank: u8) -> Vec<u8> {
    with_checksum(vec![b'B', b'E', bank])
}

pub fn emulation_get_frame() -> Vec<u8> {
    with_checksum(b"BER".to_vec())
}

pub fn saved_set_frame(bank: u8) -> Vec<u8> {
    with_checksum(vec![b'B', b'S', bank])
}

pub fn saved_get_frame() -> Vec<u8> {
    with_checksum(b"BES".to_vec())
}

/// Set the I/O bank, the live emulation bank, and the saved emulation bank.
pub fn set_banks(port: &mut dyn Port, bank: u8) -> Result<()> {
    check_bank(bank)?;
    for frame in [
        io_set_frame(bank),
        emulation_set_frame(bank),
        saved_set_frame(bank),
    ] {
        transport::write_all(port, &frame)?;
        transport::expect_ok(port)?;
    }
    Ok(())
}

pub fn get_banks(port: &mut dyn Port) -> Result<Banks> {
    Ok(Banks {
        io: read_bank(port, &io_get_frame())?,
        emulation: read_bank(port, &emulation_get_frame())?,
        saved: read_bank(port, &saved_get_frame())?,
    })
}

fn read_bank(port: &mut dyn Port, frame: &[u8]) -> Result<u8> {
    transport::write_all(port, frame)?;
    let reply = transport::read_exact(port, 1)?;
    Ok(reply[0])
}
