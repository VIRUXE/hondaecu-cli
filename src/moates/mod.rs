//! Protocol and session types for Moates Burn1, Burn2, Ostrich, and Demon.

#![forbid(unsafe_code)]

pub mod burner;
pub mod demon;
pub mod emulator;
pub mod error;
pub mod frame;
pub mod identify;
pub mod transport;
pub mod vendor;

pub use error::{Error, Result};
