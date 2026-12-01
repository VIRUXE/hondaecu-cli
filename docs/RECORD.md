# Recording a drive

`hondaecu-cli record <rom.bin> <out.csv>` runs a ROM on the modelled box and
writes what it was seen to do, one line for every 10 ms of ECU time: injector
pulse widths, the edges of the ignition output, the idle valve duty, the
board's output pins and any RAM bytes asked for.

`check` answers one question on one fixed drive. `record` gives the numbers,
on that drive or on one described in a file, and judges nothing. It is made
for comparing: two ROM images on the same drive (what did this change to a
table do?), or one image in two conditions.

## Running it

```
hondaecu-cli record <rom.bin> <out.csv> [--drive <file>] [--ram <a,b,c-d>] [--ram-summary <file>]
                                        [--pc-summary <file>] [--table-reads <file>] [--table-range <lo-hi>]
                                        [--serial-out <file>]
                                        [--ecu p28|p30] [--board-gearbox manual|automatic]
                                        [--car <preset-name|file>] [--set key=value]...
```

The ROM is loaded as for `check` (a stray byte after the image is ignored and
noted). The car is described as for `check` (`--car`, `--set`, `--ecu`,
`--board-gearbox`; docs/CHECK.md, "Describing the car"); nothing is asked, a
value not given takes its preset's.

```text
$ hondaecu-cli record P28-230.bin drive.csv --ram C1,A7,236
ROM note: ignored 1 extra byte at the end (00h)
Recorded 7050 lines, 70.5 s of ECU time over 9 legs, to drive.csv
```

Exit status: 0 recorded, 1 the ROM stopped executing (an instruction that is
not one, or one the emulator lacks: the recording holds everything up to
there and the last line printed says where), 2 a bad command line or a file
that could not be read or written.

## The drive

Without `--drive` the drive is the one `check` runs for the same car, up to
its code read-out (docs/CHECK.md, "The script"): key on, cranking, cold idle,
warm idle, idle with the A/C on when the car has it, cruise, full throttle,
lift off, warm idle again.

With `--drive <file>` the drive is read from a text file, one leg per line:

```
# name; seconds; settings
key on;        3;    rpm=0 map=100
cranking;      1.5;  rpm=300 map=90 starter
idle;          8;    rpm=800 map=35
pull;          12;   rpm=2000..8800 map=98 tps=100 speed=100 in_gear
lift off;      14;   rpm=6000..1100 map=25 speed=80 in_gear
low battery;   5;    rpm=800 map=35 vbatt=11
```

`#` starts a comment; blank lines are skipped. A setting is `input=value`,
`input=from..to` (the input then runs from the one to the other over the leg,
linearly, stepped every 10 ms) or the name of a switch. A line that cannot be
read is refused with its number.

| input | unit | when not given |
|---|---|---|
| `rpm` | engine speed, rpm | must be given |
| `map` | manifold pressure, kPa, as the model's sensor takes it (below) | must be given |
| `tps` | throttle, % | 0 |
| `ect` | coolant, deg C | 88 |
| `iat` | intake air, deg C | 25 |
| `vbatt` | battery, volts | 14.2 |
| `o2` | oxygen sensor, volts | 0.45 |
| `speed` | road speed, km/h | 0 |
| `knock` | the knock level a P30 box's knock board reports, 0 to 127 (the ROM's knock retard, a quarter degree each); only with `ecu = p30` and `knock_sensor = yes` | 0 |
| `d17` | volts a device drives on connector D17, the EGR lift sensor input (A/D channel 3) | the board's own level: the battery divider without an EGR sensor |

| switch | meaning |
|---|---|
| `starter` | the starter is turning |
| `ac` | A/C requested (only on a car with `ac = yes`) |
| `in_gear` | an automatic is in D4 (park/neutral without it); nothing on a manual |
| `d3` | an automatic is in gear with the selector in D3 instead of D4 (implies `in_gear`); nothing on a manual |
| `brake` | the brake pedal is pressed |
| `service_connector` | the service connector is jumpered |
| `shift` | an A/T controller signals a shift on the D4 and D3 lines at the start of the leg: both released, then D3 alone, then both, 0.9 s in all, then the selector's levels again (docs/GEARBOX.md); nothing on a manual |

`serial=<bytes>` puts bytes on the ECU's serial line at the start of the leg,
as a tester would: hex, comma separated, `a..b` for every byte from `a` to
`b` (`serial=20,05,10,0C,BF`, `serial=00..0F`). The setting may be given more
than once; the bytes go in the order written, back to back, each taking the
byte time of the baud rate the ROM has set. A drive with any `serial=` has
a tester on the line, and the line is one wire, so the ECU also hears every
byte it sends; a drive without one has nothing on the line and runs exactly
as before. docs/SERIAL.md has the model and ROM 230's request frame, and
`serve`, which puts the same line on a TCP socket.

Inputs are those of `check`'s script (`wiring.rs`, `engine.rs`): they are
conditions given to the box, not an engine that answers. The engine speed
does not rise because the ROM gave more fuel.

Three things about the inputs, seen on the stock P28-230 image:

- **`map` is not what the ROM takes it for.** The model's sensor gives 0.5 V
  at 10 kPa and 4.5 V at 250 kPa (`EngineState::sync_sensors_to_bus`). The
  stock ROM turns the reading into its MAP value as 2 x (8-bit reading - 24)
  (RAM A7h; 0x4F21), and the scale tuning programs give that value for the
  stock sensor is kPa = value x 0.361 + 11.4. `map=98` therefore reaches the
  ROM as 98h, which that scale reads as 66 kPa: `check`'s full-throttle stage
  is a part-load one to the ROM. For a pressure P on the stock scale give
  `map = (P + 5.9) x 1.625 - 19.9`: 38 for 30 kPa, 63 for 45, 120 for 80, 149
  for 98.
- **The coolant value follows a change of `ect` only once it holds still.**
  With `ect` moving from -10 to 88 over ten seconds, RAM C1h stayed at its
  cold value (DFh) throughout and took the warm one (23h) within a second of
  the leg where `ect` stopped moving. And three seconds are too few after a
  step: in the default drive C1h is still 23h at the end of `cold idle`
  (0 C), so the ROM never ran that stage cold. To record a cold engine, give
  the cold `ect` from the first leg on.
- **An intake air temperature the sensor table puts at the rail is a
  fault.** `iat=-10` reads FFh (`IAT_VOLTS`); the ROM then holds its intake
  air value C0h at 57h (0x2485, 0x3BED) and keeps it there when the reading
  comes back. A temperature inside the table is followed (25 C: 7Bh).

## The columns

One line per 10 ms slice, taken at the end of the slice.

| column | what it is |
|---|---|
| `t` | ECU time, seconds from power-on |
| `leg` | the leg's name |
| `rpm`, `map_kpa`, `tps_pct`, `ect_c`, `iat_c`, `vbatt`, `o2_v`, `speed_kmh` | the inputs of this slice |
| `inj1_us` .. `inj4_us` | width of the last finished pulse on each injector output, microseconds, measured on the modelled output stage (docs/INJECTION.md) |
| `inj_opens` | injector openings so far, all four outputs |
| `ign_falls` | falling edges of the ignition output so far (the count `check` calls ignitions) |
| `ign_rise_deg`, `ign_fall_deg` | where on the crank the ignition output last rose and last fell: degrees after the TDC signal before it, 0 up to 180 |
| `ign_low_us`, `ign_high_us` | how long the ignition output was low before its last rise, and high before its last fall, microseconds |
| `iacv_duty_pct` | conducting share of the idle valve's last PWM period |
| `port_b`, `port_c` | the 82C55's output ports, hex; empty until the ROM has programmed them. Bits: `P28_PB_*` and `P28_PC_*` in `bus.rs` (port B: 0 A/C clutch off, 1 purge off, 2 alternator control, 3 fan off, 4 lock-up solenoid, 7 fuel pump off; port C: 0 VTEC solenoid, 2 oxygen sensor heater off, 4 check-engine light) |
| `breaks` | BRK instructions executed so far: after the first second each one is a reset |
| `ram_XXX` | one column per `--ram` address: that RAM byte, decimal |

An empty field means there is nothing to report yet (no ignition edge so far,
ports not programmed).

### The ignition columns

The ignition output is timer 3's realtime output (`P28_IGNITION_TIMER`). The
board model does not say which of its edges fires the coil, so both are
recorded. On the stock P28-230 image:

| leg (end) | rpm | `ign_low_us` | `ign_high_us` | `ign_rise_deg` |
|---|---|---|---|---|
| warm idle | 800 | 4536 | 32962 | 173.7 |
| cold idle | 1500 | 4536 | 15468 | 161.7 |
| cruise | 2500 | 3981 | 8020 | 151.4 |
| full throttle | 8995 | 2465 | 867 | 140.4 |

The output is low for about four and a half milliseconds before each rise at
any speed that leaves room for it, and the rest of the time high: the low
time is the coil's charge time (dwell) and the rise is the spark. Raising the
bytes of the ROM's dwell table at 69E6h by a quarter lengthens `ign_low_us`
from 4543 to 5571 at idle and changes nothing else; raising those of the
low-cam ignition map at 724Eh moves `ign_rise_deg` from 173.6 to 168.4 at
idle and leaves `ign_low_us` alone.

`ign_rise_deg` counts from the modelled TDC *signal*
(`EngineState::degrees_after_tdc_signal`). Where that signal sits against
piston top dead centre is a property of the distributor the model does not
have, so the column compares runs and legs; it is not an advance before top
dead centre. On the stock image 190 minus `ign_rise_deg` is close to the
ignition map's value for the cell in use (16.5 degrees at the idle cells:
173.7; about 38 at 2500 rpm and light load: 151.4), which is what a signal
ten degrees before top dead centre would give; that figure is an observation
on one ROM, not a property of the model.

## The RAM summary

`--ram-summary <file>` writes, for every leg and every RAM byte (000h to
47Fh), the least and greatest value seen at the ends of the leg's slices, the
mean, and the value at the end of the leg:

```
leg,address,least,greatest,mean,last
warm idle,0C1,35,35,35.000,35
```

Comparing the summaries of two ROM images that differ in one table shows
which RAM bytes that table reaches, without knowing in advance where to look.
The model is deterministic: the same image on the same drive gives the same
file, so every difference comes from the difference between the images. Some
bytes move for any difference, and are not evidence about a table: 2EAh is
the running sum of the ROM's own checksum, and timers and counters that are
read at slice ends shift when the code takes a different path.

## The profile

`--pc-summary <file>` writes, for every leg, how many times each instruction
ran:

```
leg,address,times
warm idle,0E7F,2135
```

`address` is where the instruction starts, and the count is taken as the
instruction is about to run. An instruction that did not run in a leg has no
line for that leg.

Put next to a listing of the ROM, the profile shows which code a drive
reaches. An instruction that names a table and never runs says the table was
not read in that drive; one that runs only in the cold legs, or only on an
automatic car, says what the table belongs to. Recording the same drive on
several cars (`--car`, `--set`), or on images that differ in one switch byte,
sorts the tables of a ROM that way without reading the code first.

The profile counts instructions, not reads. A table that the code reaches as
another table's address plus an offset is named by no instruction, and looks
unread in a listing however often it is used.

## Limits

- The inputs are scripted (above). Nothing here says what an engine would do.
- What `check` does not model is not modelled here either (docs/CHECK.md,
  "Which values change the run today", "Assumptions").
- A slice is 10 ms: a column shows the last event before the end of the
  slice, not every event. `inj_opens`, `ign_falls` and `breaks` are counts
  and miss nothing.

## Table reads

`--table-reads <file>` writes, for every leg, which instruction read which
byte of the table range (`--table-range`, hex, default `6000-7FFF`), how many
times, and the RAM byte the value went to:

```
leg,instruction,address,times,stored_to,stored_pct
idle,4EC0,625A,869,1E6,100
```

`instruction` is the instruction that read the byte: for a table read through
a lookup routine (`VCAL`, `CAL`), that routine, not its caller. `address` is
the byte read; a word counts once, at its first byte. Instruction fetches are
not reads.

`stored_to` is the RAM byte the value went to, and `stored_pct` the share of
the reads after which it went there. It is found by the stack: a lookup
routine reads the table deeper in the stack than its caller, so the first RAM
write once the stack is back at the caller's level or above is where the
caller kept the result. A table read by the caller itself (no call) takes the
first RAM write at the same depth. Writes to the live register bank (r0..r7),
the live pointing registers (X1, X2, DP, USP, 8 bytes at 80h + 8 x SCB, which
stepping through a table writes) and the stack do not count, and neither does
anything later than 24 instructions after the read. The stack pointer is
taken before each instruction, so an interrupt taken in the same step does not
lend the read its own depth. This is the place the value went in the common
case, not a data-flow analysis: a value combined with others before it is
stored is credited to that store.

On the P30-type ROM 230 over the warm drive it gives, for example, the two
tip-in decay tables (`6257`, `6269`) as stored to 1E6h and 1E8h, the dwell
table (`69E6`) to 24Ah and its battery factor (`69F6`) to 24Bh, each alone.
The start-up checksum reads every byte of the ROM once; its reads appear under
its own instruction.

## The serial line

`--serial-out <file>` writes, for every leg, each byte that crossed the
serial line in it: those the ECU sent and those the drive's `serial=`
settings sent it, in order, with the ECU time at which the byte's stop bit
ended:

```
leg,t,from,byte,received
ask 16-27,6.001581,tester,20,yes
ask 16-27,6.007043,ecu,00,yes
```

`from` is `ecu` or `tester`; `byte` is hex. `received` says whether the ECU's
receiver took the byte in: `no` for a byte sent while the ROM had receiving
switched off (SRCON bit 7 clear), which is lost. A byte the ECU sent counts
as received when it came back to it through the one-wire line. A byte still
on the line when a leg ends is written under the leg it ends in.

docs/SERIAL.md shows it on ROM 230: a request through its tester protocol,
the reply checked against the RAM it reports, and `--table-reads` showing
the ROM's address list read entry by entry.
