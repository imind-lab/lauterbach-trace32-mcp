// SPDX-License-Identifier: Apache-2.0

//! TRACE32 address objects: the textual grammar and the A32/A64 block codec.
//!
//! Textual addresses follow `[<access>:][<machine>:::][<space>::]<value>`.
//! The segments are peeled in that order:
//!
//! 1. the access class is the text before the first `:`, but only when that
//!    colon is not immediately followed by another `:` (so `D::0x100` denotes
//!    the space `D`, not the access class `D`);
//! 2. the machine is the text before the first `:::`;
//! 3. the space is the text before the first `::`;
//! 4. the remainder is the numeric value, parsed with the shared integer
//!    grammar and restricted to `0..=u64::MAX`.
//!
//! Access classes are stored **without** their colon; [`Address::display`]
//! re-adds it. Machine and space names are parsed for callers that need them
//! but are not representable in this object codec (the protocol's `MI`/`SI`
//! tags carry numeric IDs, not textual names); [`Address::encode`] rejects a
//! non-empty machine or space instead of silently targeting the debugger's
//! default machine/space.
//!
//! The object codec writes the A64 layout
//! `type:u16 | address:u64 | AC... | XX`, optionally preceded by nothing else.
//! Decoding accepts both A32 (`type = 2`) and A64 (`type = 3`) blocks and
//! skips the optional tags listed in `docs/protocol-spec.md` §5.1. An unknown
//! tag is an error rather than a guess, because its value layout is unknown
//! and skipping it could desynchronise the tag stream.

use crate::error::{Error, Result};
use crate::util::parse_int;
use crate::wire::{CursorError, Reader, Writer};

/// `T32_ADDRTYPE_A32`.
const ADDRTYPE_A32: u16 = 2;
/// `T32_ADDRTYPE_A64`.
const ADDRTYPE_A64: u16 = 3;

// Tag names are two ASCII bytes; comparing their little-endian `u16` value is
// equivalent to comparing the bytes in wire order.
const TAG_AC: u16 = u16::from_le_bytes(*b"AC");
const TAG_WI: u16 = u16::from_le_bytes(*b"WI");
const TAG_CO: u16 = u16::from_le_bytes(*b"CO");
const TAG_SI: u16 = u16::from_le_bytes(*b"SI");
const TAG_AT: u16 = u16::from_le_bytes(*b"AT");
/// The official C encoder writes the attribute tag constant as `0x4A41`
/// (wire bytes `41 4A`), although the protocol spec's byte column spells
/// `"AT"` (`41 54`). Both spellings are the same tag with a `u32` value, so
/// both are accepted.
const TAG_AT_OFFICIAL: u16 = 0x4A41;
const TAG_MU: u16 = u16::from_le_bytes(*b"MU");
// Machine id. (`IM`, as spelled in the task brief, is a typo for the official
// `MI` tag; the wire bytes are `4d 49`, as written by the official C API.)
const TAG_MI: u16 = u16::from_le_bytes(*b"MI");
/// Target size of MAU. The protocol spec's tag table omits it, but the
/// official encoder/parser pair uses `"TU"` with a `u16` value.
const TAG_TU: u16 = u16::from_le_bytes(*b"TU");
const TAG_XX: u16 = u16::from_le_bytes(*b"XX");

/// A parsed TRACE32 address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    /// Access class (`D`, `P`, `ND`, ...), stored without the trailing colon.
    ///
    /// On the wire another client may send the AC payload with its colon
    /// (`"D:"`); [`Address::decode`] strips one trailing `:` so this field
    /// always holds the normalized, colon-less form.
    pub access: Option<String>,
    /// Machine name from the `machine:::` prefix.
    pub machine: Option<String>,
    /// Address-space name from the `space::` prefix.
    pub space: Option<String>,
    /// Numeric address value.
    pub value: u64,
}

impl Address {
    /// Parse a textual address.
    ///
    /// Valid examples include `0x20000000`, `4096`, `D:0x1000`,
    /// `cpu0:::0x8000`, `D:cpu0:::0x8000`, and `myspace::0x100`. The numeric
    /// part must be non-negative and fit in a `u64`; no target range or
    /// accessibility checks are performed. Every failure reports the frozen
    /// message `cannot parse address '<input>': expected e.g. '0x20000000' or
    /// 'D:0x1000'`.
    pub fn parse(input: &str) -> Result<Self> {
        let (access, rest) = match input.find(':') {
            // The access separator only applies when the colon is not the
            // first byte of a `::`/`:::` prefix.
            Some(index) if !input[index + 1..].starts_with(':') => {
                (Some(input[..index].to_owned()), &input[index + 1..])
            }
            _ => (None, input),
        };

        let (machine, rest) = match rest.find(":::") {
            Some(index) => (Some(rest[..index].to_owned()), &rest[index + 3..]),
            None => (None, rest),
        };

        let (space, rest) = match rest.find("::") {
            Some(index) => (Some(rest[..index].to_owned()), &rest[index + 2..]),
            None => (None, rest),
        };

        let value = parse_int(rest)
            .ok()
            .and_then(|number| u64::try_from(number).ok())
            .ok_or_else(|| invalid_address(input))?;

        // Prefix segments are spliced verbatim into the wire address block;
        // whitespace inside an access class or machine/space name cannot be
        // honored by TRACE32, so such inputs fail with the frozen parse
        // error instead of encoding a request the target must reject.
        let has_whitespace = |segment: &str| segment.chars().any(char::is_whitespace);
        if access.as_deref().is_some_and(has_whitespace)
            || machine.as_deref().is_some_and(has_whitespace)
            || space.as_deref().is_some_and(has_whitespace)
        {
            return Err(invalid_address(input));
        }

        Ok(Self {
            access,
            machine,
            space,
            value,
        })
    }

    /// Encode this address as an A64 block, with `offset` added to the value.
    ///
    /// The block is `type:u16 (3) | address:u64 | tags | "XX"`. The only tag
    /// emitted is the access class, when present: `"AC"`, a `u16` length that
    /// includes the terminating NUL and is rounded up to 16-bit alignment,
    /// the access bytes, the NUL, and one pad byte when `len + 1` is odd.
    ///
    /// A non-empty machine or space name cannot be encoded (the protocol's
    /// `MI`/`SI` tags hold numeric ids, not names), so it is rejected before
    /// anything is written instead of silently acting on the default
    /// machine/space.
    pub fn encode(&self, offset: u64, writer: &mut Writer) -> Result<()> {
        if self.machine.as_deref().is_some_and(|m| !m.is_empty())
            || self.space.as_deref().is_some_and(|s| !s.is_empty())
        {
            return Err(Error::InvalidArgument(
                "address machine/space prefixes are not supported by the Remote API address encoding"
                    .to_owned(),
            ));
        }
        writer.u16_le(ADDRTYPE_A64);
        writer.u64_le(self.value.wrapping_add(offset));

        if let Some(access) = &self.access {
            // The length field covers the string plus its NUL and is rounded
            // up to 16-bit alignment; official `streamAddressParams` writes
            // the padded length, so the decoder consumes exactly that many
            // bytes.
            // The access class is stored normalized, without the colon, so
            // that `display` can re-add it exactly once. The official C
            // example sends `"D:"`, so the length field counts the colon; T32
            // accepts the colon-less form emitted here as well.
            let length = access.len() + 1;
            let padded = length + (length % 2);
            // An access class beyond ~65 KB cannot be represented by the u16
            // length field; reject it instead of wrapping it on the wire.
            let encoded_length = u16::try_from(padded).map_err(|_| {
                Error::InvalidArgument(format!(
                    "access class '{}' is too long to encode ({} bytes)",
                    access,
                    access.len()
                ))
            })?;
            writer.u16_le(TAG_AC);
            writer.u16_le(encoded_length);
            writer.bytes(access.as_bytes());
            writer.u8(0);
            if padded > length {
                writer.u8(0);
            }
        }

        writer.u16_le(TAG_XX);
        Ok(())
    }

    /// Decode an A32 or A64 address block.
    ///
    /// Optional tags other than the access class are skipped by their known
    /// width (`WI`/`CO`/`MU`/`TU` one `u16`, `SI`/`AT` one `u32`, `MI` a
    /// four-byte slot). A trailing colon on the wire access string (as sent by
    /// the official C API example) is stripped, matching the official
    /// extraction logic. An unknown tag or truncated input is reported as
    /// `Error::InvalidArgument`; decoding never panics.
    pub fn decode(reader: &mut Reader<'_>) -> Result<Self> {
        let address_type = read_u16(reader)?;
        let value = match address_type {
            ADDRTYPE_A32 => u64::from(read_u32(reader)?),
            ADDRTYPE_A64 => read_u64(reader)?,
            other => {
                return Err(Error::InvalidArgument(format!(
                    "unsupported address type {other}: expected 2 (A32) or 3 (A64)"
                )));
            }
        };

        let mut access = None;
        loop {
            let tag = read_u16(reader)?;
            match tag {
                TAG_XX => break,
                TAG_AC => {
                    let length = usize::from(read_u16(reader)?);
                    let data = read_bytes(reader, length)?;
                    let terminator = data.iter().position(|byte| *byte == 0).ok_or_else(|| {
                        Error::InvalidArgument(
                            "address access-class tag is not NUL-terminated".to_owned(),
                        )
                    })?;
                    let mut text = String::from_utf8_lossy(&data[..terminator]).into_owned();
                    // Official `extractAddressParams` drops the trailing
                    // colon the C API puts in the payload.
                    if text.ends_with(':') {
                        text.pop();
                    }
                    access = Some(text);
                }
                TAG_WI | TAG_CO | TAG_MU | TAG_TU => {
                    read_u16(reader)?;
                }
                TAG_SI | TAG_AT | TAG_AT_OFFICIAL => {
                    read_u32(reader)?;
                }
                TAG_MI => {
                    read_bytes(reader, 4)?;
                }
                other => {
                    return Err(Error::InvalidArgument(format!(
                        "unknown address tag 0x{other:04x}"
                    )));
                }
            }
        }

        Ok(Self {
            access,
            machine: None,
            space: None,
            value,
        })
    }

    /// Render the canonical display form.
    ///
    /// The access class, when non-empty, is followed by a colon; the value is
    /// printed as `0x` plus at least eight lowercase hex digits. Machine and
    /// space do not participate.
    pub fn display(&self) -> String {
        match &self.access {
            Some(access) if !access.is_empty() => {
                format!("{access}:0x{:08x}", self.value)
            }
            _ => format!("0x{:08x}", self.value),
        }
    }
}

/// The frozen parse-failure message.
fn invalid_address(input: &str) -> Error {
    Error::InvalidArgument(format!(
        "cannot parse address '{input}': expected e.g. '0x20000000' or 'D:0x1000'"
    ))
}

/// Map a cursor failure to the model's argument error category.
fn cursor_error(err: CursorError) -> Error {
    Error::InvalidArgument(err.to_string())
}

fn read_u16(reader: &mut Reader<'_>) -> Result<u16> {
    reader.u16_le().map_err(cursor_error)
}

fn read_u32(reader: &mut Reader<'_>) -> Result<u32> {
    reader.u32_le().map_err(cursor_error)
}

fn read_u64(reader: &mut Reader<'_>) -> Result<u64> {
    reader.u64_le().map_err(cursor_error)
}

fn read_bytes<'a>(reader: &mut Reader<'a>, length: usize) -> Result<&'a [u8]> {
    reader.bytes(length).map_err(cursor_error)
}
