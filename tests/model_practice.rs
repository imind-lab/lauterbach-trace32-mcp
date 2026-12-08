// SPDX-License-Identifier: Apache-2.0

//! Contract tests for decoding `evaluate_function` results
//! (`model::practice::decode_eval_result`).
//!
//! The result type code from the RCL response selects how the result text is
//! interpreted. The table is frozen by `docs/tool-spec.md`: booleans, binary,
//! hex and decimal integers, floats, time values, time ranges, the empty
//! result, and the pass-through string types.

use lauterbach_trace32_mcp::model::decode_eval_result;
use serde_json::json;

#[test]
fn boolean_results_use_trimmed_true_and_false_markers() {
    assert_eq!(decode_eval_result(0x0001, "TRUE()"), json!(true));
    assert_eq!(decode_eval_result(0x0001, "FALSE()"), json!(false));
    assert_eq!(decode_eval_result(0x0001, " TRUE() "), json!(true));
    assert_eq!(decode_eval_result(0x0001, " FALSE() "), json!(false));
    // Anything else is reported as the trimmed text.
    assert_eq!(decode_eval_result(0x0001, " MAYBE "), json!("MAYBE"));
    assert_eq!(decode_eval_result(0x0001, "true()"), json!("true()"));
}

#[test]
fn binary_values_parse_as_i64() {
    assert_eq!(decode_eval_result(0x0002, "0b1011"), json!(11));
    assert_eq!(decode_eval_result(0x0002, "1011"), json!(11));
    assert_eq!(decode_eval_result(0x0002, "0b0"), json!(0));
    // Parse failures return the original text unchanged.
    assert_eq!(decode_eval_result(0x0002, "0b102"), json!("0b102"));
    assert_eq!(decode_eval_result(0x0002, "0b"), json!("0b"));
}

#[test]
fn hex_values_parse_as_i64() {
    assert_eq!(decode_eval_result(0x0004, "0x1f"), json!(31));
    assert_eq!(decode_eval_result(0x0004, "1f"), json!(31));
    assert_eq!(decode_eval_result(0x0004, "0xFF"), json!(255));
    assert_eq!(decode_eval_result(0x0004, "0x0"), json!(0));
    assert_eq!(decode_eval_result(0x0004, "0xZZ"), json!("0xZZ"));
    assert_eq!(decode_eval_result(0x0004, "0x"), json!("0x"));
}

#[test]
fn hex_values_beyond_i64_fall_back_to_u64() {
    // A 64-bit register holding -1 is printed as 0xFFFFFFFFFFFFFFFF; like the
    // decimal path, hex must fall back to u64 instead of degrading to text.
    assert_eq!(
        decode_eval_result(0x0004, "0xFFFFFFFFFFFFFFFF"),
        json!(u64::MAX)
    );
    assert_eq!(
        decode_eval_result(0x0002, &format!("0b{}", "1".repeat(64))),
        json!(u64::MAX)
    );
    // Values beyond u64 stay as the original text.
    assert_eq!(
        decode_eval_result(0x0004, "0x10000000000000000"),
        json!("0x10000000000000000")
    );
}

#[test]
fn decimal_values_strip_one_trailing_dot_and_try_i64_then_u64() {
    assert_eq!(decode_eval_result(0x0008, "42"), json!(42));
    assert_eq!(decode_eval_result(0x0008, "42."), json!(42));
    assert_eq!(decode_eval_result(0x0008, "-7"), json!(-7));
    // Above i64::MAX but within u64: the u64 fallback applies.
    assert_eq!(
        decode_eval_result(0x0008, "18446744073709551615"),
        json!(u64::MAX)
    );
    // One trailing dot is stripped; a second one remains and fails.
    assert_eq!(decode_eval_result(0x0008, "12.."), json!("12.."));
    assert_eq!(
        decode_eval_result(0x0008, "18446744073709551616"),
        json!("18446744073709551616")
    );
    assert_eq!(decode_eval_result(0x0008, "abc"), json!("abc"));
}

#[test]
fn float_values_are_trimmed_and_non_finite_becomes_null() {
    assert_eq!(decode_eval_result(0x0010, "3.5"), json!(3.5));
    assert_eq!(decode_eval_result(0x0010, " 2.25 "), json!(2.25));
    assert_eq!(decode_eval_result(0x0010, "-0.5"), json!(-0.5));

    // Any non-finite representation maps to null.
    assert_eq!(decode_eval_result(0x0010, "NAN"), json!(null));
    assert_eq!(decode_eval_result(0x0010, "NaN"), json!(null));
    assert_eq!(decode_eval_result(0x0010, "nan"), json!(null));
    assert_eq!(decode_eval_result(0x0010, "SNAN"), json!(null));
    assert_eq!(decode_eval_result(0x0010, "-SNAN"), json!(null));
    assert_eq!(decode_eval_result(0x0010, "inf"), json!(null));
    assert_eq!(decode_eval_result(0x0010, "-inf"), json!(null));
    assert_eq!(decode_eval_result(0x0010, "infinity"), json!(null));

    // Parse failures return the trimmed text, not the original.
    assert_eq!(decode_eval_result(0x0010, "abc"), json!("abc"));
    assert_eq!(decode_eval_result(0x0010, " abc "), json!("abc"));
}

#[test]
fn time_values_drop_the_final_character() {
    assert_eq!(decode_eval_result(0x0400, "1.5s"), json!(1.5));
    assert_eq!(decode_eval_result(0x0400, "12.s"), json!(12.0));
    // Exactly one final character is dropped, so a two-letter unit does not
    // parse and the original text is returned.
    assert_eq!(decode_eval_result(0x0400, "2ms"), json!("2ms"));
    // The unit may be multi-byte; dropping it must stay on a char boundary.
    assert_eq!(decode_eval_result(0x0400, "2.5µ"), json!(2.5));
    // Parse failures return the original text.
    assert_eq!(decode_eval_result(0x0400, "abc"), json!("abc"));
    assert_eq!(decode_eval_result(0x0400, "badµ"), json!("badµ"));
    assert_eq!(decode_eval_result(0x0400, ""), json!(""));
}

#[test]
fn time_ranges_split_on_dot_dot_or_dash_dash() {
    assert_eq!(decode_eval_result(0x0800, "1.5s..2.5s"), json!([1.5, 2.5]));
    assert_eq!(decode_eval_result(0x0800, "1.5s--2.5s"), json!([1.5, 2.5]));
    // Segments that do not parse are dropped, not fatal.
    assert_eq!(decode_eval_result(0x0800, "1.5s..xxs"), json!([1.5]));
    // With no parseable segment the array is empty.
    assert_eq!(decode_eval_result(0x0800, "a..b"), json!([]));
    assert_eq!(decode_eval_result(0x0800, "a--b"), json!([]));
}

#[test]
fn empty_result_is_null() {
    assert_eq!(decode_eval_result(0x8000, ""), json!(null));
    assert_eq!(decode_eval_result(0x8000, "ignored"), json!(null));
}

#[test]
fn string_like_types_pass_the_original_text_through() {
    for code in [0x0000, 0x0020, 0x0040, 0x0080, 0x0100, 0x0200, 0x4000] {
        assert_eq!(
            decode_eval_result(code, "  raw text "),
            json!("  raw text "),
            "type code 0x{code:04x}"
        );
    }
    assert_eq!(decode_eval_result(0x0020, "hello"), json!("hello"));
    assert_eq!(decode_eval_result(0x0100, "0x1000"), json!("0x1000"));
    assert_eq!(decode_eval_result(0x4000, "0x3"), json!("0x3"));
    // Unknown codes are treated as plain text as well.
    assert_eq!(decode_eval_result(0x1234, "0x1"), json!("0x1"));
}
