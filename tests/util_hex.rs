// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the byte/string helpers: hex decoding, hex dumps,
//! ASCII rendering, integer parsing, and tilde expansion.
//!
//! These tests pin the externally visible layouts used by the memory tools:
//! lowercase two-digit hex bytes, a zero-padded eight-character address
//! column, sixteen bytes per row, and a dot for every non-printable byte.

use std::path::PathBuf;

use lauterbach_trace32_mcp::error::Error;
use lauterbach_trace32_mcp::util::{
    ascii_repr, expand_tilde, hex_decode, hex_dump, hex_value, parse_int,
};

fn invalid_message<T>(result: Result<T, Error>) -> Option<String> {
    match result {
        Err(Error::InvalidArgument(message)) => Some(message),
        _ => None,
    }
}

#[test]
fn hex_decode_accepts_plain_and_whitespace_forms() {
    assert_eq!(hex_decode("").unwrap(), Vec::<u8>::new());
    assert_eq!(hex_decode(" \t\n").unwrap(), Vec::<u8>::new());
    assert_eq!(hex_decode("00ff10").unwrap(), vec![0x00, 0xff, 0x10]);
    assert_eq!(
        hex_decode("DEadBEEF").unwrap(),
        vec![0xde, 0xad, 0xbe, 0xef]
    );
    assert_eq!(
        hex_decode(" de ad\tbe\nef ").unwrap(),
        vec![0xde, 0xad, 0xbe, 0xef]
    );
}

#[test]
fn hex_decode_rejects_a_0x_prefix_because_x_is_not_a_hex_digit() {
    let message = invalid_message(hex_decode("0x")).unwrap();
    assert_eq!(message, "invalid hex digit at position 0 in '0x'");

    let message = invalid_message(hex_decode("0x1234")).unwrap();
    assert_eq!(message, "invalid hex digit at position 0 in '0x1234'");

    let message = invalid_message(hex_decode("0XDEAD")).unwrap();
    assert_eq!(message, "invalid hex digit at position 0 in '0XDEAD'");
}

#[test]
fn hex_decode_rejects_odd_lengths_with_the_frozen_message() {
    let message = invalid_message(hex_decode("abc")).unwrap();
    assert_eq!(
        message,
        "hex string must have an even number of digits, got 3"
    );

    let message = invalid_message(hex_decode("de ad e")).unwrap();
    assert_eq!(
        message,
        "hex string must have an even number of digits, got 5"
    );
}

#[test]
fn hex_decode_rejects_non_hex_characters_with_the_frozen_message() {
    let message = invalid_message(hex_decode("zz")).unwrap();
    assert_eq!(message, "invalid hex digit at position 0 in 'zz'");

    let message = invalid_message(hex_decode("12 3x")).unwrap();
    assert_eq!(message, "invalid hex digit at position 2 in '12 3x'");

    let message = invalid_message(hex_decode("0x12.3")).unwrap();
    assert_eq!(message, "invalid hex digit at position 0 in '0x12.3'");

    // Full-width digits are not ASCII hex digits.
    let message = invalid_message(hex_decode("１２")).unwrap();
    assert_eq!(message, "invalid hex digit at position 0 in '１２'");
}

#[test]
fn hex_dump_formats_a_full_row() {
    let data: Vec<u8> = (0u8..16).collect();
    let dump = hex_dump(&data, 0x1000);
    assert_eq!(
        dump,
        "00001000  00 01 02 03 04 05 06 07 08 09 0a 0b 0c 0d 0e 0f   |................|"
    );
}

#[test]
fn hex_dump_pads_the_last_partial_row() {
    let dump = hex_dump(b"Hi\0", 0x20);
    assert!(dump.starts_with("00000020  48 69 00 "), "dump={dump:?}");
    assert!(dump.ends_with("  |Hi.|"), "dump={dump:?}");
    // address (8) + gap (2) + hex field (48) + gap (2) + pipes and ascii (5)
    assert_eq!(dump.len(), 8 + 2 + 48 + 2 + 1 + 3 + 1);
}

#[test]
fn hex_dump_uses_one_line_per_sixteen_bytes() {
    let data: Vec<u8> = (0u8..17).collect();
    let dump = hex_dump(&data, 0);
    let lines: Vec<&str> = dump.lines().collect();
    assert_eq!(lines.len(), 2, "dump={dump:?}");
    assert!(lines[0].starts_with("00000000  00 01 02"));
    assert!(lines[0].ends_with("  |................|"));
    assert!(lines[1].starts_with("00000010  10 "), "line={:?}", lines[1]);
    assert!(lines[1].ends_with("  |.|"));
}

#[test]
fn hex_dump_renders_non_printable_bytes_as_dots() {
    let dump = hex_dump(&[0x1f, 0x20, 0x7e, 0x7f, 0xff], 0);
    assert!(dump.ends_with("  |. ~..|"), "dump={dump:?}");
    assert!(dump.starts_with("00000000  1f 20 7e 7f ff "));
}

#[test]
fn hex_dump_is_empty_for_no_data() {
    assert_eq!(hex_dump(&[], 0), "");
}

#[test]
fn hex_dump_keeps_eight_address_digits_for_large_bases() {
    let dump = hex_dump(&[0xaa], 0xdead_beef);
    assert!(dump.starts_with("deadbeef  aa "), "dump={dump:?}");
}

#[test]
fn hex_value_uses_minimal_lowercase_digits() {
    assert_eq!(hex_value(0), "0x0");
    assert_eq!(hex_value(0x2a), "0x2a");
    assert_eq!(hex_value(0xdead_beef), "0xdeadbeef");
    assert_eq!(hex_value(u64::MAX), "0xffffffffffffffff");
}

#[test]
fn ascii_repr_keeps_printable_bytes_only() {
    assert_eq!(ascii_repr(b"AB\x00~\x7f"), "AB.~.");
    assert_eq!(ascii_repr(b" !~"), " !~");
    assert_eq!(ascii_repr(b""), "");
}

#[test]
fn parse_int_accepts_all_supported_radices_and_signs() {
    assert_eq!(parse_int("42").unwrap(), 42);
    assert_eq!(parse_int("-42").unwrap(), -42);
    assert_eq!(parse_int("+42").unwrap(), 42);
    assert_eq!(parse_int("0x2A").unwrap(), 42);
    assert_eq!(parse_int("0X2a").unwrap(), 42);
    assert_eq!(parse_int("0b101010").unwrap(), 42);
    assert_eq!(parse_int("0B101010").unwrap(), 42);
    assert_eq!(parse_int("0o52").unwrap(), 42);
    assert_eq!(parse_int("0O52").unwrap(), 42);
    assert_eq!(parse_int("-0x10").unwrap(), -16);
    assert_eq!(parse_int("  +0x10  ").unwrap(), 16);
    // The sign may appear before or after the radix prefix.
    assert_eq!(parse_int("+0x10").unwrap(), 16);
    assert_eq!(parse_int("0x-1").unwrap(), -1);
    assert_eq!(parse_int("0x+10").unwrap(), 16);
    assert_eq!(parse_int("0b-10").unwrap(), -2);
    assert_eq!(parse_int("0o-7").unwrap(), -7);
}

#[test]
fn parse_int_rejects_underscores_and_malformed_input() {
    for text in [
        "", "   ", "0x", "0b", "0o", "_", "+", "-", "--5", "12x", "0b102", "0o8", "1 0", "1_000",
        "0xFF_FF", "-1_0",
    ] {
        let message = invalid_message(parse_int(text))
            .unwrap_or_else(|| panic!("expected InvalidArgument for {text:?}"));
        assert_eq!(message, format!("not an integer: '{}'", text.trim()));
    }
}

#[test]
fn parse_int_enforces_the_i128_range() {
    assert_eq!(
        parse_int("170141183460469231731687303715884105727").unwrap(),
        i128::MAX
    );
    assert_eq!(
        parse_int("-170141183460469231731687303715884105728").unwrap(),
        i128::MIN
    );
    for text in [
        "170141183460469231731687303715884105728",
        "-170141183460469231731687303715884105729",
        "0x80000000000000000000000000000000",
        "-0x80000000000000000000000000000001",
    ] {
        let message = invalid_message(parse_int(text))
            .unwrap_or_else(|| panic!("expected InvalidArgument for {text:?}"));
        assert_eq!(message, format!("not an integer: '{}'", text.trim()));
    }
    assert_eq!(
        parse_int("0x7fffffffffffffffffffffffffffffff").unwrap(),
        i128::MAX
    );
    assert_eq!(
        parse_int("-0x80000000000000000000000000000000").unwrap(),
        i128::MIN
    );
}

#[test]
fn expand_tilde_leaves_unrelated_paths_unchanged() {
    assert_eq!(expand_tilde("relative/dir"), PathBuf::from("relative/dir"));
    assert_eq!(
        expand_tilde("/absolute/dir"),
        PathBuf::from("/absolute/dir")
    );
    assert_eq!(expand_tilde("~other/user"), PathBuf::from("~other/user"));
    assert_eq!(expand_tilde(""), PathBuf::from(""));
}

#[test]
fn expand_tilde_uses_the_home_directory_when_available() {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        eprintln!("skipping: HOME is not set in this environment");
        return;
    };
    assert_eq!(expand_tilde("~"), home);
    assert_eq!(expand_tilde("~/t32/pdf"), home.join("t32/pdf"));
    assert_eq!(expand_tilde("~/"), home);
    // Windows-style separators after `~` expand the same way.
    assert_eq!(expand_tilde("~\\t32\\pdf"), home.join("t32\\pdf"));
}
