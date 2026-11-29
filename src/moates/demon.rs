//! Demon onboard logger.
//!
//! `DR` plus a setup payload and a checksum arms the logger. The device answers
//! `O`. Each later `d` returns one raw packet and no checksum. Honda channel
//! decoding is left to the caller; this module prints nothing.

use super::error::{Error, Result};
use super::frame::with_checksum;
use super::transport::{self, Port};

/// ADC mask used when the caller does not pass a setup payload.
pub const DEFAULT_ADC_MASK: u8 = 0x0f;

/// Baud divisor from the Moates logger example (38400).
pub const BAUD_DIVISOR_38400: u8 = 0x17;

/// ADC-only setup. Element count 0 asks for the ADC channels and no element table.
///
/// Bytes after `DR`: mask, baud divisor, `0x00`, `0x05`, element count.
pub fn adc_setup(mask: u8) -> Vec<u8> {
    with_checksum(vec![b'D', b'R', mask, BAUD_DIVISOR_38400, 0x00, 0x05, 0x00])
}

/// Build a `DR` frame. `payload` is everything after `DR` and before the checksum.
pub fn setup_from_hex(text: &str) -> Result<Vec<u8>> {
    let payload = parse_hex(text)?;
    let mut frame = vec![b'D', b'R'];
    frame.extend(payload);
    Ok(with_checksum(frame))
}

pub fn parse_hex(text: &str) -> Result<Vec<u8>> {
    let cleaned: String = text
        .chars()
        .filter(|ch| !ch.is_whitespace() && *ch != ',')
        .collect();
    let cleaned = cleaned.replace("0x", "").replace("0X", "");
    if cleaned.is_empty() || !cleaned.len().is_multiple_of(2) {
        return Err(Error::usage("setup hex needs an even number of digits"));
    }
    if !cleaned.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return Err(Error::usage("setup hex has a non-hex digit"));
    }
    let mut out = Vec::with_capacity(cleaned.len() / 2);
    let bytes = cleaned.as_bytes();
    for pair in bytes.chunks(2) {
        let text = std::str::from_utf8(pair).expect("hex digits are ascii");
        let byte = u8::from_str_radix(text, 16).expect("digits were checked");
        out.push(byte);
    }
    Ok(out)
}

/// Send a setup frame and require `O`.
pub fn start_log(port: &mut dyn Port, setup: &[u8]) -> Result<()> {
    transport::write_all(port, setup)?;
    transport::expect_ok(port)
}

/// Request one packet. `length` is required because an ADC-only reply size is not fixed here.
pub fn log_once(port: &mut dyn Port, length: usize) -> Result<Vec<u8>> {
    if length == 0 {
        return Err(Error::usage("packet length must be at least 1"));
    }
    transport::write_all(port, b"d")?;
    transport::read_exact(port, length)
}
