//! Wire-level fixtures. No serial port is opened.

use std::time::Duration;

use moates::burner::{
    self, Chip, erase_header, image_offset, program, read_request, transfer_header, write_request,
};
use moates::demon::{self, adc_setup};
use moates::emulator::{self, saved_set_frame};
use moates::frame::{checksum, with_checksum};
use moates::identify::{self, Family, Identity, speed_frame};
use moates::transport::MemoryPort;
use moates::vendor::{self, set_request};
use pretty_assertions::assert_eq;

const SERIAL: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];

#[test]
fn vv_is_two_bytes_and_a_direct_reply_selects_the_family() {
    let mut port = MemoryPort::new();
    port.push_read(vec![5, 1, b'X']);

    let (identity, baud) = identify::identify(&mut port).unwrap();

    assert_eq!(port.log, vec![b"VV".to_vec()]);
    assert_eq!(port.bauds, vec![921_600]);
    assert_eq!(baud, 921_600);
    assert_eq!(identity.family, Family::Burn);
    assert_eq!(identity.version_label(), "5.01.X");
    assert_eq!(identity.raw, [5, 1, b'X']);
}

#[test]
fn speed_frames_are_s00s_and_s07_with_its_sum() {
    assert_eq!(speed_frame(0), vec![b'S', 0x00, b'S']);
    assert_eq!(speed_frame(7), vec![83, 7, 90]);
}

#[test]
fn identify_falls_back_through_both_speed_frames() {
    let mut port = MemoryPort::new();
    port.push_timeout();
    port.push_read(vec![0x00]);
    port.push_read(vec![b'O']);
    port.push_read(vec![10, 15, b'O']);

    let (identity, baud) = identify::identify(&mut port).unwrap();

    assert_eq!(identity.family, Family::Ostrich1);
    assert_eq!(identity.version_label(), "10.15.O");
    assert_eq!(baud, 921_600);
    assert_eq!(
        port.log,
        vec![
            b"VV".to_vec(),
            speed_frame(0),
            speed_frame(7),
            b"VV".to_vec(),
        ]
    );
    assert_eq!(port.bauds, vec![921_600, 115_200, 921_600]);
}

#[test]
fn identify_accepts_the_first_speed_frame() {
    let mut port = MemoryPort::new();
    port.push_timeout();
    port.push_read(vec![b'O']);
    port.push_read(vec![20, 4, b'O']);

    let (identity, _) = identify::identify(&mut port).unwrap();

    assert_eq!(identity.family, Family::Ostrich2);
    assert_eq!(identity.version_label(), "20.04.O");
    assert_eq!(port.log[1], vec![b'S', 0, b'S']);
    assert_eq!(port.log.len(), 3);
}

#[test]
fn classify_keeps_ostrich_and_demon_ahead_of_the_burn_byte() {
    let cases = [
        ([10, 15, b'O'], Family::Ostrich1, "Ostrich 1.0"),
        ([20, 4, b'O'], Family::Ostrich2, "Ostrich 2.0"),
        ([1, 0, b'O'], Family::Ostrich, "Ostrich"),
        ([5, 0, b'O'], Family::Ostrich, "Ostrich"),
        ([1, 0, b'D'], Family::Demon, "Demon"),
        ([11, 1, b'Z'], Family::Demon, "Demon"),
        ([5, 0, b'D'], Family::Demon, "Demon"),
        ([5, 1, b'X'], Family::Burn, "Burn1/Burn2"),
        ([1, 2, 3], Family::Unknown, "unknown"),
    ];
    for (raw, family, label) in cases {
        let identity = Identity::from_raw(raw);
        assert_eq!(identity.family, family, "{raw:?}");
        assert_eq!(identity.family.label(), label);
    }
    assert_eq!(Identity::from_raw([1, 2, 3]).version_label(), "1.02.03");
    assert!(Family::Demon.is_emulator());
    assert!(Family::Ostrich2.allows_vendor());
    assert!(!Family::Burn.allows_vendor());
    assert!(!Family::Unknown.is_emulator());
}

#[test]
fn emulator_read_and_write_frames_cover_a_page_and_a_chunk() {
    let read = emulator::read_frame(0, 256).unwrap();
    assert_eq!(
        read,
        vec![b'Z', b'R', 1, 0, 0, checksum(&[b'Z', b'R', 1, 0, 0])]
    );

    let chunk = emulator::read_frame(0x1_0000, 0x1000).unwrap();
    assert_eq!(&chunk[..5], &[b'Z', b'R', 16, 1, 0]);
    assert_eq!(*chunk.last().unwrap(), checksum(&chunk[..chunk.len() - 1]));

    let data = vec![0x11u8; 256];
    let write = emulator::write_frame(0, &data).unwrap();
    assert_eq!(&write[..5], &[b'Z', b'W', 1, 0, 0]);
    assert_eq!(&write[5..261], &data[..]);
    assert_eq!(write[261], checksum(&write[..261]));
}

#[test]
fn emulator_read_checks_the_payload_checksum_and_write_expects_o() {
    let mut port = MemoryPort::new();
    let payload = vec![0xa5u8; 0x1100];
    let mut first = payload[..0x1000].to_vec();
    first.push(checksum(&payload[..0x1000]));
    let mut second = payload[0x1000..].to_vec();
    second.push(checksum(&payload[0x1000..]));
    port.push_read(first);
    port.push_read(second);

    let got = emulator::read(&mut port, 0, 0x1100).unwrap();
    assert_eq!(got, payload);
    assert_eq!(&port.log[0][..5], &[b'Z', b'R', 16, 0, 0]);
    assert_eq!(&port.log[1][..5], &[b'Z', b'R', 1, 0, 0x10]);

    let mut port = MemoryPort::new();
    port.push_read(vec![b'O']);
    emulator::write(&mut port, 0, &vec![0x11; 256]).unwrap();
    assert_eq!(port.log[0][1], b'W');
    assert_eq!(port.log.len(), 1);
}

#[test]
fn verify_names_the_first_mismatch() {
    let mut device = vec![0xffu8; 256];
    device[0x34] = 0xab;
    let sum = checksum(&device);
    device.push(sum);
    let mut port = MemoryPort::new();
    port.push_read(device);

    let mut file = vec![0xffu8; 256];
    file[0x34] = 0xcd;
    let error = emulator::verify(&mut port, 0x1200, &file).unwrap_err();
    assert_eq!(
        error.to_string(),
        "mismatch at 0x1234: device 0xab, file 0xcd"
    );
}

#[test]
fn bank_frames_and_a_set_of_all_three() {
    assert_eq!(emulator::io_get_frame(), vec![b'B', b'R', b'R', 230]);
    assert_eq!(saved_set_frame(0), vec![b'B', b'S', 0, 149]);
    assert_eq!(emulator::emulation_get_frame().last().copied(), Some(217));
    assert_eq!(emulator::saved_get_frame().last().copied(), Some(218));
    assert_eq!(emulator::io_set_frame(0).last().copied(), Some(148));

    let mut port = MemoryPort::new();
    port.push_read(vec![2]);
    port.push_read(vec![3]);
    port.push_read(vec![4]);
    let banks = emulator::get_banks(&mut port).unwrap();
    assert_eq!(banks.io, 2);
    assert_eq!(banks.emulation, 3);
    assert_eq!(banks.saved, 4);
    assert_eq!(port.log[0], emulator::io_get_frame());
    assert_eq!(port.log[1], emulator::emulation_get_frame());
    assert_eq!(port.log[2], emulator::saved_get_frame());

    let mut port = MemoryPort::new();
    port.push_read(vec![b'O']);
    port.push_read(vec![b'O']);
    port.push_read(vec![b'O']);
    emulator::set_banks(&mut port, 1).unwrap();
    assert_eq!(port.log[0], emulator::io_set_frame(1));
    assert_eq!(port.log[1], emulator::emulation_set_frame(1));
    assert_eq!(port.log[2], saved_set_frame(1));

    let mut port = MemoryPort::new();
    let error = emulator::set_banks(&mut port, 9).unwrap_err();
    assert!(port.log.is_empty(), "{error}");
}

#[test]
fn every_chip_header_uses_a_zero_count_for_256_and_a_bank_when_the_chip_has_one() {
    assert_eq!(
        transfer_header(Chip::Sst27sf512, b'R', 0, 256).unwrap(),
        vec![b'5', b'R', 0, 0, 0]
    );
    assert_eq!(
        transfer_header(Chip::Sst27sf512, b'R', 0, 16).unwrap()[2],
        16
    );
    assert_eq!(
        transfer_header(Chip::At29c256, b'W', 0x0100, 256).unwrap(),
        vec![b'2', b'W', 0, 0x01, 0x00]
    );
    assert_eq!(
        transfer_header(Chip::Am29f040, b'R', 0x1_2345, 256).unwrap(),
        vec![b'4', b'R', 0, 1, 0x23, 0x45]
    );
    assert_eq!(
        transfer_header(Chip::EecIv, b'W', 0x1_2345, 256).unwrap(),
        vec![b'J', b'W', 0, 1, 0x23, 0x45]
    );
    assert_eq!(
        transfer_header(Chip::M2732a, b'R', 0, 256).unwrap(),
        vec![b'3', b'R', 0, 0, 0]
    );

    let data = vec![0x11u8; 256];
    let frame = write_request(Chip::Sst27sf512, 0, &data).unwrap();
    assert_eq!(&frame[..5], &[b'5', b'W', 0, 0, 0]);
    assert_eq!(&frame[5..261], &data[..]);
    assert_eq!(frame[261], checksum(&frame[..261]));

    let read = read_request(Chip::Sst27sf512, 0, 256).unwrap();
    assert_eq!(read, with_checksum(vec![b'5', b'R', 0, 0, 0]));

    assert_eq!(
        erase_header(Chip::Sst27sf512, 0).unwrap(),
        with_checksum(vec![b'5', b'E'])
    );
    assert_eq!(
        erase_header(Chip::Am29f040, 3).unwrap(),
        with_checksum(vec![b'4', b'E', 3])
    );
    assert_eq!(
        erase_header(Chip::EecIv, 7).unwrap(),
        with_checksum(vec![b'J', b'E', 7])
    );
    assert!(erase_header(Chip::M2732a, 0).is_err());
    assert!(erase_header(Chip::At29c256, 0).is_err());
    assert!(write_request(Chip::M2732a, 0, &data).is_err());
}

#[test]
fn a_32k_file_sits_at_the_top_of_a_64k_chip() {
    assert_eq!(image_offset(65536, 32768, None).unwrap(), 32768);
    assert_eq!(image_offset(65536, 32768, Some(0)).unwrap(), 0);
    let error = image_offset(65536, 100, None).unwrap_err();
    assert!(error.to_string().contains("--address"), "{error}");
    assert!(image_offset(65536, 0, None).is_err());
    assert!(image_offset(65536, 65537, None).is_err());
}

#[test]
fn m2732a_write_sends_nothing_and_at29c256_program_skips_erase() {
    let mut port = MemoryPort::new();
    let error = program(&mut port, Chip::M2732a, &vec![0; 256], None, Duration::ZERO).unwrap_err();
    assert!(port.log.is_empty(), "{error}");
    assert!(error.to_string().contains("read-only"));

    let image = vec![0x5a; 256];
    let mut reply = image.clone();
    reply.push(checksum(&image));
    let mut port = MemoryPort::new();
    port.push_read(vec![b'O']);
    port.push_read(reply);
    let offset = program(&mut port, Chip::At29c256, &image, None, Duration::ZERO).unwrap();
    assert_eq!(offset, 0x7f00);
    assert_eq!(port.log.len(), 2);
    assert_eq!(port.log[0][1], b'W');
    assert_eq!(port.log[1][1], b'R');
    assert!(port.log.iter().all(|frame| frame[1] != b'E'));
}

#[test]
fn sst_program_erases_blank_checks_writes_and_verifies() {
    let image = vec![0x5a; 256];
    let mut port = MemoryPort::new();
    port.push_read(vec![b'O']);
    for _ in 0..(0x1_0000 / 256) {
        let mut page = vec![0xff; 256];
        page.push(checksum(&page));
        port.push_read(page);
    }
    port.push_read(vec![b'O']);
    let mut verify = image.clone();
    verify.push(checksum(&image));
    port.push_read(verify);

    let offset = program(&mut port, Chip::Sst27sf512, &image, None, Duration::ZERO).unwrap();

    assert_eq!(offset, 0xff00);
    assert_eq!(port.log[0], erase_header(Chip::Sst27sf512, 0).unwrap());
    assert_eq!(port.log[1][1], b'R');
    assert_eq!(port.log[port.log.len() - 2][1], b'W');
    assert_eq!(port.log.last().unwrap()[1], b'R');
}

#[test]
fn am29f040_erase_walks_eight_banks() {
    let mut port = MemoryPort::new();
    for _ in 0..8 {
        port.push_read(vec![b'O']);
    }
    burner::erase(&mut port, Chip::Am29f040, Duration::ZERO).unwrap();
    assert_eq!(port.log.len(), 8);
    assert_eq!(port.log[0], erase_header(Chip::Am29f040, 0).unwrap());
    assert_eq!(port.log[7], erase_header(Chip::Am29f040, 7).unwrap());
}

#[test]
fn demon_adc_setup_and_one_packet() {
    let frame = adc_setup(0x0f);
    assert_eq!(&frame[..7], &[b'D', b'R', 0x0f, 0x17, 0x00, 0x05, 0x00]);
    assert_eq!(frame[7], checksum(&frame[..7]));

    let custom = demon::setup_from_hex("0F 17").unwrap();
    assert_eq!(&custom[..4], &[b'D', b'R', 0x0f, 0x17]);
    assert_eq!(
        *custom.last().unwrap(),
        checksum(&custom[..custom.len() - 1])
    );

    let mut port = MemoryPort::new();
    port.push_read(vec![b'O']);
    demon::start_log(&mut port, &frame).unwrap();
    port.push_read(vec![0xaa, 0xbb]);
    let packet = demon::log_once(&mut port, 2).unwrap();
    assert_eq!(packet, vec![0xaa, 0xbb]);
    assert_eq!(port.log[0], frame);
    assert_eq!(port.log[1], b"d");
}

#[test]
fn published_demon_example_trailing_byte_is_not_the_eight_bit_sum() {
    let example = [
        0x44u8, 0x52, 0x0f, 0x17, 0x00, 0x05, 0x04, 0x05, 0x05, 0x1d, 0x1b, 0x14, 0x1e, 0x15, 0x05,
        0x05, 0x20, 0x10, 0x11, 0x12, 0x13, 0x05, 0x05, 0x16, 0x22, 0x1c, 0x17, 0x18, 0x05, 0x05,
        0x19, 0x1a, 0x21, 0x22, 0x1f,
    ];
    assert_eq!(example.len(), 35);
    let sum = checksum(&example[..example.len() - 1]);
    assert_eq!(sum, 0xcb);
    assert_eq!(example[example.len() - 1], 0x1f);
    assert_ne!(sum, example[example.len() - 1]);
}

#[test]
fn vendor_read_and_set_frames_for_none_and_ectune() {
    assert_eq!(vendor::read_frame(), vec![78, 83, 0xa1]);

    let none = set_request(Family::Ostrich1, 0, SERIAL, false).unwrap();
    let ectune = set_request(Family::Demon, 1, SERIAL, true).unwrap();
    assert_eq!(&none[..2], &[b'N', 0]);
    assert_eq!(&ectune[..2], &[b'N', 1]);
    assert_eq!(&none[2..10], &SERIAL);
    assert_eq!(&ectune[2..10], &SERIAL);
    assert_eq!(none.last().copied(), Some(checksum(&none[..10])));
    assert_eq!(ectune.last().copied(), Some(checksum(&ectune[..10])));

    let demon_reset = set_request(Family::Demon, 0, SERIAL, false).unwrap();
    assert_eq!(demon_reset[1], 0);
    let ostrich = set_request(Family::Ostrich2, 1, SERIAL, false).unwrap();
    assert_eq!(ostrich[1], 1);
}

#[test]
fn demon_nonzero_vendor_without_confirm_builds_no_frame_and_sends_nothing() {
    for vendor_id in [1u8, 4] {
        let error = set_request(Family::Demon, vendor_id, SERIAL, false).unwrap_err();
        assert!(error.to_string().contains("wipes"), "{error}");
    }

    let mut port = MemoryPort::new();
    let error = vendor::write_vendor(&mut port, Family::Demon, 1, false).unwrap_err();
    assert!(port.log.is_empty(), "{error}");
    assert!(error.to_string().contains("wipes"));

    let mut port = MemoryPort::new();
    let error = vendor::write_vendor(&mut port, Family::Demon, 4, false).unwrap_err();
    assert!(port.log.is_empty(), "{error}");
}

#[test]
fn ostrich_set_and_demon_reset_do_talk() {
    let mut reply = vec![0u8];
    reply.extend_from_slice(&SERIAL);
    reply.push(checksum(&reply));

    let mut port = MemoryPort::new();
    port.push_read(reply.clone());
    port.push_read(vec![b'O']);
    vendor::write_vendor(&mut port, Family::Ostrich2, 1, false).unwrap();
    assert_eq!(port.log[0], vendor::read_frame());
    assert_eq!(port.log[1][1], 1);

    let mut port = MemoryPort::new();
    port.push_read(reply);
    port.push_read(vec![b'O']);
    vendor::write_vendor(&mut port, Family::Demon, 0, false).unwrap();
    assert_eq!(port.log[0], vec![b'N', b'S', 0xa1]);
    assert_eq!(port.log[1][1], 0);
}
