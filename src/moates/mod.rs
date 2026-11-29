//! Protocol and session types for Moates Burn1, Burn2, Ostrich, and Demon,
//! and the `hondaecu-cli moates` command that drives them.

#![forbid(unsafe_code)]

pub mod burner;
pub mod cli;
pub mod demon;
pub mod device;
#[cfg(test)]
mod device_tests;
pub mod emulator;
pub mod error;
pub mod frame;
pub mod identify;
pub mod serve;
#[cfg(test)]
mod tests;
pub mod transport;
pub mod vendor;

pub use error::{Error, Result};
