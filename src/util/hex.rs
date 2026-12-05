// SPDX-License-Identifier: Apache-2.0

//! Hex decoding, hex dumping, ASCII rendering, and integer parsing.
//!
//! The output layout is part of the memory tools' visible contract: addresses
//! are printed as at least eight lowercase hex digits, each row holds sixteen
//! bytes, and the ASCII column substitutes a dot for every byte outside the
//! printable ASCII range.

use std::fmt::Write as _;

use crate::error::{Error, Result};

/// Decode a hexadecimal byte string.
///
/// Arbitrary whitespace between digits is ignored, and upper- and lowercase
/// digits are equivalent. A `0x`/`0X` prefix is **not** accepted: every
/// non-whitespace character is a hex digit, so `0x1234` fails on `x`. An
/// empty or whitespace-only string decodes to an empty vector. Odd digit
/// counts and non-hex characters are rejected with the frozen messages
/// `hex string must have an even number of digits, got <n>` and
/// `invalid hex digit at position <i> in '<input>'`.
pub fn hex_decode(input: &str) -> Result<Vec<u8>> {
    let compact: String = input.chars().filter(|ch| !ch.is_whitespace()).collect();

    if compact.is_empty() {
        return Ok(Vec::new());
    }

    let digit_count = compact.chars().count();
    if !digit_count.is_multiple_of(2) {
        return Err(Error::InvalidArgument(format!(
            "hex string must have an even number of digits, got {digit_count}"
        )));
    }

    // The baseline reports the start of the failing two-digit group, not the
    // exact offending character, so `0x12` fails at position 0.
    for (group, pair) in compact.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        if !pair[0].is_ascii_hexdigit() || !pair[1].is_ascii_hexdigit() {
            return Err(Error::InvalidArgument(format!(
                "invalid hex digit at position {} in '{input}'",
                group * 2
            )));
        }
    }

    let mut bytes = Vec::with_capacity(digit_count / 2);
    for pair in compact.as_bytes().as_chunks::<2>().0 {
        // All digits were validated as ASCII above, so this conversion cannot
        // fail; the error branch keeps the function panic-free regardless.
        let text = std::str::from_utf8(pair).map_err(|_| {
            Error::InvalidArgument("hex string contains a non-ASCII digit".to_owned())
        })?;
        let byte = u8::from_str_radix(text, 16)
            .map_err(|_| Error::InvalidArgument(format!("invalid hex byte '{text}'")))?;
        bytes.push(byte);
    }
    Ok(bytes)
}

/// Render a canonical hex dump.
///
/// Rows are joined with `\n` and contain no trailing newline. Each row starts
/// with the zero-padded address followed by the bytes in lowercase hex and an
/// ASCII rendering in which non-printable bytes appear as `.`.
pub fn hex_dump(data: &[u8], base: u64) -> String {
    let mut output = String::new();
    for (row, chunk) in data.chunks(16).enumerate() {
        if row > 0 {
            output.push('\n');
        }
        let address = base.wrapping_add((row as u64).wrapping_mul(16));
        let _ = write!(output, "{address:08x}  ");

        let mut hex = String::with_capacity(47);
        for (index, byte) in chunk.iter().enumerate() {
            if index > 0 {
                hex.push(' ');
            }
            let _ = write!(hex, "{byte:02x}");
        }
        // 16 bytes occupy 47 columns ("xx " repeated, minus the final space);
        // padding to 48 keeps the ASCII column aligned on a short final row.
        let _ = write!(output, "{hex:<48}  |{}|", ascii_repr(chunk));
    }
    output
}

/// Render a numeric value as `0x` plus minimal lowercase hexadecimal.
///
/// Unlike the address display form, this does not zero-pad; `0` becomes
/// `0x0` and `0x2a` becomes `0x2a`. This is the format used by the `pc`
/// field and other numeric hex results.
pub fn hex_value(value: u64) -> String {
    format!("0x{value:x}")
}

/// Render bytes as printable ASCII, replacing every other byte with `.`.
pub fn ascii_repr(data: &[u8]) -> String {
    data.iter()
        .map(|&byte| {
            if (0x20..=0x7e).contains(&byte) {
                char::from(byte)
            } else {
                '.'
            }
        })
        .collect()
}

/// Parse a signed 128-bit integer.
///
/// Accepted forms: decimal, `0x` hex, `0b` binary, and `0o` octal. An optional
/// `+`/`-` sign may appear before or after the radix prefix (`+0x10` and
/// `0x-1` are both valid). Leading and trailing whitespace is ignored, but
/// `_` digit separators are not accepted. Every failure, including malformed
/// digits and `i128` overflow, reports `not an integer: '<input>'`.
pub fn parse_int(input: &str) -> Result<i128> {
    let text = input.trim();

    let (sign, unsigned) = match text.as_bytes().first() {
        Some(b'+') => ("+", &text[1..]),
        Some(b'-') => ("-", &text[1..]),
        _ => ("", text),
    };

    let (radix, digits, has_prefix) = if let Some(rest) = unsigned
        .strip_prefix("0x")
        .or_else(|| unsigned.strip_prefix("0X"))
    {
        (16, rest, true)
    } else if let Some(rest) = unsigned
        .strip_prefix("0b")
        .or_else(|| unsigned.strip_prefix("0B"))
    {
        (2, rest, true)
    } else if let Some(rest) = unsigned
        .strip_prefix("0o")
        .or_else(|| unsigned.strip_prefix("0O"))
    {
        (8, rest, true)
    } else {
        (10, text, false)
    };

    // `from_str_radix` handles a leading sign in the digit text, which is how
    // a post-prefix sign such as `0x-1` is interpreted. A pre-prefix sign is
    // re-attached here. Without a prefix, `text` already carries any sign.
    let textual = if has_prefix {
        format!("{sign}{digits}")
    } else {
        text.to_owned()
    };

    i128::from_str_radix(&textual, radix)
        .map_err(|_| Error::InvalidArgument(format!("not an integer: '{text}'")))
}
