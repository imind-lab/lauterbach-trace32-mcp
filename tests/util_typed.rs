// SPDX-License-Identifier: Apache-2.0

//! Contract tests for typed memory conversion (`util::typed`).
//!
//! The dtype names and byte-order spellings are part of the frozen helper
//! contract: `int8`, `uint8`, `int16`, `uint16`, `int32`, `uint32`, `int64`,
//! `uint64`, `float`, and `double`, with exactly `little` or `big`. A short
//! read yields JSON `null`, extra trailing bytes are ignored, and non-finite
//! floats also decode to `null` because JSON cannot represent them.

use serde_json::{Value, json};

use lauterbach_trace32_mcp::error::Error;
use lauterbach_trace32_mcp::util::{decode_typed, dtype_width, encode_typed};

fn invalid_message<T>(result: Result<T, Error>) -> Option<String> {
    match result {
        Err(Error::InvalidArgument(message)) => Some(message),
        _ => None,
    }
}

fn is_invalid_argument<T>(result: Result<T, Error>) -> bool {
    invalid_message(result).is_some()
}

#[test]
fn dtype_width_reports_the_frozen_width_table() {
    for (dtype, width) in [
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
    ] {
        assert_eq!(dtype_width(dtype).unwrap(), width, "{dtype}");
    }
    match dtype_width("uint128") {
        Err(Error::InvalidArgument(message)) => {
            assert_eq!(message, "unsupported data type 'uint128'");
        }
        other => panic!("expected InvalidArgument, got {other:?}"),
    }
}

#[test]
fn decodes_unsigned_integers_in_both_orders() {
    assert_eq!(
        decode_typed("uint8", &[0xab], "little").unwrap(),
        json!(171)
    );
    assert_eq!(
        decode_typed("uint16", &[0x12, 0x34], "little").unwrap(),
        json!(0x3412u16)
    );
    assert_eq!(
        decode_typed("uint16", &[0x12, 0x34], "big").unwrap(),
        json!(0x1234u16)
    );
    assert_eq!(
        decode_typed("uint32", &[0x78, 0x56, 0x34, 0x12], "little").unwrap(),
        json!(0x1234_5678u32)
    );
    assert_eq!(
        decode_typed("uint32", &[0x12, 0x34, 0x56, 0x78], "big").unwrap(),
        json!(0x1234_5678u32)
    );
    assert_eq!(
        decode_typed("uint64", &[0xff; 8], "little").unwrap(),
        json!(u64::MAX)
    );
}

#[test]
fn decodes_signed_integers_in_both_orders() {
    assert_eq!(decode_typed("int8", &[0xff], "little").unwrap(), json!(-1));
    assert_eq!(
        decode_typed("int16", &[0xfe, 0xff], "little").unwrap(),
        json!(-2)
    );
    assert_eq!(
        decode_typed("int16", &[0xff, 0xfe], "big").unwrap(),
        json!(-2)
    );
    assert_eq!(
        decode_typed("int32", &[0x00, 0x00, 0x00, 0x80], "little").unwrap(),
        json!(i32::MIN)
    );
    assert_eq!(
        decode_typed("int32", &[0x80, 0x00, 0x00, 0x00], "big").unwrap(),
        json!(i32::MIN)
    );
    assert_eq!(
        decode_typed("int64", &i64::MIN.to_le_bytes(), "little").unwrap(),
        json!(i64::MIN)
    );
    assert_eq!(
        decode_typed("int64", &i64::MAX.to_be_bytes(), "big").unwrap(),
        json!(i64::MAX)
    );
}

#[test]
fn decodes_floats_in_both_orders() {
    let value = decode_typed("float", &1.5f32.to_le_bytes(), "little").unwrap();
    assert_eq!(value.as_f64(), Some(1.5));

    let value = decode_typed("float", &(-0.25f32).to_be_bytes(), "big").unwrap();
    assert_eq!(value.as_f64(), Some(-0.25));

    let value = decode_typed("double", &(-2.25f64).to_le_bytes(), "little").unwrap();
    assert_eq!(value.as_f64(), Some(-2.25));

    let value = decode_typed("double", &3.5f64.to_be_bytes(), "big").unwrap();
    assert_eq!(value.as_f64(), Some(3.5));
}

#[test]
fn short_reads_decode_to_null() {
    assert_eq!(
        decode_typed("uint32", &[0, 0], "little").unwrap(),
        Value::Null
    );
    assert_eq!(
        decode_typed("uint64", &[1, 2, 3], "big").unwrap(),
        Value::Null
    );
    assert_eq!(decode_typed("uint8", &[], "little").unwrap(), Value::Null);
    assert_eq!(
        decode_typed("double", &[0; 4], "little").unwrap(),
        Value::Null
    );
}

#[test]
fn extra_trailing_bytes_are_ignored() {
    assert_eq!(
        decode_typed("uint32", &[1, 0, 0, 0, 9, 9], "little").unwrap(),
        json!(1)
    );
    assert_eq!(
        decode_typed("uint16", &[0x34, 0x12, 0xff], "little").unwrap(),
        json!(0x1234u16)
    );
    assert_eq!(decode_typed("uint8", &[7, 8], "little").unwrap(), json!(7));
}

#[test]
fn non_finite_floats_decode_to_null() {
    assert_eq!(
        decode_typed("float", &f32::NAN.to_le_bytes(), "little").unwrap(),
        Value::Null
    );
    assert_eq!(
        decode_typed("float", &f32::INFINITY.to_be_bytes(), "big").unwrap(),
        Value::Null
    );
    assert_eq!(
        decode_typed("double", &f64::NEG_INFINITY.to_le_bytes(), "little").unwrap(),
        Value::Null
    );
}

#[test]
fn encodes_integers_in_both_orders() {
    assert_eq!(
        encode_typed("uint8", &json!(255), "little").unwrap(),
        vec![0xff]
    );
    assert_eq!(
        encode_typed("uint16", &json!(0x1234), "little").unwrap(),
        vec![0x34, 0x12]
    );
    assert_eq!(
        encode_typed("uint16", &json!(0x1234), "big").unwrap(),
        vec![0x12, 0x34]
    );
    assert_eq!(
        encode_typed("uint32", &json!(0x1234_5678u32), "little").unwrap(),
        vec![0x78, 0x56, 0x34, 0x12]
    );
    assert_eq!(
        encode_typed("uint64", &json!(u64::MAX), "big").unwrap(),
        vec![0xff; 8]
    );
    assert_eq!(
        encode_typed("int8", &json!(-128), "little").unwrap(),
        vec![0x80]
    );
    assert_eq!(
        encode_typed("int8", &json!(127), "little").unwrap(),
        vec![0x7f]
    );
    assert_eq!(
        encode_typed("int16", &json!(-2), "little").unwrap(),
        vec![0xfe, 0xff]
    );
    assert_eq!(
        encode_typed("int64", &json!(i64::MIN), "little").unwrap(),
        i64::MIN.to_le_bytes().to_vec()
    );
}

#[test]
fn integer_encoding_accepts_integral_json_floats() {
    assert_eq!(
        encode_typed("uint8", &json!(5.0), "little").unwrap(),
        vec![5]
    );
    assert_eq!(
        encode_typed("int16", &json!(-3.0), "big").unwrap(),
        (-3i16).to_be_bytes().to_vec()
    );
}

#[test]
fn integer_encoding_rejects_non_numbers_and_fractional_values() {
    for value in [
        json!(1.5),
        json!("5"),
        json!("0x10"),
        json!(true),
        Value::Null,
        json!([5]),
        json!({"value": 5}),
    ] {
        assert!(
            is_invalid_argument(encode_typed("uint8", &value, "little")),
            "accepted {value}"
        );
    }
}

#[test]
fn integer_encoding_range_checks_each_dtype() {
    let message = invalid_message(encode_typed("uint8", &json!(256), "little")).unwrap();
    assert_eq!(message, "value 256 out of range for 'uint8' (0..=255)");

    let message = invalid_message(encode_typed("int8", &json!(-129), "little")).unwrap();
    assert_eq!(message, "value -129 out of range for 'int8' (-128..=127)");

    assert!(is_invalid_argument(encode_typed(
        "uint8",
        &json!(-1),
        "little"
    )));
    assert!(is_invalid_argument(encode_typed(
        "int8",
        &json!(128),
        "little"
    )));
    assert!(is_invalid_argument(encode_typed(
        "uint16",
        &json!(0x1_0000),
        "big"
    )));
    assert!(is_invalid_argument(encode_typed(
        "int16",
        &json!(0x8000),
        "big"
    )));
    assert!(is_invalid_argument(encode_typed(
        "uint32",
        &json!(-1),
        "little"
    )));
    assert!(is_invalid_argument(encode_typed(
        "uint64",
        &json!(-1),
        "little"
    )));
    assert!(is_invalid_argument(encode_typed(
        "uint64",
        &json!(1.844_674_407_370_955_2e19),
        "little"
    )));
}

#[test]
fn encodes_finite_floats() {
    assert_eq!(
        encode_typed("float", &json!(1.5), "little").unwrap(),
        1.5f32.to_le_bytes().to_vec()
    );
    assert_eq!(
        encode_typed("float", &json!(-0.25), "big").unwrap(),
        (-0.25f32).to_be_bytes().to_vec()
    );
    assert_eq!(
        encode_typed("double", &json!(-2.25), "little").unwrap(),
        (-2.25f64).to_le_bytes().to_vec()
    );
    assert_eq!(
        encode_typed("double", &json!(3.5), "big").unwrap(),
        3.5f64.to_be_bytes().to_vec()
    );
}

#[test]
fn encodes_reject_non_finite_floats() {
    // The brief's `json!(1e999)` / `json!(-1e999)` spellings cannot be written
    // in this workspace: Rust rejects an out-of-range f64 literal
    // (`deny overflowing_literals`), and this serde_json build answers
    // "number out of range" while parsing an overflowing JSON number instead
    // of yielding +inf (verified: `1e999`, `1e400`, `1e309`, and a 400-digit
    // integer all fail to parse). The non-finite class they target is pinned
    // directly below: an infinite or NaN f64 must be rejected by the float
    // dtypes rather than written as IEEE bit patterns (0x7f800000 /
    // 0xff800000 for `float`, 0x7ff8000000000000 for `double`) in target
    // memory.
    //
    // serde_json maps every non-finite f64 to `Value::Null` (`Value::from`,
    // `to_value`, and `Number::from_f64` all refuse it), so the reachable
    // fixture is that conversion result; the assertion covers both halves of
    // the contract: a non-finite f64 never arrives as an encodable Number, and
    // whatever the conversion yields is rejected by the float dtypes. The
    // guard that rejects an actual non-finite f64 is pinned by the unit tests
    // in `src/util/typed.rs` (`encode_f64_typed_rejects_non_finite_values`
    // and `encode_f64_typed_helper_matches_the_public_path`), which drive the
    // same float-encoding path with `f64::INFINITY`/`f64::NEG_INFINITY`/
    // `f64::NAN` directly — no JSON fixture can do that in this dependency
    // configuration.
    for value in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
        let value = Value::from(value);
        assert!(
            !value.is_number() || value.as_f64().is_none_or(f64::is_finite),
            "a non-finite f64 must never reach the dtype check as a finite number"
        );
        for dtype in ["float", "double"] {
            for order in ["little", "big"] {
                assert!(
                    is_invalid_argument(encode_typed(dtype, &value, order)),
                    "accepted non-finite {value} for {dtype} ({order})"
                );
            }
        }
    }

    // Overflowing JSON text is rejected at the parse layer, so it can never
    // reach the float dtypes as an encodable infinity either.
    assert!(serde_json::from_str::<Value>("1e999").is_err());
    assert!(serde_json::from_str::<Value>("-1e999").is_err());
}

#[test]
fn float_encoding_rejects_non_numbers_and_out_of_range_values() {
    for value in [
        json!("1.5"),
        json!("NaN"),
        json!("inf"),
        json!(true),
        Value::Null,
    ] {
        assert!(
            is_invalid_argument(encode_typed("float", &value, "little")),
            "accepted {value}"
        );
        assert!(
            is_invalid_argument(encode_typed("double", &value, "little")),
            "accepted {value}"
        );
    }

    let message = invalid_message(encode_typed("float", &json!(1e40), "little")).unwrap();
    assert_eq!(message, "value out of range for 'float' (±3.4028235e38)");
    assert!(is_invalid_argument(encode_typed(
        "float",
        &json!(-1e40),
        "big"
    )));
    assert!(is_invalid_argument(encode_typed(
        "float",
        &json!(3.5e38),
        "little"
    )));

    // The boundary itself is representable.
    let encoded = encode_typed("float", &json!(f64::from(f32::MAX)), "little").unwrap();
    assert_eq!(encoded, f32::MAX.to_le_bytes().to_vec());
}

#[test]
fn byteorder_is_case_sensitive_and_limited_to_little_and_big() {
    assert_eq!(
        decode_typed("uint16", &[0x34, 0x12], "little").unwrap(),
        json!(0x1234u16)
    );
    assert_eq!(
        decode_typed("uint16", &[0x12, 0x34], "big").unwrap(),
        json!(0x1234u16)
    );

    for order in [
        "LE", "le", "Le", "Little", "BE", "be", "Big", "", "middle", "native",
    ] {
        let message = invalid_message(decode_typed("uint16", &[0, 0], order)).unwrap();
        assert_eq!(
            message,
            format!("invalid byteorder '{order}' (expected 'little' or 'big')")
        );
        let message = invalid_message(encode_typed("uint16", &json!(0), order)).unwrap();
        assert_eq!(
            message,
            format!("invalid byteorder '{order}' (expected 'little' or 'big')")
        );
    }
}

#[test]
fn rejects_unknown_dtypes() {
    for dtype in [
        "", "u8", "i8", "f32", "f64", "bool", "uint128", "float32", "double64", " uint8",
    ] {
        let message = invalid_message(decode_typed(dtype, &[0], "little")).unwrap();
        assert_eq!(message, format!("unsupported data type '{dtype}'"));
        let message = invalid_message(encode_typed(dtype, &json!(0), "little")).unwrap();
        assert_eq!(message, format!("unsupported data type '{dtype}'"));
    }
}

#[test]
fn round_trips_every_dtype() {
    let cases: &[(&str, Value)] = &[
        ("uint8", json!(200)),
        ("uint16", json!(60000)),
        ("uint32", json!(4_000_000_000u32)),
        ("uint64", json!(u64::MAX - 7)),
        ("int8", json!(-100)),
        ("int16", json!(-30000)),
        ("int32", json!(-2_000_000_000)),
        ("int64", json!(i64::MIN + 9)),
        ("float", json!(1.25)),
        ("double", json!(-123.5)),
    ];
    for (dtype, value) in cases {
        let bytes = encode_typed(dtype, value, "big").unwrap();
        let decoded = decode_typed(dtype, &bytes, "big").unwrap();
        assert_eq!(&decoded, value, "dtype={dtype}");
    }
}
