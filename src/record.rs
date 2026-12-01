//! The `record` command: run a ROM on the modelled box through a drive and
//! write what it was seen to do, every 10 ms of ECU time, as CSV.
//!
//! `check` gives a verdict on one fixed drive. `record` gives the numbers:
//! the injector pulse widths, the edges of the ignition output, the idle
//! valve duty, the board outputs and any RAM bytes asked for, slice by
//! slice, on that same drive or on one described in a file. Nothing is
//! judged. See docs/RECORD.md.

use std::io::Write;

use crate::bench::Bench;
use crate::bus::{CPU_HZ, P28_ADC_EGR, RAM_SIZE};
use crate::car::Setup;
use crate::check;
use crate::engine::EngineState;
use crate::gearbox;
use crate::ppi82c55::{PORT_B, PORT_C};
use crate::script::{self, SLICE_SECONDS};
use crate::wiring::{apply_engine, apply_static, apply_switches, Switches};

pub const USAGE: &str = "\
Usage: hondaecu-cli record <rom.bin> <out.csv> [options]
  --drive <file>                     the drive to run; default: the drive of `check`, without its code read-out
  --ram <a,b,c-d>                    also record these RAM bytes (hex addresses and ranges)
  --ram-summary <file>               also write, for every leg, the least, greatest, mean and last value of every RAM byte
  --pc-summary <file>                also write, for every leg, how many times each instruction ran
  --table-reads <file>               also write, for every leg, which instruction read which byte of the
                                     table range, how often, and the RAM byte first written after the read
  --table-range <lo-hi>              the addresses --table-reads watches (hex); default 6000-7FFF
  --serial-out <file>                also write, for every leg, each byte on the serial line: what the ECU
                                     sent and what serial= sent it, with the time its stop bit ended
  --ecu p28|p30                      as for check
  --board-gearbox manual|automatic   as for check
  --car <preset|file>                as for check
  --set key=value                    as for check; may be repeated
A drive file has one leg per line: name; seconds; settings. A setting is input=value or
input=from..to (rpm, map, tps, ect, iat, vbatt, o2, speed) or a switch (starter, ac, in_gear, d3,
brake, service_connector) or shift (an A/T controller signals a shift at the start of the leg)
or serial=<hex bytes> (comma separated, a..b for a run of bytes), sent to the ECU's serial port
at the start of the leg. rpm and map are required; see docs/RECORD.md and docs/GEARBOX.md.
Exit status: 0 recorded, 1 the ROM stopped executing, 2 bad command line or unreadable file.";

/// One stretch of a drive. Every input runs from its first value to its
/// second, linearly in time, stepped once per slice.
#[derive(Debug, Clone, PartialEq)]
pub struct Leg {
    pub name: String,
    pub seconds: f64,
    pub rpm: (f64, f64),
    pub map_kpa: (f64, f64),
    pub tps_pct: (f64, f64),
    pub ect_celsius: (f64, f64),
    pub iat_celsius: (f64, f64),
    pub vbatt_volts: (f64, f64),
    pub o2_volts: (f64, f64),
    pub speed_kmh: (f64, f64),
    /// Volts a device drives on connector D17 (the EGR lift sensor input,
    /// A/D channel 3). `None` leaves the pin as the board and `egr` have it.
    pub d17_volts: Option<(f64, f64)>,
    /// The knock level a P30 box's knock board reports (0..127), when the
    /// setup has one with its sensor.
    pub knock_level: (f64, f64),
    pub switches: Switches,
    /// Bytes a tester puts on the serial line at the start of the leg.
    pub serial: Vec<u8>,
    /// An A/T controller signals a shift on the D4 and D3 lines at the start
    /// of the leg (`gearbox::shift_lines`).
    pub shift: bool,
}

impl Leg {
    /// A leg at one engine speed and manifold pressure with everything else
    /// at rest: closed throttle, standing still, no switch, the coolant warm
    /// as in `check`, and the intake air, battery and oxygen sensor where
    /// `EngineState::new` puts them, which is where `check` leaves them.
    pub fn at_rest(name: &str, seconds: f64, rpm: (f64, f64), map_kpa: (f64, f64)) -> Leg {
        let rest = EngineState::new();
        let still = |v: f64| (v, v);
        Leg {
            name: name.to_string(),
            seconds,
            rpm,
            map_kpa,
            tps_pct: still(0.0),
            ect_celsius: still(script::WARM_ECT_CELSIUS),
            iat_celsius: still(rest.iat_celsius),
            vbatt_volts: still(rest.vbatt_volts),
            o2_volts: still(rest.o2_volts),
            speed_kmh: still(0.0),
            d17_volts: None,
            knock_level: still(0.0),
            switches: Switches::default(),
            serial: Vec::new(),
            shift: false,
        }
    }
}

/// The drive `check` runs for `setup`, without the code read-out: that stage
/// only waits for the lamp to blink.
pub fn check_drive(setup: &Setup) -> Vec<Leg> {
    script::stages(setup)
        .into_iter()
        .filter(|stage| stage.name != script::CODE_READ_OUT)
        .map(|stage| Leg {
            tps_pct: (stage.tps_pct, stage.tps_pct),
            ect_celsius: (stage.ect_celsius, stage.ect_celsius),
            speed_kmh: (stage.speed_kmh, stage.speed_kmh),
            switches: stage.switches,
            ..Leg::at_rest(stage.name, stage.seconds, stage.rpm, (stage.map_kpa, stage.map_kpa))
        })
        .collect()
}

/// `value` or `from..to`.
fn parse_range(value: &str) -> Option<(f64, f64)> {
    let number = |s: &str| s.trim().parse::<f64>().ok().filter(|v| v.is_finite());
    match value.split_once("..") {
        Some((from, to)) => Some((number(from)?, number(to)?)),
        None => number(value).map(|v| (v, v)),
    }
}

/// `serial=` bytes: hex, comma separated, `a..b` for every byte from a to b
/// in either direction.
fn parse_serial(value: &str) -> Result<Vec<u8>, String> {
    let byte = |s: &str| {
        u8::from_str_radix(s.trim().trim_start_matches("0x"), 16)
            .map_err(|_| format!("\"{s}\" is not a byte in hex"))
    };
    let mut bytes = Vec::new();
    for item in value.split(',') {
        match item.split_once("..") {
            Some((from, to)) => {
                let (from, to) = (byte(from)?, byte(to)?);
                if from <= to {
                    bytes.extend(from..=to);
                } else {
                    bytes.extend((to..=from).rev());
                }
            }
            None => bytes.push(byte(item)?),
        }
    }
    Ok(bytes)
}

/// The settings of one leg, put into `leg`: `input=value`, `input=from..to`,
/// `serial=<hex bytes>` or the name of a switch, separated by spaces. Returns
/// whether `rpm` and `map` were among them.
pub fn parse_settings(settings: &str, leg: &mut Leg) -> Result<(bool, bool), String> {
    let (mut rpm, mut map) = (false, false);
    for setting in settings.split_whitespace() {
        let Some((input, value)) = setting.split_once('=') else {
            match setting {
                "starter" => leg.switches.starter = true,
                "ac" => leg.switches.ac = true,
                "in_gear" => leg.switches.in_gear = true,
                "d3" => leg.switches.d3 = true,
                "brake" => leg.switches.brake = true,
                "service_connector" => leg.switches.service_connector = true,
                "shift" => leg.shift = true,
                other => return Err(format!("unknown switch \"{other}\"")),
            }
            continue;
        };
        if input == "serial" {
            leg.serial.extend(parse_serial(value)?);
            continue;
        }
        let range = parse_range(value).ok_or_else(|| format!("\"{value}\" is not a number or from..to"))?;
        match input {
            "rpm" => (leg.rpm, rpm) = (range, true),
            "map" => (leg.map_kpa, map) = (range, true),
            "tps" => leg.tps_pct = range,
            "ect" => leg.ect_celsius = range,
            "iat" => leg.iat_celsius = range,
            "vbatt" => leg.vbatt_volts = range,
            "o2" => leg.o2_volts = range,
            "speed" => leg.speed_kmh = range,
            "d17" => leg.d17_volts = Some(range),
            "knock" => leg.knock_level = range,
            other => return Err(format!("unknown input \"{other}\"")),
        }
    }
    Ok((rpm, map))
}

/// A drive file: one leg per line, `name; seconds; settings`. `#` starts a
/// comment and blank lines are skipped. A setting is `input=value`,
/// `input=from..to` or the name of a switch. `rpm` and `map` must be given;
/// every other input rests where `Leg::at_rest` puts it. Errors name the line.
pub fn parse_drive(text: &str) -> Result<Vec<Leg>, String> {
    let mut legs = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let bad = |what: String| format!("line {}: {what}", index + 1);
        let parts: Vec<&str> = line.split(';').map(str::trim).collect();
        let [name, seconds, settings] = parts[..] else {
            return Err(bad("expected `name; seconds; settings`".to_string()));
        };
        if name.is_empty() {
            return Err(bad("the leg has no name".to_string()));
        }
        let seconds = seconds
            .parse::<f64>()
            .ok()
            .filter(|s| s.is_finite() && *s >= SLICE_SECONDS)
            .ok_or_else(|| bad(format!("\"{seconds}\" is not a number of seconds of at least {SLICE_SECONDS}")))?;
        let mut leg = Leg::at_rest(name, seconds, (0.0, 0.0), (0.0, 0.0));
        let (rpm, map) = parse_settings(settings, &mut leg).map_err(bad)?;
        if !rpm || !map {
            return Err(bad("a leg needs rpm and map".to_string()));
        }
        legs.push(leg);
    }
    if legs.is_empty() {
        return Err("the drive has no legs".to_string());
    }
    Ok(legs)
}

/// `a,b,c-d` in hex: RAM addresses and inclusive ranges, in the order given.
pub fn parse_ram_list(list: &str) -> Result<Vec<u16>, String> {
    let address = |s: &str| {
        u16::from_str_radix(s.trim().trim_start_matches("0x"), 16)
            .ok()
            .filter(|&a| (a as usize) < RAM_SIZE)
            .ok_or_else(|| format!("\"{s}\" is not a RAM address below {RAM_SIZE:X}h"))
    };
    let mut addresses = Vec::new();
    for item in list.split(',').filter(|item| !item.trim().is_empty()) {
        match item.split_once('-') {
            Some((from, to)) => {
                let (from, to) = (address(from)?, address(to)?);
                if from > to {
                    return Err(format!("\"{item}\" runs backwards"));
                }
                addresses.extend(from..=to);
            }
            None => addresses.push(address(item)?),
        }
    }
    Ok(addresses)
}

/// The edges of the ignition output, placed on the crank as they happen.
#[derive(Debug, Default)]
struct IgnitionWatch {
    rose_at: Option<u64>,
    fell_at: Option<u64>,
    rise_degrees: Option<f64>,
    fall_degrees: Option<f64>,
    /// How long the output was high before it last fell, and low before it
    /// last rose.
    high_us: Option<f64>,
    low_us: Option<f64>,
}

impl IgnitionWatch {
    /// Called after every instruction: an edge is placed with the engine
    /// speed of the moment it happened.
    fn observe(&mut self, bench: &Bench) {
        let microseconds = |from: Option<u64>, to: Option<u64>| match (from, to) {
            (Some(from), Some(to)) if from <= to => Some((to - from) as f64 * 1e6 / CPU_HZ as f64),
            _ => None,
        };
        if bench.bus.ignition_rose_at != self.rose_at {
            self.rose_at = bench.bus.ignition_rose_at;
            self.rise_degrees = self.rose_at.and_then(|c| bench.engine.degrees_after_tdc_signal(c, CPU_HZ));
            self.low_us = microseconds(self.fell_at, self.rose_at);
        }
        if bench.bus.ignition_fell_at != self.fell_at {
            self.fell_at = bench.bus.ignition_fell_at;
            self.fall_degrees = self.fell_at.and_then(|c| bench.engine.degrees_after_tdc_signal(c, CPU_HZ));
            self.high_us = microseconds(self.rose_at, self.fell_at);
        }
    }
}

/// Least, greatest, sum and last of every RAM byte over the slices of a leg.
struct RamSummary {
    least: [u8; RAM_SIZE],
    greatest: [u8; RAM_SIZE],
    sum: [u64; RAM_SIZE],
    last: [u8; RAM_SIZE],
    samples: u64,
}

impl RamSummary {
    fn new() -> RamSummary {
        RamSummary { least: [0xFF; RAM_SIZE], greatest: [0; RAM_SIZE], sum: [0; RAM_SIZE], last: [0; RAM_SIZE], samples: 0 }
    }

    fn sample(&mut self, ram: &[u8; RAM_SIZE]) {
        for (i, &byte) in ram.iter().enumerate() {
            self.least[i] = self.least[i].min(byte);
            self.greatest[i] = self.greatest[i].max(byte);
            self.sum[i] += byte as u64;
        }
        self.last = *ram;
        self.samples += 1;
    }

    fn write(&self, leg: &str, out: &mut dyn Write) -> std::io::Result<()> {
        for i in 0..RAM_SIZE {
            let mean = self.sum[i] as f64 / self.samples.max(1) as f64;
            writeln!(out, "{},{:03X},{},{},{:.3},{}", csv_text(leg), i, self.least[i], self.greatest[i], mean, self.last[i])?;
        }
        Ok(())
    }
}

/// A name as a CSV field: quoted when it holds a comma or a quote.
fn csv_text(text: &str) -> String {
    if text.contains([',', '"']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_string()
    }
}

fn optional<T: std::fmt::Display>(value: Option<T>) -> String {
    value.map_or_else(String::new, |v| v.to_string())
}

/// The columns of the recording, before those of `--ram`.
pub const COLUMNS: &str = "t,leg,rpm,map_kpa,tps_pct,ect_c,iat_c,vbatt,o2_v,speed_kmh,\
inj1_us,inj2_us,inj3_us,inj4_us,inj_opens,ign_falls,ign_rise_deg,ign_fall_deg,ign_low_us,ign_high_us,iacv_duty_pct,port_b,port_c,breaks";

/// What a recording came to.
#[derive(Debug, Clone, PartialEq)]
pub struct Recorded {
    pub lines: usize,
    pub seconds: f64,
    /// Why execution stopped, when it did.
    pub stopped: Option<String>,
}

/// Where the per-leg reports of a recording go; each is optional.
#[derive(Default)]
pub struct Reports<'a> {
    /// Least, greatest, mean and last of every RAM byte.
    pub ram_summary: Option<&'a mut dyn Write>,
    /// How many times each instruction ran.
    pub pc_summary: Option<&'a mut dyn Write>,
    /// Which instruction read which byte of `table_range`, and where the value went.
    pub table_reads: Option<&'a mut dyn Write>,
    /// The code-space addresses `table_reads` watches, both ends included.
    pub table_range: (u16, u16),
    /// Every byte on the serial line: what the ECU sent and what the drive's
    /// `serial=` settings sent it.
    pub serial_out: Option<&'a mut dyn Write>,
}

/// How many instructions after a table read a RAM write still counts as the
/// place the value went: a lookup routine returns its result within this many.
const STORE_WINDOW: u32 = 24;

/// The table reads of one leg: (instruction, byte read) -> (times, RAM byte
/// the value went to -> times).
#[derive(Default)]
struct TableReads {
    seen: std::collections::BTreeMap<(u16, u16), (u64, std::collections::BTreeMap<u16, u64>)>,
    pending: Option<Pending>,
}

/// A read whose destination is not known yet.
struct Pending {
    key: (u16, u16),
    /// The stack pointer at the read: a table is mostly read inside a lookup
    /// routine, and its result is stored by the caller once the routine has
    /// returned, with the stack pointer above this.
    ssp: u16,
    /// The first RAM write at the same stack depth: the destination of a read
    /// made by the caller itself, used if no write follows a return.
    same_depth: Option<u16>,
    /// The stack pointer once the routine that made the read has returned.
    caller: Option<u16>,
    age: u32,
}

impl TableReads {
    /// Account for the accesses of the instruction at `pc`, which just ran;
    /// `ssp` is the stack pointer it ran with (sampled before it: an interrupt
    /// taken in the same step would otherwise lend it the interrupt's depth). Instruction fetches (within 8
    /// bytes of `pc`) and the second byte of a word read are not counted as
    /// reads; writes to the register bank, to the live pointing registers (X1,
    /// X2, DP, USP: 8 bytes at 80h + 8 x SCB, which stepping through a table
    /// writes) and to the stack are not counted as the place a value went.
    fn instruction(&mut self, pc: u16, bus: &mut crate::bus::Bus, range: (u16, u16), bank: u16, pointers: u16, ssp: u16) {
        let Some(log) = bus.access.as_deref_mut() else { return };
        let code = std::mem::take(log.code.get_mut());
        let writes: Vec<u16> = log
            .writes
            .drain(..)
            .map(|w| w.addr)
            .filter(|&a| {
                a.wrapping_sub(bank) >= 16
                    && a.wrapping_sub(pointers) >= 8
                    && a.wrapping_sub(ssp.wrapping_sub(32)) >= 48
                    && (0x80..0x400).contains(&a)
            })
            .collect();
        log.reads.clear();
        if let Some(p) = self.pending.as_mut() {
            p.age += 1;
            // The first time the stack is above the read's, the lookup has
            // returned: that is the caller's level. Writes below it (an
            // interrupt that comes after) are not the caller's.
            if ssp > p.ssp && p.caller.is_none() {
                p.caller = Some(ssp);
            }
            if let Some(&to) = writes.first() {
                match p.caller {
                    Some(level) if ssp >= level => {

                        let key = p.key;
                        self.pending = None;
                        self.stored(key, to);
                    }
                    None if ssp == p.ssp && p.same_depth.is_none() => p.same_depth = Some(to),
                    _ => {}
                }
            }
            if self.pending.as_ref().is_some_and(|p| p.age > STORE_WINDOW) {
                self.settle();
            }
        }
        let mut last = None;
        for (addr, _) in code {
            let fetch = addr.wrapping_sub(pc) < 8;
            let second = last == Some(addr.wrapping_sub(1));
            last = Some(addr);
            if fetch || second || addr < range.0 || addr > range.1 {
                continue;
            }
            self.settle();
            self.seen.entry((pc, addr)).or_default().0 += 1;
            self.pending = Some(Pending { key: (pc, addr), ssp, same_depth: None, caller: None, age: 0 });
        }
    }

    /// Give up waiting for a return: a same-depth write, if any, is the destination.
    fn settle(&mut self) {
        if let Some(Pending { key, same_depth: Some(to), .. }) = self.pending.take() {
            self.stored(key, to);
        }
    }

    fn stored(&mut self, key: (u16, u16), to: u16) {
        *self.seen.entry(key).or_default().1.entry(to).or_default() += 1;
    }

    fn write(&self, leg: &str, report: &mut dyn Write) -> std::io::Result<()> {
        for ((pc, addr), (times, stores)) in &self.seen {
            let (to, share) = match stores.iter().max_by_key(|(_, n)| **n) {
                Some((to, n)) => (format!("{to:03X}"), format!("{:.0}", *n as f64 * 100.0 / *times as f64)),
                None => (String::new(), String::new()),
            };
            writeln!(report, "{},{pc:04X},{addr:04X},{times},{to},{share}", csv_text(leg))?;
        }
        Ok(())
    }
}

/// Put the engine and switches where `leg` has them `progress` (0 to 1) of
/// the way through it, and the sensors on the bus.
pub fn set_inputs(bench: &mut Bench, setup: &Setup, leg: &Leg, progress: f64) {
    let at = |range: (f64, f64)| range.0 + (range.1 - range.0) * progress;
    let engine = &mut bench.engine;
    engine.rpm = at(leg.rpm);
    engine.map_kpa = at(leg.map_kpa);
    engine.tps_pct = at(leg.tps_pct);
    engine.ect_celsius = at(leg.ect_celsius);
    engine.iat_celsius = at(leg.iat_celsius);
    engine.vbatt_volts = at(leg.vbatt_volts);
    engine.o2_volts = at(leg.o2_volts);
    engine.speed_kmh = at(leg.speed_kmh);
    bench.engine.sync_sensors_to_bus(&mut bench.bus);
    // A device on D17 drives the pin through the board's series resistor; the
    // A/D input draws no current, so the pin reads the device's voltage.
    if let Some(volts) = leg.d17_volts {
        bench.bus.adc_inputs[P28_ADC_EGR] = (at(volts) / 5.0 * 1023.0).round().clamp(0.0, 1023.0) as u16;
    }
    apply_switches(&mut bench.bus, setup, &leg.switches);
    bench.bus.knock.level = at(leg.knock_level).round().clamp(0.0, 127.0) as u8;
    if leg.shift {
        gearbox::apply_shift_lines(&mut bench.bus, setup, gearbox::shift_lines(progress * leg.seconds));
    }
}

/// Run `legs` on a freshly built `bench` wired as `setup`, writing one line
/// per slice to `out` and the per-leg `reports` that were asked for. A leg
/// the ROM stops in is cut short there and ends the recording.
pub fn record(
    bench: &mut Bench,
    setup: &Setup,
    legs: &[Leg],
    ram: &[u16],
    out: &mut dyn Write,
    mut reports: Reports,
) -> std::io::Result<Recorded> {
    apply_static(&mut bench.bus, setup);
    apply_engine(&mut bench.engine, setup);

    write!(out, "{COLUMNS}")?;
    for address in ram {
        write!(out, ",ram_{address:03X}")?;
    }
    writeln!(out)?;
    if let Some(report) = reports.ram_summary.as_deref_mut() {
        writeln!(report, "leg,address,least,greatest,mean,last")?;
    }
    if let Some(report) = reports.pc_summary.as_deref_mut() {
        writeln!(report, "leg,address,times")?;
    }
    if let Some(report) = reports.table_reads.as_deref_mut() {
        writeln!(report, "leg,instruction,address,times,stored_to,stored_pct")?;
        bench.bus.access = Some(Box::new(crate::bus::AccessLog { on: true, ..Default::default() }));
    }
    let range = reports.table_range;
    if let Some(report) = reports.serial_out.as_deref_mut() {
        writeln!(report, "leg,t,from,byte,received")?;
    }
    // A drive that sends serial bytes has a tester on the line, and the line
    // is one wire: the ECU hears its own bytes (`uart.rs`, "Echo"). A drive
    // without serial bytes has nothing on it and runs as it always did.
    if legs.iter().any(|leg| !leg.serial.is_empty()) {
        bench.bus.uart.echo = true;
    }

    let mut ignition = IgnitionWatch::default();
    let mut lines = 0;
    let mut stopped = None;
    for leg in legs {
        let slices = (leg.seconds / SLICE_SECONDS).round().max(1.0) as usize;
        let mut ram_summary = RamSummary::new();
        // Indexed by program address; counted only when the report is wanted.
        let mut executed = reports.pc_summary.is_some().then(|| vec![0u32; 0x1_0000]);
        let mut table_reads = reports.table_reads.is_some().then(TableReads::default);
        // The instruction that just ran is the one `cpu.pc` pointed at before it.
        let mut ran = bench.cpu.pc;
        let mut ran_ssp = bench.cpu.ssp;
        let line_from = bench.bus.uart.log.len();
        bench.bus.uart.send(&leg.serial);
        for slice in 0..slices {
            set_inputs(bench, setup, leg, slice as f64 / slices as f64);

            // After every instruction: `cpu.pc` is the one about to run.
            let running = bench.run_observed(SLICE_SECONDS, |b| {
                ignition.observe(b);
                if let Some(executed) = executed.as_mut() {
                    executed[b.cpu.pc as usize] += 1;
                }
                if let Some(reads) = table_reads.as_mut() {
                    let (bank, pointers) = (b.cpu.bank_base(), 0x80 + b.cpu.scb() * 8);
                    reads.instruction(ran, &mut b.bus, range, bank, pointers, ran_ssp);
                }
                ran = b.cpu.pc;
                ran_ssp = b.cpu.ssp;
            });

            let engine = &bench.engine;
            let bus = &bench.bus;
            let pulse = bus.injector_last_pulse_us;
            let port = |p| optional(bus.ppi.output(p).map(|byte| format!("{byte:02X}")));
            write!(
                out,
                "{:.2},{},{:.0},{:.1},{:.1},{:.1},{:.1},{:.2},{:.2},{:.1},{},{},{},{},{},{},{},{},{},{},{:.1},{},{},{}",
                bench.seconds(),
                csv_text(&leg.name),
                engine.rpm,
                engine.map_kpa,
                engine.tps_pct,
                engine.ect_celsius,
                engine.iat_celsius,
                engine.vbatt_volts,
                engine.o2_volts,
                engine.speed_kmh,
                pulse[0],
                pulse[1],
                pulse[2],
                pulse[3],
                bus.injector_open_count.iter().sum::<u64>(),
                bus.ignition_event_count,
                optional(ignition.rise_degrees.map(|d| format!("{d:.1}"))),
                optional(ignition.fall_degrees.map(|d| format!("{d:.1}"))),
                optional(ignition.low_us.map(|us| format!("{us:.0}"))),
                optional(ignition.high_us.map(|us| format!("{us:.0}"))),
                bus.iacv_duty_cycle_pct,
                port(PORT_B),
                port(PORT_C),
                bench.log.break_count,
            )?;
            for &address in ram {
                write!(out, ",{}", bus.ram[address as usize])?;
            }
            writeln!(out)?;
            lines += 1;
            ram_summary.sample(&bench.bus.ram);

            if !running {
                stopped = bench.log.stop.as_ref().map(|(t, stop)| format!("{stop} at {t:.2} s, in \"{}\"", leg.name));
                break;
            }
        }
        if let Some(report) = reports.ram_summary.as_deref_mut() {
            ram_summary.write(&leg.name, report)?;
        }
        if let Some(report) = reports.serial_out.as_deref_mut() {
            for byte in &bench.bus.uart.log[line_from..] {
                writeln!(
                    report,
                    "{},{:.6},{},{:02X},{}",
                    csv_text(&leg.name),
                    byte.at as f64 / CPU_HZ as f64,
                    if byte.from_ecu { "ecu" } else { "tester" },
                    byte.byte,
                    if byte.received { "yes" } else { "no" },
                )?;
            }
        }
        if let (Some(report), Some(reads)) = (reports.table_reads.as_deref_mut(), &table_reads) {
            reads.write(&leg.name, report)?;
        }
        if let (Some(report), Some(executed)) = (reports.pc_summary.as_deref_mut(), &executed) {
            for (address, &times) in executed.iter().enumerate().filter(|(_, times)| **times > 0) {
                writeln!(report, "{},{address:04X},{times}", csv_text(&leg.name))?;
            }
        }
        if stopped.is_some() {
            break;
        }
    }
    Ok(Recorded { lines, seconds: bench.seconds(), stopped })
}

#[derive(Debug, Clone, PartialEq)]
pub struct Args {
    pub rom: String,
    pub out: String,
    pub drive: Option<String>,
    pub ram: Vec<u16>,
    pub ram_summary: Option<String>,
    pub pc_summary: Option<String>,
    pub table_reads: Option<String>,
    pub table_range: (u16, u16),
    pub serial_out: Option<String>,
    pub car: Option<String>,
    pub sets: Vec<(String, String)>,
}

/// `args[0]` is the command name and is skipped.
pub fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut files = Vec::new();
    let mut parsed = Args { rom: String::new(), out: String::new(), drive: None, ram: Vec::new(), ram_summary: None, pc_summary: None, table_reads: None, table_range: (0x6000, 0x7FFF), serial_out: None, car: None, sets: Vec::new() };
    let mut it = args.iter().skip(1);
    while let Some(arg) = it.next() {
        let mut value = |flag: &str| it.next().cloned().ok_or_else(|| format!("{flag} needs a value"));
        match arg.as_str() {
            "--drive" => parsed.drive = Some(value("--drive")?),
            "--ram" => parsed.ram.extend(parse_ram_list(&value("--ram")?)?),
            "--ram-summary" => parsed.ram_summary = Some(value("--ram-summary")?),
            "--pc-summary" => parsed.pc_summary = Some(value("--pc-summary")?),
            "--table-reads" => parsed.table_reads = Some(value("--table-reads")?),
            "--serial-out" => parsed.serial_out = Some(value("--serial-out")?),
            "--table-range" => {
                let text = value("--table-range")?;
                let bad = || format!("--table-range needs lo-hi in hex, got \"{text}\"");
                let (lo, hi) = text.split_once('-').ok_or_else(bad)?;
                let lo = u16::from_str_radix(lo.trim(), 16).map_err(|_| bad())?;
                let hi = u16::from_str_radix(hi.trim(), 16).map_err(|_| bad())?;
                if lo > hi {
                    return Err(bad());
                }
                parsed.table_range = (lo, hi);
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
        1 => return Err("no output file given".to_string()),
        2 => {}
        _ => return Err(format!("unexpected extra argument \"{}\"", files[2])),
    }
    parsed.out = files.pop().unwrap_or_default();
    parsed.rom = files.pop().unwrap_or_default();
    Ok(parsed)
}

/// The whole command. Returns the exit status.
pub fn run(args: &[String], out: &mut impl Write, err: &mut impl Write) -> i32 {
    if args.iter().skip(1).any(|a| a == "--help" || a == "-h") {
        let _ = writeln!(out, "{USAGE}");
        return 0;
    }
    let args = match parse_args(args) {
        Ok(args) => args,
        Err(e) => {
            let _ = writeln!(err, "{e}\n{USAGE}");
            return 2;
        }
    };
    let mut bench = match Bench::from_file(&args.rom) {
        Ok(bench) => bench,
        Err(e) => {
            let _ = writeln!(err, "cannot use ROM {}: {e}", args.rom);
            return 2;
        }
    };
    if let Some(note) = &bench.rom_note {
        let _ = writeln!(err, "ROM note: {note}");
    }
    let car = check::Args {
        rom: args.rom.clone(),
        car: args.car.clone(),
        sets: args.sets.clone(),
        report: None,
        no_prompt: true,
        no_why: true,
    };
    let mut setup = match check::build_setup(&car, None) {
        Ok(setup) => setup,
        Err(e) => {
            let _ = writeln!(err, "{e}");
            return 2;
        }
    };
    check::settle_board_gearbox(&mut setup);
    let legs = match &args.drive {
        None => check_drive(&setup),
        Some(path) => {
            let parsed = std::fs::read_to_string(path)
                .map_err(|e| format!("cannot read drive file {path}: {e}"))
                .and_then(|text| {
                    // Windows Notepad saves UTF-8 with a byte-order mark.
                    parse_drive(text.strip_prefix('\u{feff}').unwrap_or(&text)).map_err(|e| format!("drive file {path}: {e}"))
                });
            match parsed {
                Ok(legs) => legs,
                Err(e) => {
                    let _ = writeln!(err, "{e}");
                    return 2;
                }
            }
        }
    };

    let create = |path: &str| std::fs::File::create(path).map(std::io::BufWriter::new).map_err(|e| format!("cannot write {path}: {e}"));
    let mut csv = match create(&args.out) {
        Ok(file) => file,
        Err(e) => {
            let _ = writeln!(err, "{e}");
            return 2;
        }
    };
    let open_report = |path: &Option<String>| path.as_deref().map(create).transpose();
    let opened = [&args.ram_summary, &args.pc_summary, &args.table_reads, &args.serial_out].map(open_report);
    let [mut ram_summary, mut pc_summary, mut table_reads, mut serial_out] = match opened {
        [Ok(ram), Ok(pc), Ok(reads), Ok(serial)] => [ram, pc, reads, serial],
        [Err(e), ..] | [_, Err(e), ..] | [_, _, Err(e), _] | [.., Err(e)] => {
            let _ = writeln!(err, "{e}");
            return 2;
        }
    };
    let reports = Reports {
        ram_summary: ram_summary.as_mut().map(|file| file as &mut dyn Write),
        pc_summary: pc_summary.as_mut().map(|file| file as &mut dyn Write),
        table_reads: table_reads.as_mut().map(|file| file as &mut dyn Write),
        table_range: args.table_range,
        serial_out: serial_out.as_mut().map(|file| file as &mut dyn Write),
    };
    let recorded = record(&mut bench, &setup, &legs, &args.ram, &mut csv, reports).and_then(|recorded| {
        csv.flush()?;
        for report in [&mut ram_summary, &mut pc_summary, &mut table_reads, &mut serial_out].into_iter().flatten() {
            report.flush()?;
        }
        Ok(recorded)
    });
    match recorded {
        Ok(recorded) => {
            let _ = writeln!(
                out,
                "Recorded {} lines, {:.1} s of ECU time over {} legs, to {}",
                recorded.lines,
                recorded.seconds,
                legs.len(),
                args.out
            );
            match recorded.stopped {
                Some(stop) => {
                    let _ = writeln!(out, "The ROM stopped executing: {stop}");
                    1
                }
                None => 0,
            }
        }
        Err(e) => {
            let _ = writeln!(err, "cannot write the recording: {e}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_drive_file_gives_legs_with_ranges_switches_and_rest_values() {
        let legs = parse_drive(
            "# a comment\n\
             \n\
             cold crank; 1.5; rpm=300 map=90 ect=-10 starter   # trailing comment\n\
             sweep; 14; rpm=2000..9000 map=98 tps=100 speed=0..100 in_gear vbatt=11.5\n",
        )
        .unwrap();
        assert_eq!(legs.len(), 2);
        let crank = &legs[0];
        assert_eq!((crank.name.as_str(), crank.seconds), ("cold crank", 1.5));
        assert_eq!((crank.rpm, crank.map_kpa, crank.ect_celsius), ((300.0, 300.0), (90.0, 90.0), (-10.0, -10.0)));
        assert!(crank.switches.starter && !crank.switches.in_gear);
        // Not given: at rest.
        assert_eq!((crank.tps_pct, crank.speed_kmh), ((0.0, 0.0), (0.0, 0.0)));
        assert_eq!(crank.vbatt_volts, (14.2, 14.2));
        let sweep = &legs[1];
        assert_eq!((sweep.rpm, sweep.speed_kmh), ((2000.0, 9000.0), (0.0, 100.0)));
        assert_eq!((sweep.ect_celsius, sweep.vbatt_volts), ((88.0, 88.0), (11.5, 11.5)));
        assert!(sweep.switches.in_gear && !sweep.switches.starter);
    }

    #[test]
    fn shift_is_a_leg_setting_that_puts_the_shift_lines_on_the_latch() {
        use crate::bus::{P28_IN_AT_GEAR_DRIVE_3, P28_IN_AT_GEAR_DRIVE_4, P28_IN_AT_GEAR_POSITION};
        let legs = parse_drive("shift; 2; rpm=2500 map=60 speed=50 in_gear shift\ncruise; 2; rpm=2500 map=60 in_gear").unwrap();
        assert!(legs[0].shift && legs[0].switches.in_gear);
        assert!(!legs[1].shift);

        let setup = Setup::preset("stock-p28-automatic").unwrap();
        let mut bench = Bench::new(&vec![0xFF; 32768]);
        let lines = |bench: &mut Bench, leg: &Leg, t: f64| {
            set_inputs(bench, &setup, leg, t / leg.seconds);
            bench.bus.p28_input_port & (P28_IN_AT_GEAR_POSITION | P28_IN_AT_GEAR_DRIVE_3 | P28_IN_AT_GEAR_DRIVE_4)
        };
        assert_eq!(lines(&mut bench, &legs[0], 0.0), 0);
        assert_eq!(lines(&mut bench, &legs[0], gearbox::ARM_SECONDS), P28_IN_AT_GEAR_DRIVE_3);
        let recover = gearbox::ARM_SECONDS + gearbox::REDUCE_SECONDS;
        assert_eq!(lines(&mut bench, &legs[0], recover), P28_IN_AT_GEAR_DRIVE_3 | P28_IN_AT_GEAR_DRIVE_4);
        // Over: the selector, in D4, has the lines again.
        assert_eq!(lines(&mut bench, &legs[0], 1.5), P28_IN_AT_GEAR_DRIVE_4);
        assert_eq!(lines(&mut bench, &legs[1], 0.0), P28_IN_AT_GEAR_DRIVE_4);
    }

    #[test]
    fn d17_drives_a_d_channel_3_and_without_it_the_board_level_stays() {
        let legs = parse_drive("sweep; 4; rpm=3000 map=60 d17=0..5\nidle; 2; rpm=800 map=35").unwrap();
        assert_eq!(legs[0].d17_volts, Some((0.0, 5.0)));
        assert_eq!(legs[1].d17_volts, None);

        let setup = Setup::preset("stock-p28-manual").unwrap();
        let mut bench = Bench::new(&vec![0xFF; 32768]);
        let ai3 = |bench: &mut Bench, leg: &Leg, progress: f64| {
            set_inputs(bench, &setup, leg, progress);
            bench.bus.adc_inputs[P28_ADC_EGR]
        };
        assert_eq!(ai3(&mut bench, &legs[0], 0.0), 0);
        assert_eq!(ai3(&mut bench, &legs[0], 0.5), 512);
        assert_eq!(ai3(&mut bench, &legs[0], 1.0), 1023);
        // No device: the battery divider, as `sync_sensors_to_bus` has it.
        let mut rest = Bench::new(&vec![0xFF; 32768]);
        EngineState::new().sync_sensors_to_bus(&mut rest.bus);
        assert_eq!(ai3(&mut bench, &legs[1], 0.0), rest.bus.adc_inputs[P28_ADC_EGR]);
    }

    #[test]
    fn a_range_may_run_between_negative_numbers() {
        let legs = parse_drive("warm up; 5; rpm=1500 map=45 ect=-20..-5 iat=-10").unwrap();
        assert_eq!(legs[0].ect_celsius, (-20.0, -5.0));
        assert_eq!(legs[0].iat_celsius, (-10.0, -10.0));
    }

    #[test]
    fn a_bad_drive_line_is_refused_with_its_number() {
        let refused = |text: &str| parse_drive(text).unwrap_err();
        assert_eq!(refused("idle; 5"), "line 1: expected `name; seconds; settings`");
        assert_eq!(refused("\nidle; five; rpm=800 map=35"), "line 2: \"five\" is not a number of seconds of at least 0.01");
        assert_eq!(refused("idle; 5; rpm=800"), "line 1: a leg needs rpm and map");
        assert_eq!(refused("idle; 5; rpm=800 map=35 boost=3"), "line 1: unknown input \"boost\"");
        assert_eq!(refused("idle; 5; rpm=800 map=35 clutch"), "line 1: unknown switch \"clutch\"");
        assert_eq!(refused("idle; 5; rpm=800..x map=35"), "line 1: \"800..x\" is not a number or from..to");
        assert_eq!(refused("; 5; rpm=800 map=35"), "line 1: the leg has no name");
        assert_eq!(refused("# nothing\n"), "the drive has no legs");
    }

    #[test]
    fn a_serial_setting_takes_hex_bytes_and_runs() {
        let legs = parse_drive("ask; 0.5; rpm=0 map=100 serial=20,05,00,08..0A,0x3 serial=FF..FD").unwrap();
        assert_eq!(legs[0].serial, vec![0x20, 0x05, 0x00, 0x08, 0x09, 0x0A, 0x03, 0xFF, 0xFE, 0xFD]);
        assert!(parse_drive("idle; 5; rpm=800 map=35").unwrap()[0].serial.is_empty());
        assert_eq!(
            parse_drive("ask; 1; rpm=0 map=100 serial=20,1G").unwrap_err(),
            "line 1: \"1G\" is not a byte in hex"
        );
        assert_eq!(parse_drive("ask; 1; rpm=0 map=100 serial=100").unwrap_err(), "line 1: \"100\" is not a byte in hex");
        let args = parse_args(&strings(&["record", "a.bin", "b.csv", "--serial-out", "s.csv"])).unwrap();
        assert_eq!(args.serial_out.as_deref(), Some("s.csv"));
    }

    /// A ROM that echoes every serial byte it receives, plus one: the drive's
    /// bytes reach it at the byte time, and what it sends is written out.
    #[test]
    fn serial_bytes_are_sent_at_the_start_of_a_leg_and_the_reply_is_written() {
        // 0x0100: set the port up as ROM 230 does, enable the receive
        // interrupt, then loop. 0x0180: receive handler.
        let mut rom = vec![0xFF; 32768];
        rom[0] = 0x00;
        rom[1] = 0x01;
        rom[0x0A] = 0x80; // receive-ready vector -> 0x0180
        rom[0x0B] = 0x01;
        let main = [
            0xA0, 0x98, 0x00, 0x02, // MOV SSP, #0200h
            0xC5, 0x49, 0x98, 0xDF, // MOVB STTMR, #0DFh
            0xC5, 0x4A, 0x98, 0x12, // MOVB STTMC, #12h
            0xC5, 0x50, 0x98, 0x1C, // MOVB STCON, #1Ch
            0xC5, 0x54, 0x98, 0x8C, // MOVB SRCON, #8Ch
            0xB5, 0x1A, 0x98, 0x02, 0x00, // MOV IE, #0002h
            0xA2, 0x18, // SB PSWH.0 (MIE)
            0xCB, 0xFE, // SJ $
        ];
        rom[0x100..0x100 + main.len()].copy_from_slice(&main);
        let handler = [
            0xF5, 0x55, // LB A, SRBUF
            0x86, 0x01, // ADDB A, #1
            0xD5, 0x51, // STB A, STBUF
            0x02, // RTI
        ];
        rom[0x180..0x180 + handler.len()].copy_from_slice(&handler);
        let mut bench = Bench::new(&rom);
        let setup = Setup::preset("stock-p28-manual").unwrap();
        let legs = parse_drive("quiet; 0.01; rpm=0 map=100\nask; 0.05; rpm=0 map=100 serial=10").unwrap();
        let (mut csv, mut serial) = (Vec::new(), Vec::new());
        let reports = Reports { serial_out: Some(&mut serial), ..Default::default() };
        let recorded = record(&mut bench, &setup, &legs, &[], &mut csv, reports).unwrap();
        assert_eq!(recorded.stopped, None);
        let serial = String::from_utf8(serial).unwrap();
        let rows: Vec<Vec<&str>> = serial.lines().skip(1).map(|l| l.split(',').collect()).collect();
        assert_eq!(serial.lines().next(), Some("leg,t,from,byte,received"));
        let what: Vec<(&str, &str, &str)> = rows.iter().map(|r| (r[0], r[2], r[3])).collect();
        // The tester's byte, then the ECU's answer, which the echo brings
        // back to it to be answered again, to the end of the leg.
        assert_eq!(&what[..4], &[("ask", "tester", "10"), ("ask", "ecu", "11"), ("ask", "ecu", "12"), ("ask", "ecu", "13")]);
        assert!(rows.iter().all(|r| r[4] == "yes"), "{serial}");
        let t = |i: usize| rows[i][1].parse::<f64>().unwrap();
        // 5280 cycles a byte at 5 MHz: 1.056 ms, plus the handler's few
        // microseconds between bytes.
        assert!((t(0) - (0.01 + 0.001056)).abs() < 3e-6, "{serial}");
        for i in 1..4 {
            let gap = t(i) - t(i - 1);
            assert!(gap > 0.001056 && gap < 0.00110, "{serial}");
        }
    }

    #[test]
    fn a_ram_list_takes_addresses_and_ranges_in_hex() {
        assert_eq!(parse_ram_list("C1,0x236,153-155").unwrap(), vec![0xC1, 0x236, 0x153, 0x154, 0x155]);
        assert_eq!(parse_ram_list("").unwrap(), Vec::<u16>::new());
        assert!(parse_ram_list("480").unwrap_err().contains("not a RAM address"));
        assert!(parse_ram_list("zz").unwrap_err().contains("not a RAM address"));
        assert_eq!(parse_ram_list("20-10").unwrap_err(), "\"20-10\" runs backwards");
    }

    #[test]
    fn the_default_drive_is_that_of_check_without_the_read_out() {
        let setup = Setup::preset("stock-p28-manual").unwrap();
        let stages = script::stages(&setup);
        let legs = check_drive(&setup);
        assert_eq!(legs.len(), stages.len() - 1);
        assert!(legs.iter().all(|leg| leg.name != script::CODE_READ_OUT));
        for (leg, stage) in legs.iter().zip(&stages) {
            assert_eq!(leg.name, stage.name);
            assert_eq!((leg.seconds, leg.rpm), (stage.seconds, stage.rpm));
            assert_eq!(leg.map_kpa, (stage.map_kpa, stage.map_kpa));
            assert_eq!(leg.ect_celsius, (stage.ect_celsius, stage.ect_celsius));
            assert_eq!(leg.switches, stage.switches);
        }
        // What `check` never sets stays where a new engine has it.
        let rest = EngineState::new();
        assert_eq!(legs[0].iat_celsius, (rest.iat_celsius, rest.iat_celsius));
        assert_eq!(legs[0].vbatt_volts, (rest.vbatt_volts, rest.vbatt_volts));
    }

    #[test]
    fn table_reads_take_a_file_and_a_hex_range() {
        let args = parse_args(&strings(&["record", "a.bin", "b.csv", "--table-reads", "r.csv", "--table-range", "5800-7FFF"])).unwrap();
        assert_eq!(args.table_reads.as_deref(), Some("r.csv"));
        assert_eq!(args.table_range, (0x5800, 0x7FFF));
        let default = parse_args(&strings(&["record", "a.bin", "b.csv"])).unwrap();
        assert_eq!(default.table_range, (0x6000, 0x7FFF));
        for bad in ["7FFF-6000", "6000", "60G0-7000"] {
            assert!(parse_args(&strings(&["record", "a.bin", "b.csv", "--table-range", bad])).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_command_line_needs_a_rom_and_an_output_file() {
        assert_eq!(parse_args(&strings(&["record"])).unwrap_err(), "no ROM file given");
        assert_eq!(parse_args(&strings(&["record", "a.bin"])).unwrap_err(), "no output file given");
        assert_eq!(
            parse_args(&strings(&["record", "a.bin", "b.csv", "c"])).unwrap_err(),
            "unexpected extra argument \"c\""
        );
        let args = parse_args(&strings(&[
            "record", "a.bin", "--ram", "C1,236", "b.csv", "--ram", "153-154", "--drive", "d.txt", "--ecu", "p30", "--set", "ac=yes",
            "--pc-summary", "pc.csv",
        ]))
        .unwrap();
        assert_eq!(args.pc_summary.as_deref(), Some("pc.csv"));
        assert_eq!((args.rom.as_str(), args.out.as_str()), ("a.bin", "b.csv"));
        assert_eq!(args.ram, vec![0xC1, 0x236, 0x153, 0x154]);
        assert_eq!(args.drive.as_deref(), Some("d.txt"));
        assert_eq!(args.sets, vec![("ecu".to_string(), "p30".to_string()), ("ac".to_string(), "yes".to_string())]);
    }

    /// A ROM that only loops: nothing is programmed, so the recording has
    /// its lines and columns but no outputs.
    #[test]
    fn a_recording_has_a_header_and_one_line_per_slice() {
        let mut rom = vec![0xFF; 32768];
        rom[0] = 0x00;
        rom[1] = 0x01;
        rom[0x100] = 0xCB; // SJ to itself
        rom[0x101] = 0xFE;
        let mut bench = Bench::new(&rom);
        let setup = Setup::preset("stock-p28-manual").unwrap();
        let legs = parse_drive("one; 0.05; rpm=1000 map=40\ntwo, with a comma; 0.03; rpm=2000 map=60 ect=20").unwrap();
        let (mut csv, mut summary, mut profile) = (Vec::new(), Vec::new(), Vec::new());
        let reports = Reports { ram_summary: Some(&mut summary), pc_summary: Some(&mut profile), ..Default::default() };
        let recorded = record(&mut bench, &setup, &legs, &[0x0C1, 0x236], &mut csv, reports).unwrap();
        assert_eq!(recorded.lines, 8);
        assert_eq!(recorded.stopped, None);
        let csv = String::from_utf8(csv).unwrap();
        let rows: Vec<&str> = csv.lines().collect();
        assert_eq!(rows[0], format!("{COLUMNS},ram_0C1,ram_236"));
        assert_eq!(rows.len(), 9);
        assert!(rows[1].starts_with("0.01,one,1000,40.0,0.0,88.0,"), "{}", rows[1]);
        assert!(rows[6].starts_with("0.06,\"two, with a comma\",2000,60.0,0.0,20.0,"), "{}", rows[6]);
        // Every line has every column.
        let columns = rows[0].split(',').count();
        assert_eq!(rows[1].split(',').count(), columns);
        // The summary: a header, then every RAM byte of each leg.
        let summary = String::from_utf8(summary).unwrap();
        assert_eq!(summary.lines().count(), 1 + 2 * RAM_SIZE);
        assert_eq!(summary.lines().next(), Some("leg,address,least,greatest,mean,last"));
        // The profile: the one instruction of this ROM, run in both legs. It
        // takes 8 machine cycles (cycle time 200 ns at 5 MHz).
        let profile = String::from_utf8(profile).unwrap();
        let profile: Vec<&str> = profile.lines().collect();
        assert_eq!(profile.len(), 3, "{profile:?}");
        assert_eq!(profile[0], "leg,address,times");
        assert!(profile[1].starts_with("one,0100,"), "{}", profile[1]);
        assert!(profile[2].starts_with("\"two, with a comma\",0100,"), "{}", profile[2]);
        let times = |line: &str| line.rsplit(',').next().unwrap().parse::<u64>().unwrap();
        // Five slices against three: the counts stand as 5 to 3.
        assert!((times(profile[1]) as f64 / times(profile[2]) as f64 - 5.0 / 3.0).abs() < 0.01, "{profile:?}");
    }

    fn rom() -> String {
        crate::fixtures::p28_rom_path()
    }

    /// Columns of a recording by name.
    fn column<'a>(rows: &[&'a str], name: &str) -> Vec<&'a str> {
        let at = rows[0].split(',').position(|c| c == name).unwrap_or_else(|| panic!("no column {name}"));
        rows[1..].iter().map(|row| row.split(',').nth(at).unwrap()).collect()
    }

    #[test]
    #[cfg_attr(not(feature = "p28-rom"), ignore = "needs the stock P28 ROM: enable feature p28-rom")]
    fn the_stock_rom_is_recorded_idling_and_revving() {
        let mut bench = Bench::from_file(&rom()).unwrap();
        let setup = Setup::preset("stock-p28-manual").unwrap();
        let legs = parse_drive(
            "key on; 6; rpm=0 map=100\n\
             cranking; 1.5; rpm=300 map=90 starter\n\
             idle; 6; rpm=800 map=35\n\
             revving; 3; rpm=3000 map=45 tps=15 speed=60 in_gear\n",
        )
        .unwrap();
        let mut csv = Vec::new();
        let recorded = record(&mut bench, &setup, &legs, &[0x0C1], &mut csv, Reports::default()).unwrap();
        assert_eq!(recorded.stopped, None);
        let csv = String::from_utf8(csv).unwrap();
        let rows: Vec<&str> = csv.lines().collect();
        assert_eq!(rows.len(), 1 + 1650);

        let leg = column(&rows, "leg");
        let last_of = |name: &str| leg.iter().rposition(|l| *l == name).unwrap();
        let number = |name: &str, row: usize| column(&rows, name)[row].parse::<f64>().unwrap();
        let (idle, revving) = (last_of("idle"), last_of("revving"));

        // Warm: RAM C1h, the ROM's coolant value, is near the sensor reading
        // of 88 C (20h, see `engine::ECT_VOLTS`).
        assert!((0x20..=0x26).contains(&(number("ram_0C1", idle) as u8)), "{}", rows[idle + 1]);
        // Fuel and ignition at idle and at 3000 rpm. The ignition output is
        // low for a few milliseconds before each rise at either speed (the
        // dwell), and rises earlier in the cycle at 3000 rpm and part load
        // than at idle (more advance).
        for row in [idle, revving] {
            assert!(number("inj1_us", row) > 500.0, "{}", rows[row + 1]);
            assert!((2000.0..6000.0).contains(&number("ign_low_us", row)), "{}", rows[row + 1]);
            assert!((0.0..180.0).contains(&number("ign_fall_deg", row)), "{}", rows[row + 1]);
        }
        assert!(number("ign_rise_deg", revving) < number("ign_rise_deg", idle) - 10.0);
        assert!(number("ign_high_us", revving) < number("ign_high_us", idle));
        assert!(number("inj_opens", revving) > number("inj_opens", idle));
        assert!(number("ign_falls", revving) > number("ign_falls", idle) + 100.0);
        // The idle valve is driven, and the board is programmed.
        assert!(number("iacv_duty_pct", idle) > 0.0);
        assert!(!column(&rows, "port_b")[idle].is_empty());
    }
}
