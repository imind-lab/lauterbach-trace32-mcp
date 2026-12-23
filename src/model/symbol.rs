// SPDX-License-Identifier: Apache-2.0

//! Symbol query request blocks and response records (`docs/protocol-spec.md`
//! §5.4).
//!
//! A symbol block is a tag stream:
//!
//! ```text
//! ["AD" + address block] ["NM" + padded name] ["SZ" + size:u64]
//! ["NE" + padded name extension] ["PR"/"PT" + padded path] ["XX"]
//! ```
//!
//! Padded strings carry a `u16` length that includes the terminating NUL and
//! is rounded up to 16-bit alignment. The query-by-name request is a bare
//! `NM` block; the query-by-address request is the fixed eight-byte
//! `address:u32 | max_len:u32` payload, and its response is a NUL-terminated
//! symbol name (`symbol_name_from_response`).
//!
//! The name extension (`NE`) is concatenated to the name, matching the
//! official `extractSymbolParams` parser. The legacy `PT` tag supplies the
//! path just like `PR`. Unknown tags are errors because their value width is
//! unknown; a missing `XX` at end of buffer is tolerated because older
//! TRACE32 versions omit it.

use crate::error::{Error, Result};
use crate::model::Address;
use crate::wire::{CursorError, Reader, Writer};

const TAG_AD: u16 = u16::from_le_bytes(*b"AD");
const TAG_NM: u16 = u16::from_le_bytes(*b"NM");
const TAG_NE: u16 = u16::from_le_bytes(*b"NE");
const TAG_SZ: u16 = u16::from_le_bytes(*b"SZ");
const TAG_PR: u16 = u16::from_le_bytes(*b"PR");
const TAG_PT: u16 = u16::from_le_bytes(*b"PT");
const TAG_XX: u16 = u16::from_le_bytes(*b"XX");

/// A decoded symbol response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Symbol {
    /// Symbol name; empty when TRACE32 returned no `NM` tag (for example
    /// when an address is not at a symbol's start address).
    pub name: String,
    /// Symbol address, when the response carried an `AD` block.
    pub address: Option<Address>,
    /// Symbol size in bytes, when present.
    pub size: Option<u64>,
    /// Source path from the `PR` (or legacy `PT`) tag.
    pub path: Option<String>,
}

impl Symbol {
    /// Decode a symbol response block.
    ///
    /// Tags may appear in any order; `AD` supplies the address, `NM` the
    /// name, `NE` a name extension concatenated to the name, `SZ` the size,
    /// and `PR`/`PT` the path. A missing `XX` at end of input is accepted; an
    /// unknown tag, truncated input, or a padded string without its NUL is
    /// reported as `Error::InvalidArgument`.
    pub fn decode(reader: &mut Reader<'_>) -> Result<Self> {
        // Collect the raw name bytes first: `NE` may precede `NM`, and a
        // multibyte UTF-8 sequence can be split across the 64-byte `NM`/`NE`
        // boundary by the encoder. Decoding each segment separately would
        // corrupt that character and lose an `NE` that arrived before `NM`.
        let mut name = None::<Vec<u8>>;
        let mut extensions: Vec<Vec<u8>> = Vec::new();
        let mut address = None;
        let mut size = None;
        let mut path = None;

        loop {
            // Older TRACE32 versions omit the "XX" end marker; stop cleanly
            // at end of input instead of failing.
            if reader.remaining() == 0 {
                break;
            }
            let tag = read_u16(reader)?;
            match tag {
                TAG_XX => break,
                TAG_AD => address = Some(Address::decode(reader)?),
                TAG_NM => name = Some(read_padded_bytes(reader, "symbol name")?),
                TAG_NE => extensions.push(read_padded_bytes(reader, "symbol name extension")?),
                TAG_SZ => size = Some(read_u64(reader)?),
                TAG_PR | TAG_PT => {
                    path = Some(
                        String::from_utf8_lossy(&read_padded_bytes(reader, "symbol path")?)
                            .into_owned(),
                    );
                }
                other => {
                    return Err(Error::InvalidArgument(format!(
                        "unknown symbol tag 0x{other:04x}"
                    )));
                }
            }
        }

        let mut name_bytes = name.unwrap_or_default();
        for extension in extensions {
            name_bytes.extend_from_slice(&extension);
        }
        let name = String::from_utf8_lossy(&name_bytes).into_owned();

        Ok(Self {
            name,
            address,
            size,
            path,
        })
    }
}

/// Encode the symbol block of a query-by-name request.
///
/// The block is `"NM" + u16 length + name + NUL [+ pad] + "XX"`. The length
/// includes the NUL and is rounded up to 16-bit alignment. Names longer than
/// 64 bytes are split like the official `streamSymbolParams` encoder: the
/// first 64 bytes go to `NM` and the remainder to `NE` (byte semantics, as
/// in the C API). The caller wraps this block in the `02 74 68` command
/// prefix and the message size.
pub fn symbol_name_request(name: &str) -> Result<Vec<u8>> {
    let mut writer = Writer::new();
    let bytes = name.as_bytes();
    if bytes.len() > 64 {
        write_padded_tag_bytes(&mut writer, TAG_NM, &bytes[..64])?;
        write_padded_tag_bytes(&mut writer, TAG_NE, &bytes[64..])?;
    } else {
        write_padded_tag_bytes(&mut writer, TAG_NM, bytes)?;
    }
    writer.u16_le(TAG_XX);
    Ok(writer.into_inner())
}

/// Encode the eight-byte payload of a query-by-address request.
///
/// The payload is `address:u32 | StringLength:u32`, little-endian.
pub fn symbol_by_address_request(address: u32, max_len: u32) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(8);
    bytes.extend_from_slice(&address.to_le_bytes());
    bytes.extend_from_slice(&max_len.to_le_bytes());
    bytes
}

/// Extract the NUL-terminated symbol name from a query-by-address response.
///
/// Everything before the first NUL is returned; a payload without a NUL is
/// returned whole. Invalid UTF-8 is replaced with `U+FFFD` so the name can be
/// carried in a JSON string.
pub fn symbol_name_from_response(payload: &[u8]) -> String {
    let end = payload
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(payload.len());
    String::from_utf8_lossy(&payload[..end]).into_owned()
}

/// Write a padded `u16`-length byte-string tag (byte semantics, matching
/// the official encoder's `strlen`-based lengths).
///
/// A tag whose padded length does not fit a `u16` (a name over ~65.5 KB,
/// reachable through the unbounded `query_symbol_by_name` argument) is
/// rejected instead of silently wrapping the length field on the wire.
fn write_padded_tag_bytes(writer: &mut Writer, tag: u16, text: &[u8]) -> Result<()> {
    let unpadded = text.len() + 1;
    let padded = unpadded + (unpadded % 2);
    let length = u16::try_from(padded).map_err(|_| {
        Error::InvalidArgument(format!(
            "symbol name segment longer than 65535 bytes ({} bytes) is not supported",
            text.len()
        ))
    })?;
    writer.u16_le(tag);
    writer.u16_le(length);
    writer.bytes(text);
    writer.u8(0);
    if padded > unpadded {
        writer.u8(0);
    }
    Ok(())
}

/// Read a padded `u16`-length byte payload (after the tag).
///
/// The string must be NUL-terminated inside its padded field; the bytes before
/// the NUL are returned undecoded so callers can concatenate `NM`/`NE` before
/// UTF-8 decoding. An absent NUL is an error.
fn read_padded_bytes(reader: &mut Reader<'_>, what: &str) -> Result<Vec<u8>> {
    let length = usize::from(read_u16(reader)?);
    let data = read_bytes(reader, length)?;
    let terminator = data
        .iter()
        .position(|byte| *byte == 0)
        .ok_or_else(|| Error::InvalidArgument(format!("{what} tag is not NUL-terminated")))?;
    Ok(data[..terminator].to_vec())
}

/// Map a cursor failure to the model's argument error category.
fn cursor_error(err: CursorError) -> Error {
    Error::InvalidArgument(err.to_string())
}

fn read_u16(reader: &mut Reader<'_>) -> Result<u16> {
    reader.u16_le().map_err(cursor_error)
}

fn read_u64(reader: &mut Reader<'_>) -> Result<u64> {
    reader.u64_le().map_err(cursor_error)
}

fn read_bytes<'a>(reader: &mut Reader<'a>, length: usize) -> Result<&'a [u8]> {
    reader.bytes(length).map_err(cursor_error)
}
