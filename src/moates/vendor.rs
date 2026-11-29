//! Ostrich and Demon vendor id.
//!
//! `NS` reads a vendor byte and eight serial bytes. `N` writes a vendor byte and
//! those same eight serial bytes back. Vendor 0 is none. Vendor 1 is eCtune.
//! A Demon treats a non-zero vendor write as a wipe of the emulation image, so
//! that write is refused until the caller passes the confirm flag. The refusal
//! happens before any `NS` or `N` frame is built.
//!
//! Writing a fresh serial (`Nn`) is intentionally absent.

use super::error::{Error, Result};
use super::frame::{checksum, with_checksum};
use super::identify::Family;
use super::transport::{self, Port};

pub const VENDOR_NONE: u8 = 0;
pub const VENDOR_ECTUNE: u8 = 1;

const WIPE: &str = "setting this vendor on a Demon wipes the emulation image; pass --confirm-wipe";

/// Vendor byte plus the eight serial bytes the device reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VendorRecord {
    pub id: u8,
    pub serial: [u8; 8],
}

impl VendorRecord {
    pub fn label(self) -> String {
        match self.id {
            VENDOR_NONE => "0 (none)".to_string(),
            VENDOR_ECTUNE => "1 (ectune)".to_string(),
            other => other.to_string(),
        }
    }

    pub fn serial_hex(self) -> String {
        self.serial
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// `N S` plus the checksum `0xA1`.
pub fn read_frame() -> Vec<u8> {
    with_checksum(b"NS".to_vec())
}

/// `N`, vendor, eight serial bytes, checksum.
///
/// A Demon and a non-zero vendor returns [`Err`] and no frame unless `confirm_wipe` is set.
pub fn set_request(
    family: Family,
    vendor: u8,
    serial: [u8; 8],
    confirm_wipe: bool,
) -> Result<Vec<u8>> {
    ensure_allowed(family, vendor, confirm_wipe)?;
    let mut frame = vec![b'N', vendor];
    frame.extend_from_slice(&serial);
    Ok(with_checksum(frame))
}

pub fn read_vendor(port: &mut dyn Port) -> Result<VendorRecord> {
    transport::write_all(port, &read_frame())?;
    let reply = transport::read_exact(port, 10)?;
    parse_reply(&reply)
}

/// Read the current serial, then write `vendor` with that serial.
///
/// On a Demon, a non-zero vendor returns before the read and before the write.
pub fn write_vendor(
    port: &mut dyn Port,
    family: Family,
    vendor: u8,
    confirm_wipe: bool,
) -> Result<VendorRecord> {
    ensure_allowed(family, vendor, confirm_wipe)?;
    let current = read_vendor(port)?;
    let frame = set_request(family, vendor, current.serial, confirm_wipe)?;
    transport::write_all(port, &frame)?;
    transport::expect_ok(port)?;
    Ok(current)
}

pub fn parse_reply(buf: &[u8]) -> Result<VendorRecord> {
    if buf.len() != 10 {
        return Err(Error::usage("vendor reply must be 10 bytes"));
    }
    let expected = checksum(&buf[..9]);
    if buf[9] != expected {
        return Err(Error::Checksum {
            got: buf[9],
            expected,
        });
    }
    let mut serial = [0u8; 8];
    serial.copy_from_slice(&buf[1..9]);
    Ok(VendorRecord { id: buf[0], serial })
}

fn ensure_allowed(family: Family, vendor: u8, confirm_wipe: bool) -> Result<()> {
    if family.is_demon() && vendor != VENDOR_NONE && !confirm_wipe {
        return Err(Error::usage(WIPE));
    }
    if !family.allows_vendor() {
        return Err(Error::usage("vendor commands need an Ostrich or a Demon"));
    }
    Ok(())
}
