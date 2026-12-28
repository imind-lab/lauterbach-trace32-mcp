// SPDX-License-Identifier: Apache-2.0

//! Source-level variable tools.
//!
//! `read_variable` returns `Var.VALUE(<name>)` decoded by the shared PRACTICE
//! result table. `write_variable` normalizes the incoming JSON value before
//! building the `Var.Assign <name>=<value>` text: strings go through
//! [`parse_int`](crate::util::parse_int) as `i64`, then `u64`, then a finite
//! `f64`; integer literals that `parse_int` rejects purely for overflowing
//! `i128` — i.e. anything wider than 128 bits, which includes every integer
//! literal wider than 64 bits — stay verbatim (an f64 detour would silently
//! rewrite their digits), strings that match none of those forms remain
//! strings, and other JSON values are passed through unchanged.
//! JSON numbers are serialized canonically and kept strings are sent raw.

use serde_json::{Value, json};

use crate::error::Error;
use crate::tools::args::Args;
use crate::tools::{ToolContext, ToolFuture, ToolOutput};
use crate::util::parse_int;

/// Whether `name` is safe to splice into `Var.VALUE(<name>)` /
/// `Var.Assign <name>=...`.
///
/// TRACE32's expression channel accepts function calls, so an unvalidated
/// name would let a Read-class tool execute target code under the readonly
/// policy. The allowed set covers identifier, member, scope and array-index
/// forms (`main\counter`, `s.field`, `arr[3]`, `ns::var`) while excluding
/// parentheses, quotes, operators and whitespace.
pub fn valid_variable_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().all(|character| {
            character.is_ascii_alphanumeric()
                || matches!(character, '_' | '.' | ':' | '\\' | '[' | ']')
        })
}

/// The frozen `ValueError` message for a rejected variable name.
pub fn invalid_variable_name(name: &str) -> Error {
    Error::InvalidArgument(format!(
        "invalid variable name: {name:?} (allowed: ASCII letters, digits, and '_ . : \\ [ ]' characters)"
    ))
}

/// Build the `{name, value}` result shared by the read and write tools.
pub fn variable_result(name: &str, value: Value) -> Value {
    json!({
        "name": name,
        "value": value,
    })
}

/// Normalize one `write_variable` value.
///
/// Strings are parsed in order as `i64`, `u64`, then a finite `f64`; an
/// integer literal that fits neither the `i64` nor the `u64` range is kept
/// verbatim instead of taking a lossy `f64` detour, and that includes integer
/// literals beyond `i128`, which `parse_int` cannot parse at all and would
/// otherwise fall through to the same detour. A string that matches none of
/// those is kept verbatim. Every non-string JSON value is returned unchanged.
pub fn normalize_write_value(value: &Value) -> Value {
    let Value::String(text) = value else {
        return value.clone();
    };

    if let Ok(number) = parse_int(text) {
        if let Ok(signed) = i64::try_from(number) {
            return Value::from(signed);
        }
        if let Ok(unsigned) = u64::try_from(number) {
            return Value::from(unsigned);
        }
        // Wider than 64 bits: an f64 detour would silently rewrite the
        // digits (18446744073709551617 -> 1.8446744073709552e19), so the
        // literal is sent verbatim for TRACE32's own arithmetic to read.
        return value.clone();
    }

    // `parse_int` failed: if the text was a well-formed integer literal, it
    // overflowed i128, so keep it verbatim rather than routing it through the
    // lossy f64 branch (which silently rewrites the digits).
    if is_integer_literal(text) {
        return value.clone();
    }

    match text.trim().parse::<f64>() {
        Ok(float) if float.is_finite() => Value::from(float),
        _ => value.clone(),
    }
}

/// Whether `text` is a well-formed integer literal in some radix: an optional
/// `+`/`-` sign, an optional `0x`/`0b`/`0o` prefix (the sign may also appear
/// after the prefix, as `parse_int` allows), then zero or more valid digits for
/// that radix — a bare `0x`/`0b`/`0o` with no digits therefore counts as this
/// shape, and `from_str_radix` below is what rejects it. Used to keep integer
/// literals that overflow `i128` verbatim instead of letting the lossy `f64`
/// branch rewrite them.
fn is_integer_literal(text: &str) -> bool {
    let text = text.trim();
    let (sign, unsigned) = match text.as_bytes().first() {
        Some(b'+') => ("+", &text[1..]),
        Some(b'-') => ("-", &text[1..]),
        _ => ("", text),
    };
    let (digits, radix) = if let Some(rest) = unsigned
        .strip_prefix("0x")
        .or_else(|| unsigned.strip_prefix("0X"))
    {
        (format!("{sign}{rest}"), 16)
    } else if let Some(rest) = unsigned
        .strip_prefix("0b")
        .or_else(|| unsigned.strip_prefix("0B"))
    {
        (format!("{sign}{rest}"), 2)
    } else if let Some(rest) = unsigned
        .strip_prefix("0o")
        .or_else(|| unsigned.strip_prefix("0O"))
    {
        (format!("{sign}{rest}"), 8)
    } else {
        (text.to_owned(), 10)
    };
    // `from_str_radix` accepts a leading sign in the digit text (that is how a
    // post-prefix sign such as `0x-1` is read), so `digits` may start with it.
    // It is the *only* overflow signal we need: if the shape is valid but
    // `from_str_radix` rejects it, the literal exceeded i128.
    //
    // The digit check must therefore skip at most one leading sign and reject
    // every other `+`/`-`: filtering them all out would let a malformed
    // literal such as `1-2` pass as "an integer that overflowed i128" and be
    // sent verbatim to TRACE32 as an expression.
    i128::from_str_radix(&digits, radix).is_err() && valid_digits(&digits, radix)
}

/// Whether `digits` is an optional leading sign followed only by digits valid
/// in `radix`. A sign anywhere but the leading position makes the text
/// malformed rather than an overflowed integer literal.
fn valid_digits(digits: &str, radix: u32) -> bool {
    let mut characters = digits.chars();
    if matches!(characters.next(), Some('+' | '-')) {
        characters.all(|character| digit_is_valid(character, radix))
    } else {
        digits
            .chars()
            .all(|character| digit_is_valid(character, radix))
    }
}

fn digit_is_valid(character: char, radix: u32) -> bool {
    match radix {
        16 => character.is_ascii_hexdigit(),
        2 => character == '0' || character == '1',
        8 => ('0'..='7').contains(&character),
        _ => character.is_ascii_digit(),
    }
}

/// Render a normalized value as the right-hand side of `Var.Assign`.
///
/// Kept strings are sent raw; every other JSON value uses its canonical JSON
/// text (`42` → `"42"`, `1.5` → `"1.5"`, `true` → `"true"`).
pub fn assignment_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Read one scalar program variable.
pub fn read_variable(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut connected = context.connected().await?;
        let client = connected.client();

        let args = Args::new(arguments);
        let name = args.required_s("read_variable", "name")?;
        if !valid_variable_name(&name) {
            return Err(invalid_variable_name(&name));
        }
        let value = client.read_variable(&name).await?;
        Ok(ToolOutput::Json(variable_result(&name, value)))
    })
}

/// Write one scalar program variable.
pub fn write_variable(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut connected = context.connected().await?;
        let client = connected.client();

        let args = Args::new(arguments);
        let name = args.required_s("write_variable", "name")?;
        if !valid_variable_name(&name) {
            return Err(invalid_variable_name(&name));
        }
        let value = args
            .value("value")
            .cloned()
            .ok_or_else(|| Error::InvalidArgument("write_variable requires 'value'".to_owned()))?;

        let normalized = normalize_write_value(&value);
        if normalized
            .as_str()
            .is_some_and(|text| text.chars().any(char::is_control))
        {
            return Err(Error::InvalidArgument(
                "write_variable string value must not contain control characters".to_owned(),
            ));
        }
        client
            .write_variable(&name, &assignment_text(&normalized))
            .await?;
        Ok(ToolOutput::Json(variable_result(&name, normalized)))
    })
}

#[cfg(test)]
mod tests {
    use super::is_integer_literal;

    /// A sign anywhere but the leading position makes the text malformed, not
    /// an overflowed integer literal: such a literal must fall through to the
    /// float/verbatim branches instead of being handed to TRACE32 verbatim.
    #[test]
    fn interior_signs_are_malformed_not_overflowed() {
        for text in [
            "1-2",
            "1-99999999999999999999999999999999999999",
            "0x1-2",
            "-1-2",
            "1+2",
            "--1",
        ] {
            assert!(
                !is_integer_literal(text),
                "{text:?} must not classify as an integer literal"
            );
        }
    }

    /// Literals wider than i128 still classify as integer literals so
    /// `normalize_write_value` keeps them verbatim.
    #[test]
    fn overflowed_literals_still_classify_as_integers() {
        for text in [
            "9".repeat(60),
            format!("-{}", "9".repeat(60)),
            format!("0x{}", "f".repeat(40)),
            "0b".to_owned() + &"1".repeat(200),
        ] {
            assert!(
                is_integer_literal(&text),
                "{text:?} must classify as an integer literal"
            );
        }
    }

    /// Shapes that carry no integer digits never classify as integer literals.
    /// A bare `0x`/`0b`/`0o` prefix (and the empty/whitespace text that
    /// reduces to one) is the documented exception: `is_integer_literal`'s doc
    /// comment states it counts as this shape and `from_str_radix` is what
    /// rejects it, so the text stays verbatim.
    #[test]
    fn non_integer_shapes_are_not_integers() {
        for text in ["2.5", "1_000", "1e3", "abc", "12abc", "0xZ"] {
            assert!(
                !is_integer_literal(text),
                "{text:?} must not classify as an integer literal"
            );
        }
    }

    /// A bare radix prefix — with or without a sign, the empty string, and
    /// whitespace — reduces to a digit text that `from_str_radix` rejects
    /// while the digit check passes, so it classifies as an integer literal
    /// and stays verbatim (documented in the `is_integer_literal` doc
    /// comment; `normalize_write_value` sends it to TRACE32 untouched).
    #[test]
    fn bare_radix_prefixes_and_blank_text_stay_verbatim() {
        for text in ["0x", "0b", "0o", "", " ", "0x-", "0x+", "-0x"] {
            assert!(
                is_integer_literal(text),
                "{text:?} must classify as an integer literal"
            );
        }
    }

    /// Well-formed literals within i128 are not "overflowed" and so return
    /// false — the f64/i64/u64 branches of `normalize_write_value` handle them.
    #[test]
    fn in_range_literals_are_not_integers() {
        for text in ["1", "-1", "+1", "0x10", "0b1010", "0o17", "42"] {
            assert!(
                !is_integer_literal(text),
                "{text:?} must not classify as an overflowed integer literal"
            );
        }
    }
}
