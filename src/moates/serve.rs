//! `hondaecu-cli moates serve`: be an Ostrich 2.0 with the emulated ECU
//! plugged into it.
//!
//! One thread owns the line (a serial port or a TCP socket) and the
//! [`Ostrich`]; it answers every frame. The main thread runs the ECU in real
//! time on a drive. A write that lands in the 32 KiB the ECU reads is handed
//! over as a [`RomPatch`] and put into the CPU's ROM image between two
//! instructions, so the next instruction already reads it.

use std::io::{self, BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::device::{Event, Ostrich, RomPatch};
use super::error::{Error, Result};
use super::transport::NATIVE_BAUD;
use crate::bench::Bench;
use crate::car::Setup;
use crate::record::{self, Leg};
use crate::script::SLICE_SECONDS;
use crate::wiring::{apply_engine, apply_static};

/// A frame that stops arriving for this long is dropped.
const FRAME_SILENCE: Duration = Duration::from_millis(500);

/// How long one read of the line waits.
const POLL: Duration = Duration::from_millis(2);

/// Patches on their way from the line to the CPU.
#[derive(Default)]
pub struct LiveRom {
    waiting: AtomicBool,
    patches: Mutex<Vec<RomPatch>>,
}

impl LiveRom {
    pub fn push(&self, patch: RomPatch) {
        self.patches.lock().unwrap_or_else(|e| e.into_inner()).push(patch);
        self.waiting.store(true, Ordering::Release);
    }

    /// Cheap enough to ask after every instruction.
    pub fn waiting(&self) -> bool {
        self.waiting.load(Ordering::Acquire)
    }

    /// Put every waiting patch into `rom`. Returns how many bytes changed.
    pub fn apply(&self, rom: &mut [u8]) -> usize {
        let patches = std::mem::take(&mut *self.patches.lock().unwrap_or_else(|e| e.into_inner()));
        self.waiting.store(false, Ordering::Release);
        let mut changed = 0;
        for patch in patches {
            let end = patch.offset + patch.bytes.len();
            for (old, new) in rom[patch.offset..end].iter_mut().zip(&patch.bytes) {
                changed += usize::from(*old != *new);
                *old = *new;
            }
        }
        changed
    }
}

/// The far end of the line.
pub enum Link {
    Serial(Box<dyn serialport::SerialPort>),
    Tcp(TcpStream),
}

impl Link {
    /// `Ok(None)`: nothing yet. `Ok(Some(0))`: the other side went away.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<Option<usize>> {
        let got = match self {
            Link::Serial(port) => match port.read(buf) {
                Ok(0) => return Ok(None),
                other => other,
            },
            Link::Tcp(stream) => stream.read(buf),
        };
        match got {
            Ok(n) => Ok(Some(n)),
            Err(e) if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        match self {
            Link::Serial(port) => {
                port.write_all(bytes)?;
                port.flush()
            }
            Link::Tcp(stream) => {
                stream.write_all(bytes)?;
                stream.flush()
            }
        }
    }

    fn set_baud(&mut self, baud: u32) -> io::Result<()> {
        match self {
            Link::Serial(port) => port.set_baud_rate(baud).map_err(|e| io::Error::other(e.to_string())),
            Link::Tcp(_) => Ok(()),
        }
    }
}

/// Answer frames on `link` until the other side closes it, the line fails,
/// or `quit` is set.
pub fn answer(link: &mut Link, device: &mut Ostrich, live: &LiveRom, quit: &AtomicBool, say: &dyn Fn(String)) -> io::Result<()> {
    let mut buf = [0u8; 8192];
    let mut last_byte = Instant::now();
    while !quit.load(Ordering::Relaxed) {
        let n = match link.read(&mut buf)? {
            None => {
                if last_byte.elapsed() > FRAME_SILENCE && device.drop_partial() {
                    say("dropped a frame that stopped arriving".to_string());
                }
                continue;
            }
            Some(0) => return Ok(()),
            Some(n) => n,
        };
        last_byte = Instant::now();
        let out = device.feed(&buf[..n]);
        if !out.reply.is_empty() {
            link.write_all(&out.reply)?;
        }
        for event in out.events {
            match event {
                Event::Rom(patch) => {
                    say(describe_patch(&patch));
                    live.push(patch);
                }
                Event::Elsewhere { start, length } => {
                    say(format!("memory {start:#07X} ({length} bytes) written, not the ECU's ROM"));
                }
                Event::Baud(baud) => {
                    say(format!("line now at {baud} baud"));
                    link.set_baud(baud)?;
                }
            }
        }
    }
    Ok(())
}

fn describe_patch(patch: &RomPatch) -> String {
    let last = patch.offset + patch.bytes.len() - 1;
    if patch.bytes.len() == 1 {
        format!("ROM {:#06X} = {:02X}", patch.offset, patch.bytes[0])
    } else {
        format!("ROM {:#06X}..{last:#06X} written ({} bytes)", patch.offset, patch.bytes.len())
    }
}

/// `127.0.0.1:N` for a bare port number, else the address as given.
pub fn tcp_address(text: &str) -> String {
    if text.chars().all(|c| c.is_ascii_digit()) { format!("127.0.0.1:{text}") } else { text.to_string() }
}

/// What `serve` was asked to do.
pub struct Options<'a> {
    pub rom: &'a Path,
    pub port: Option<&'a str>,
    pub tcp: Option<&'a str>,
    pub drive: Option<&'a Path>,
    pub car: Option<String>,
    pub sets: Vec<(String, String)>,
    pub save: Option<&'a Path>,
    pub seconds: Option<f64>,
}

/// The drive `serve` runs when none is given: the key on, the starter, then a
/// warm idle that lasts until the program stops.
pub fn default_drive() -> Vec<Leg> {
    let cranking = Leg {
        switches: crate::wiring::Switches { starter: true, ..Default::default() },
        ..Leg::at_rest("cranking", 1.5, (300.0, 300.0), (90.0, 90.0))
    };
    vec![
        Leg::at_rest("key on", 2.0, (0.0, 0.0), (100.0, 100.0)),
        cranking,
        Leg::at_rest("idle", 1.0, (800.0, 800.0), (35.0, 35.0)),
    ]
}

/// The last leg held where it ends, for ever.
pub fn hold(leg: &Leg) -> Leg {
    let end = |range: (f64, f64)| (range.1, range.1);
    Leg {
        rpm: end(leg.rpm),
        map_kpa: end(leg.map_kpa),
        tps_pct: end(leg.tps_pct),
        ect_celsius: end(leg.ect_celsius),
        iat_celsius: end(leg.iat_celsius),
        vbatt_volts: end(leg.vbatt_volts),
        o2_volts: end(leg.o2_volts),
        speed_kmh: end(leg.speed_kmh),
        serial: Vec::new(),
        seconds: f64::INFINITY,
        ..leg.clone()
    }
}

fn build_setup(options: &Options) -> Result<Setup> {
    let car = crate::check::Args {
        rom: options.rom.display().to_string(),
        car: options.car.clone(),
        sets: options.sets.clone(),
        report: None,
        no_prompt: true,
        no_why: true,
    };
    let mut setup = crate::check::build_setup(&car, None).map_err(Error::usage)?;
    crate::check::settle_board_gearbox(&mut setup);
    Ok(setup)
}

fn read_drive(path: &Path) -> Result<Vec<Leg>> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| Error::usage(format!("cannot read drive file {}: {e}", path.display())))?;
    record::parse_drive(text.strip_prefix('\u{feff}').unwrap_or(&text))
        .map_err(|e| Error::usage(format!("drive file {}: {e}", path.display())))
}

fn fresh_bench(rom: &[u8], setup: &Setup, legs: &[Leg]) -> Bench {
    let mut bench = Bench::new(rom);
    apply_static(&mut bench.bus, setup);
    apply_engine(&mut bench.engine, setup);
    if legs.iter().any(|leg| !leg.serial.is_empty()) {
        bench.bus.uart.echo = true;
    }
    bench
}

fn open_line(options: &Options) -> Result<(String, Option<Link>, Option<TcpListener>)> {
    match (options.port, options.tcp) {
        (Some(name), None) => {
            let port = serialport::new(name, NATIVE_BAUD)
                .data_bits(serialport::DataBits::Eight)
                .parity(serialport::Parity::None)
                .stop_bits(serialport::StopBits::One)
                .timeout(POLL)
                .open()
                .map_err(|e| Error::Serial(format!("{name}: {e}")))?;
            Ok((format!("{name} at {NATIVE_BAUD} 8N1"), Some(Link::Serial(port)), None))
        }
        (None, Some(text)) => {
            let address = tcp_address(text);
            let listener = TcpListener::bind(&address).map_err(|e| Error::usage(format!("cannot listen on {address}: {e}")))?;
            let shown = listener.local_addr().map(|a| a.to_string()).unwrap_or(address);
            Ok((format!("TCP {shown}"), None, Some(listener)))
        }
        _ => Err(Error::usage("serve needs --port <COMx|tty> or --tcp <port|host:port>, one of them")),
    }
}

/// Run the command. Returns when `--seconds` have passed or a line `q` is typed.
pub fn run(options: Options) -> Result<()> {
    let mut loader = Bench::from_file(&options.rom.display().to_string())
        .map_err(|e| Error::usage(format!("cannot use ROM {}: {e}", options.rom.display())))?;
    if let Some(note) = loader.rom_note.take() {
        eprintln!("ROM note: {note}");
    }
    let rom = loader.bus.rom.clone();
    let setup = build_setup(&options)?;
    let mut legs = match options.drive {
        Some(path) => read_drive(path)?,
        None => default_drive(),
    };
    let held = hold(legs.last().expect("a drive has a leg"));
    legs.push(held);

    let (line, serial, listener) = open_line(&options)?;
    let live = Arc::new(LiveRom::default());
    let quit = Arc::new(AtomicBool::new(false));
    let started = Instant::now();
    let say = move |text: String| eprintln!("[{:7.2} s] {text}", started.elapsed().as_secs_f64());

    let mut device = Ostrich::new(&rom);
    let io_thread = {
        let (live, quit) = (Arc::clone(&live), Arc::clone(&quit));
        thread::spawn(move || {
            let result = match (serial, listener) {
                (Some(mut link), _) => answer(&mut link, &mut device, &live, &quit, &say),
                (None, Some(listener)) => serve_tcp(&listener, &mut device, &live, &quit, &say),
                (None, None) => Ok(()),
            };
            if let Err(e) = &result {
                say(format!("line failed: {e}"));
            }
            quit.store(true, Ordering::Relaxed);
        })
    };
    eprintln!("emulated Ostrich 2.0 ({}) on {line}; the ECU runs {}", super::identify::Identity::from_raw(super::device::VERSION).version_label(), options.rom.display());
    eprintln!("type q and Enter to stop{}", if options.save.is_some() { " and save" } else { "" });
    {
        let quit = Arc::clone(&quit);
        thread::spawn(move || {
            for line in io::stdin().lock().lines() {
                match line {
                    Ok(text) if text.trim().eq_ignore_ascii_case("q") => {
                        quit.store(true, Ordering::Relaxed);
                        return;
                    }
                    Ok(_) => {}
                    Err(_) => return,
                }
            }
        });
    }

    let image = drive(&rom, &setup, &legs, &live, &quit, options.seconds);
    quit.store(true, Ordering::Relaxed);
    let _ = io_thread.join();
    if let Some(path) = options.save {
        std::fs::write(path, &image).map_err(|e| Error::usage(format!("cannot write {}: {e}", path.display())))?;
        eprintln!("saved the ROM the ECU was running to {}", path.display());
    }
    Ok(())
}

fn serve_tcp(listener: &TcpListener, device: &mut Ostrich, live: &LiveRom, quit: &AtomicBool, say: &dyn Fn(String)) -> io::Result<()> {
    listener.set_nonblocking(true)?;
    while !quit.load(Ordering::Relaxed) {
        let (stream, peer) = match listener.accept() {
            Ok(accepted) => accepted,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(20));
                continue;
            }
            Err(e) => return Err(e),
        };
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(POLL))?;
        stream.set_nodelay(true)?;
        say(format!("client connected from {peer}"));
        let mut link = Link::Tcp(stream);
        match answer(&mut link, device, live, quit, say) {
            Ok(()) => say(format!("client {peer} closed the connection")),
            Err(e) => say(format!("client {peer}: {e}")),
        }
    }
    Ok(())
}

/// Run the ECU in real time until `quit` or `seconds`. Returns the ROM image
/// it was running at the end.
fn drive(rom: &[u8], setup: &Setup, legs: &[Leg], live: &LiveRom, quit: &AtomicBool, seconds: Option<f64>) -> Vec<u8> {
    let started = Instant::now();
    let wall = || started.elapsed().as_secs_f64();
    let mut image = rom.to_vec();
    // ECU time that has already passed in earlier runs of the drive, so the
    // pacing carries on after a restart.
    let mut offset = 0.0;
    'power: loop {
        let mut bench = fresh_bench(&image, setup, legs);
        let mut next_status = 0.0;
        let mut behind_said = false;
        for leg in legs {
            let slices = if leg.seconds.is_finite() { (leg.seconds / SLICE_SECONDS).round().max(1.0) as u64 } else { u64::MAX };
            bench.bus.uart.send(&leg.serial);
            for slice in 0..slices {
                let progress = if leg.seconds.is_finite() { slice as f64 / slices as f64 } else { 0.0 };
                record::set_inputs(&mut bench, setup, leg, progress);
                let running = bench.run_observed(SLICE_SECONDS, |b| {
                    if live.waiting() {
                        live.apply(&mut b.bus.rom);
                    }
                });
                let now = offset + bench.seconds();
                if now >= next_status {
                    next_status = now.floor() + 1.0;
                    status(&bench, leg, now);
                }
                if !running {
                    if let Some((t, stop)) = &bench.log.stop {
                        eprintln!("the ECU stopped: {stop} at {t:.2} s, in \"{}\". It powers up again on the next write.", leg.name);
                    }
                    image.clone_from(&bench.bus.rom);
                    // Wait, still answering frames, for a write or the end.
                    loop {
                        if quit.load(Ordering::Relaxed) || seconds.is_some_and(|s| wall() >= s) {
                            return image;
                        }
                        if live.waiting() {
                            live.apply(&mut image);
                            offset = wall();
                            continue 'power;
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                }
                if quit.load(Ordering::Relaxed) || seconds.is_some_and(|s| now >= s) {
                    if live.waiting() {
                        live.apply(&mut bench.bus.rom);
                    }
                    return bench.bus.rom.clone();
                }
                // Real time: the ECU does not run ahead of the clock.
                let ahead = now - wall();
                if ahead > 0.0 {
                    thread::sleep(Duration::from_secs_f64(ahead));
                } else if ahead < -1.0 && !behind_said {
                    behind_said = true;
                    eprintln!("note: this computer runs the ECU slower than real time ({:.1} s behind)", -ahead);
                }
            }
        }
    }
}

fn status(bench: &Bench, leg: &Leg, t: f64) {
    let pulse = bench.bus.injector_last_pulse_us;
    eprintln!(
        "t {t:6.1} s  {:<10} rpm {:5.0}  map {:5.1} kPa  injector {} {} {} {} us",
        leg.name, bench.engine.rpm, bench.engine.map_kpa, pulse[0], pulse[1], pulse[2], pulse[3]
    );
}
