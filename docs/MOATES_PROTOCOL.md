# Moates frames this program sends

The command bytes below are the ones `hondaecu-cli moates` puts on the wire. The code is in `src/moates/`; the commands are in [MOATES.md](MOATES.md). Checksums are an 8-bit wrapping sum of the bytes that precede them. The success byte is `O` (`0x4F`).

## Sources

The vendor's sheet is the Moates Hardware Interfacing Guide v19 (2/11/10), linked from <https://shop.moates.net/pages/dev-hardware-interfacing-guide> as <https://static.moates.net/zips/firmware/protocols/Moates%20Hardware%20Protocols%20v19.zip>.

A fetch of that zip on 2026-11-28 returned Cloudflare HTTP 522 (origin timeout). The bytes in this file are taken from clients that speak to the same devices:

- Ostrich 2 memory, banks, and `NS`: <https://github.com/mstrand/ostrich2>
- Burn1/Burn2 chip commands and the `S 00 S` speed-up: <https://github.com/keith-daigle/moates>
- `VV` family bytes, the `S, 7` speed-up, and vendor set/reset: what eCtune sends to the same devices

The spreadsheet is not in this repository. A copy of the same v19 sheet is in the ostrich2 repository above, as `docs/Moates Hardware Protocols v19.xls`; its Ostrich 2.0 page is what the device side below follows where the clients are silent. It names no 27C128/256/512 type bytes for the burners, so those stay out, and the Ostrich 2 address trace stays out too.

## `VV`

Two bytes, `V V`, and no checksum.

The reply is three bytes: major, minor, id. Printed as `{major}.{minor:02}.{id}` when the id is a printable character (`20.04.O`, `5.01.X`).

| Reply | Family |
| --- | --- |
| id `'O'` and major 10 | Ostrich 1.0 |
| id `'O'` and major 20 | Ostrich 2.0 |
| id `'O'`, any other major | Ostrich, same emulator commands |
| id `'D'` | Demon. Original Demon and Demon II both use `'D'`. |
| major 11, any id other than `'O'` | Demon (older reply) |
| major `0x05` | Burn1/Burn2. Same command set. |
| anything else | printed and left alone |

`'O'` and `'D'` are tested before major `0x05`. An unknown triple is printed. No later command is sent.

The Burn client appends a checksum to `VV` (`V V 0xAC`, because `'V'+'V' = 172`) by way of its generic sender. The Ostrich client and eCtune send the two bytes alone. This program sends the two bytes alone.

## Speed-up

Identify opens at 921600 8N1 with a 400 ms timeout. On timeout it drops to 115200 and tries, in order:

| Code | Frame | Where it comes from |
| --- | --- | --- |
| 0 | `53 00 53` (`S 00 S`) | Burn client |
| 7 | `53 07 5A` | eCtune, already at 115200 |

A reply of `O` moves the port back to 921600 for a second `VV`. Transfers after that use a 2 s timeout. An erase waits 1 s (tests pass a zero wait) and then reads `O`.

## Emulator memory

Ostrich 1.0, Ostrich 2.0, a generic Ostrich, and both Demons use these commands. The image is 512 KiB. Address and length are multiples of 256. One frame carries 1 to 16 pages (256 to 4096 bytes). The count byte is `length >> 8` and is never 0.

| Command | Frame |
| --- | --- |
| Read | `Z R count (addr>>16 & 7) (addr>>8) checksum`, then `data checksum` |
| Write | `Z W count (addr>>16 & 7) (addr>>8) data checksum`, then `O` |

The write checksum covers the header and the data.

Banks are 0 through 8. A set expects `O`. A get returns one byte.

| Command | Frame | Checksum example |
| --- | --- | --- |
| Set I/O bank | `B R bank checksum` | bank 0 → `42 52 00 94` (148) |
| Get I/O bank | `B R R checksum` | `42 52 52 E6` (230) |
| Set emulation bank | `B E bank checksum` | |
| Get emulation bank | `B E R checksum` | 217 |
| Set saved emulation bank | `B S bank checksum` | bank 0 → `42 53 00 95` (149) |
| Get saved emulation bank | `B E S checksum` | 218 |

`bank set` sends I/O, then emulation, then saved.

eCtune sends 135 as the checksum of a bank-0 I/O set. 135 is the sum of `B E 0`, and the sum of `B R 0` is 148. This program sends the running sum, which is what the other bank frames eCtune sends add up to (217, 218, 149, 150).

## Burn1 / Burn2

The first byte is the chip. Then `R`, `W`, or `E`. The count byte is the length, and 0 means 256. Address bytes are the high byte then the low byte of the low 16 bits. Banked chips insert `address >> 16` in front of those two bytes.

| Chip | Type | Size | Banked | Write | Erase |
| --- | --- | --- | --- | --- | --- |
| SST27SF512 | `5` | `0x10000` | no | yes | one erase, no bank byte |
| AT29C256 | `2` | `0x8000` | no | yes | no erase command; the chip erases while programming |
| AM29F040 | `4` | `0x80000` | 8 × 64 KiB | yes | erase per bank, then `O` |
| 2732A | `3` | `0x1000` | no | no | no |
| EEC-IV / F3 via F2A | `J` | `0x80000` | 8 × 64 KiB | yes | same as the AM29F040 |

Read: header + checksum, reply is data + checksum.

Write: header, then data, then one checksum of header and data, then `O`. The checksum is not placed between the header and the data.

Erase: `type E [bank] checksum`, wait, `O`.

A read of 256 bytes at address 0 on an SST27SF512 is `35 52 00 00 00` plus the sum. A read of address `0x12345` on an AM29F040 is type `4`, `R`, count `0`, bank `1`, `0x23`, `0x45`, then the sum.

`burn write` places a short file at `chip_size - file_len`. 32768 bytes into a 65536-byte chip land at `0x8000`.

## Vendor

Ostrich and Demon only.

| Action | Frame |
| --- | --- |
| Read | `4E 53 A1` (`N S` plus sum). Reply is vendor, 8 serial bytes, checksum. |
| Set | `N vendor serial[8] checksum`, then `O`. |

Vendor 0 is none. Vendor 1 is eCtune. Any other byte is sent as itself when `--id` is passed. The serial bytes in a set are the bytes just read. A new serial is not written.

On a Demon, a vendor other than 0 wipes the emulation image. `set_request` returns an error for that case unless the confirm flag is set, and the caller does that check before the `NS` read. No `N` frame is built.

## Demon logger

Setup is `D R`, then the payload, then a checksum, and the device answers `O`. The default payload is:

```
0F 17 00 05 00
```

mask `0x0F`, baud divisor `0x17` (38400 in the vendor example), `0x00`, `0x05`, element count `0`. Element count 0 is ADC only.

The vendor page shows a longer example whose last byte is `0x1F`. The sum of the bytes before it is `0xCB`, so that blob is not an 8-bit-sum frame and this program does not send it. `--setup` is how a real table is passed. The checksum is added here.

`d` (`0x64`) asks for one packet. The reply is the raw bytes, with no checksum. `--length` says how many to read. Honda channel numbers are not decoded.

## Device side

`hondaecu-cli serve --ostrich` answers these frames as an Ostrich 2.0 (`src/moates/device.rs`; the command is in [MOATES.md](MOATES.md), "Emulated Ostrich"). Every frame but `VV` ends in the 8-bit sum of the bytes before it; a frame whose sum is wrong is answered `?` and changes nothing. `?` is the sheet's reply for "failed checksum, failed command execution, or other failure".

| Frame | Answer |
| --- | --- |
| `V V` | `14 04 4F`: major 20 (Ostrich 2.0), minor 4, id `O` |
| `S 00 cs` | `O`, then the line runs at 921600 |
| `S 07 cs` | `O`, then 115200. The `O` goes at the old baud, as the sheet says. Any other code: `?` |
| `B R n cs`, `B E n cs`, `B S n cs` | `O` for n 0 to 8 (I/O, emulation, saved emulation bank); `?` above 8 |
| `B R R cs`, `B E R cs`, `B E S cs` | the I/O, emulation, saved emulation bank, one byte |
| `R n MSB LSB cs` | n bytes (0 is 256) from `MSB:LSB` in the I/O bank, then their sum |
| `W n MSB LSB data cs` | `O`; n bytes (0 is 256) into the I/O bank at `MSB:LSB` |
| `Z R n MMSB MSB cs` | n pages of 256 (0 is 256 pages, 64 KiB), then their sum |
| `Z W n MMSB MSB data cs` | `O`; n pages (0 is 256) written. The sum covers the header and the data |
| `N S cs` | vendor, eight serial bytes (`EMULATED`, `45 4D 55 4C 41 54 45 44`), their sum. Vendor 0 at start |
| `N vendor serial[8] cs` | `O` and the new vendor when the serial is the device's; `?` otherwise |
| anything else | `?`, and the bytes that came with it are dropped |

Addresses. An `R`, `W`, `ZR` or `ZW` address is an offset in the I/O bank's 64 KiB and wraps inside it. `MMSB` counts only while the I/O bank is 8: then the address is `(MMSB & 7) << 16 | MSB << 8` over the whole 512 KiB. That is the sheet's "The MMSB value will only be taken into account when the bank response of a 'B'+'R'+'R'+ CS = 8".

What the ECU reads. A 28-pin 27C256 socket sees the top 32 KiB of the emulation bank: ROM address `a` is memory `bank * 0x10000 + 0x8000 + a`. The sheet: "if you upload a 32k file, upload it from 8000-FFFF". Emulation bank 8 presents the full 4 Mbit to a socket that has the address lines for it; a 28-pin socket has no A16 to A18, and this device takes them as low, so bank 8 shows bank 0's top half.

Framing. A frame can arrive in any number of pieces and is answered once it is whole. A frame that stops arriving for 0.5 s is dropped. An unknown first byte, or `B` or `Z` followed by a byte no frame has there, is answered with one `?` and everything buffered with it is dropped: the device cannot tell where an unknown frame ends.

Choices the sources leave open:

- `B S n` sets only the saved bank. The sheet's wording ("make it persistent") could also mean the live one; the clients send `B E n` as well, so they see no difference.
- `N S` followed by anything is a vendor read. The sheet's vendor change, `N` + vendor + serial, would begin the same way for vendor `53h`; that vendor cannot be set here.
- The serial-number change (`N n` plus eight bytes) is refused: the sheet's wording does not say what the device answers, and nothing this program talks to sends it. It answers `?`.
- The sheet also lists `r`, `w` and `X` block frames, forms of `R`, `W`, `ZR` and `ZW` encrypted with randomizer bytes, and the address-trace frame `T`. No client this program was checked against sends them, and they are answered `?`.
- The baud of a real serial line is set when the speed-up says so. On a TCP socket and on a virtual COM pair the baud changes nothing.

## Left out on purpose

- 27C128, 27C256, 27C512 type bytes
- Ostrich 2 address trace
- APU1, QuarterHorse, RoadRunner, Hulog, Jaybird
- HDR1 and F2E
- A keyed vendor mode and the blank-serial `Nn` write
- A Neptune vendor byte, until a source names one
