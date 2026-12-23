// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the address model (`model::address`).
//!
//! `Address::parse` implements the grammar
//! `[access:][machine:::][space::]value`, `encode` writes the A64 address
//! block used by remote objects, and `decode` parses A32/A64 blocks while
//! skipping the optional tags the Remote API may attach. Parsing failures use
//! one frozen message and decoding never panics on truncated input.

use lauterbach_trace32_mcp::error::Error;
use lauterbach_trace32_mcp::model::Address;
use lauterbach_trace32_mcp::wire::{Reader, Writer};

fn parse(input: &str) -> Address {
    Address::parse(input).unwrap_or_else(|err| panic!("expected {input:?} to parse, got {err:?}"))
}

fn assert_parse_error(input: &str) {
    match Address::parse(input) {
        Err(Error::InvalidArgument(message)) => assert_eq!(
            message,
            format!("cannot parse address '{input}': expected e.g. '0x20000000' or 'D:0x1000'"),
            "unexpected failure message for {input:?}"
        ),
        other => panic!("expected InvalidArgument for {input:?}, got {other:?}"),
    }
}

fn assert_decode_error(data: &[u8]) {
    match Address::decode(&mut Reader::new(data)) {
        Err(Error::InvalidArgument(_)) => {}
        other => panic!("expected InvalidArgument for {data:02x?}, got {other:?}"),
    }
}

#[test]
fn parses_bare_addresses() {
    let address = parse("0x20000000");
    assert_eq!(address.access, None);
    assert_eq!(address.machine, None);
    assert_eq!(address.space, None);
    assert_eq!(address.value, 0x2000_0000);

    assert_eq!(parse("4096").value, 4096);
    assert_eq!(parse("0b1010").value, 10);
    assert_eq!(parse("0o17").value, 15);
}

#[test]
fn parses_access_class_prefixes() {
    let address = parse("D:0x1000");
    assert_eq!(address.access.as_deref(), Some("D"));
    assert_eq!(address.machine, None);
    assert_eq!(address.space, None);
    assert_eq!(address.value, 0x1000);

    assert_eq!(parse("P:0x8000").access.as_deref(), Some("P"));
    assert_eq!(parse("ND:0x10").access.as_deref(), Some("ND"));
    // The access class is preserved verbatim, including its case.
    assert_eq!(parse("d:0xab").access.as_deref(), Some("d"));

    // A leading colon selects an empty access class.
    let empty_access = parse(":0x100");
    assert_eq!(empty_access.access.as_deref(), Some(""));
    assert_eq!(empty_access.value, 0x100);
}

#[test]
fn whitespace_in_prefix_segments_is_rejected() {
    // An access class or machine/space name carrying whitespace parses
    // today but is spliced verbatim into the wire address block, where
    // TRACE32 cannot honor it. Such inputs must fail with the frozen parse
    // error instead of producing a request the target must reject.
    assert_parse_error("D :0x1000");
    assert_parse_error("cpu 0:::0x100");
    assert_parse_error("cpu0:::bad space::0x100");

    // The tight forms still parse.
    assert_eq!(parse("D:0x1000").access.as_deref(), Some("D"));
    assert_eq!(parse("cpu0:::0x100").machine.as_deref(), Some("cpu0"));
}

#[test]
fn parses_machine_and_space_prefixes() {
    let machine = parse("cpu0:::0x8000");
    assert_eq!(machine.access, None);
    assert_eq!(machine.machine.as_deref(), Some("cpu0"));
    assert_eq!(machine.space, None);
    assert_eq!(machine.value, 0x8000);

    let access_and_machine = parse("D:cpu0:::0x8000");
    assert_eq!(access_and_machine.access.as_deref(), Some("D"));
    assert_eq!(access_and_machine.machine.as_deref(), Some("cpu0"));
    assert_eq!(access_and_machine.space, None);

    let space = parse("myspace::0x100");
    assert_eq!(space.access, None);
    assert_eq!(space.machine, None);
    assert_eq!(space.space.as_deref(), Some("myspace"));
    assert_eq!(space.value, 0x100);

    // `::` right after the first colon makes the text a space, not an access
    // class: the access separator only applies when it is not followed by a
    // second colon.
    let colon_pair = parse("D::0x100");
    assert_eq!(colon_pair.access, None);
    assert_eq!(colon_pair.space.as_deref(), Some("D"));

    // A triple colon is the machine separator, so `D` is the machine.
    let triple_colon = parse("D:::0x100");
    assert_eq!(triple_colon.access, None);
    assert_eq!(triple_colon.machine.as_deref(), Some("D"));
    assert_eq!(triple_colon.value, 0x100);

    // `::` at the start yields an empty space name.
    let empty_space = parse("::0x100");
    assert_eq!(empty_space.access, None);
    assert_eq!(empty_space.space.as_deref(), Some(""));
    assert_eq!(empty_space.value, 0x100);
}

#[test]
fn parses_whitespace_and_number_forms() {
    assert_eq!(parse(" 0x20000000 ").value, 0x2000_0000);
    assert_eq!(parse("D: 0x1000").value, 0x1000);
    assert_eq!(parse("0X20").value, 0x20);
    assert_eq!(parse("0xffffffffffffffff").value, u64::MAX);
    assert_eq!(parse("18446744073709551615").value, u64::MAX);
}

#[test]
fn rejects_invalid_addresses_with_the_frozen_message() {
    assert_parse_error("");
    assert_parse_error("notanaddr");
    assert_parse_error("D:0x1000:0x0");
    assert_parse_error("0x");
    assert_parse_error("D:");
    assert_parse_error("-1");
    assert_parse_error("D:-0x10");
    assert_parse_error("0x10000000000000000"); // 2^64, above u64::MAX
    assert_parse_error("18446744073709551616"); // 2^64 in decimal
}

#[test]
fn encodes_a64_block_without_access_class() {
    let address = Address {
        access: None,
        machine: None,
        space: None,
        value: 0x2000,
    };
    let mut writer = Writer::new();
    address.encode(0, &mut writer).unwrap();
    assert_eq!(
        writer.into_inner(),
        vec![
            0x03, 0x00, // type = A64
            0x00, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // address = 0x2000
            0x58, 0x58, // "XX"
        ]
    );
}

#[test]
fn encodes_access_class_tag() {
    let address = Address {
        access: Some("D".to_owned()),
        machine: None,
        space: None,
        value: 0x1000,
    };
    let mut writer = Writer::new();
    address.encode(0, &mut writer).unwrap();
    let bytes = writer.into_inner();
    assert_eq!(bytes.len(), 18);
    assert_eq!(
        bytes,
        vec![
            0x03, 0x00, // type = A64
            0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // address = 0x1000
            0x41, 0x43, // "AC"
            0x02, 0x00, // length = "D" + NUL
            0x44, 0x00, // "D" + NUL
            0x58, 0x58, // "XX"
        ]
    );
}

#[test]
fn encodes_access_class_with_even_padding() {
    // An access class whose `len + 1` is odd is padded, and the wired length
    // field holds the padded size so the decoder stays tag-aligned.
    let address = Address {
        access: Some("ND".to_owned()),
        machine: None,
        space: None,
        value: 0,
    };
    let mut writer = Writer::new();
    address.encode(0, &mut writer).unwrap();
    let bytes = writer.into_inner();
    assert_eq!(bytes.len(), 20);
    assert_eq!(&bytes[10..14], &[0x41, 0x43, 0x04, 0x00]); // "AC", length 4
    assert_eq!(&bytes[14..18], b"ND\0\0");
    assert_eq!(&bytes[18..20], b"XX");
}

#[test]
fn encode_applies_offset_and_wraps() {
    let address = Address {
        access: None,
        machine: None,
        space: None,
        value: 0x1000,
    };
    let mut writer = Writer::new();
    address.encode(0x10, &mut writer).unwrap();
    let bytes = writer.into_inner();
    assert_eq!(&bytes[2..10], &0x1010u64.to_le_bytes());

    let top = Address {
        access: None,
        machine: None,
        space: None,
        value: u64::MAX,
    };
    let mut writer = Writer::new();
    top.encode(1, &mut writer).unwrap();
    let bytes = writer.into_inner();
    assert_eq!(&bytes[2..10], &0u64.to_le_bytes());
}

#[test]
fn encode_decode_round_trip() {
    let address = Address {
        access: Some("ND".to_owned()),
        machine: None,
        space: None,
        value: 0xdead_beef,
    };
    let mut writer = Writer::new();
    address.encode(0x24, &mut writer).unwrap();
    let bytes = writer.into_inner();

    let decoded = Address::decode(&mut Reader::new(&bytes)).expect("round trip should decode");
    assert_eq!(decoded.access.as_deref(), Some("ND"));
    assert_eq!(decoded.machine, None);
    assert_eq!(decoded.space, None);
    assert_eq!(decoded.value, 0xdead_beef_u64.wrapping_add(0x24));
}

#[test]
fn encode_rejects_machine_and_space_prefixes_instead_of_dropping_them() {
    for (machine, space) in [
        (Some("cpu0"), None),
        (None, Some("space")),
        (Some("cpu0"), Some("space")),
    ] {
        let address = Address {
            access: Some("D".to_owned()),
            machine: machine.map(str::to_owned),
            space: space.map(str::to_owned),
            value: 0x1000,
        };
        let mut writer = Writer::new();
        let error = address
            .encode(0, &mut writer)
            .expect_err("machine/space names must not be silently dropped");
        assert!(
            matches!(error, Error::InvalidArgument(_)),
            "expected InvalidArgument, got {error:?}"
        );
        assert!(
            writer.into_inner().is_empty(),
            "rejection must happen before writing any bytes"
        );
    }

    // Empty prefixes denote the default and stay encodable.
    let empty = Address::parse("::0x100").unwrap();
    let mut writer = Writer::new();
    empty.encode(0, &mut writer).unwrap();
    assert!(!writer.into_inner().is_empty());
}

#[test]
fn decode_reads_a32_blocks() {
    let mut writer = Writer::new();
    writer.u16_le(2);
    writer.u32_le(0x1000);
    writer.bytes(b"XX");
    let decoded = Address::decode(&mut Reader::new(&writer.into_inner())).unwrap();
    assert_eq!(decoded.access, None);
    assert_eq!(decoded.value, 0x1000);
}

#[test]
fn decode_strips_trailing_colon_from_access_class() {
    // The protocol-spec §5.1 block shape: another client may send the AC
    // payload as `D:` + NUL + pad. The model stores access classes without
    // the colon, so decoding must normalize it.
    let bytes = [
        0x03, 0x00, // type = A64
        0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // address = 0x1000
        0x41, 0x43, 0x04, 0x00, // "AC", length 4
        0x44, 0x3a, 0x00, 0x00, // "D:" + NUL + pad
        0x58, 0x58, // "XX"
    ];
    let decoded = Address::decode(&mut Reader::new(&bytes)).expect("colon access should decode");
    assert_eq!(decoded.access.as_deref(), Some("D"));
    assert_eq!(decoded.display(), "D:0x00001000");
}

#[test]
fn decode_keeps_access_class_without_trailing_colon() {
    let bytes = [
        0x03, 0x00, // type = A64
        0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // address = 0x1000
        0x41, 0x43, 0x02, 0x00, // "AC", length 2
        0x44, 0x00, // "D" + NUL
        0x58, 0x58, // "XX"
    ];
    let decoded =
        Address::decode(&mut Reader::new(&bytes)).expect("colon-less access should decode");
    assert_eq!(decoded.access.as_deref(), Some("D"));
    assert_eq!(decoded.display(), "D:0x00001000");
}

#[test]
fn decode_skips_optional_tags() {
    let mut writer = Writer::new();
    writer.u16_le(3);
    writer.u64_le(0x8000);
    writer.bytes(b"AC");
    writer.u16_le(2);
    writer.bytes(b"D\0");
    writer.bytes(b"WI");
    writer.u16_le(4);
    writer.bytes(b"CO");
    writer.u16_le(1);
    writer.bytes(b"SI");
    writer.u32_le(7);
    writer.bytes(b"AT");
    writer.u32_le(0x1234);
    writer.bytes(b"MU");
    writer.u16_le(2);
    writer.bytes(b"MI");
    writer.u32_le(0); // 4-byte slot, low u16 carries the machine id
    writer.bytes(b"XX");

    let decoded = Address::decode(&mut Reader::new(&writer.into_inner())).unwrap();
    assert_eq!(decoded.access.as_deref(), Some("D"));
    assert_eq!(decoded.value, 0x8000);
}

#[test]
fn decode_skips_official_attribute_and_target_mau_tags() {
    let mut writer = Writer::new();
    writer.u16_le(3);
    writer.u64_le(0x1000);
    // The official C encoder writes the AT constant as 0x4A41.
    writer.bytes(&[0x41, 0x4A]);
    writer.u32_le(0x1);
    // The same tag spelled as the ASCII bytes used by the docs table.
    writer.bytes(b"AT");
    writer.u32_le(0x2);
    // Target size of MAU (`TU`, u16 value) from the official tag set.
    writer.bytes(b"TU");
    writer.u16_le(2);
    writer.bytes(b"XX");

    let decoded = Address::decode(&mut Reader::new(&writer.into_inner())).unwrap();
    assert_eq!(decoded.access, None);
    assert_eq!(decoded.value, 0x1000);
}

#[test]
fn decode_rejects_unknown_tags_and_types() {
    // Type 5 is neither A32 (2) nor A64 (3).
    assert_decode_error(&[0x05, 0x00, 0x58, 0x58]);

    // A well-formed prefix followed by a tag this decoder does not know.
    let mut writer = Writer::new();
    writer.u16_le(3);
    writer.u64_le(0x1000);
    writer.bytes(b"ZZ");
    writer.bytes(b"XX");
    assert_decode_error(&writer.into_inner());
}

#[test]
fn decode_reports_truncation_without_panicking() {
    // Empty input.
    assert_decode_error(&[]);
    // One byte of the type field.
    assert_decode_error(&[0x03]);
    // Address cut short.
    assert_decode_error(&[0x03, 0x00, 0x01, 0x02, 0x03]);
    // Complete address but no tag list terminator.
    let mut writer = Writer::new();
    writer.u16_le(3);
    writer.u64_le(0x1000);
    assert_decode_error(&writer.into_inner());
    // Partial tag.
    let mut writer = Writer::new();
    writer.u16_le(3);
    writer.u64_le(0x1000);
    writer.u8(b'A');
    assert_decode_error(&writer.into_inner());
    // Access-class length larger than the remaining input.
    let mut writer = Writer::new();
    writer.u16_le(3);
    writer.u64_le(0x1000);
    writer.bytes(b"AC");
    writer.u16_le(8);
    writer.bytes(b"D\0");
    assert_decode_error(&writer.into_inner());
    // Access-class string without the required NUL terminator.
    let mut writer = Writer::new();
    writer.u16_le(3);
    writer.u64_le(0x1000);
    writer.bytes(b"AC");
    writer.u16_le(2);
    writer.bytes(b"DE");
    writer.bytes(b"XX");
    assert_decode_error(&writer.into_inner());
}

#[test]
fn display_uses_access_prefix_and_padded_hex() {
    assert_eq!(parse("D:0x1000").display(), "D:0x00001000");
    assert_eq!(parse("P:0x123456789").display(), "P:0x123456789");
    assert_eq!(parse("0x1000").display(), "0x00001000");
    assert_eq!(parse(":0x100").display(), "0x00000100");

    // Machine and space are parsed but do not participate in display.
    let address = Address {
        access: Some("D".to_owned()),
        machine: Some("cpu0".to_owned()),
        space: Some("space".to_owned()),
        value: 1,
    };
    assert_eq!(address.display(), "D:0x00000001");
    let bare = Address {
        access: None,
        machine: Some("cpu0".to_owned()),
        space: Some("space".to_owned()),
        value: 0x2000_0000,
    };
    assert_eq!(bare.display(), "0x20000000");
}

#[test]
fn encode_rejects_access_classes_too_long_for_the_u16_length() {
    let address = Address::parse(&format!("A{}:0x1000", "a".repeat(66_000)))
        .expect("the grammar accepts any access class");
    let mut writer = Writer::new();
    let error = address
        .encode(0, &mut writer)
        .expect_err("an oversized access class must be rejected, not wrapped");
    assert!(
        error.to_string().contains("too long"),
        "unexpected error: {error}"
    );
}
