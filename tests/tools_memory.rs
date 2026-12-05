// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the memory tools' pure result builders and the typed
//! value helpers added for those tools.
//!
//! The handlers themselves are exercised through the empty-client path in
//! `tests/tools_connection.rs`; here we cover the shapes that do not need a
//! debugger: hex/ASCII rendering, dtype widths, typed round trips, and the
//! right-padding of short target reads.

use serde_json::{Value, json};

use lauterbach_trace32_mcp::error::Error;
use lauterbach_trace32_mcp::tools::memory::{decode_padded, memory_result};
use lauterbach_trace32_mcp::util::dtype_width;
use lauterbach_trace32_mcp::util::typed::{decode_typed, encode_typed};

#[test]
fn dtype_width_covers_all_ten_supported_types() {
    let expected = [
        ("int8", 1usize),
        ("uint8", 1),
        ("int16", 2),
        ("uint16", 2),
        ("int32", 4),
        ("uint32", 4),
        ("int64", 8),
        ("uint64", 8),
        ("float", 4),
        ("double", 8),
    ];
    for (dtype, width) in expected {
        assert_eq!(dtype_width(dtype).unwrap(), width, "{dtype}");
    }
}

#[test]
fn dtype_width_rejects_unknown_types_with_the_frozen_message() {
    match dtype_width("uint128") {
        Err(Error::InvalidArgument(message)) => {
            assert_eq!(message, "unsupported data type 'uint128'");
        }
        other => panic!("expected InvalidArgument, got {other:?}"),
    }
}

#[test]
fn memory_result_renders_contiguous_lowercase_hex_ascii_and_length() {
    let value = memory_result(
        "0x20000000",
        &[0xde, 0xad, 0x00, 0x41, 0x7f, 0x80, 0x20, 0x7e],
    );
    assert_eq!(value["address"], json!("0x20000000"));
    assert_eq!(value["hex"], json!("dead00417f80207e"));
    assert_eq!(value["ascii"], json!("...A.. ~"));
    assert_eq!(value["length"], json!(8));
}

#[test]
fn memory_result_keeps_the_address_echo_and_handles_empty_data() {
    let value = memory_result("D:0x1000", &[]);
    assert_eq!(value["address"], json!("D:0x1000"));
    assert_eq!(value["hex"], json!(""));
    assert_eq!(value["ascii"], json!(""));
    assert_eq!(value["length"], json!(0));
}

#[test]
fn typed_round_trips_cover_signed_unsigned_float_and_double() {
    let cases: &[(&str, Value)] = &[
        ("int8", json!(-128)),
        ("uint8", json!(255)),
        ("int16", json!(-32768)),
        ("uint16", json!(65535)),
        ("int32", json!(-2_147_483_648i64)),
        ("uint32", json!(4_294_967_295u64)),
        ("int64", json!(-9_223_372_036_854_775_808i64)),
        ("uint64", json!(18_446_744_073_709_551_615u64)),
    ];
    for (dtype, value) in cases {
        for order in ["little", "big"] {
            let bytes = encode_typed(dtype, value, order).unwrap();
            let decoded = decode_typed(dtype, &bytes, order).unwrap();
            assert_eq!(&decoded, value, "{dtype} {order}");
        }
    }

    for (dtype, value) in [("float", 1.5f64), ("double", -2.25f64)] {
        for order in ["little", "big"] {
            let json_value = json!(value);
            let bytes = encode_typed(dtype, &json_value, order).unwrap();
            let decoded = decode_typed(dtype, &bytes, order).unwrap();
            assert_eq!(decoded.as_f64(), Some(value), "{dtype} {order}");
        }
    }
}

#[test]
fn short_reads_are_right_padded_with_zeros_before_decoding() {
    // Two little-endian bytes of a uint32 are the low half.
    assert_eq!(
        decode_padded("uint32", &[0x12, 0x34], "little").unwrap(),
        json!(0x3412u32)
    );
    // Big-endian short reads keep the bytes at the most significant end.
    assert_eq!(
        decode_padded("uint32", &[0x12, 0x34], "big").unwrap(),
        json!(0x1234_0000u32)
    );
    // Empty reads become zero, never null.
    assert_eq!(decode_padded("uint16", &[], "little").unwrap(), json!(0));
    assert_eq!(decode_padded("uint8", &[], "little").unwrap(), json!(0));
    assert_eq!(decode_padded("double", &[], "big").unwrap(), json!(0.0));

    // Full-width reads decode normally.
    assert_eq!(
        decode_padded("uint16", &[0x34, 0x12], "little").unwrap(),
        json!(0x1234u16)
    );
}

#[test]
fn decode_padded_rejects_invalid_byteorder_with_the_frozen_message() {
    match decode_padded("uint32", &[1, 2, 3, 4], "middle") {
        Err(Error::InvalidArgument(message)) => assert_eq!(
            message,
            "invalid byteorder 'middle' (expected 'little' or 'big')"
        ),
        other => panic!("expected InvalidArgument, got {other:?}"),
    }
}
