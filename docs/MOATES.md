# Moates hardware

`hondaecu-cli moates` controls a Moates Burn1, Burn2, Ostrich (1.0 and 2.0),
or Demon (original and Demon II) on an FTDI virtual COM port.

```
hondaecu-cli moates id
hondaecu-cli moates read -o rom.bin
hondaecu-cli moates burn write --chip sst27sf512 -i hondata.bin
```

The devices speak 8N1. Ostrich 2.0 and the burners are native at 921600. A cold unit may still be at 115200; `moates` sends the speed-up frame and retries `VV` at 921600.

This part has not been run against a device. `cargo test` drives an in-memory port. A bench checklist is at the bottom.

`hondaecu-cli moates --help` lists the commands, and `--help` after any of them lists its options. A bad command line exits with status 2, a device or file error with status 1.

## Getting it

`moates` is part of `hondaecu-cli`: the release archives and a build from source both have it (see the README, "Quick start" and "Building and testing"). On Linux the program uses the system's `libudev` to find the USB port; building it there needs `pkg-config` and the libudev headers (`libudev-dev` on Debian and Ubuntu).

## Port

`--port` selects the COM port or tty. With no `--port`, the command uses the only USB device whose vendor id is `0403` (FTDI). Several FTDI devices is an error that names them. `hondaecu-cli moates list` prints those devices and does not open a port.

Set the FTDI latency timer to 1 ms before a long transfer. This program cannot set it: the serialport crate has no latency-timer call. On Windows that setting is in Device Manager, on the USB serial port, under Advanced. Unplug the device and plug it back in after changing it.

## Commands

`hondaecu-cli moates id` prints the family, the firmware bytes, the raw `VV` reply, the port, and the baud.

Ostrich and Demon (both of them) share the emulator commands. A full read is 512 KiB. `--start` and `--length` narrow it. `--address` on `write` and `verify` defaults to 0. Address and length are multiples of 256.

```
hondaecu-cli moates read -o rom.bin
hondaecu-cli moates read -o rom.bin --start 0x8000 --length 32768
hondaecu-cli moates write -i rom.bin --address 0x8000
hondaecu-cli moates verify -i rom.bin --address 0x8000
hondaecu-cli moates bank get
hondaecu-cli moates bank set 0
```

`bank set` writes the I/O bank, the live emulation bank, and the saved emulation bank. Bank 0 is the 28-pin view. Bank 8 is the full 4 Mbit image.

A 32 KiB Honda image goes at `--address 0x8000`. A bank is 64 KiB and a 28-pin socket shows its top half, so the Moates sheet says a 32 KiB file goes at 8000-FFFF; that is also where `burn write` puts one on a 64 KiB chip. At `--address 0` the bytes land where the ECU does not read them.

The address's top byte (`address >> 16`) only counts while the I/O bank is 8. With I/O bank 0 to 7 a transfer stays inside that bank's 64 KiB, so a 512 KiB read returns the same bank eight times.

Burn commands refuse to run unless `VV` says Burn1/Burn2. Burn1 and Burn2 share hardware byte `0x05` and the same command set.

```
hondaecu-cli moates burn read --chip sst27sf512 -o chip.bin
hondaecu-cli moates burn write --chip sst27sf512 -i hondata.bin
hondaecu-cli moates burn verify --chip sst27sf512 -i hondata.bin
hondaecu-cli moates burn erase --chip sst27sf512
hondaecu-cli moates burn blank --chip sst27sf512
```

A file shorter than the chip is placed at the top (`chip size - file length`), so a 32 KiB Honda bin lands at `0x8000` in an SST27SF512. `--address` overrides that. The address and the file length have to be multiples of 256.

`burn write` on an erasable chip erases, blank-checks the whole chip for `0xFF`, programs the span, and reads it back. The AT29C256 erases itself while programming, so that chip skips the separate erase and blank-check.

Demon logging refuses to run unless `VV` says Demon. `--length` is required: the ADC-only setup does not carry a packet size. Packets are printed as hex until Ctrl-C. Channel decoding is left out.

```
hondaecu-cli moates demon log --length 16
hondaecu-cli moates demon log --length 16 --rate 10 --setup "0F 17 00 05 00"
```

`--setup` replaces the bytes after `DR` and before the checksum. The default setup is ADC-only: mask `0x0F`, baud divisor `0x17`, then `00 05 00`.

## Chips

| `--chip` | Type byte | Size | Commands |
| --- | --- | --- | --- |
| `sst27sf512`, `27sf512` | `5` | 64 KiB | read, write, verify, erase, blank |
| `at29c256` | `2` | 32 KiB | read, write, verify, blank |
| `am29f040` | `4` | 512 KiB, 8 banks | read, write, verify, erase, blank |
| `m2732a` | `3` | 4 KiB | read, verify, blank |
| `eeciv` | `J` | 512 KiB, 8 banks | read, write, verify, erase, blank |

`eeciv` is an F3 module through the F2A adapter. Erase on `am29f040` and `eeciv` is one command per 64 KiB bank.

27C128, 27C256, and 27C512 can be read on the burner hardware. Their type bytes are not in the public clients this program was checked against, nor in the Moates protocol sheet (v19), so those chips are left out. See [MOATES_PROTOCOL.md](MOATES_PROTOCOL.md).

## Vendor id

`hondaecu-cli moates vendor` prints the vendor byte and the eight serial bytes. `hondaecu-cli moates vendor set` writes a new vendor byte and the same serial.

| Command | Byte |
| --- | --- |
| `vendor set none` | 0 |
| `vendor set ectune` | 1 |
| `vendor set --id 0xNN` | that byte |

A Neptune vendor byte is not in the clients this program was checked against. `--id` is how you send one once a hardware report names it.

On a Demon, any vendor other than 0 wipes the emulation image. That command stops, and sends no vendor frame, unless you pass `--confirm-wipe`. Ostrich, and `vendor set none` on a Demon, do not need the flag.

After a successful set, unplug the device, count to three, and plug it back in.

## Emulated Ostrich

`hondaecu-cli serve` with `--ostrich` or `--ostrich-tcp` is the device end. It answers the Ostrich 2.0 frames on a serial port or a TCP socket, with the emulated ECU from `check` and `record` plugged into it, running a ROM in real time. A program that talks to an Ostrich reads the ROM and writes it while the engine runs, and a write reaches the CPU at the next instruction, as with a real emulator in the car. There is no car and no hardware: this is how a ROM change is tried end to end.

```
hondaecu-cli serve <rom.bin> (--ostrich <COMx|tty> | --ostrich-tcp <port|host:port>)
                   [--drive <file>] [--car <preset|file>] [--set key=value]...
                   [--ecu p28|p30] [--board-gearbox manual|automatic]
                   [--save <file>] [--seconds <n>]
```

- `--ostrich` opens a serial port at 921600 8N1. `--ostrich-tcp` listens on a socket instead (a bare number is a port on this computer); one client at a time, and the next one finds the memory as the last left it.
- The same command serves the ECU's serial line (`--line`) and takes the engine speed, the load and the other inputs over a control channel (`--control`): docs/SERIAL.md, "Over TCP". They are on the same running ECU, so a change written through the Ostrich shows in what the serial line reports.
- `--drive` is a drive file as for `record` (docs/RECORD.md). It runs once and its last leg is then held where it ends. Without it the ECU gets 2 s with the key on, 1.5 s on the starter, then a warm idle (800 rpm, 35 kPa) until the program stops.
- `--car`, `--set`, `--ecu` and `--board-gearbox` describe the car as for `check`.
- `--save` writes the 32 KiB the ECU was running when the program stops. Type `q` and Enter to stop, or pass `--seconds`. Ctrl-C stops without saving.

Once a second it prints the ECU time, the leg, the engine speed, the manifold pressure and the last pulse of each injector. Every write that reaches the ROM is printed with its addresses, in ROM terms (`0x0000..0x7FFF`).

### What the ECU sees

The memory is the Ostrich's 512 KiB, all `FFh` at the start, in eight banks of 64 KiB. The ROM given on the command line is put at `0x8000..0xFFFF` of bank 0, and every bank starts at 0. The ECU, in a 28-pin 27C256 socket, reads the top half of the emulation bank: ROM address `a` is memory `emulation bank * 0x10000 + 0x8000 + a`. Emulation bank 8 presents the whole 4 Mbit; a 28-pin socket has no A16 to A18, so this program reads them low and the ECU sees bank 0's top half.

So a client writes a Honda image at `0x8000` (above), and a ROM byte at `a` is at `0x8000 + a`: the fuel cell at ROM `0x7051` is emulator address `0xF051`. A write anywhere else changes memory and not the running ECU. Setting the emulation bank to another bank puts that bank's top half in front of the ECU at once.

A write the ECU sees is copied into the CPU's ROM image between two instructions. The next instruction reads the new bytes, so a write that breaks the ROM's checksum makes a stock P28 reset some seconds later, as it would in the car (`check`, "settles after power-on"). If the ROM stops the emulator (an invalid instruction), the device goes on answering, and the next write powers the ECU up again on the image as it then is.

### What it answers

The frames are described in [MOATES_PROTOCOL.md](MOATES_PROTOCOL.md), "Device side". In short: `VV` answers `14 04 4F` (Ostrich 2.0, firmware 20.04, id `O`); `NS` answers vendor 0 and the serial `EMULATED`; bank sets answer `O` and gets answer the bank; `R`, `W`, `ZR` and `ZW` read and write memory; and a frame with a wrong checksum, a bank above 8, or a command it does not know answers `?` and changes nothing.

### With TunerPro RT

TunerPro RT talks to an Ostrich on a COM port, so it needs a virtual serial port pair: two COM ports joined by a null-modem cable in software. com0com is one (install it yourself; this program installs no driver). With the pair COM10 and COM11:

```
hondaecu-cli serve P28-230.bin --ostrich COM11 --save tuned.bin
```

and point TunerPro RT's Ostrich 2.0 emulation at COM10. `serve` prints every write: one that reaches the ECU in ROM addresses, one that does not as `memory ... written, not the ECU's ROM` with its emulator addresses. If an upload from TunerPro shows up as the second kind, it put the image where the 28-pin socket does not read. A virtual pair passes the bytes whatever the baud, so the speed-up frame changes nothing on it but is answered as a device would.

This has not been run with TunerPro RT or with a virtual pair: there is no such pair on the computer this was written on. Which frames TunerPro RT sends is not known from a capture; if it sends one this device does not know, the window shows `?` replies to it. A report of what it sent is welcome.

### Trying it without a serial pair

The client in this program reaches the same device over TCP with `--tcp`. This was run on 2026-11-29 with the stock P28 ROM 230, at idle. The low-cam fuel map cell at ROM `0x7051` (`87h`) is the one read at 800 rpm and 35 kPa; it was raised to `A7h`, and the ROM's checksum filler at `0x7FFF` lowered from `FFh` to `DFh` so the sum of the image stays 0. Both bytes are in the same 4 KiB, so one `ZW` frame carries both and the ECU never sees half of the change.

```
> hondaecu-cli serve P28-230.bin --ostrich-tcp 5555 --seconds 22 --save saved.bin
```

From another window, ten seconds in:

```
> hondaecu-cli moates --tcp 5555 id
family: Ostrich 2.0
version: 20.04.O
raw: 14 04 4f
port: 5555
baud: 921600
> hondaecu-cli moates --tcp 5555 read -o top.bin --start 0xF000 --length 4096
read 4096 bytes into top.bin
    (top.bin offset 0x051 set from 87 to A7, offset 0xFFF from FF to DF: top-richer.bin)
> hondaecu-cli moates --tcp 5555 write -i top-richer.bin --address 0xF000
wrote 4096 bytes at 0xf000
> hondaecu-cli moates --tcp 5555 verify -i top-richer.bin --address 0xF000
verified 4096 bytes at 0xf000
```

What `serve` printed (the connect and close lines of each command left out):

```
t    9.0 s  idle       rpm   800  map  35.0 kPa  injector 2265 2263 2266 2265 us
t   10.0 s  idle       rpm   800  map  35.0 kPa  injector 2258 2260 2261 2261 us
[  10.11 s] Ostrich: ROM 0x7000..0x7FFF written (4096 bytes)
t   11.0 s  idle       rpm   800  map  35.0 kPa  injector 2943 2938 2935 2947 us
t   12.0 s  idle       rpm   800  map  35.0 kPa  injector 2872 2880 2879 2876 us
t   14.0 s  idle       rpm   800  map  35.0 kPa  injector 2747 2747 2742 2754 us
t   16.0 s  idle       rpm   800  map  35.0 kPa  injector 2619 2618 2617 2617 us
t   20.0 s  idle       rpm   800  map  35.0 kPa  injector 2597 2597 2596 2595 us
saved the ROM the ECU was running to saved.bin
```

The injector pulse went from 2260 us to 2940 us within the second after the write, then settled near 2600 us as the ROM's own corrections worked on it (the modelled oxygen sensor stays at 0.45 V). `saved.bin` differs from the original ROM at `0x7051` and `0x7FFF` only. A full read of `0x8000..0xFFFF` before the write was the ROM file byte for byte.

An earlier try changed `0x7050` and `0x705A`, two bytes beside the idle's cells that it barely depends on, without mending the checksum: the injector pulse did not move, and about four seconds later the ROM reset itself, then again every few seconds, as a stock P28 does on a bad sum.

## What the tests cover

`cargo test` runs `src/moates/tests.rs`, which checks framing against an in-memory port: `VV`, both speed-up frames, emulator read/write/bank, every chip header, one Demon `DR` plus `d` exchange, vendor read/set for vendor 0 and vendor 1, and the Demon wipe guard. A refused Demon vendor set builds no frame.

`src/moates/device_tests.rs` joins the client to the emulated Ostrich through an in-memory line that carries both directions: identify (also from a cold device at 115200, through the speed-up), bank get and set, a full 32 KiB write read back and verified, a partial write, frames with a bad checksum, the vendor read and set, the byte frames `R` and `W`, the high address byte in I/O bank 8, a frame that arrives in pieces, an unknown command, and a write that changes what a running CPU executes.

## Bench checklist

Run this on hardware when you have it. The results belong in a [Moates hardware report](https://github.com/VIRUXE/hondaecu-cli/issues/new?template=moates-hardware-report.yml) so the next protocol gap can be filled from a real reply.

1. Set the FTDI latency timer to 1 ms. Unplug the device, count to three, plug it back in.
2. `hondaecu-cli moates list`, then `hondaecu-cli moates id --port COMx`.
3. On an Ostrich or Demon: `hondaecu-cli moates vendor`, then `hondaecu-cli moates bank get`, then `hondaecu-cli moates read -o dump.bin --length 256`.
4. On a burner: `hondaecu-cli moates burn read --chip <chip> -o chip.bin` before any write.
5. Treat `vendor set ectune` on a Demon as a wipe. Pass `--confirm-wipe` only when that is what you want.

## Out of scope

APU1, QuarterHorse, RoadRunner, Hulog, and Jaybird. Ostrich 2 address trace. 27C128/256/512 type bytes. Honda channel decoding of Demon log packets. Writing a new serial number. HDR1 and F2E adapters.
