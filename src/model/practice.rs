// SPDX-License-Identifier: Apache-2.0

//! Decoding of `T32_ExecuteFunction` (`evaluate_function`) result text.
//!
//! The Remote API returns a result type code plus the result in textual form
//! (`docs/protocol-spec.md` §3.3.1). The official `EVAL.TYPE()` table names
//! the types; `docs/tool-spec.md` freezes how each type maps to JSON. The
//! function here is pure, so the whole table is testable without a debugger.

use serde_json::{Value, json};

/// Decode the text of an `evaluate_function` result.
///
/// The mapping is frozen in `docs/tool-spec.md` under `evaluate_function`:
///
/// * `0x0001` boolean: trimmed `TRUE()`/`FALSE()`, otherwise the trimmed text;
/// * `0x0002` binary and `0x0004` hex integers: parsed as `i64`, with the
///   original text returned when parsing fails;
/// * `0x0008` decimal: one trailing `.` is dropped, then `i64` and `u64` are
///   tried, with the original text returned when both fail;
/// * `0x0010` float: trimmed, non-finite/`SNAN`/`NAN` variants become `null`,
///   and parse failures return the trimmed text;
/// * `0x0400` time: the final character (the unit) is dropped and the rest is
///   parsed as `f64`, with failures returning the original text;
/// * `0x0800` time range: `--` is normalised to `..`, each segment loses its
///   final character, and the segments that parse as `f64` form the array;
/// * `0x8000` empty result: `null`;
/// * everything else, including `0x0000`, is returned as the original text.
///
/// An unrecognised type code therefore degrades to the raw text rather than
/// failing the tool call.
pub fn decode_eval_result(result_type: u32, text: &str) -> Value {
    match result_type {
        0x0001 => decode_boolean(text),
        0x0002 => decode_integer(text, "0b", 2),
        0x0004 => decode_integer(text, "0x", 16),
        0x0008 => decode_decimal(text),
        0x0010 => decode_float(text),
        0x0400 => decode_time(text),
        0x0800 => decode_time_range(text),
        0x8000 => Value::Null,
        _ => Value::String(text.to_owned()),
    }
}

/// Boolean results compare the trimmed text exactly against the PRACTICE
/// markers; any other value is reported as the trimmed text.
fn decode_boolean(text: &str) -> Value {
    let trimmed = text.trim();
    match trimmed {
        "TRUE()" => Value::Bool(true),
        "FALSE()" => Value::Bool(false),
        _ => Value::String(trimmed.to_owned()),
    }
}

/// Binary and hex integers follow the same parse-and-fall-back rule as the
/// decimal path: `i64` first, then `u64` (a 64-bit register holding `-1` is
/// printed as `0xFFFFFFFFFFFFFFFF`), and finally the raw text.
fn decode_integer(text: &str, prefix: &str, radix: u32) -> Value {
    let digits = text.strip_prefix(prefix).unwrap_or(text);
    if let Ok(value) = i64::from_str_radix(digits, radix) {
        json!(value)
    } else if let Ok(value) = u64::from_str_radix(digits, radix) {
        json!(value)
    } else {
        Value::String(text.to_owned())
    }
}

/// Decimal results may carry one trailing `.`; `i64` is tried before `u64`
/// so that values above `i64::MAX` still decode as integers.
fn decode_decimal(text: &str) -> Value {
    let digits = text.strip_suffix('.').unwrap_or(text);
    if let Ok(value) = digits.parse::<i64>() {
        json!(value)
    } else if let Ok(value) = digits.parse::<u64>() {
        json!(value)
    } else {
        Value::String(text.to_owned())
    }
}

/// Floats are trimmed. `SNAN`/`-SNAN`/`NAN` (in any case) and any parsed
/// non-finite value become `null` because JSON cannot carry them.
fn decode_float(text: &str) -> Value {
    let trimmed = text.trim();
    if matches!(
        trimmed.to_ascii_uppercase().as_str(),
        "SNAN" | "-SNAN" | "NAN"
    ) {
        return Value::Null;
    }
    match trimmed.parse::<f64>() {
        Ok(value) if value.is_finite() => json!(value),
        Ok(_) => Value::Null,
        Err(_) => Value::String(trimmed.to_owned()),
    }
}

/// Time values are printed with a unit suffix; dropping that final character
/// leaves the number.
fn decode_time(text: &str) -> Value {
    match drop_last_char(text).parse::<f64>() {
        Ok(value) => json!(value),
        Err(_) => Value::String(text.to_owned()),
    }
}

/// A time range is printed as two time values separated by `..` or `--`.
/// Segments that do not parse are dropped, so the result may be empty.
fn decode_time_range(text: &str) -> Value {
    let normalized = text.replace("--", "..");
    let values = normalized
        .split("..")
        .filter_map(|segment| drop_last_char(segment).parse::<f64>().ok())
        .map(Value::from)
        .collect();
    Value::Array(values)
}

/// Remove the final Unicode scalar value, never splitting a multi-byte
/// character.
fn drop_last_char(text: &str) -> &str {
    match text.char_indices().next_back() {
        Some((index, _)) => &text[..index],
        None => text,
    }
}
