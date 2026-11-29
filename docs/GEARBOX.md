# The automatic gearbox's lines

A P28-type box has three A/T inputs on its switch latch (4700h): park and
neutral on bit 5 (connector B5), "gear drive 3" on bit 6 (B7) and "gear
drive 4" on bit 7 (B15), as the Bomarc drawing of the board names them
(sheet 2). Each is pulled up on the board and read as 1 when the car grounds
it. `wiring::apply_switches` puts the selector's position switches there
(`in_gear`, `d3`; docs/RECORD.md).

`record` can also put on the D4 and D3 lines the sequence an A/T controller
signals a shift with: the leg setting `shift`. This page says what the ROM
does with those lines, what that sequence is, what is established about it
and what is not, and shows it on ROM 304.

## What the ROM does with the two lines

On ROM 304 (a P28 type), addresses of that image:

- **Only with an option on.** 0x7B45..0x7B4F set flag 227h.0 on an
  automatic (216h.3) only when bit 7 of the option byte at 0x7BA6 is set; it
  is 00h in the stock image. With 227h.0 set, 0x7B9A..0x7B9E also set 227h.2,
  and the ROM's own lock-up control (0x378E, the tables 656Ah..66B0h, reached
  from 0x29DC only with 227h.2 clear) no longer runs.
- **Sampling.** 0x5D0E..0x5D1C read the latch, invert it and shift bits 7
  and 6 into RAM 258h, two bits per call. The main loop calls it twice at
  0x2B6A..0x2B6D and twice at 0x2BB9..0x2BBC, so 258h holds the last four
  samples of the pair.
- **A filter, not a pulse detector.** 0x2BCA..0x2BEB take the pair only when
  258h is 00h, FFh, AAh or 55h: the four values in which all four samples are
  the same. AAh is "D4 line released, D3 line grounded" four times over and
  55h the reverse, so these are two steady levels, not a line that toggles.
  The latest D3 level (inverted) goes to 22Ch.0, the D4 level to 22Ch.2, the
  previous ones to 22Ch.1 and 22Ch.3.
- **The sequence** (0x2BEE..0x2C91), with 22Ch.4 as "armed":

  | D4 line | D3 line | 22Ch.4 | the ROM |
  |---|---|---|---|
  | released | released | clear | arms: sets 22Ch.4, factor 247h = FFh (0x2C6A..0x2C76), but only when it got past the entry test below |
  | released | grounded | set | factor 247h from table 66BEh by road speed 0CCh, recovery step 2ACh from 66C6h (0x2C51..0x2C68) |
  | grounded | grounded | set | 247h + step every pass until it overflows; then 22Ch.4 clears and 247h = 0 (0x2C3F..0x2C4C) |
  | grounded | released | set | 247h = FFh, stays armed (0x2C35..0x2C39) |
  | released | released | set | recovers if 247h is between 01h and FEh, else 247h = FFh and stays armed |

  Each row from "arm" on changes one line from the row before: D4 alone,
  neither, D3 alone, both, D4 alone again, a two-bit Gray code.
- **A window.** Timer 2CAh is loaded with FFh on every pass that is not in
  a shift (0x2C48) and counts down; once it reaches 0, 0x2C82..0x2C91 clear
  22Ch.4 and the factor. In the emulator it ran out 2.6 s after arming.
- **The ignition.** 0x0BB6..0x0BBC multiply the ignition map value by 247h
  and keep the high byte when 247h is not 0.
- **An output.** While armed and reducing the ROM sets PSWL.4, which
  0x2C7D..0x2C7F copy to P0.4, the port B bit 4 output that drives lock-up
  solenoid A on the modelled board (the `port_b` column: 6Bh becomes 7Bh).
- **An entry test the stock code shuts.** 22Ch.4 can only be set the first
  time through 0x2C23..0x2C29: coolant byte 0D9h below 01h and 22Ch.5 set.
  22Ch.5 is "engine speed code 238h above a limit" (0x2BEE..0x2BF7), and the
  limit is FFh in both halves of its hysteresis, so 22Ch.5 is never set and
  the ROM never arms. With 0x7BA6 = 80h alone the tables at 66BEh and 66C6h
  are not read (shown below). Opening the three code bytes (0x2BEF = 00h,
  0x2BF4 = 00h, 0x2C26 = FFh) lets it arm whenever the engine turns.

## What the lines are on the car

Established:

- On the board the two inputs are the ones Bomarc labels "gear drive 4" (B15)
  and "gear drive 3" (B7): pulled-up inputs read as 1 when grounded. A
  position switch to ground and an open-collector output of another unit
  would both drive them; the board does not say which is fitted.
- With the option off (stock), the ROM reads bits 5, 6 and 7 as park/neutral,
  D3 and D4 (0x32A8..0x32AE) and runs the lock-up clutch itself (0x378E),
  through the two lock-up solenoids. That is a gearbox that shifts
  hydraulically and leaves the lock-up to the engine computer: the selector's
  position switches are all it tells the ECU, and nothing on these lines
  changes during a shift.
- With the option on, the ROM stops its own lock-up control, filters the two
  lines for steady levels and acts on the sequence in the table above.

Inferred, not established:

- That the option is for a gearbox with its own controller, which shifts
  and locks up by itself and asks the engine computer for less torque during
  a shift on these two lines, and that the P0.4 output is the ECU's answer
  back to it. The reasons: the ROM gives up its own lock-up control exactly
  when the option is on; the "both lines grounded" state is one a selector's
  position switch never presents; and the four states are stepped through as
  a Gray code, which is how two lines are sent so that a sample caught
  between two states is never read as a third. Which Honda car uses this, and
  what its controller really sends, no source at hand shows: the pgmfi wiki's
  P28 and A/T-versus-manual pages say nothing about these lines.
- The length of each step. Nothing gives it; the model's values are below.

The ROM never sees which gear the car is in, only these levels, so the model
has no gear.

## The model

`src/gearbox.rs`. A leg with the setting `shift` (docs/RECORD.md) has, from
its start:

| from | to | D4 line | D3 line | what the ROM does |
|---|---|---|---|---|
| 0 s | 0.1 s | released | released | arms |
| 0.1 s | 0.6 s | released | grounded | reduces: factor from 66BEh |
| 0.6 s | 0.9 s | grounded | grounded | recovers by the step from 66C6h |
| 0.9 s | end of the leg | the selector's | the selector's | |

and the park/neutral line released. The lengths are assumptions (above):
long enough for the ROM's four-sample filter, short of its 2.5 s window. On a
manual car the setting changes nothing. A drive without `shift` runs exactly
as before.

## On ROM 304

The image: 304stock.bin with 0x7BA6 = 80h, the three entry bytes opened
(0x2BEF = 00h, 0x2BF4 = 00h, 0x2C26 = FFh) and the checksum byte at 0x7FFF
set so that the 32 KiB sum to 0 modulo 256. The drive, on the
`stock-p28-automatic` car:

```
key on;        3;    rpm=0 map=140
cranking;      1.5;  rpm=300 map=130 starter
after start;   5;    rpm=1000 map=45
idle;          4;    rpm=800 map=38
pull away;     4;    rpm=1500..2500 map=100 tps=30 speed=0..40 in_gear
shift 1-2;     2;    rpm=2500..1800 map=100 tps=30 speed=40..45 in_gear shift
second;        3;    rpm=1800..2800 map=100 tps=30 speed=45..65 in_gear
shift 2-3;     2;    rpm=2800..2100 map=100 tps=30 speed=65..70 in_gear shift
third;         3;    rpm=2100..2800 map=100 tps=30 speed=70..90 in_gear
shift 3-4;     2;    rpm=2800..2200 map=90 tps=30 speed=90..95 in_gear shift
cruise;        4;    rpm=2200 map=60 tps=10 speed=95 in_gear
```

```
hondaecu-cli record at-shift.bin at-shift.csv --drive drive-shift.txt --car stock-p28-automatic \
    --ram 22C,247,2AC,2CA --table-reads at-shift-tr.csv --table-range 66BE-66CD
```

`--table-reads` gives, apart from the start-up checksum's reads (2B83), the
two tables read only in the three shift legs, 49 times each, by the pair
lookup routine (5839, 5845, 584F), the step stored to 2ACh:

```
leg,instruction,address,times,stored_to,stored_pct
shift 1-2,584F,66BE,49,,
shift 1-2,584F,66C6,49,2AC,100
shift 2-3,584F,66BE,49,,
shift 2-3,584F,66C6,49,2AC,100
shift 3-4,584F,66BE,49,,
shift 3-4,584F,66C6,49,2AC,96
```

The same drive on the image with only 0x7BA6 = 80h reads neither table: 22Ch
stays at 0Fh and 03h, 22Ch.4 and 22Ch.5 clear.

The stock tables hold FFh everywhere: 247h is FFh through the reduction, which
takes 1/256 off the map value, and the step FFh ends the recovery on its first
pass. Setting the four factor bytes of 66BEh (66BFh, 66C1h, 66C3h, 66C5h) to
80h halves the map value while the D3 line is grounded:

| leg | ECU time | road speed | stock 66BEh: 247h, `ign_rise_deg` | 66BEh factors 80h: 247h, `ign_rise_deg` |
|---|---|---|---|---|
| shift 1-2 | 17.65 s | 40 km/h | FFh, 158.6 | 80h, 175.3 |
| shift 1-2 | 18.10 s | 42 km/h | FFh, 160.1 | 80h, 176.2 |
| shift 1-2 | 18.20 s | 42 km/h | 0, 160.5 | 0, 160.6 |
| shift 2-3 | 22.80 s | 66 km/h | FFh, 156.1 | 80h, 173.8 |
| shift 3-4 | 27.80 s | 91 km/h | FFh, 154.2 | 80h, 172.9 |

The spark comes about 17 degrees later for the half second of the D3 line,
and at the same place again once the shift is over (`ign_rise_deg` counts
after the TDC signal: a larger value is less advance; docs/RECORD.md). Port B
bit 4 is on from the arming to the end of the reduction in both runs.
