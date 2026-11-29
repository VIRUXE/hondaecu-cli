//! The client in this module against the emulated Ostrich in `device.rs`,
//! through an in-memory line. No serial port is opened.

use pretty_assertions::assert_eq;

use super::device::loopback::DevicePort;
use super::device::{Ostrich, RomPatch, REFUSED, ROM_SIZE, SERIAL};
use super::emulator::{self, Banks};
use super::error::Error;
use super::frame::with_checksum;
use super::identify::{self, Family};
use super::serve::LiveRom;
use super::vendor;
use crate::bench::{Bench, Stop};

/// A ROM whose reset vector is 0x0100, where it jumps to itself for ever.
fn spinning_rom() -> Vec<u8> {
    let mut rom = vec![0xFF; ROM_SIZE];
    rom[0] = 0x00;
    rom[1] = 0x01;
    rom[0x100] = 0xCB; // SJ
    rom[0x101] = 0xFE; // to itself
    rom
}

fn connected(device: Ostrich) -> DevicePort {
    let mut port = DevicePort::new(device);
    let (identity, baud) = identify::identify(&mut port).unwrap();
    assert_eq!(identity.family, Family::Ostrich2);
    assert_eq!(baud, 921_600);
    port
}

#[test]
fn the_client_identifies_the_emulated_device_as_an_ostrich_2() {
    let mut port = DevicePort::new(Ostrich::new(&spinning_rom()));
    let (identity, baud) = identify::identify(&mut port).unwrap();
    assert_eq!(identity.family, Family::Ostrich2);
    assert_eq!(identity.version_label(), "20.04.O");
    assert_eq!(identity.raw, [20, 4, b'O']);
    assert_eq!(baud, 921_600);
}

#[test]
fn a_cold_device_at_115200_is_found_through_the_speed_up() {
    let mut port = DevicePort::new(Ostrich::cold(&spinning_rom()));
    let (identity, baud) = identify::identify(&mut port).unwrap();
    assert_eq!(identity.family, Family::Ostrich2);
    assert_eq!(baud, 921_600);
    assert_eq!(port.device.baud(), 921_600);
}

#[test]
fn the_speed_up_frame_for_115200_moves_the_device_there() {
    let mut port = DevicePort::new(Ostrich::new(&spinning_rom()));
    assert_eq!(port.raw(&identify::speed_frame(7)), b"O");
    assert_eq!(port.device.baud(), 115_200);
    assert_eq!(port.raw(&[b'S', 9, b'S' + 9]), vec![REFUSED]);
}

#[test]
fn banks_read_back_as_set_and_the_emulation_bank_moves_the_rom() {
    let rom = spinning_rom();
    let mut port = connected(Ostrich::new(&rom));
    assert_eq!(emulator::get_banks(&mut port).unwrap(), Banks { io: 0, emulation: 0, saved: 0 });

    emulator::set_banks(&mut port, 3).unwrap();
    assert_eq!(emulator::get_banks(&mut port).unwrap(), Banks { io: 3, emulation: 3, saved: 3 });
    // Bank 3 is erased: the ECU now reads FFh everywhere.
    assert_eq!(port.patches.last().unwrap(), &RomPatch { offset: 0, bytes: vec![0xFF; ROM_SIZE] });

    emulator::set_banks(&mut port, 0).unwrap();
    assert_eq!(port.patches.last().unwrap(), &RomPatch { offset: 0, bytes: rom.clone() });
    assert_eq!(port.device.rom(), &rom[..]);

    // Bank 9 does not exist.
    assert_eq!(port.raw(&with_checksum(vec![b'B', b'E', 9])), vec![REFUSED]);
    assert_eq!(port.device.banks(), (0, 0, 0));
}

#[test]
fn a_full_32k_write_reads_back_and_verifies() {
    let mut port = connected(Ostrich::new(&spinning_rom()));
    let image: Vec<u8> = (0..ROM_SIZE).map(|i| (i * 7 + i / 256) as u8).collect();

    emulator::write(&mut port, 0x8000, &image).unwrap();
    emulator::verify(&mut port, 0x8000, &image).unwrap();
    assert_eq!(emulator::read(&mut port, 0x8000, ROM_SIZE).unwrap(), image);
    assert_eq!(port.device.rom(), &image[..]);

    // Eight 4 KiB frames, eight patches, end to end over the whole image.
    assert_eq!(port.patches.len(), 8);
    let mut joined = vec![0u8; ROM_SIZE];
    for patch in &port.patches {
        joined[patch.offset..patch.offset + patch.bytes.len()].copy_from_slice(&patch.bytes);
    }
    assert_eq!(joined, image);
}

#[test]
fn a_partial_write_changes_only_its_page_and_only_the_rom_half_reaches_the_ecu() {
    let rom = spinning_rom();
    let mut port = connected(Ostrich::new(&rom));

    emulator::write(&mut port, 0x9000, &[0x5A; 256]).unwrap();
    assert_eq!(port.patches, vec![RomPatch { offset: 0x1000, bytes: vec![0x5A; 256] }]);

    // The bottom half of the bank is memory the 28-pin socket does not show.
    emulator::write(&mut port, 0x0000, &[0x11; 512]).unwrap();
    assert_eq!(port.patches.len(), 1);

    let bank = emulator::read(&mut port, 0, 0x1_0000).unwrap();
    assert_eq!(&bank[..512], &[0x11; 512][..]);
    assert_eq!(&bank[512..0x8000], &vec![0xFF; 0x8000 - 512][..]);
    let mut expected = rom.clone();
    expected[0x1000..0x1100].fill(0x5A);
    assert_eq!(&bank[0x8000..], &expected[..]);
}

#[test]
fn a_frame_with_a_bad_checksum_is_refused_and_changes_nothing() {
    let rom = spinning_rom();
    let mut port = connected(Ostrich::new(&rom));

    let mut frame = emulator::write_frame(0x8000, &[0x00; 256]).unwrap();
    *frame.last_mut().unwrap() ^= 0x01;
    assert_eq!(port.raw(&frame), vec![REFUSED]);
    assert!(port.patches.is_empty());
    assert_eq!(port.device.rom(), &rom[..]);

    let mut frame = emulator::read_frame(0x8000, 256).unwrap();
    *frame.last_mut().unwrap() ^= 0x01;
    assert_eq!(port.raw(&frame), vec![REFUSED]);

    // A bank set with a wrong sum is refused the same way.
    let mut bad = emulator::io_set_frame(0);
    *bad.last_mut().unwrap() = 135;
    assert_eq!(port.raw(&bad), vec![REFUSED]);

    // The line is still in step: the next frame is answered.
    assert_eq!(emulator::read(&mut port, 0x8000, 256).unwrap(), rom[..256].to_vec());
}

#[test]
fn a_refused_write_reaches_the_client_as_not_ok() {
    let mut port = connected(Ostrich::new(&spinning_rom()));
    // An I/O bank the device does not have: the set is refused.
    let frame = with_checksum(vec![b'B', b'R', 12]);
    super::transport::write_all(&mut port, &frame).unwrap();
    let error = super::transport::expect_ok(&mut port).unwrap_err();
    assert!(matches!(error, Error::NotOk { reply: REFUSED }), "{error}");
}

#[test]
fn the_vendor_reads_back_and_a_set_needs_the_current_serial() {
    let mut port = connected(Ostrich::new(&spinning_rom()));
    let record = vendor::read_vendor(&mut port).unwrap();
    assert_eq!((record.id, record.serial), (0, SERIAL));

    vendor::write_vendor(&mut port, Family::Ostrich2, 1, false).unwrap();
    assert_eq!(vendor::read_vendor(&mut port).unwrap().id, 1);

    let mut wrong = vec![b'N', 0];
    wrong.extend_from_slice(b"SOMEONES");
    assert_eq!(port.raw(&with_checksum(wrong)), vec![REFUSED]);
    assert_eq!(vendor::read_vendor(&mut port).unwrap().id, 1);
}

#[test]
fn the_byte_frames_r_and_w_reach_the_io_bank() {
    let mut port = connected(Ostrich::new(&spinning_rom()));
    assert_eq!(port.raw(&with_checksum(vec![b'W', 2, 0x80, 0x10, 0xAB, 0xCD])), b"O");
    assert_eq!(port.patches, vec![RomPatch { offset: 0x10, bytes: vec![0xAB, 0xCD] }]);
    assert_eq!(port.raw(&with_checksum(vec![b'R', 2, 0x80, 0x10])), vec![0xAB, 0xCD, 0xAB_u8.wrapping_add(0xCD)]);
    // Count 0 is 256 bytes.
    let reply = port.raw(&with_checksum(vec![b'R', 0, 0x80, 0x00]));
    assert_eq!(reply.len(), 257);
}

#[test]
fn the_high_address_byte_counts_only_in_io_bank_8() {
    let mut port = connected(Ostrich::new(&spinning_rom()));
    // I/O bank 0: 0x38000 is bank 0's 0x8000, the ROM.
    emulator::write(&mut port, 0x3_8000, &[0x22; 256]).unwrap();
    assert_eq!(port.device.memory()[0x8000], 0x22);
    assert_eq!(port.device.memory()[0x3_8000], 0xFF);

    emulator::set_banks(&mut port, 8).unwrap();
    emulator::write(&mut port, 0x3_8000, &[0x33; 256]).unwrap();
    assert_eq!(port.device.memory()[0x3_8000], 0x33);
    assert_eq!(port.device.memory()[0x8000], 0x22);
    assert_eq!(emulator::read(&mut port, 0x3_8000, 256).unwrap(), vec![0x33; 256]);
    // Emulation bank 8 on a 28-pin socket shows bank 0's top half.
    assert_eq!(port.device.rom()[0], 0x22);
}

#[test]
fn a_frame_split_across_reads_is_answered_once_it_is_whole() {
    let mut device = Ostrich::new(&spinning_rom());
    let frame = emulator::write_frame(0x8000, &[0x44; 4096]).unwrap();
    let mut replies = Vec::new();
    for piece in frame.chunks(61) {
        replies.extend(device.feed(piece).reply);
    }
    assert_eq!(replies, b"O");
    assert_eq!(device.rom()[..4096], [0x44; 4096]);
}

#[test]
fn a_write_the_ecu_does_not_see_is_reported_as_elsewhere() {
    let mut device = Ostrich::new(&spinning_rom());
    let out = device.feed(&emulator::write_frame(0x0000, &[0x11; 512]).unwrap());
    assert_eq!(out.reply, b"O");
    assert_eq!(out.events, vec![super::device::Event::Elsewhere { start: 0, length: 512 }]);
}

#[test]
fn an_unknown_command_is_refused_and_the_next_frame_works() {
    let mut device = Ostrich::new(&spinning_rom());
    assert_eq!(device.feed(b"Q").reply, vec![REFUSED]);
    assert_eq!(device.feed(b"VV").reply, vec![20, 4, b'O']);
}

#[test]
fn a_write_through_the_device_changes_what_the_running_cpu_reads() {
    let rom = spinning_rom();
    let mut bench = Bench::new(&rom);
    let live = LiveRom::default();
    let observe = |b: &mut Bench| {
        if live.waiting() {
            live.apply(&mut b.bus.rom);
        }
    };
    assert!(bench.run_observed(0.01, observe));
    assert_eq!(bench.cpu.pc, 0x0100);

    // The client rewrites the page holding the loop: 0xB4 at 0x0100 is not
    // an instruction.
    let mut port = connected(Ostrich::new(&rom));
    let mut page = port.device.rom()[0x100..0x200].to_vec();
    page[0] = 0xB4;
    emulator::write(&mut port, 0x8100, &page).unwrap();
    for patch in port.patches.drain(..) {
        live.push(patch);
    }

    assert!(!bench.run_observed(0.01, observe));
    assert!(matches!(bench.log.stop, Some((_, Stop::UndefinedOpcode { pc: 0x0100, byte: 0xB4 }))));
    assert_eq!(bench.bus.rom[0x100], 0xB4);
    assert_eq!(bench.bus.rom, port.device.rom());
}
