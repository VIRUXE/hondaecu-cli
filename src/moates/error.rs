use std::io;

/// A failure talking to a device, or a command the device should not run.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("serial port: {0}")]
    Serial(String),
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("timed out waiting for the device")]
    Timeout,
    #[error("device rejected the command (reply {reply:#04x})")]
    NotOk { reply: u8 },
    #[error("checksum mismatch: device {got:#04x}, computed {expected:#04x}")]
    Checksum { got: u8, expected: u8 },
    #[error("{0}")]
    Usage(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn usage(message: impl Into<String>) -> Self {
        Self::Usage(message.into())
    }
}

pub(crate) fn io_to_error(error: io::Error) -> Error {
    if error.kind() == io::ErrorKind::TimedOut {
        Error::Timeout
    } else {
        Error::Io(error)
    }
}
