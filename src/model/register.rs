// SPDX-License-Identifier: Apache-2.0

//! Register object codec (`docs/protocol-spec.md` §5.2).
//!
//! A register object starts with a `u16` width type
//! (`T32_REGTYPE_R32 = 2` through `T32_REGTYPE_R512 = 6`) followed by a tag
//! stream. Each tag is a little-endian `u16` whose wire bytes spell two ASCII
//! characters:
//!
//! * `44 49` — register id (`u32`), spelling `DI` on the wire although the
//!   official C source comments call it `"ID"`;
//! * `4e 4d` — name: `u16` length (including the terminating NUL and rounded
//!   up to 16-bit alignment) followed by that many bytes;
//! * `43 4f` — core (`u16`);
//! * `4c 41` — value: `width.byte_len()` bytes, little-endian u64 chunks,
//!   kept in wire order;
//! * `58 58` — end marker. Older TRACE32 versions omit it, so running out of
//!   input after a complete tag is tolerated.
//!
//! A read-by-name request sends the width type, an `NM` tag, and `XX`; the
//! register id is not known for a name lookup, so no `ID` tag is written.
//! Responses are decoded tag by tag; an unknown tag is an error rather than a
//! guess, because its payload width is unknown and skipping it could
//! desynchronise the stream.

use std::fmt;

use crate::error::{Error, Result};
use crate::wire::{CursorError, Reader, Writer};

// Tag values are read as little-endian `u16`s; comparing them with the
// little-endian reading of the two wire bytes is equivalent to comparing the
// bytes in wire order.
const TAG_ID: u16 = u16::from_le_bytes(*b"DI");
const TAG_NM: u16 = u16::from_le_bytes(*b"NM");
const TAG_CO: u16 = u16::from_le_bytes(*b"CO");
const TAG_VALUE: u16 = u16::from_le_bytes(*b"LA");
const TAG_XX: u16 = u16::from_le_bytes(*b"XX");

/// Width of a register value on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RegisterWidth {
    /// 32-bit register (`T32_REGTYPE_R32`).
    R32,
    /// 64-bit register (`T32_REGTYPE_R64`).
    R64,
    /// 128-bit register (`T32_REGTYPE_R128`).
    R128,
    /// 256-bit register (`T32_REGTYPE_R256`).
    R256,
    /// 512-bit register (`T32_REGTYPE_R512`).
    R512,
}

impl RegisterWidth {
    /// The `T32_REGTYPE_*` numeric code written as the object's first `u16`.
    pub fn wire_type(self) -> u16 {
        match self {
            RegisterWidth::R32 => 2,
            RegisterWidth::R64 => 3,
            RegisterWidth::R128 => 4,
            RegisterWidth::R256 => 5,
            RegisterWidth::R512 => 6,
        }
    }

    /// Number of value bytes carried on the wire (little-endian u64 chunks).
    pub fn byte_len(self) -> usize {
        match self {
            RegisterWidth::R32 => 4,
            RegisterWidth::R64 => 8,
            RegisterWidth::R128 => 16,
            RegisterWidth::R256 => 32,
            RegisterWidth::R512 => 64,
        }
    }

    /// Resolve a wire type code, rejecting `NONE`/`COMMON`/unknown values.
    fn from_wire_type(code: u16) -> Option<Self> {
        match code {
            2 => Some(RegisterWidth::R32),
            3 => Some(RegisterWidth::R64),
            4 => Some(RegisterWidth::R128),
            5 => Some(RegisterWidth::R256),
            6 => Some(RegisterWidth::R512),
            _ => None,
        }
    }
}

impl fmt::Display for RegisterWidth {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            RegisterWidth::R32 => "R32",
            RegisterWidth::R64 => "R64",
            RegisterWidth::R128 => "R128",
            RegisterWidth::R256 => "R256",
            RegisterWidth::R512 => "R512",
        })
    }
}

/// A decoded register object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Register {
    /// Register name from the optional `NM` tag; `None` when the response
    /// carried no name.
    pub name: Option<String>,
    /// Value width.
    pub width: RegisterWidth,
    /// Value bytes in wire order (little-endian u64 chunks, low chunk first).
    pub bytes: Vec<u8>,
    /// Target core id from the optional `CO` tag.
    pub core: Option<u16>,
}

impl Register {
    /// Encode the parameter block of a read-by-name request.
    ///
    /// The block is `type:u16 | "NM" | len:u16 | name | NUL | pad |
    /// ["CO" | core:u16] | "XX"`. The length field includes the terminating
    /// NUL and is rounded up to 16-bit alignment; one zero pad byte follows
    /// the NUL when that length is odd. No `ID` tag is written because the
    /// register id is unknown for a lookup by name; `width` is the
    /// `T32_REGTYPE_*` code the caller wants to request and `core` is the
    /// optional target core written before the end marker.
    pub fn encode_read(
        name: &str,
        width: RegisterWidth,
        core: Option<u16>,
        writer: &mut Writer,
    ) -> Result<()> {
        writer.u16_le(width.wire_type());

        // The length field counts the NUL and is padded to even, matching the
        // official `streamRegisterParams` encoder. A register name beyond
        // ~65 KB (reachable through the unbounded `read_register` argument)
        // cannot be represented and is rejected instead of wrapping.
        let unpadded = name.len() + 1;
        let padded = unpadded + (unpadded % 2);
        let encoded_length = u16::try_from(padded).map_err(|_| {
            Error::InvalidArgument(format!(
                "register name longer than 65535 bytes ({} bytes) is not supported",
                name.len()
            ))
        })?;
        writer.u16_le(TAG_NM);
        writer.u16_le(encoded_length);
        writer.bytes(name.as_bytes());
        writer.u8(0);
        if padded > unpadded {
            writer.u8(0);
        }

        if let Some(core) = core {
            writer.u16_le(TAG_CO);
            writer.u16_le(core);
        }

        writer.u16_le(TAG_XX);
        Ok(())
    }

    /// Decode a register object response.
    ///
    /// The width type must be one of the `T32_REGTYPE_R32..R512` codes. Tags
    /// may appear in any order; `ID`/`CO` are skipped by their known widths,
    /// `NM` supplies the name when present (which must be NUL-terminated and
    /// UTF-8), and `LA` supplies the value. A missing value, an unknown tag,
    /// or truncated input is reported as `Error::InvalidArgument`; a missing
    /// `XX` marker at the end of the buffer is accepted for older TRACE32
    /// versions.
    pub fn decode(reader: &mut Reader<'_>) -> Result<Self> {
        let width_code = read_u16(reader)?;
        let width = RegisterWidth::from_wire_type(width_code).ok_or_else(|| {
            Error::InvalidArgument(format!(
                "unsupported register width type {width_code}: expected 2 (R32) through 6 (R512)"
            ))
        })?;

        let mut name = None;
        let mut value = None;
        let mut core = None;

        loop {
            // Older TRACE32 versions omit the "XX" end marker; stopping at
            // end of input is safe because every preceding tag was consumed
            // in full.
            if reader.remaining() == 0 {
                break;
            }

            let tag = read_u16(reader)?;
            match tag {
                TAG_XX => break,
                TAG_ID => {
                    read_u32(reader)?;
                }
                TAG_NM => {
                    let length = usize::from(read_u16(reader)?);
                    let data = read_bytes(reader, length)?;
                    let terminator = data.iter().position(|byte| *byte == 0).ok_or_else(|| {
                        Error::InvalidArgument("register name tag is not NUL-terminated".to_owned())
                    })?;
                    name = Some(
                        std::str::from_utf8(&data[..terminator])
                            .map_err(|_| {
                                Error::InvalidArgument(
                                    "register name is not valid UTF-8".to_owned(),
                                )
                            })?
                            .to_owned(),
                    );
                }
                TAG_CO => {
                    core = Some(read_u16(reader)?);
                }
                TAG_VALUE => {
                    value = Some(read_bytes(reader, width.byte_len())?.to_vec());
                }
                other => {
                    return Err(Error::InvalidArgument(format!(
                        "unknown register tag 0x{other:04x}"
                    )));
                }
            }
        }

        let bytes = value.ok_or_else(|| {
            Error::InvalidArgument("register response has no value tag".to_owned())
        })?;
        Ok(Self {
            name,
            width,
            bytes,
            core,
        })
    }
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

fn read_bytes<'a>(reader: &mut Reader<'a>, length: usize) -> Result<&'a [u8]> {
    reader.bytes(length).map_err(cursor_error)
}
