# The serial port

The MSM66207 has one serial port. The model (`src/uart.rs`) runs it in UART
mode at the baud rate the ROM sets. `record` can put bytes on its line
(`serial=` in a drive) and write out what crossed it (`--serial-out`;
docs/RECORD.md), and `serve` puts the line on a TCP socket while the ROM runs
in real time ("Over TCP" below). This page says what is modelled, from where,
and what the P30-type ROM 230 does with the port.

## Sources

- MSM66201/207 user's manual, chapter 11 (baud rate generators, pp. 116-120:
  Fig. 11-4, the formula on p. 117, Table 11-3) and chapter 12 (serial port,
  pp. 121-131: Fig. 12-1, Table 12-2, Fig. 12-3 SRCON, p. 125 STBUF and the
  transmission register, p. 130 SRSTAT, p. 131 transmission in UART mode).
  The scan is missing pages 132 to 146 (the rest of the serial chapter) and
  the right half of p. 123, which holds the STCON bit table.
- Table 17-1 (p. 166): IRQ bit 1 is "serial port receiving ready" (vector
  000Ah), bit 2 "serial port transmission ready" (000Ch), bit 3 the receive
  baud rate generator overflow (000Eh), bit 14 the transmit one (0024h).
- The ML66517 and MSM66573 user's manuals, for the sense of the stop-bit
  bit, where the 66207 page is missing.
- The ROM: the listing of ROM 230, addresses below.

## What is modelled

- **Baud rate.** In UART mode a bit is 16 periods of the baud rate generator
  and a period is `256 - reload` counts of its clock: B = f / (256 - D) / 16
  (p. 117). The clock is chosen by bits 7..5 of STTMC (SRTMC for the receive
  generator): 1/2 CLK, which is one machine cycle, or a time base tap, taken
  as 2, 4, 8, 16, 64 or 256 machine cycles as for the timers. STTMC bits 1..0
  = 01 clock transmission from the transmit generator, 10 both directions
  (p. 116); SRTMC bit 0 = 1 clocks reception from the receive generator; bit 4
  starts a generator.
- **Frame.** Start bit, 5 to 8 data bits (bits 3..2 of STCON and SRCON), a
  parity bit when bit 5 is set, and the stop bits: one when receiving; when
  transmitting, one if STCON bit 4 is set and two if not. That last sense is
  the later family's (the 66207's table is missing). A byte that cannot be
  timed from the registers (generator stopped, external clock, timer mode)
  takes 1.056 ms, the stock setting's ten bits.
- **Receiving.** The bytes of a `serial=` setting go on the line back to
  back. When a byte's stop bit is in and SRCON bit 7 (receiving allowed) is
  set, the byte is put in SRBUF and IRQ bit 1 is requested; a byte that
  arrives before the last was read sets SRSTAT bit 1 and replaces it
  (p. 130). With SRCON bit 7 clear the byte is lost.
- **Transmitting.** A write to STBUF moves to the transmission register at
  once if it is free and requests IRQ bit 2, transmission ready (pp. 125,
  131); a byte written while it is busy waits in STBUF and moves over, with
  its own request, when it frees. The byte is on the line for one byte time.
- **The echo.** ROM 230 never enables IRQ bit 2 (its IE values are 2BABh
  and A9A3h) and sends its replies from the receive handler at 01FDh, one
  byte each time that handler runs. A reply can only go on if each byte it
  sends comes back to its receiver: the ECU and the tester share one wire.
  That is read from the ROM, not from a board trace (the Bomarc drawing does
  not show the serial pins). With a `serial=` setting in the drive the line
  is that wire, and the ECU receives every byte it sends at the moment the
  byte ends. `serve` has the echo only with `--one-wire`.

Not modelled: the generator counters and their overflow interrupts (IRQ
bits 3 and 14; ROM 230 uses bit 3 as a software interrupt and does not
enable 14), the synchronous and multiprocessor modes, parity and framing
errors, and two senders on the wire at the same time. A drive with no
`serial=` setting has nothing on the line, and a ROM that never writes STBUF
runs exactly as it did before the port was modelled.

## ROM 230's tester protocol

**Which protocol.** Bit 1 of RAM 354h chooses between two (0x569D..0x56B5:
with the option byte at 6011h zero, the bit is set when the U6/X5 sample,
RAM 3C3h, is 80h or more). On the P28 board U6/X5 is R50's pull-up with
jumper J11 open, so it reads FFh and the bit is set. With the bit clear the
port is set up differently (STTMR = FBh, 62500 bps; STCON = 31h and SRCON =
A1h, the multiprocessor mode) and the handler takes another branch (0x0287),
where a received byte is itself the RAM address to send. That one is not
described or tried here.

**Port setup** (0x2560..0x257F): STTM = STTMR = DFh, STTMC = 12h, STCON =
1Ch, SRCON = 8Ch. That is the transmit generator on 1/2 CLK for both
directions, 5 MHz / 33 / 16 = 9470 bps (Table 11-3 gives 9470 for DFh),
8 data bits, no parity, one stop bit, receiving allowed: 10 bits, 1.056 ms a
byte. The integrity check at 0x38B5..0x38D6 tests these same values while
354h.1 is set.

**Request.** The receive handler (0x023F..0x027D) keeps its state in the
register bank at 378h (r0..r7 = 378h..37Fh):

| byte | handler | kept in |
|---|---|---|
| 1, command | 0x025F: a new frame when r7 is 0 | r1 (379h), and starts the sum in r6 |
| 2, length | 0x0269 | r2 (37Ah) |
| 3 | 0x024C | r3 (37Bh) |
| 4 .. length-1 | 0x024C | r4 (37Ch), each overwriting the last |
| last | 0x026E | the checksum |

`length` counts every byte of the frame, checksum included. The frame is
taken (354h.7 set, 0x027A) when the bytes sum to 0 modulo 256 and the
command is 20h..3Fh. r7 is set to 2 on every byte and counted down by the
main loop (0x26EF), so a pause between bytes starts a new frame.

**Commands** (0x25A1.., run from the main loop once 354h.7 is set):

- `20h`: send RAM. First 38Eh/38Fh are loaded with the word at ACh and
  390h/391h with the word at 3D4h. The reply is `r3` = first entry and `r4`
  = count into the list of RAM addresses at 6B5Ch: entry n is the word at
  6B5Ch + 2n, and the byte sent is the RAM byte at that address
  (0x021A..0x0225).
- `21h`: clears learned and stored values according to bits 0 and 1 of the
  third byte (0x2604..0x2660). Not used here.
- `30h`..`36h`: set 2E6h and 39Bh (0x25D7..0x2600); a reply with no data.

**Reply** (0x2665..0x2684, then 0x0211..0x023D): the first byte, `command
AND 1Fh`, is written to STBUF by the main loop; every following byte by the
receive handler as the one before comes back:

| byte | value |
|---|---|
| 1 | command AND 1Fh |
| 2 | r2: `count + 3` for command 20h, 3 for 30h..36h |
| 3 .. r2 | the RAM bytes of entries `r3` .. `r3 + count - 1` |
| last | the checksum: the reply's bytes sum to 0 |

A request for entries 16 to 27 is therefore `20 05 10 0C BF`.

## On ROM 230

Drive (`record P28-230.bin out.csv --drive serial.txt --serial-out
serial-out.csv --table-reads reads.csv --table-range 6B56-6C5B --ram
3C8,3C0,A3,3C1,392,C2,400,C3,393,3C6,BF,2F5`):

```
# ROM 230 tester requests: command 20h, length 5, first entry, count, checksum
key on;        3;    rpm=0 map=100
idle;          3;    rpm=800 map=35
ask 16-27;     0.5;  rpm=800 map=35 serial=20,05,10,0C,BF
ask 0-63;      0.5;  rpm=800 map=35 serial=20,05,00,40,9B
ask 64-127;    0.5;  rpm=800 map=35 serial=20,05,40,40,5B
```

The five request bytes end at 6.001581 s .. 6.005805 s, one byte time apart.
The ECU starts its reply 1.2 ms after the last (the main loop has to come
round to 0x25A1) and sends a byte every 1.08 ms:

```
00 0F 21 7D 2E 80 19 17 00 93 80 80 80 00 62
```

Entries 16 to 27 are 3C8h, 3C0h, A3h, 3C1h, 392h, C2h, 400h, C3h, 393h,
3C6h, BFh and 2F5h, and the recording's `--ram` columns for them at 6.00,
6.01 and 6.02 s read `21 7D 2E 80 19 17 00 93 80 80 80 00`: the reply's data,
byte for byte. The fifteen bytes sum to 0. The two 64-entry requests are
answered with 67 bytes each, both summing to 0; the first starts `00 43 09
28`, 09 28 being the word at ACh just copied to 38Eh/38Fh.

`--table-reads` over 6B56-6C5B shows the list read by the handler's `LC A,
[DP]` at 0x0222, one read per entry sent: 12 reads of 6B7C..6B92 in the
first request, 64 of 6B5C..6BDA and 64 of 6BDC..6C5A in the other two, so
every entry from 6B5Ch to 6C5Ah. (The `idle` leg's reads by 0x2839 are the
start-up checksum.) The six bytes at 6B56h..6B5Bh before the list are not
read by command 20h.

## Over TCP

`hondaecu-cli serve <rom.bin> --line <port|host:port>` runs the ROM in real
time and serves its serial line on a TCP socket. A program that would open
the ECU's serial port connects there instead. The socket carries the line's
bytes and nothing else: no framing, no baud rate to set. What is answered,
and how, is the ROM's own serial code.

```
hondaecu-cli serve <rom.bin> [--line <port|host:port>] [--one-wire] [--control <port|host:port>]
                             [--ostrich <COMx|tty> | --ostrich-tcp <port|host:port>] [--save <file>]
                             [--drive <file>] [--seconds <n>]
                             [--ecu p28|p30] [--board-gearbox manual|automatic]
                             [--car <preset-name|file>] [--set key=value]...
```

`serve` is one running ECU with what plugs into it: the serial line and the
control channel described here, and an Ostrich 2.0 in the ROM socket
(`--ostrich`, `--ostrich-tcp`, `--save`; docs/MOATES.md, "Emulated
Ostrich"). At least one of `--line`, `--ostrich` and `--ostrich-tcp` must be
given.

A bare port number listens on 127.0.0.1; port 0 takes a free port, and the
first lines printed say which. Exit status: 0 stopped by `q` and Enter or by
`--seconds`, 1 the ROM stopped executing, 2 a bad command line or a file that
could not be read.

**The line.** Bytes written to the socket go on the line back to back, each
taking the byte time of the baud rate the ROM has set, and reach the ROM as
"Receiving" above says. Bytes the ROM sends are written to the socket as
their stop bits end. One program is served at a time; while none is
connected the ECU sends to a line with nothing on it. The ECU runs in steps
of 2 ms of its own time and does not run ahead of the clock, so a byte from
the socket is on the line at most 2 ms after it arrives.

**Two wires or one.** By default receive and transmit are two wires: the ECU
does not hear itself, and the program gets only what the ECU sent. With
`--one-wire` they are one: the ECU hears every byte it sends ("The echo"
above) and the program gets every byte on the line in order, its own
included, as an interface on a single-wire line would give them. ROM 230's
tester protocol needs `--one-wire`.

**The drive.** The ECU first runs the drive given with `--drive`
(docs/RECORD.md, "The drive"), or key on for 2 s, cranking for 1.5 s and a
warm idle at 800 rpm and 35 kPa, and then holds where the drive ended. A
`serial=` setting in the drive is sent at the start of its leg, as in
`record`.

**The control channel.** With `--control` a second socket takes lines of
text, each the settings of a drive leg: `rpm=3000 map=60 tps=20 ac`. The
first line ends the drive, and from then on the inputs are what the lines
say:

- an input the line names takes the value given; one it does not name stays
  as it is;
- a switch (`starter`, `ac`, `in_gear`, `d3`, `brake`, `service_connector`)
  is on when the line names it and off when it does not;
- `from..to`, `shift` and `serial=` belong to drive files and are refused.

Each line is answered with `ok`, or with `error:` and what was wrong, in
which case nothing changed. Several programs may be connected at once. As in
a drive the inputs are conditions given to the box: the engine speed is what
the line says, whatever the ROM does with the fuel.

### On ROM 230

```
> hondaecu-cli serve P28-230.bin --line 47811 --control 47812 --one-wire --seconds 14
ROM note: ignored 1 extra byte at the end (00h)
the ECU runs P28-230.bin
its serial line (one wire) is on TCP 127.0.0.1:47811
the control channel is on TCP 127.0.0.1:47812
type q and Enter to stop
[   0.01 s] t    0.0 s  key on     rpm     0  map 100.0 kPa  injector 0 0 0 0 us
[   0.46 s] control: 127.0.0.1:62155 connected
[   0.46 s] serial line: 127.0.0.1:62154 connected
[   3.00 s] t    3.0 s  cranking   rpm   300  map  90.0 kPa  injector 6890 6890 6891 6892 us
[   6.00 s] t    6.0 s  idle       rpm   800  map  35.0 kPa  injector 2362 2363 2363 2365 us
[   6.55 s] control: rpm=3000 map=60 tps=20
[   7.00 s] t    7.0 s  control    rpm  3000  map  60.0 kPa  injector 3932 3920 3908 3909 us
```

A program on the two sockets wrote the request for entries 16 to 27, `20 05
10 0C BF`, to the first at idle, then `rpm=3000 map=60 tps=20` to the second,
and the request again. What it read from the first socket:

```
20 05 10 0C BF 00 0F 21 7D 2E 80 19 17 00 93 80 80 80 00 62
20 05 10 0C BF 00 0F 21 7D 44 80 42 17 00 93 80 80 80 00 23
```

Its own five bytes come back first, the line being one wire. The reply at
idle is byte for byte the one `record` wrote for the same request above. At
3000 rpm two of the twelve RAM bytes differ (entries 18 and 20, RAM A3h and
392h) and the checksum with them; both replies sum to 0. From the last byte
written to the last byte read took 23 ms on this computer: 21 ms are the
twenty bytes on the line at 1.056 ms each.

### With an Ostrich on the same ECU

The line and the Ostrich are on one ECU, so what a tuning program writes
shows in what a logging program then reads. With

```
> hondaecu-cli serve P28-230.bin --line 47821 --one-wire --ostrich-tcp 47823 --seconds 18 --save saved.bin
```

the request for entries 0 to 63, `20 05 00 40 9B`, was written to the line
at 9 s, at idle. Then the low-cam fuel cell read at 800 rpm and 35 kPa, ROM
`0x7051`, was raised from `87h` to `A7h` through the Ostrich, with the
checksum filler at `0x7FFF` lowered to match (the change of docs/MOATES.md,
"Trying it without a serial pair"), and the request written again four
seconds later:

```
[   9.00 s] t    9.0 s  idle       rpm   800  map  35.0 kPa  injector 2263 2264 2265 2265 us
[   9.44 s] Ostrich: ROM 0x7000..0x7FFF written (4096 bytes)
[  10.00 s] t   10.0 s  idle       rpm   800  map  35.0 kPa  injector 2655 2657 2656 2656 us
```

Both replies are 67 bytes and sum to 0. Three of the 64 entries differ:

| entry | RAM | before | after |
|---|---|---|---|
| 32 | 149h | 83 | 86 |
| 37 | 390h | 37 | 92 |
| 40 | 399h | 4F | 4D |

What those RAM bytes hold is not worked out here; that they moved with the
fuel cell and the injector pulse is the point. `saved.bin` differs from the
ROM file at `0x7051` and `0x7FFF` only.

The tests in `src/serve.rs` do the same on free ports with the ECU running
as fast as the computer goes; the one that needs ROM 230 is behind the
`p28-rom` feature.
