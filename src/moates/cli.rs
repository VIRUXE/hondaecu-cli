//! `hondaecu-cli moates`: command-line control for a Moates Burn1, Burn2,
//! Ostrich, or Demon.

use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use clap::{Parser, Subcommand};

use super::burner::{self, Chip, ERASE_WAIT};
use super::demon::{self, DEFAULT_ADC_MASK};
use super::emulator::{self, Banks};
use super::error::{Error, Result};
use super::identify::{self, Identity};
use super::serve;
use super::transport::{self, Port, TRANSFER_TIMEOUT};
use super::vendor::{self, VendorRecord};

#[derive(Debug, Parser)]
#[command(
    name = "moates",
    bin_name = "hondaecu-cli moates",
    about = "Talk to a Moates Burner, Ostrich, or Demon",
    arg_required_else_help = true
)]
struct Cli {
    /// Serial port. When omitted, the only FTDI device (USB VID 0403) is used.
    #[arg(long, global = true)]
    port: Option<String>,

    /// TCP address instead of a serial port: `host:port`, or a port number on
    /// this computer. `serve` listens there; every other command connects.
    #[arg(long, global = true, conflicts_with = "port")]
    tcp: Option<String>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// List FTDI serial ports (USB VID 0403) without opening them.
    List,
    /// Read the three VV identity bytes and print the device family.
    Id,
    /// Read Ostrich or Demon emulation memory into a file.
    Read {
        /// File that receives the bytes.
        #[arg(short, long)]
        output: PathBuf,
        /// First address. Decimal, or hex with an 0x prefix. Defaults to 0.
        #[arg(long, value_parser = parse_number)]
        start: Option<u32>,
        /// Number of bytes. Defaults to the rest of the 512 KiB image.
        #[arg(long, value_parser = parse_number)]
        length: Option<u32>,
    },
    /// Write a file into Ostrich or Demon emulation memory, starting at --address.
    Write {
        /// File to write. The length must be a multiple of 256.
        #[arg(short, long)]
        input: PathBuf,
        /// First address. Defaults to 0. Decimal, or hex with an 0x prefix.
        #[arg(long, value_parser = parse_number)]
        address: Option<u32>,
    },
    /// Compare a file with Ostrich or Demon emulation memory.
    Verify {
        /// File to compare.
        #[arg(short, long)]
        input: PathBuf,
        /// First address. Defaults to 0.
        #[arg(long, value_parser = parse_number)]
        address: Option<u32>,
    },
    /// Read or set the I/O bank, the emulation bank, and the saved emulation bank.
    Bank {
        #[command(subcommand)]
        command: BankCommand,
    },
    /// Read, program, verify, erase, or blank-check a chip in a Burn1 or Burn2.
    Burn {
        #[command(subcommand)]
        command: BurnCommand,
    },
    /// Demon onboard logger. Packets are printed as raw hex.
    Demon {
        #[command(subcommand)]
        command: DemonCommand,
    },
    /// Print the vendor id and serial. `vendor set` changes the vendor id.
    Vendor {
        #[command(subcommand)]
        action: Option<VendorCommand>,
    },
    /// Be an Ostrich 2.0 with the emulated ECU running a ROM behind it.
    ///
    /// A tuning program on the other end of --port (one side of a virtual COM
    /// pair) or --tcp reads and writes the ROM while the ECU runs; a write
    /// takes effect at the next instruction. Type q and Enter to stop.
    Serve {
        /// The ROM the ECU starts with. It sits at 0x8000..0xFFFF of bank 0.
        rom: PathBuf,
        /// The drive to run, as for `record`; its last leg is then held. Default: key on, crank, idle.
        #[arg(long)]
        drive: Option<PathBuf>,
        /// Car preset or file, as for `check`.
        #[arg(long)]
        car: Option<String>,
        /// key=value, as for `check`. May be repeated.
        #[arg(long = "set", value_name = "KEY=VALUE")]
        sets: Vec<String>,
        /// p28 or p30, as for `check`.
        #[arg(long)]
        ecu: Option<String>,
        /// manual or automatic, as for `check`.
        #[arg(long)]
        board_gearbox: Option<String>,
        /// On stopping, write the 32 KiB the ECU was running to this file.
        #[arg(long)]
        save: Option<PathBuf>,
        /// Stop after this many seconds.
        #[arg(long)]
        seconds: Option<f64>,
    },
}

#[derive(Debug, Subcommand)]
enum BankCommand {
    /// Print the I/O bank, the emulation bank, and the saved emulation bank.
    Get,
    /// Set all three banks. 0 is the 28-pin view. 8 is the full 4 Mbit image.
    Set {
        /// Bank number, 0 through 8.
        #[arg(value_parser = parse_bank)]
        bank: u8,
    },
}

#[derive(Debug, Subcommand)]
enum BurnCommand {
    /// Read a chip into a file. Defaults to the whole chip.
    Read {
        /// Chip in the burner socket.
        #[arg(long, value_enum)]
        chip: Chip,
        /// File that receives the bytes.
        #[arg(short, long)]
        output: PathBuf,
        /// First address. Decimal, or hex with an 0x prefix. Defaults to 0.
        #[arg(long, value_parser = parse_number)]
        start: Option<u32>,
        /// Number of bytes. Defaults to the rest of the chip.
        #[arg(long, value_parser = parse_number)]
        length: Option<u32>,
    },
    /// Program a file. A short file sits at the top of the chip unless --address is set.
    ///
    /// Erasable chips are erased and blank-checked first. The AT29C256 erases itself
    /// while programming. The 2732A is refused.
    Write {
        /// Chip in the burner socket.
        #[arg(long, value_enum)]
        chip: Chip,
        /// File to program. The length must be a multiple of 256.
        #[arg(short, long)]
        input: PathBuf,
        /// Where the file starts. Defaults to the top of the chip.
        #[arg(long, value_parser = parse_number)]
        address: Option<u32>,
    },
    /// Compare a file with the chip. Placement matches `burn write`.
    Verify {
        /// Chip in the burner socket.
        #[arg(long, value_enum)]
        chip: Chip,
        /// File to compare.
        #[arg(short, long)]
        input: PathBuf,
        /// Where the file starts. Defaults to the top of the chip.
        #[arg(long, value_parser = parse_number)]
        address: Option<u32>,
    },
    /// Erase a chip. The AT29C256 and the 2732A have no erase command.
    Erase {
        /// Chip in the burner socket.
        #[arg(long, value_enum)]
        chip: Chip,
    },
    /// Read the chip and require every byte to be 0xFF.
    Blank {
        /// Chip in the burner socket.
        #[arg(long, value_enum)]
        chip: Chip,
    },
}

#[derive(Debug, Subcommand)]
enum DemonCommand {
    /// Print logger packets until Ctrl-C.
    ///
    /// --length is required: an ADC-only packet has no length in the setup frame.
    Log {
        /// Packets per second.
        #[arg(long, default_value_t = 10, value_parser = parse_rate)]
        rate: u32,
        /// Bytes to read after each `d`.
        #[arg(long, value_parser = parse_packet_len)]
        length: usize,
        /// Hex bytes placed after `DR` and before the checksum. Defaults to an ADC-only setup.
        #[arg(long)]
        setup: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum VendorCommand {
    /// Set the vendor id. The eight serial bytes stay as they are.
    ///
    /// `none` sends 0. `ectune` sends 1. `--id` sends any other byte.
    /// On a Demon, any vendor other than 0 wipes the emulation image and needs --confirm-wipe.
    /// After a successful set, unplug the device, count to three, and plug it back in.
    Set {
        /// `none` or `ectune`.
        target: Option<String>,
        /// Vendor byte, decimal or 0xNN.
        #[arg(long, value_parser = parse_vendor_id)]
        id: Option<u8>,
        /// Allow a non-zero vendor write on a Demon. That write wipes the emulation image.
        #[arg(long)]
        confirm_wipe: bool,
    },
}

/// Run `hondaecu-cli moates ...`. `args[0]` is the word `moates`.
///
/// Returns the exit status: 0 on success, 1 when the device or a file
/// fails. A bad command line prints clap's message and exits with 2, and
/// `--help` prints the help and exits with 0, as clap does.
pub fn run_from(args: &[String]) -> i32 {
    match run(Cli::parse_from(args)) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("error: {error}");
            1
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    let open = |port: Option<&str>| match cli.tcp.as_deref() {
        Some(address) => Ok((address.to_string(), transport::open_tcp(address)?)),
        None => open_named(port),
    };
    match cli.command {
        Command::List => list_ports(),
        Command::Id => {
            let (name, mut port) = open(cli.port.as_deref())?;
            let (identity, baud) = connect(&mut *port)?;
            print_identity(&name, &identity, baud);
            Ok(())
        }
        Command::Read {
            output,
            start,
            length,
        } => {
            let (_name, mut port) = open(cli.port.as_deref())?;
            let (identity, _) = connect(&mut *port)?;
            require_emulator(&identity)?;
            let start = start.unwrap_or(0);
            let length = span_length(start, length, emulator::SIZE)?;
            let data = emulator::read(&mut *port, start, length)?;
            write_file(&output, &data)?;
            println!("read {} bytes into {}", data.len(), output.display());
            Ok(())
        }
        Command::Write { input, address } => {
            let (_name, mut port) = open(cli.port.as_deref())?;
            let (identity, _) = connect(&mut *port)?;
            require_emulator(&identity)?;
            let data = read_file(&input)?;
            let address = address.unwrap_or(0);
            emulator::write(&mut *port, address, &data)?;
            println!("wrote {} bytes at {address:#x}", data.len());
            Ok(())
        }
        Command::Verify { input, address } => {
            let (_name, mut port) = open(cli.port.as_deref())?;
            let (identity, _) = connect(&mut *port)?;
            require_emulator(&identity)?;
            let data = read_file(&input)?;
            let address = address.unwrap_or(0);
            emulator::verify(&mut *port, address, &data)?;
            println!("verified {} bytes at {address:#x}", data.len());
            Ok(())
        }
        Command::Bank { command } => {
            let (_name, mut port) = open(cli.port.as_deref())?;
            let (identity, _) = connect(&mut *port)?;
            require_emulator(&identity)?;
            match command {
                BankCommand::Get => {
                    print_banks(emulator::get_banks(&mut *port)?);
                    Ok(())
                }
                BankCommand::Set { bank } => {
                    emulator::set_banks(&mut *port, bank)?;
                    println!("bank {bank} set for i/o, emulation, and saved emulation");
                    Ok(())
                }
            }
        }
        Command::Burn { command } => {
            let (_name, port) = open(cli.port.as_deref())?;
            run_burn(port, command)
        }
        Command::Serve {
            rom,
            drive,
            car,
            sets,
            ecu,
            board_gearbox,
            save,
            seconds,
        } => {
            let mut pairs = Vec::new();
            if let Some(ecu) = ecu {
                pairs.push(("ecu".to_string(), ecu));
            }
            if let Some(gearbox) = board_gearbox {
                pairs.push(("board_gearbox".to_string(), gearbox));
            }
            for setting in sets {
                let (key, value) = setting
                    .split_once('=')
                    .ok_or_else(|| Error::usage(format!("--set needs key=value, got \"{setting}\"")))?;
                pairs.push((key.to_string(), value.to_string()));
            }
            serve::run(serve::Options {
                rom: &rom,
                port: cli.port.as_deref(),
                tcp: cli.tcp.as_deref(),
                drive: drive.as_deref(),
                car,
                sets: pairs,
                save: save.as_deref(),
                seconds,
            })
        }
        Command::Demon { command } => {
            let DemonCommand::Log {
                rate,
                length,
                setup,
            } = command;
            let setup = match setup {
                Some(text) => demon::setup_from_hex(&text)?,
                None => demon::adc_setup(DEFAULT_ADC_MASK),
            };
            let (_name, mut port) = open(cli.port.as_deref())?;
            let (identity, _) = connect(&mut *port)?;
            require_family(
                &identity,
                identity.family.is_demon(),
                "onboard logging needs a Demon",
            )?;
            demon::start_log(&mut *port, &setup)?;
            println!("logging {length} byte packets at {rate} Hz");
            let pause = Duration::from_secs(1) / rate;
            loop {
                let packet = demon::log_once(&mut *port, length)?;
                println!("{}", format_raw(&packet));
                thread::sleep(pause);
            }
        }
        Command::Vendor { action } => {
            let (_name, mut port) = open(cli.port.as_deref())?;
            let (identity, _) = connect(&mut *port)?;
            require_family(
                &identity,
                identity.family.allows_vendor(),
                "vendor commands need an Ostrich or a Demon",
            )?;
            match action {
                None => {
                    print_vendor(vendor::read_vendor(&mut *port)?);
                    Ok(())
                }
                Some(VendorCommand::Set {
                    target,
                    id,
                    confirm_wipe,
                }) => {
                    let vendor_id = vendor_choice(target.as_deref(), id)?;
                    vendor::write_vendor(&mut *port, identity.family, vendor_id, confirm_wipe)?;
                    println!("vendor set. Unplug the device, count to three, and plug it back in.");
                    Ok(())
                }
            }
        }
    }
}

fn run_burn(mut port: Box<dyn Port>, command: BurnCommand) -> Result<()> {
    let (identity, _) = connect(&mut *port)?;
    require_family(
        &identity,
        identity.family.is_burn(),
        "this command needs a Burn1 or Burn2",
    )?;
    match command {
        BurnCommand::Read {
            chip,
            output,
            start,
            length,
        } => {
            let start = start.unwrap_or(0);
            let length = span_length(start, length, chip.size())?;
            let data = burner::read_span(&mut *port, chip, start, length)?;
            write_file(&output, &data)?;
            println!(
                "read {} bytes from {} into {}",
                data.len(),
                chip.as_str(),
                output.display()
            );
            Ok(())
        }
        BurnCommand::Write {
            chip,
            input,
            address,
        } => {
            let data = read_file(&input)?;
            let offset = burner::program(&mut *port, chip, &data, address, ERASE_WAIT)?;
            println!(
                "wrote {} bytes to {} at {offset:#x}",
                data.len(),
                chip.as_str()
            );
            Ok(())
        }
        BurnCommand::Verify {
            chip,
            input,
            address,
        } => {
            let data = read_file(&input)?;
            let offset = burner::image_offset(chip.size(), data.len(), address)?;
            burner::verify(&mut *port, chip, offset, &data)?;
            println!(
                "verified {} bytes on {} at {offset:#x}",
                data.len(),
                chip.as_str()
            );
            Ok(())
        }
        BurnCommand::Erase { chip } => {
            burner::erase(&mut *port, chip, ERASE_WAIT)?;
            println!("erased {}", chip.as_str());
            Ok(())
        }
        BurnCommand::Blank { chip } => {
            burner::blank(&mut *port, chip)?;
            println!("{} is blank", chip.as_str());
            Ok(())
        }
    }
}

fn list_ports() -> Result<()> {
    let found = transport::ftdi_ports()?;
    if found.is_empty() {
        println!("no FTDI device found (USB VID 0403)");
        return Ok(());
    }
    for port in found {
        println!("{}  {}", port.name, port.detail);
    }
    Ok(())
}

fn open_named(explicit: Option<&str>) -> Result<(String, Box<dyn Port>)> {
    let name = match explicit {
        Some(name) => name.to_string(),
        None => only_ftdi_port()?,
    };
    let port = transport::open_serial(&name)?;
    Ok((name, port))
}

fn only_ftdi_port() -> Result<String> {
    let found = transport::ftdi_ports()?;
    match found.len() {
        0 => Err(Error::usage(
            "no FTDI device found (USB VID 0403); pass --port if the device is on another adapter",
        )),
        1 => Ok(found.into_iter().next().unwrap().name),
        _ => {
            let mut message = String::from("several FTDI devices; pass --port\n");
            for port in found {
                message.push_str(&format!("  {}  {}\n", port.name, port.detail));
            }
            Err(Error::usage(message))
        }
    }
}

fn connect(port: &mut dyn Port) -> Result<(Identity, u32)> {
    let (identity, baud) = identify::identify(port)?;
    port.set_timeout(TRANSFER_TIMEOUT).map_err(|error| {
        if error.kind() == std::io::ErrorKind::TimedOut {
            Error::Timeout
        } else {
            Error::Io(error)
        }
    })?;
    Ok((identity, baud))
}

fn print_identity(name: &str, identity: &Identity, baud: u32) {
    println!("family: {}", identity.family.label());
    println!("version: {}", identity.version_label());
    println!("raw: {}", format_raw(&identity.raw));
    println!("port: {name}");
    println!("baud: {baud}");
}

fn require_emulator(identity: &Identity) -> Result<()> {
    require_family(
        identity,
        identity.family.is_emulator(),
        "this command needs an Ostrich or a Demon",
    )
}

fn require_family(identity: &Identity, ok: bool, need: &str) -> Result<()> {
    if identity.family == super::identify::Family::Unknown {
        return Err(Error::usage(format!(
            "unrecognized identity {}",
            format_raw(&identity.raw)
        )));
    }
    if ok {
        Ok(())
    } else {
        Err(Error::usage(format!(
            "{need} (VV says {} {})",
            identity.family.label(),
            identity.version_label()
        )))
    }
}

fn print_banks(banks: Banks) {
    println!("io: {}", banks.io);
    println!("emulation: {}", banks.emulation);
    println!("saved: {}", banks.saved);
}

fn print_vendor(record: VendorRecord) {
    println!("vendor: {}", record.label());
    println!("serial: {}", record.serial_hex());
}

fn vendor_choice(target: Option<&str>, id: Option<u8>) -> Result<u8> {
    match (target, id) {
        (Some(_), Some(_)) => Err(Error::usage("pass a vendor name or --id, not both")),
        (None, None) => Err(Error::usage("pass none, ectune, or --id")),
        (Some(name), None) => match name.to_ascii_lowercase().as_str() {
            "none" => Ok(vendor::VENDOR_NONE),
            "ectune" => Ok(vendor::VENDOR_ECTUNE),
            _ => Err(Error::usage("vendor name must be none or ectune")),
        },
        (None, Some(id)) => Ok(id),
    }
}

fn span_length(start: u32, length: Option<u32>, size: usize) -> Result<usize> {
    if start as usize > size {
        return Err(Error::usage("start is past the end of the device"));
    }
    match length {
        Some(length) => Ok(length as usize),
        None => Ok(size - start as usize),
    }
}

fn read_file(path: &PathBuf) -> Result<Vec<u8>> {
    let data = std::fs::read(path)
        .map_err(|error| Error::usage(format!("cannot read {}: {error}", path.display())))?;
    if data.is_empty() {
        return Err(Error::usage("file is empty"));
    }
    Ok(data)
}

fn write_file(path: &PathBuf, bytes: &[u8]) -> Result<()> {
    std::fs::write(path, bytes)
        .map_err(|error| Error::usage(format!("cannot write {}: {error}", path.display())))
}

fn format_raw(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn parse_number(text: &str) -> std::result::Result<u32, String> {
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    let radix = if digits.len() == text.len() { 10 } else { 16 };
    if digits.is_empty() {
        return Err(format!("not a number: {text}"));
    }
    u32::from_str_radix(digits, radix).map_err(|_| format!("not a number: {text}"))
}

fn parse_vendor_id(text: &str) -> std::result::Result<u8, String> {
    let value = parse_number(text)?;
    u8::try_from(value).map_err(|_| format!("vendor id must fit in one byte: {text}"))
}

fn parse_bank(text: &str) -> std::result::Result<u8, String> {
    let bank: u8 = text
        .parse()
        .map_err(|_| format!("bank must be 0 through 8, got {text}"))?;
    if bank > 8 {
        Err(format!("bank must be 0 through 8, got {bank}"))
    } else {
        Ok(bank)
    }
}

fn parse_rate(text: &str) -> std::result::Result<u32, String> {
    let rate: u32 = text
        .parse()
        .map_err(|_| format!("rate must be at least 1 Hz, got {text}"))?;
    if rate == 0 {
        Err("rate must be at least 1 Hz".to_string())
    } else {
        Ok(rate)
    }
}

fn parse_packet_len(text: &str) -> std::result::Result<usize, String> {
    let length: usize = text
        .parse()
        .map_err(|_| format!("packet length must be at least 1, got {text}"))?;
    if length == 0 {
        Err("packet length must be at least 1".to_string())
    } else {
        Ok(length)
    }
}
