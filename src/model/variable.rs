// SPDX-License-Identifier: Apache-2.0

//! Variable and PRACTICE-macro object codecs (`docs/protocol-spec.md` §5.5 and
//! §5.6).
//!
//! The official variable read/write subcommands (`0x74/0x65` and `0x74/0x69`)
//! carry the variable name, and for writes an eight-byte little-endian scalar,
//! in the RCL payload. [`variable_request`] encodes the read-name payload and
//! [`variable_decode`] combines the low/high `u32` words of a read response.
//! These are object-level primitives; the tool layer reads and writes
//! variables through its own PRACTICE path.
//!
//! The PRACTICE macro codec is a frozen model primitive. Its request layout is
//! `set:u16 | name_len:u16 | name | [value_len:u16 | value]`, all
//! little-endian, with no NUL terminators; [`macro_decode`] drops the two
//! type-marker bytes the frozen service response carries ahead of the text.
//! Macro semantics belong to the PRACTICE command language, not to an official
//! RCL macro TLV.

use serde_json::Value;

use crate::error::{Error, Result};
use crate::wire::Writer;

/// Encode the payload of a variable read request (`0x74/0x65`).
///
/// The payload is the variable name followed by one NUL byte; the caller adds
/// the command/sub-command prefix and message id.
pub fn variable_request(name: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(name.len() + 1);
    bytes.extend_from_slice(name.as_bytes());
    bytes.push(0);
    bytes
}

/// Decode a variable read response into a JSON number.
///
/// The payload carries the value as two little-endian `u32` words: the low
/// word at offset 0 and the high word at offset 4. A payload shorter than
/// eight bytes is a `Variable` error.
pub fn variable_decode(payload: &[u8]) -> Result<Value> {
    if payload.len() < 8 {
        return Err(Error::Variable("truncated variable response".to_owned()));
    }
    let low = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
    let high = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
    Ok(Value::from(u64::from(low) | (u64::from(high) << 32)))
}

/// Encode a PRACTICE macro request.
///
/// The layout is `set:u16 | name_len:u16 | name`, followed when `value` is
/// present by `value_len:u16 | value`. All lengths and the set flag are
/// little-endian; no NUL terminators are written. A name or value longer
/// than 65535 bytes cannot be represented by its `u16` length field and is
/// rejected instead of being silently truncated.
pub fn macro_request(name: &str, set: bool, value: Option<&str>) -> Result<Vec<u8>> {
    let name_len = u16::try_from(name.len()).map_err(|_| {
        Error::InvalidArgument(format!(
            "macro name longer than 65535 bytes ({} bytes) is not supported",
            name.len()
        ))
    })?;
    let mut writer = Writer::new();
    writer.u16_le(if set { 1 } else { 0 });
    writer.u16_le(name_len);
    writer.bytes(name.as_bytes());
    if let Some(value) = value {
        let value_len = u16::try_from(value.len()).map_err(|_| {
            Error::InvalidArgument(format!(
                "macro value longer than 65535 bytes ({} bytes) is not supported",
                value.len()
            ))
        })?;
        writer.u16_le(value_len);
        writer.bytes(value.as_bytes());
    }
    Ok(writer.into_inner())
}

/// Decode a PRACTICE macro response.
///
/// The first two bytes are type markers, so a payload of two bytes or fewer
/// carries no text and decodes to the empty string. The remainder is
/// interpreted as lossy UTF-8 so invalid bytes never fail the decode.
pub fn macro_decode(payload: &[u8]) -> String {
    if payload.len() <= 2 {
        return String::new();
    }
    String::from_utf8_lossy(&payload[2..]).into_owned()
}
