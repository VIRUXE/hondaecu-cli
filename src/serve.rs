//! The `serve` command: run a ROM in real time, as the ECU in a car, with
//! what plugs into that ECU on sockets.
//!
//! - **The serial line** (`--line`). A program that talks to the ECU's serial
//!   port connects to a TCP socket instead: every byte it writes goes on the
//!   line of the modelled UART (`uart.rs`) and arrives one byte time later,
//!   and every byte the ROM's own serial routines send comes back. Nothing of
//!   a protocol is known here; the ROM answers, or does not.
//! - **The control channel** (`--control`). A second socket takes lines of
//!   text that set the inputs the engine and the car give the ECU (`rpm=3000
//!   map=60 tps=20`), in the words of a drive file.
//! - **An Ostrich 2.0** (`--ostrich`, `--ostrich-tcp`) in the ROM socket. A
//!   tuning program reads and writes the ROM through it while the ECU runs,
//!   and a write reaches the CPU at the next instruction (`moates/serve.rs`,
//!   `moates/device.rs`).
//!
//! All of them are on the one running ECU, so a ROM change made through the
//! Ostrich shows in what the serial line then reports. See docs/SERIAL.md,
//! "Over TCP", and docs/MOATES.md, "Emulated Ostrich".

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::bench::Bench;
use crate::car::Setup;
use crate::check;
use crate::moates::device::Ostrich;
use crate::moates::serve::{answer, open_serial, serve_tcp, tcp_address, Link, LiveRom};
use crate::record::{self, Leg};
use crate::wiring::{apply_engine, apply_static, Switches};

pub const USAGE: &str = "\
Usage: hondaecu-cli serve <rom.bin> [options]     at least one of --line, --ostrich, --ostrich-tcp
  --line <port|host:port>            serve the ECU's serial line on this TCP socket; a bare port listens on 127.0.0.1
  --one-wire                         the line's receive and transmit share one wire: the ECU hears what it sends,
                                     and the program on the socket hears what it sends too
  --control <port|host:port>         listen here for lines that set the inputs, as in a drive file:
                                     rpm=3000 map=60 tps=20 ac
  --ostrich <COMx|tty>               be an Ostrich 2.0 in the ECU's ROM socket, on this serial port (921600 8N1)
  --ostrich-tcp <port|host:port>     the same on a TCP socket, for `hondaecu-cli moates --tcp`
  --save <file>                      on stopping, write the 32 KiB the ECU was running to this file
  --drive <file>                     the drive to run first (docs/RECORD.md); default: key on, cranking, a warm idle
  --seconds <n>                      stop after this much ECU time
  --ecu p28|p30                      as for check
  --board-gearbox manual|automatic   as for check
  --car <preset|file>                as for check
  --set key=value                    as for check; may be repeated
The ECU runs in real time and holds the end of the drive until a control line changes the inputs.
A control line names the inputs that change; an input it does not name stays as it is, and the
switches (starter, ac, in_gear, d3, brake, service_connector) are on when the line names them and
off when it does not. Each line is answered with `ok` or `error: <why>`.
A write through the Ostrich that lands in the ROM reaches the CPU at the next instruction.
Type q and Enter to stop.
Exit status: 0 stopped by q or --seconds, 1 the ROM stopped executing, 2 bad command line or unreadable file.";

/// ECU time run between two looks at the clock. Bytes from the socket reach
/// the line at most this long after they arrive.
pub const STEP_SECONDS: f64 = 0.002;

/// How long a thread waits before it looks at `quit` again.
const POLL: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Args {
    pub rom: String,
    pub line: Option<String>,
    pub control: Option<String>,
    pub one_wire: bool,
    pub ostrich: Option<String>,
    pub ostrich_tcp: Option<String>,
    pub save: Option<String>,
    pub drive: Option<String>,
    pub seconds: Option<f64>,
    pub car: Option<String>,
    pub sets: Vec<(String, String)>,
}

/// `args[0]` is the command name and is skipped.
pub fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut parsed = Args::default();
    let mut files = Vec::new();
    let mut it = args.iter().skip(1);
    while let Some(arg) = it.next() {
        let mut value = |flag: &str| it.next().cloned().ok_or_else(|| format!("{flag} needs a value"));
        match arg.as_str() {
            "--line" => parsed.line = Some(value("--line")?),
            "--ostrich" => parsed.ostrich = Some(value("--ostrich")?),
            "--ostrich-tcp" => parsed.ostrich_tcp = Some(value("--ostrich-tcp")?),
            "--save" => parsed.save = Some(value("--save")?),
            "--control" => parsed.control = Some(value("--control")?),
            "--one-wire" => parsed.one_wire = true,
            "--drive" => parsed.drive = Some(value("--drive")?),
            "--seconds" => {
                let text = value("--seconds")?;
                let seconds = text.parse::<f64>().ok().filter(|s| s.is_finite() && *s > 0.0);
                parsed.seconds = Some(seconds.ok_or_else(|| format!("--seconds needs a number above 0, got \"{text}\""))?);
            }
            "--ecu" => parsed.sets.push(("ecu".to_string(), value("--ecu")?)),
            "--board-gearbox" => parsed.sets.push(("board_gearbox".to_string(), value("--board-gearbox")?)),
            "--car" => parsed.car = Some(value("--car")?),
            "--set" => {
                let setting = value("--set")?;
                let (key, val) = setting
                    .split_once('=')
                    .ok_or_else(|| format!("--set needs key=value, got \"{setting}\""))?;
                parsed.sets.push((key.to_string(), val.to_string()));
            }
            flag if flag.starts_with('-') => return Err(format!("unknown option \"{flag}\"")),
            path => files.push(path.to_string()),
        }
    }
    match files.len() {
        0 => return Err("no ROM file given".to_string()),
        1 => {}
        _ => return Err(format!("unexpected extra argument \"{}\"", files[1])),
    }
    parsed.rom = files.pop().unwrap_or_default();
    if parsed.ostrich.is_some() && parsed.ostrich_tcp.is_some() {
        return Err("--ostrich and --ostrich-tcp are the same Ostrich: give one of them".to_string());
    }
    if parsed.line.is_none() && parsed.ostrich.is_none() && parsed.ostrich_tcp.is_none() {
        return Err("serve needs something to serve: --line, --ostrich or --ostrich-tcp".to_string());
    }
    Ok(parsed)
}

/// Bytes on their way from the socket to the line.
#[derive(Default)]
struct Wire {
    waiting: AtomicBool,
    bytes: Mutex<Vec<u8>>,
}

impl Wire {
    fn push(&self, bytes: &[u8]) {
        self.bytes.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(bytes);
        self.waiting.store(true, Ordering::Release);
    }

    /// Cheap enough to ask after every instruction.
    fn waiting(&self) -> bool {
        self.waiting.load(Ordering::Acquire)
    }

    fn take(&self) -> Vec<u8> {
        let mut bytes = self.bytes.lock().unwrap_or_else(|e| e.into_inner());
        self.waiting.store(false, Ordering::Release);
        std::mem::take(&mut *bytes)
    }
}

/// The inputs as the control channel last left them.
struct Inputs {
    changed: AtomicBool,
    leg: Mutex<Leg>,
}

impl Inputs {
    fn leg(&self) -> Leg {
        self.leg.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// One line of the control channel, applied on top of `now`: the inputs it
/// names change, the others stay, and the switches are those it names.
pub fn control_leg(line: &str, now: &Leg) -> Result<Leg, String> {
    let mut leg = Leg { switches: Switches::default(), serial: Vec::new(), shift: false, ..now.clone() };
    record::parse_settings(line, &mut leg)?;
    if leg.shift {
        return Err("shift is for drive files: it needs a leg that starts and ends".to_string());
    }
    if !leg.serial.is_empty() {
        return Err("serial= is for drive files: write the bytes to the serial socket".to_string());
    }
    let inputs = [leg.rpm, leg.map_kpa, leg.tps_pct, leg.ect_celsius, leg.iat_celsius, leg.vbatt_volts, leg.o2_volts, leg.speed_kmh];
    if inputs.iter().any(|range| range.0 != range.1) {
        return Err("from..to is for drive files: a control line sets one value".to_string());
    }
    leg.name = "control".to_string();
    Ok(leg)
}

/// The drive run when none is given: the key on, the starter, then a warm
/// idle.
pub fn default_drive() -> Vec<Leg> {
    let cranking = Leg {
        switches: Switches { starter: true, ..Default::default() },
        ..Leg::at_rest("cranking", 1.5, (300.0, 300.0), (90.0, 90.0))
    };
    vec![
        Leg::at_rest("key on", 2.0, (0.0, 0.0), (100.0, 100.0)),
        cranking,
        Leg::at_rest("idle", 1.0, (800.0, 800.0), (35.0, 35.0)),
    ]
}

/// `leg` held where it ends, for ever.
fn hold(leg: &Leg) -> Leg {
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

/// Why `Server::run` returned.
#[derive(Debug, Clone, PartialEq)]
pub enum Ended {
    /// `q`, `--seconds`, or `quit` set from outside.
    Asked,
    /// The ROM stopped executing: what, when and in which leg.
    Stopped(String),
}

type Say = Arc<dyn Fn(String) + Send + Sync>;

/// The ROM, the car and the sockets, bound and ready to run.
pub struct Server {
    rom: Vec<u8>,
    setup: Setup,
    legs: Vec<Leg>,
    line: Option<TcpListener>,
    control: Option<TcpListener>,
    one_wire: bool,
    ostrich: Option<OstrichEnd>,
    seconds: Option<f64>,
    /// False only in tests: the ECU then runs as fast as the computer can.
    pub real_time: bool,
    /// Set to end `run`.
    pub quit: Arc<AtomicBool>,
    /// Where the connect, control and status messages go.
    pub say: Say,
}

/// Where a program reaches the emulated Ostrich.
enum OstrichEnd {
    Serial(Link),
    Tcp(TcpListener),
}

fn listen(text: &str, what: &str) -> Result<TcpListener, String> {
    let address = tcp_address(text);
    let listener = TcpListener::bind(&address).map_err(|e| format!("cannot listen on {address} for {what}: {e}"))?;
    listener.set_nonblocking(true).map_err(|e| format!("{address}: {e}"))?;
    Ok(listener)
}

fn shown(listener: &TcpListener) -> String {
    listener.local_addr().map_or_else(|_| "?".to_string(), |a| a.to_string())
}

impl Server {
    /// Load the ROM, describe the car, read the drive and open the sockets.
    /// Returns the server and what to tell the user: what was noted when the
    /// ROM file was read, and where everything is served.
    pub fn open(args: &Args) -> Result<(Server, Vec<String>), String> {
        let mut loader = Bench::from_file(&args.rom).map_err(|e| format!("cannot use ROM {}: {e}", args.rom))?;
        let mut notes: Vec<String> = loader.rom_note.take().map(|note| format!("ROM note: {note}")).into_iter().collect();
        let car = check::Args { rom: args.rom.clone(), car: args.car.clone(), sets: args.sets.clone(), report: None, no_prompt: true, no_why: true };
        let mut setup = check::build_setup(&car, None)?;
        check::settle_board_gearbox(&mut setup);
        let legs = match &args.drive {
            Some(path) => {
                let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read drive file {path}: {e}"))?;
                record::parse_drive(text.strip_prefix('\u{feff}').unwrap_or(&text)).map_err(|e| format!("drive file {path}: {e}"))?
            }
            None => default_drive(),
        };
        let line = args.line.as_deref().map(|text| listen(text, "the serial line")).transpose()?;
        let control = args.control.as_deref().map(|text| listen(text, "the control channel")).transpose()?;
        let ostrich = match (&args.ostrich, &args.ostrich_tcp) {
            (Some(name), _) => {
                let (where_, link) = open_serial(name).map_err(|e| e.to_string())?;
                notes.push(format!("an Ostrich 2.0 in its ROM socket is on {where_}"));
                Some(OstrichEnd::Serial(link))
            }
            (None, Some(text)) => {
                let listener = listen(text, "the Ostrich")?;
                notes.push(format!("an Ostrich 2.0 in its ROM socket is on TCP {}", shown(&listener)));
                Some(OstrichEnd::Tcp(listener))
            }
            (None, None) => None,
        };
        notes.insert(notes.len() - usize::from(ostrich.is_some()), format!("the ECU runs {}", args.rom));
        if let Some(listener) = &line {
            notes.push(format!("its serial line ({}) is on TCP {}", if args.one_wire { "one wire" } else { "two wires" }, shown(listener)));
        }
        if let Some(listener) = &control {
            notes.push(format!("the control channel is on TCP {}", shown(listener)));
        }
        let server = Server {
            rom: loader.bus.rom.clone(),
            setup,
            legs,
            line,
            control,
            one_wire: args.one_wire,
            ostrich,
            seconds: args.seconds,
            real_time: true,
            quit: Arc::new(AtomicBool::new(false)),
            say: Arc::new(|text| eprintln!("{text}")),
        };
        Ok((server, notes))
    }

    /// Where the serial line is served, when it is.
    pub fn line_address(&self) -> Option<SocketAddr> {
        self.line.as_ref().and_then(|listener| listener.local_addr().ok())
    }

    /// Where the Ostrich listens, when it is on a TCP socket.
    pub fn ostrich_address(&self) -> Option<SocketAddr> {
        match &self.ostrich {
            Some(OstrichEnd::Tcp(listener)) => listener.local_addr().ok(),
            _ => None,
        }
    }

    /// Where the control channel listens, when there is one.
    pub fn control_address(&self) -> Option<SocketAddr> {
        self.control.as_ref().and_then(|listener| listener.local_addr().ok())
    }

    /// Run the ECU until `quit` is set, `--seconds` have passed or the ROM
    /// stops executing with no Ostrich to mend it through. Returns why it
    /// ended and the ROM image the ECU was running then.
    pub fn run(self) -> (Ended, Vec<u8>) {
        let Server { rom, setup, legs, line, control, one_wire, ostrich, seconds, real_time, quit, say } = self;
        let wire = Arc::new(Wire::default());
        let inputs = Arc::new(Inputs { changed: AtomicBool::new(false), leg: Mutex::new(hold(legs.last().expect("a drive has a leg"))) });
        let live = Arc::new(LiveRom::default());
        let (to_socket, from_ecu) = mpsc::channel::<Vec<u8>>();
        let has_line = line.is_some();
        let has_ostrich = ostrich.is_some();

        let mut threads = Vec::new();
        if let Some(listener) = line {
            let client = Arc::new(Mutex::new(None::<TcpStream>));
            {
                let (wire, client, quit, say) = (Arc::clone(&wire), Arc::clone(&client), Arc::clone(&quit), Arc::clone(&say));
                threads.push(thread::spawn(move || read_line_socket(&listener, &wire, &client, &quit, &say)));
            }
            let quit = Arc::clone(&quit);
            threads.push(thread::spawn(move || write_line_socket(&from_ecu, &client, &quit)));
        }
        if let Some(listener) = control {
            let (inputs, quit, say) = (Arc::clone(&inputs), Arc::clone(&quit), Arc::clone(&say));
            threads.push(thread::spawn(move || accept_control(&listener, &inputs, &quit, &say)));
        }
        if let Some(end) = ostrich {
            let (live, quit, say) = (Arc::clone(&live), Arc::clone(&quit), Arc::clone(&say));
            let mut device = Ostrich::new(&rom);
            threads.push(thread::spawn(move || {
                let said = |text: String| say(format!("Ostrich: {text}"));
                let result = match end {
                    OstrichEnd::Serial(mut link) => answer(&mut link, &mut device, &live, &quit, &said),
                    OstrichEnd::Tcp(listener) => serve_tcp(&listener, &mut device, &live, &quit, &said),
                };
                if let Err(e) = result {
                    said(format!("line failed: {e}"));
                }
                // Without its line the Ostrich is gone, and the run with it.
                quit.store(true, Ordering::Relaxed);
            }));
        }

        let started = Instant::now();
        let wall = || started.elapsed().as_secs_f64();
        let steps_of = |leg: &Leg| if leg.seconds.is_finite() { (leg.seconds / STEP_SECONDS).round().max(1.0) as u64 } else { u64::MAX };
        let mut image = rom;
        // ECU time that passed before the last power-up, so the pacing and
        // the times said carry on after one.
        let mut offset = 0.0;
        // The control channel has spoken: its inputs stand, also after a power-up.
        let mut controlled = false;
        let mut behind_said = false;
        let ended = 'power: loop {
            let mut bench = Bench::new(&image);
            apply_static(&mut bench.bus, &setup);
            apply_engine(&mut bench.engine, &setup);
            bench.bus.uart.echo = one_wire;
            let mut waiting: VecDeque<Leg> = legs.clone().into();
            let mut leg = waiting.pop_front().expect("a drive has a leg");
            let (mut step, mut steps) = (0, steps_of(&leg));
            if controlled {
                inputs.changed.store(true, Ordering::Release);
            } else {
                bench.bus.uart.send(&leg.serial);
            }
            let mut next_status = offset;
            loop {
                if inputs.changed.swap(false, Ordering::AcqRel) {
                    // The control channel takes over: the rest of the drive is dropped.
                    leg = inputs.leg();
                    waiting.clear();
                    (step, steps) = (0, u64::MAX);
                    controlled = true;
                } else if step >= steps {
                    leg = waiting.pop_front().unwrap_or_else(|| hold(&leg));
                    (step, steps) = (0, steps_of(&leg));
                    bench.bus.uart.send(&leg.serial);
                }
                let progress = if leg.seconds.is_finite() { step as f64 / steps as f64 } else { 0.0 };
                record::set_inputs(&mut bench, &setup, &leg, progress);
                let running = bench.run_observed(STEP_SECONDS, |b| {
                    if live.waiting() {
                        live.apply(&mut b.bus.rom);
                    }
                    if wire.waiting() {
                        b.bus.uart.send(&wire.take());
                    }
                    if !b.bus.uart.log.is_empty() {
                        // On two wires the program hears the ECU only; on one
                        // it hears every byte, its own included.
                        let bytes: Vec<u8> = b.bus.uart.log.drain(..).filter(|byte| one_wire || byte.from_ecu).map(|byte| byte.byte).collect();
                        if has_line && !bytes.is_empty() {
                            let _ = to_socket.send(bytes);
                        }
                    }
                });
                step += 1;
                let now = offset + bench.seconds();
                if now >= next_status {
                    next_status = now.floor() + 1.0;
                    let pulse = bench.bus.injector_last_pulse_us;
                    say(format!(
                        "t {now:6.1} s  {:<10} rpm {:5.0}  map {:5.1} kPa  injector {} {} {} {} us",
                        leg.name, bench.engine.rpm, bench.engine.map_kpa, pulse[0], pulse[1], pulse[2], pulse[3]
                    ));
                }
                if !running {
                    let stop = bench.log.stop.as_ref().map_or_else(String::new, |(_, stop)| format!("{stop} at {now:.2} s, in \"{}\"", leg.name));
                    image.clone_from(&bench.bus.rom);
                    if !has_ostrich {
                        break 'power Ended::Stopped(stop);
                    }
                    // The Ostrich goes on answering; a write mends the ROM.
                    say(format!("the ECU stopped: {stop}. It powers up again on the next write."));
                    loop {
                        let waited = if real_time { wall() } else { now };
                        if quit.load(Ordering::Relaxed) || seconds.is_some_and(|s| waited >= s) {
                            break 'power Ended::Asked;
                        }
                        if live.waiting() {
                            live.apply(&mut image);
                            offset = waited;
                            continue 'power;
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                }
                if quit.load(Ordering::Relaxed) || seconds.is_some_and(|s| now >= s) {
                    if live.waiting() {
                        live.apply(&mut bench.bus.rom);
                    }
                    image.clone_from(&bench.bus.rom);
                    break 'power Ended::Asked;
                }
                if real_time {
                    // The ECU does not run ahead of the clock.
                    let ahead = now - wall();
                    if ahead > 0.0 {
                        thread::sleep(Duration::from_secs_f64(ahead));
                    } else if ahead < -1.0 && !behind_said {
                        behind_said = true;
                        say(format!("note: this computer runs the ECU slower than real time ({:.1} s behind)", -ahead));
                    }
                }
            }
        };
        quit.store(true, Ordering::Relaxed);
        drop(to_socket);
        for thread in threads {
            let _ = thread.join();
        }
        (ended, image)
    }
}

/// `accept` on a non-blocking listener, until `quit`.
fn accept(listener: &TcpListener, quit: &AtomicBool) -> Option<(TcpStream, SocketAddr)> {
    while !quit.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok(accepted) => return Some(accepted),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(10)),
            Err(_) => return None,
        }
    }
    None
}

/// Take one program at a time on the serial socket and put what it writes on
/// the line.
fn read_line_socket(listener: &TcpListener, wire: &Wire, client: &Mutex<Option<TcpStream>>, quit: &AtomicBool, say: &Say) {
    let set = |stream: Option<TcpStream>| *client.lock().unwrap_or_else(|e| e.into_inner()) = stream;
    while let Some((mut stream, peer)) = accept(listener, quit) {
        let ready = stream.set_nonblocking(false).and_then(|()| stream.set_read_timeout(Some(POLL))).and_then(|()| stream.set_nodelay(true));
        let Ok(writer) = ready.and_then(|()| stream.try_clone()) else { continue };
        set(Some(writer));
        say(format!("serial line: {peer} connected"));
        let mut buf = [0u8; 4096];
        while !quit.load(Ordering::Relaxed) {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => wire.push(&buf[..n]),
                Err(e) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => {}
                Err(_) => break,
            }
        }
        set(None);
        say(format!("serial line: {peer} gone"));
    }
}

/// Write what crossed the line to the program on the serial socket; with no
/// program there the bytes are dropped, as on a line with nothing plugged in.
fn write_line_socket(from_ecu: &Receiver<Vec<u8>>, client: &Mutex<Option<TcpStream>>, quit: &AtomicBool) {
    loop {
        match from_ecu.recv_timeout(POLL) {
            Ok(bytes) => {
                if let Some(stream) = client.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                    let _ = stream.write_all(&bytes);
                }
            }
            Err(RecvTimeoutError::Timeout) if !quit.load(Ordering::Relaxed) => {}
            Err(_) => return,
        }
    }
}

/// Take programs on the control socket, each on a thread of its own.
fn accept_control(listener: &TcpListener, inputs: &Arc<Inputs>, quit: &Arc<AtomicBool>, say: &Say) {
    while let Some((stream, peer)) = accept(listener, quit) {
        let (inputs, quit, say) = (Arc::clone(inputs), Arc::clone(quit), Arc::clone(say));
        thread::spawn(move || {
            say(format!("control: {peer} connected"));
            let _ = answer_control(stream, &inputs, &quit, &say);
            say(format!("control: {peer} gone"));
        });
    }
}

fn answer_control(stream: TcpStream, inputs: &Inputs, quit: &AtomicBool, say: &Say) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_nodelay(true)?;
    let mut writer = stream.try_clone()?;
    for line in BufReader::new(stream).lines() {
        let line = line?;
        let text = line.trim();
        if text.is_empty() {
            continue;
        }
        if quit.load(Ordering::Relaxed) {
            break;
        }
        let answer = {
            let mut leg = inputs.leg.lock().unwrap_or_else(|e| e.into_inner());
            match control_leg(text, &leg) {
                Ok(next) => {
                    *leg = next;
                    inputs.changed.store(true, Ordering::Release);
                    say(format!("control: {text}"));
                    "ok\n".to_string()
                }
                Err(why) => format!("error: {why}\n"),
            }
        };
        writer.write_all(answer.as_bytes())?;
    }
    Ok(())
}

/// The whole command. Returns the exit status.
pub fn run(args: &[String], out: &mut impl Write, err: &mut impl Write) -> i32 {
    if args.iter().skip(1).any(|a| a == "--help" || a == "-h") {
        let _ = writeln!(out, "{USAGE}");
        return 0;
    }
    let opened = parse_args(args).map_err(|e| format!("{e}\n{USAGE}")).and_then(|args| Ok((Server::open(&args)?, args)));
    let ((mut server, notes), args) = match opened {
        Ok(opened) => opened,
        Err(e) => {
            let _ = writeln!(err, "{e}");
            return 2;
        }
    };
    for note in notes {
        let _ = writeln!(err, "{note}");
    }
    let _ = writeln!(err, "type q and Enter to stop{}", if args.save.is_some() { " and save" } else { "" });
    let started = Instant::now();
    server.say = Arc::new(move |text| eprintln!("[{:7.2} s] {text}", started.elapsed().as_secs_f64()));
    {
        let quit = Arc::clone(&server.quit);
        thread::spawn(move || {
            for line in std::io::stdin().lock().lines() {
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
    let (ended, image) = server.run();
    if let Some(path) = &args.save {
        match std::fs::write(path, &image) {
            Ok(()) => {
                let _ = writeln!(err, "saved the ROM the ECU was running to {path}");
            }
            Err(e) => {
                let _ = writeln!(err, "cannot write {path}: {e}");
                return 2;
            }
        }
    }
    match ended {
        Ended::Asked => 0,
        Ended::Stopped(why) => {
            let _ = writeln!(err, "The ROM stopped executing: {why}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    /// A server on free ports of this computer, running `rom` as fast as it
    /// goes and saying nothing.
    fn quiet_server(rom: &str, more: &[&str]) -> Server {
        let mut args = strings(&["serve", rom, "--line", "0", "--control", "0"]);
        args.extend(strings(more));
        let (mut server, _) = Server::open(&parse_args(&args).unwrap()).unwrap();
        server.real_time = false;
        server.say = Arc::new(|_| {});
        server
    }

    /// Read until `count` bytes are in or nothing came for a second.
    fn read_bytes(stream: &mut TcpStream, count: usize) -> Vec<u8> {
        stream.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let mut bytes = Vec::new();
        let mut buf = [0u8; 256];
        while bytes.len() < count {
            match stream.read(&mut buf) {
                Ok(n) if n > 0 => bytes.extend_from_slice(&buf[..n]),
                _ => break,
            }
        }
        bytes
    }

    #[test]
    fn the_command_line_needs_a_rom_and_something_to_serve() {
        let args = parse_args(&strings(&[
            "serve", "rom.bin", "--line", "5555", "--control", "5556", "--one-wire", "--ostrich-tcp", "5557", "--save", "tuned.bin", "--seconds", "20", "--ecu", "p30", "--set", "knock_sensor=no",
        ]))
        .unwrap();
        assert_eq!(
            args,
            Args {
                rom: "rom.bin".to_string(),
                line: Some("5555".to_string()),
                control: Some("5556".to_string()),
                one_wire: true,
                ostrich: None,
                ostrich_tcp: Some("5557".to_string()),
                save: Some("tuned.bin".to_string()),
                drive: None,
                seconds: Some(20.0),
                car: None,
                sets: vec![("ecu".to_string(), "p30".to_string()), ("knock_sensor".to_string(), "no".to_string())],
            }
        );
        assert!(parse_args(&strings(&["serve", "rom.bin", "--control", "1"])).unwrap_err().contains("something to serve"));
        assert!(parse_args(&strings(&["serve", "rom.bin", "--ostrich", "COM9", "--ostrich-tcp", "1"])).unwrap_err().contains("give one of them"));
        assert!(parse_args(&strings(&["serve", "--line", "5555"])).unwrap_err().contains("no ROM"));
        assert!(parse_args(&strings(&["serve", "rom.bin", "--line", "1", "--seconds", "0"])).unwrap_err().contains("above 0"));
    }

    #[test]
    fn a_control_line_changes_the_inputs_it_names_and_states_the_switches() {
        let idle = Leg { switches: Switches { ac: true, ..Default::default() }, ..Leg::at_rest("idle", 1.0, (800.0, 800.0), (35.0, 35.0)) };
        let next = control_leg("rpm=3000 tps=20 in_gear", &idle).unwrap();
        assert_eq!((next.rpm, next.map_kpa, next.tps_pct), ((3000.0, 3000.0), (35.0, 35.0), (20.0, 20.0)));
        assert_eq!(next.ect_celsius, idle.ect_celsius);
        assert_eq!(next.switches, Switches { in_gear: true, ..Default::default() });
        assert!(control_leg("rpm=800..3000", &idle).unwrap_err().contains("one value"));
        assert!(control_leg("serial=20", &idle).unwrap_err().contains("serial socket"));
        assert!(control_leg("shift", &idle).unwrap_err().contains("drive files"));
        assert!(control_leg("boost=2", &idle).unwrap_err().contains("unknown input"));
    }

    /// A ROM that only jumps to itself: nothing sets the serial port up, so
    /// nothing is received or sent by the ECU, but the line still carries the
    /// bytes.
    fn idle_rom() -> tempfile_path::Temp {
        let mut rom = vec![0xFFu8; 32768];
        rom[0] = 0x00;
        rom[1] = 0x01;
        rom[0x100] = 0xCB;
        rom[0x101] = 0xFE;
        tempfile_path::Temp::with(&rom)
    }

    /// A file in the temporary folder, removed when dropped.
    mod tempfile_path {
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicU32, Ordering};

        pub struct Temp(pub PathBuf);

        impl Temp {
            pub fn with(bytes: &[u8]) -> Temp {
                static NEXT: AtomicU32 = AtomicU32::new(0);
                let name = format!("hondaecu-serve-{}-{}.bin", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
                let path = std::env::temp_dir().join(name);
                std::fs::write(&path, bytes).unwrap();
                Temp(path)
            }

            pub fn path(&self) -> &str {
                self.0.to_str().unwrap()
            }
        }

        impl Drop for Temp {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
    }

    #[test]
    fn on_one_wire_the_program_hears_its_own_bytes_and_on_two_it_does_not() {
        let rom = idle_rom();
        for (one_wire, heard) in [(true, vec![0x20, 0x05, 0x10]), (false, vec![])] {
            let server = quiet_server(rom.path(), if one_wire { &["--one-wire"] } else { &[] });
            let (address, quit) = (server.line_address().unwrap(), Arc::clone(&server.quit));
            let running = thread::spawn(move || server.run());
            let mut line = TcpStream::connect(address).unwrap();
            line.write_all(&[0x20, 0x05, 0x10]).unwrap();
            assert_eq!(read_bytes(&mut line, 3), heard, "one wire: {one_wire}");
            quit.store(true, Ordering::Relaxed);
            assert_eq!(running.join().unwrap().0, Ended::Asked);
        }
    }

    #[test]
    fn the_control_channel_answers_every_line() {
        let rom = idle_rom();
        let server = quiet_server(rom.path(), &[]);
        let (address, quit) = (server.control_address().unwrap(), Arc::clone(&server.quit));
        let running = thread::spawn(move || server.run());
        let mut control = TcpStream::connect(address).unwrap();
        control.write_all(b"rpm=3000 map=60 tps=20\n\nrpm=fast\nheadlights\n").unwrap();
        let mut answers = BufReader::new(control.try_clone().unwrap()).lines();
        assert_eq!(answers.next().unwrap().unwrap(), "ok");
        assert_eq!(answers.next().unwrap().unwrap(), "error: \"fast\" is not a number or from..to");
        assert_eq!(answers.next().unwrap().unwrap(), "error: unknown switch \"headlights\"");
        quit.store(true, Ordering::Relaxed);
        drop(control);
        assert_eq!(running.join().unwrap().0, Ended::Asked);
    }

    #[test]
    fn a_rom_that_stops_executing_ends_the_run() {
        let mut bytes = vec![0xFFu8; 32768];
        (bytes[0], bytes[1], bytes[0x100]) = (0x00, 0x01, 0xB4);
        let rom = tempfile_path::Temp::with(&bytes);
        let (ended, _) = quiet_server(rom.path(), &[]).run();
        assert!(matches!(&ended, Ended::Stopped(why) if why.contains("undefined opcode") && why.contains("key on")), "{ended:?}");
    }

    /// One Ostrich frame, its checksum added when it has one, and its reply
    /// of `count` bytes.
    fn frame(ostrich: &mut TcpStream, bytes: &[u8], count: usize) -> Vec<u8> {
        let mut framed = bytes.to_vec();
        if bytes != b"VV" {
            framed.push(bytes.iter().fold(0u8, |sum, b| sum.wrapping_add(*b)));
        }
        ostrich.write_all(&framed).unwrap();
        read_bytes(ostrich, count)
    }

    #[test]
    fn a_write_through_the_ostrich_mends_a_stopped_rom_and_the_ecu_powers_up_again() {
        // B4h at the reset address is no instruction: the ECU stops at once.
        let mut bytes = vec![0xFFu8; 32768];
        (bytes[0], bytes[1], bytes[0x100], bytes[0x101]) = (0x00, 0x01, 0xB4, 0xFE);
        let rom = tempfile_path::Temp::with(&bytes);
        let server = quiet_server(rom.path(), &["--ostrich-tcp", "0"]);
        let (address, quit) = (server.ostrich_address().unwrap(), Arc::clone(&server.quit));
        let running = thread::spawn(move || server.run());
        let mut ostrich = TcpStream::connect(address).unwrap();
        assert_eq!(frame(&mut ostrich, b"VV", 3), [0x14, 0x04, 0x4F]);
        // `W`, one byte, at emulator address 8100h = ROM 0100h: CBh makes
        // the two bytes a jump to itself.
        assert_eq!(frame(&mut ostrich, &[b'W', 1, 0x81, 0x00, 0xCB], 1), b"O");
        thread::sleep(Duration::from_millis(100));
        quit.store(true, Ordering::Relaxed);
        let (ended, image) = running.join().unwrap();
        assert_eq!(ended, Ended::Asked);
        assert_eq!(image[0x100..0x102], [0xCB, 0xFE]);
    }

    /// ROM 230's tester request for entries 16 to 27 of its RAM list
    /// (docs/SERIAL.md), asked over the socket until the ROM has set the port
    /// up and answers. Returns the reply without the request's own bytes.
    #[cfg(feature = "p28-rom")]
    fn ask(line: &mut TcpStream) -> Vec<u8> {
        const REQUEST: [u8; 5] = [0x20, 0x05, 0x10, 0x0C, 0xBF];
        for _ in 0..50 {
            line.write_all(&REQUEST).unwrap();
            let heard = read_bytes(line, REQUEST.len() + 15);
            if heard.len() == REQUEST.len() + 15 {
                assert_eq!(heard[..REQUEST.len()], REQUEST);
                return heard[REQUEST.len()..].to_vec();
            }
        }
        panic!("the ROM never answered");
    }

    #[test]
    #[cfg_attr(not(feature = "p28-rom"), ignore = "needs the p28-rom feature and HONDAECU_P28_ROM")]
    fn rom_230_answers_its_tester_request_over_the_socket() {
        #[cfg(feature = "p28-rom")]
        {
            let server = quiet_server(&crate::fixtures::p28_rom_path(), &["--one-wire"]);
            let (address, control, quit) = (server.line_address().unwrap(), server.control_address().unwrap(), Arc::clone(&server.quit));
            let running = thread::spawn(move || server.run());
            let mut line = TcpStream::connect(address).unwrap();

            // Command AND 1Fh, the length, twelve RAM bytes, and a checksum
            // that brings the sum to 0.
            let idle = ask(&mut line);
            assert_eq!(idle[..2], [0x00, 0x0F]);
            assert_eq!(idle.iter().fold(0u8, |sum, b| sum.wrapping_add(*b)), 0);

            // Other inputs through the control channel, and the same request
            // is answered with other RAM values.
            let mut control = TcpStream::connect(control).unwrap();
            control.write_all(b"rpm=3000 map=60 tps=20 ect=40\n").unwrap();
            let mut answer = String::new();
            BufReader::new(control.try_clone().unwrap()).read_line(&mut answer).unwrap();
            assert_eq!(answer, "ok\n");
            let mut driven = ask(&mut line);
            for _ in 0..50 {
                if driven != idle {
                    break;
                }
                driven = ask(&mut line);
            }
            assert_eq!(driven[..2], [0x00, 0x0F]);
            assert_eq!(driven.iter().fold(0u8, |sum, b| sum.wrapping_add(*b)), 0);
            assert_ne!(driven[2..14], idle[2..14]);

            quit.store(true, Ordering::Relaxed);
            assert_eq!(running.join().unwrap().0, Ended::Asked);
        }
    }
}
