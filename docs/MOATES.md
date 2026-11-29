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
hondaecu-cli moates write -i rom.bin --address 0
hondaecu-cli moates verify -i rom.bin
hondaecu-cli moates bank get
hondaecu-cli moates bank set 0
```

`bank set` writes the I/O bank, the live emulation bank, and the saved emulation bank. Bank 0 is the 28-pin view. Bank 8 is the full 4 Mbit image.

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

27C128, 27C256, and 27C512 can be read on the burner hardware. Their type bytes are not in the public clients this program was checked against, and the Moates protocol spreadsheet did not download, so those chips are left out. See [MOATES_PROTOCOL.md](MOATES_PROTOCOL.md).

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

## What the tests cover

`cargo test` runs `src/moates/tests.rs`, which checks framing against an in-memory port: `VV`, both speed-up frames, emulator read/write/bank, every chip header, one Demon `DR` plus `d` exchange, vendor read/set for vendor 0 and vendor 1, and the Demon wipe guard. A refused Demon vendor set builds no frame.

## Bench checklist

Run this on hardware when you have it. The results belong in a [Moates hardware report](https://github.com/VIRUXE/hondaecu-cli/issues/new?template=moates-hardware-report.yml) so the next protocol gap can be filled from a real reply.

1. Set the FTDI latency timer to 1 ms. Unplug the device, count to three, plug it back in.
2. `hondaecu-cli moates list`, then `hondaecu-cli moates id --port COMx`.
3. On an Ostrich or Demon: `hondaecu-cli moates vendor`, then `hondaecu-cli moates bank get`, then `hondaecu-cli moates read -o dump.bin --length 256`.
4. On a burner: `hondaecu-cli moates burn read --chip <chip> -o chip.bin` before any write.
5. Treat `vendor set ectune` on a Demon as a wipe. Pass `--confirm-wipe` only when that is what you want.

## Out of scope

APU1, QuarterHorse, RoadRunner, Hulog, and Jaybird. Ostrich 2 address trace. 27C128/256/512 type bytes. Honda channel decoding of Demon log packets. Writing a new serial number. HDR1 and F2E adapters.
