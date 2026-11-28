//! Burn1 and Burn2 chip commands.
//!
//! The first byte is the chip type. `R`, `W`, and `E` follow. A count of 0 means
//! 256 bytes. Banked chips insert the bank byte (address bits 16..23) before the
//! low 16 bits, which go out high byte then low byte. A write checksum covers the
//! header and the payload and is sent after the payload.

use std::thread;
use std::time::Duration;

use clap::ValueEnum;

use crate::emulator::compare_at;
use crate::error::{Error, Result};
use crate::frame::{checksum, with_checksum};
use crate::transport::{self, Port};

/// How long to wait after an erase before reading `O`. Tests pass [`Duration::ZERO`].
pub const ERASE_WAIT: Duration = Duration::from_secs(1);

const BLOCK: usize = 256;

/// Chips this client knows how to name on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Chip {
    /// SST27SF512. 64 KiB. Alias `27sf512`.
    #[value(name = "sst27sf512", alias = "27sf512")]
    Sst27sf512,
    /// AT29C256. 32 KiB. The chip erases a sector as part of programming.
    #[value(name = "at29c256")]
    At29c256,
    /// AM29F040. 512 KiB, eight 64 KiB banks.
    #[value(name = "am29f040")]
    Am29f040,
    /// 2732A. 4 KiB. Read, verify, and blank-check.
    #[value(name = "m2732a")]
    M2732a,
    /// EEC-IV / F3 module through the F2A adapter. Same framing as the AM29F040.
    #[value(name = "eeciv")]
    EecIv,
}

impl Chip {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sst27sf512 => "sst27sf512",
            Self::At29c256 => "at29c256",
            Self::Am29f040 => "am29f040",
            Self::M2732a => "m2732a",
            Self::EecIv => "eeciv",
        }
    }

    pub fn type_byte(self) -> u8 {
        match self {
            Self::Sst27sf512 => b'5',
            Self::At29c256 => b'2',
            Self::Am29f040 => b'4',
            Self::M2732a => b'3',
            Self::EecIv => b'J',
        }
    }

    pub fn size(self) -> usize {
        match self {
            Self::Sst27sf512 => 0x1_0000,
            Self::At29c256 => 0x8000,
            Self::Am29f040 => 0x8_0000,
            Self::M2732a => 0x1000,
            Self::EecIv => 0x8_0000,
        }
    }

    pub fn can_write(self) -> bool {
        !matches!(self, Self::M2732a)
    }

    pub fn can_erase(self) -> bool {
        matches!(self, Self::Sst27sf512 | Self::Am29f040 | Self::EecIv)
    }

    pub fn banked(self) -> bool {
        matches!(self, Self::Am29f040 | Self::EecIv)
    }
}

/// Where a file sits on the chip.
///
/// With no address, the file is placed at the top (`chip_size - file_len`), which
/// is where a 32 KiB Honda bin sits in an SST27SF512. The address and the length
/// have to be multiples of 256.
pub fn image_offset(chip_size: usize, image_len: usize, address: Option<u32>) -> Result<u32> {
    if image_len == 0 {
        return Err(Error::usage("file is empty"));
    }
    if image_len > chip_size {
        return Err(Error::usage(format!(
            "file is {image_len} bytes and the chip is {chip_size} bytes"
        )));
    }
    let offset = match address {
        Some(address) => address,
        None => (chip_size - image_len) as u32,
    };
    if offset as u64 + image_len as u64 > chip_size as u64 {
        return Err(Error::usage("file does not fit at the requested address"));
    }
    if !offset.is_multiple_of(BLOCK as u32) || !image_len.is_multiple_of(BLOCK) {
        return Err(Error::usage(
            "address and file length must be multiples of 256; pass --address if the file should not sit at the top of the chip",
        ));
    }
    Ok(offset)
}

/// Header only. A count byte of 0 means 256. Banked chips insert the bank.
pub fn transfer_header(chip: Chip, op: u8, address: u32, len: usize) -> Result<Vec<u8>> {
    let count = if len == BLOCK {
        0
    } else if (1..BLOCK).contains(&len) {
        len as u8
    } else {
        return Err(Error::usage("a burn block is 1 to 256 bytes"));
    };
    let mut header = vec![chip.type_byte(), op, count];
    if chip.banked() {
        header.push((address >> 16) as u8);
    }
    header.push((address >> 8) as u8);
    header.push((address & 0xff) as u8);
    Ok(header)
}

/// Read command, checksum included.
pub fn read_request(chip: Chip, address: u32, len: usize) -> Result<Vec<u8>> {
    Ok(with_checksum(transfer_header(chip, b'R', address, len)?))
}

/// Write command. The checksum covers the header and `data`.
pub fn write_request(chip: Chip, address: u32, data: &[u8]) -> Result<Vec<u8>> {
    if !chip.can_write() {
        return Err(read_only(chip));
    }
    let mut frame = transfer_header(chip, b'W', address, data.len())?;
    frame.extend_from_slice(data);
    Ok(with_checksum(frame))
}

/// Erase command, checksum included. `bank` is used for the AM29F040 and EEC-IV.
pub fn erase_header(chip: Chip, bank: u8) -> Result<Vec<u8>> {
    if !chip.can_erase() {
        return Err(Error::usage(format!(
            "{} cannot be erased by the burner",
            chip.as_str()
        )));
    }
    let mut frame = vec![chip.type_byte(), b'E'];
    if chip.banked() {
        frame.push(bank);
    }
    Ok(with_checksum(frame))
}

pub fn read_span(port: &mut dyn Port, chip: Chip, address: u32, len: usize) -> Result<Vec<u8>> {
    check_span(chip, address, len)?;
    let mut out = Vec::with_capacity(len);
    let mut done = 0usize;
    while done < len {
        let at = address + done as u32;
        out.extend_from_slice(&read_block(port, chip, at, BLOCK)?);
        done += BLOCK;
    }
    Ok(out)
}

pub fn write_span(port: &mut dyn Port, chip: Chip, address: u32, data: &[u8]) -> Result<()> {
    if !chip.can_write() {
        return Err(read_only(chip));
    }
    check_span(chip, address, data.len())?;
    let mut done = 0usize;
    while done < data.len() {
        let at = address + done as u32;
        let frame = write_request(chip, at, &data[done..done + BLOCK])?;
        transport::write_all(port, &frame)?;
        transport::expect_ok(port)?;
        done += BLOCK;
    }
    Ok(())
}

pub fn erase(port: &mut dyn Port, chip: Chip, wait: Duration) -> Result<()> {
    let banks: Vec<u8> = if chip.banked() {
        (0..8).collect()
    } else {
        vec![0]
    };
    for bank in banks {
        let frame = erase_header(chip, bank)?;
        transport::write_all(port, &frame)?;
        thread::sleep(wait);
        transport::expect_ok(port)?;
    }
    Ok(())
}

pub fn blank(port: &mut dyn Port, chip: Chip) -> Result<()> {
    let mut address = 0u32;
    while (address as usize) < chip.size() {
        let block = read_block(port, chip, address, BLOCK)?;
        if let Some(index) = block.iter().position(|byte| *byte != 0xff) {
            let at = address as usize + index;
            return Err(Error::usage(format!(
                "blank check failed at {at:#x}: device {:#04x}",
                block[index]
            )));
        }
        address += BLOCK as u32;
    }
    Ok(())
}

pub fn verify(port: &mut dyn Port, chip: Chip, address: u32, image: &[u8]) -> Result<()> {
    let got = read_span(port, chip, address, image.len())?;
    compare_at(address, &got, image)
}

/// Erase (when the chip has an erase command), blank-check, program, verify.
///
/// The AT29C256 has no erase command; programming erases as it goes, so this
/// skips the erase and the blank-check. Returns the address the image occupied.
pub fn program(
    port: &mut dyn Port,
    chip: Chip,
    image: &[u8],
    address: Option<u32>,
    wait: Duration,
) -> Result<u32> {
    if !chip.can_write() {
        return Err(read_only(chip));
    }
    let offset = image_offset(chip.size(), image.len(), address)?;
    if chip.can_erase() {
        erase(port, chip, wait)?;
        blank(port, chip)?;
    }
    write_span(port, chip, offset, image)?;
    verify(port, chip, offset, image)?;
    Ok(offset)
}

fn read_only(chip: Chip) -> Error {
    Error::usage(format!("{} is read-only on the burner", chip.as_str()))
}

fn check_span(chip: Chip, address: u32, len: usize) -> Result<()> {
    if len == 0 {
        return Err(Error::usage("length must be greater than 0"));
    }
    if !len.is_multiple_of(BLOCK) || !address.is_multiple_of(BLOCK as u32) {
        return Err(Error::usage("address and length must be multiples of 256"));
    }
    if address as u64 + len as u64 > chip.size() as u64 {
        return Err(Error::usage(format!(
            "address {address:#x} plus length {len:#x} is past the end of {}",
            chip.as_str()
        )));
    }
    Ok(())
}

fn read_block(port: &mut dyn Port, chip: Chip, address: u32, len: usize) -> Result<Vec<u8>> {
    transport::write_all(port, &read_request(chip, address, len)?)?;
    let reply = transport::read_exact(port, len + 1)?;
    let expected = checksum(&reply[..len]);
    if reply[len] != expected {
        return Err(Error::Checksum {
            got: reply[len],
            expected,
        });
    }
    Ok(reply[..len].to_vec())
}
