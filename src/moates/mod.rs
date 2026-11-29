//! Protocol and session types for Moates Burn1, Burn2, Ostrich, and Demon,
//! and the `hondaecu-cli moates` command that drives them.

#![forbid(unsafe_code)]

pub mod burner;
pub mod cli;
pub mod demon;
pub mod emulator;
pub mod error;
pub mod frame;
pub mod identify;
#[cfg(test)]
mod tests;
pub mod transport;
pub mod vendor;

pub use error::{Error, Result};
