//! `VV` identity and the 115200 → 921600 speed-up.

use super::error::{Error, Result, io_to_error};
use super::frame::{self, with_checksum};
use super::transport::{self, FALLBACK_BAUD, IDENTIFY_TIMEOUT, NATIVE_BAUD, Port};

/// Which command set a `VV` reply selects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    /// Burn1 and Burn2. Both answer hardware byte `0x05`.
    Burn,
    /// Ostrich 1.0. Id byte `'O'` and major 10.
    Ostrich1,
    /// Ostrich 2.0. Id byte `'O'` and major 20.
    Ostrich2,
    /// Id byte `'O'` with a major this client does not name.
    Ostrich,
    /// Original Demon and Demon II. Both answer `'D'`. Major 11 is the older Demon reply.
    Demon,
    /// Three bytes came back and matched none of the families above.
    Unknown,
}

impl Family {
    pub fn label(self) -> &'static str {
        match self {
            Self::Burn => "Burn1/Burn2",
            Self::Ostrich1 => "Ostrich 1.0",
            Self::Ostrich2 => "Ostrich 2.0",
            Self::Ostrich => "Ostrich",
            Self::Demon => "Demon",
            Self::Unknown => "unknown",
        }
    }

    pub fn is_emulator(self) -> bool {
        matches!(
            self,
            Self::Ostrich1 | Self::Ostrich2 | Self::Ostrich | Self::Demon
        )
    }

    pub fn is_demon(self) -> bool {
        matches!(self, Self::Demon)
    }

    pub fn is_burn(self) -> bool {
        matches!(self, Self::Burn)
    }

    /// Ostrich and Demon accept `NS` / `N`. Burn1/Burn2 do not.
    pub fn allows_vendor(self) -> bool {
        self.is_emulator()
    }
}

/// Three bytes from `VV`, plus the family those bytes select.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Identity {
    pub raw: [u8; 3],
    pub family: Family,
}

impl Identity {
    pub fn from_raw(raw: [u8; 3]) -> Self {
        Self {
            family: classify(raw),
            raw,
        }
    }

    /// `{major}.{minor:02}.{id}`. The id is the character when it is printable.
    pub fn version_label(self) -> String {
        let [major, minor, id] = self.raw;
        let id_text = if id.is_ascii_graphic() {
            (id as char).to_string()
        } else {
            format!("{id:02x}")
        };
        format!("{major}.{minor:02}.{id_text}")
    }
}

/// Classify a `VV` reply. `'O'` and `'D'` win over the Burn hardware byte `0x05`.
pub fn classify(raw: [u8; 3]) -> Family {
    let [major, _, id] = raw;
    if id == b'O' {
        return match major {
            10 => Family::Ostrich1,
            20 => Family::Ostrich2,
            _ => Family::Ostrich,
        };
    }
    if id == b'D' || major == 11 {
        return Family::Demon;
    }
    if major == 0x05 {
        return Family::Burn;
    }
    Family::Unknown
}

/// Speed-up frame. Code 0 is `S 00 S`. Code 7 is the 115200 frame `S 07` plus its sum.
pub fn speed_frame(code: u8) -> Vec<u8> {
    with_checksum(vec![b'S', code])
}

/// Ask who is attached.
///
/// Sends `VV` at 921600. On timeout, drops to 115200, tries speed-up code 0 and then
/// code 7, and on `O` returns to 921600 for a second `VV`. The caller sets the
/// transfer timeout after this returns.
pub fn identify(port: &mut dyn Port) -> Result<(Identity, u32)> {
    if let Some(identity) = try_vv(port, NATIVE_BAUD)? {
        return Ok((identity, NATIVE_BAUD));
    }

    port.set_baud(FALLBACK_BAUD).map_err(io_to_error)?;
    port.set_timeout(IDENTIFY_TIMEOUT).map_err(io_to_error)?;
    for code in [0u8, 7] {
        port.discard_input().map_err(io_to_error)?;
        transport::write_all(port, &speed_frame(code))?;
        let mut reply = [0u8; 1];
        match port.read_exact(&mut reply) {
            Ok(()) if reply[0] == frame::OK => {
                if let Some(identity) = try_vv(port, NATIVE_BAUD)? {
                    return Ok((identity, NATIVE_BAUD));
                }
                return Err(did_not_answer());
            }
            Ok(()) => continue,
            Err(error) if error.kind() == std::io::ErrorKind::TimedOut => continue,
            Err(error) => return Err(io_to_error(error)),
        }
    }
    Err(did_not_answer())
}

fn did_not_answer() -> Error {
    Error::usage("device did not answer VV at 921600 or 115200")
}

fn try_vv(port: &mut dyn Port, baud: u32) -> Result<Option<Identity>> {
    port.set_baud(baud).map_err(io_to_error)?;
    port.set_timeout(IDENTIFY_TIMEOUT).map_err(io_to_error)?;
    port.discard_input().map_err(io_to_error)?;
    transport::write_all(port, b"VV")?;
    let mut raw = [0u8; 3];
    match port.read_exact(&mut raw) {
        Ok(()) => Ok(Some(Identity::from_raw(raw))),
        Err(error) if error.kind() == std::io::ErrorKind::TimedOut => Ok(None),
        Err(error) => Err(io_to_error(error)),
    }
}
