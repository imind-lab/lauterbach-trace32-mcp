// SPDX-License-Identifier: Apache-2.0

//! Breakpoint object codec (`docs/protocol-spec.md` §5.3).
//!
//! A breakpoint block is a tag stream laid out as
//!
//! ```text
//! "hh" + offset:u16 | "AD" + address block | "SZ" + size:u64 |
//! "TY" + type:u32 | "IM" + impl:u32 | "CA" + action:u32 |
//! "EN" + enable:u16 | ["CO" + core:u32] | "XX"
//! ```
//!
//! `hh` carries the block length including the final `XX` (the official
//! `streamBreakpointParams` computes `index - startindex` after writing
//! `XX`), which lets a decoder skip tags it does not understand. This
//! decoder reads the tags sequentially instead and rejects unknown tags
//! rather than guessing their value width. The block is what
//! `T32_WriteBreakpointObj` appends after
//! its six-byte `msgsize/cmd/sub/msgid/set/00` prefix; [`Breakpoint::encode`]
//! writes only the block.
//!
//! The display text is frozen by `docs/tool-spec.md`: the `action` field is
//! always rendered as `NONE`, `size`/`core` render `None` when absent, and
//! `enabled` is rendered with Rust's `True`/`False` spelling.

use std::fmt;

use crate::error::{Error, Result};
use crate::model::Address;
use crate::wire::{CursorError, Reader, Writer};

// Tag values are the little-endian `u16` readings of the two wire bytes,
// which spell the tag names in wire order.
const TAG_HH: u16 = u16::from_le_bytes(*b"hh");
const TAG_AD: u16 = u16::from_le_bytes(*b"AD");
const TAG_SZ: u16 = u16::from_le_bytes(*b"SZ");
const TAG_TY: u16 = u16::from_le_bytes(*b"TY");
const TAG_IM: u16 = u16::from_le_bytes(*b"IM");
const TAG_CA: u16 = u16::from_le_bytes(*b"CA");
const TAG_EN: u16 = u16::from_le_bytes(*b"EN");
const TAG_CO: u16 = u16::from_le_bytes(*b"CO");
const TAG_XX: u16 = u16::from_le_bytes(*b"XX");

/// Breakpoint type (`T32_BP_TYPE_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BreakpointKind {
    /// Program/execution breakpoint (`0x01`).
    Program,
    /// Read-access breakpoint (`0x02`).
    Read,
    /// Write-access breakpoint (`0x04`).
    Write,
    /// Read/write-access breakpoint (`0x06`).
    ReadWrite,
}

impl BreakpointKind {
    /// Parse the tool-facing spelling.
    ///
    /// The value is trimmed and compared ASCII-case-insensitively against
    /// `PROGRAM`, `READ`, `WRITE`, and `RW`. Any other value reports the
    /// frozen argument error `invalid breakpoint type '<value>' (expected
    /// PROGRAM, READ, WRITE or RW)` with the original text preserved.
    pub fn parse(value: &str) -> Result<Self> {
        let trimmed = value.trim();
        if trimmed.eq_ignore_ascii_case("PROGRAM") {
            Ok(BreakpointKind::Program)
        } else if trimmed.eq_ignore_ascii_case("READ") {
            Ok(BreakpointKind::Read)
        } else if trimmed.eq_ignore_ascii_case("WRITE") {
            Ok(BreakpointKind::Write)
        } else if trimmed.eq_ignore_ascii_case("RW") {
            Ok(BreakpointKind::ReadWrite)
        } else {
            Err(Error::InvalidArgument(format!(
                "invalid breakpoint type '{value}' (expected PROGRAM, READ, WRITE or RW)"
            )))
        }
    }

    /// The `T32_BP_TYPE_*` code written in the `TY` tag.
    fn wire(self) -> u32 {
        match self {
            BreakpointKind::Program => 0x01,
            BreakpointKind::Read => 0x02,
            BreakpointKind::Write => 0x04,
            BreakpointKind::ReadWrite => 0x06,
        }
    }

    /// Map a `TY` code, rejecting values outside the defined constants.
    fn from_wire(code: u32) -> Option<Self> {
        match code {
            0x01 => Some(BreakpointKind::Program),
            0x02 => Some(BreakpointKind::Read),
            0x04 => Some(BreakpointKind::Write),
            0x06 => Some(BreakpointKind::ReadWrite),
            _ => None,
        }
    }
}

impl fmt::Display for BreakpointKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            BreakpointKind::Program => "PROGRAM",
            BreakpointKind::Read => "READ",
            BreakpointKind::Write => "WRITE",
            BreakpointKind::ReadWrite => "RW",
        })
    }
}

/// Breakpoint implementation (`T32_BP_IMPL_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BreakpointImpl {
    /// Automatic selection (`0x00`).
    Auto,
    /// Software breakpoint (`0x01`).
    Soft,
    /// On-chip breakpoint (`0x02`).
    OnChip,
    /// External hardware breakpoint (`0x04`).
    Hard,
    /// Marker (`0x08`).
    Mark,
}

impl BreakpointImpl {
    /// Parse the tool-facing spelling.
    ///
    /// The value is trimmed and compared ASCII-case-insensitively against
    /// `AUTO`, `SOFT`, `ONCHIP`, `HARD`, and `MARK`. Any other value reports
    /// the frozen argument error `invalid breakpoint implementation '<value>'
    /// (expected AUTO, SOFT, ONCHIP, HARD or MARK)` with the original text
    /// preserved.
    pub fn parse(value: &str) -> Result<Self> {
        let trimmed = value.trim();
        if trimmed.eq_ignore_ascii_case("AUTO") {
            Ok(BreakpointImpl::Auto)
        } else if trimmed.eq_ignore_ascii_case("SOFT") {
            Ok(BreakpointImpl::Soft)
        } else if trimmed.eq_ignore_ascii_case("ONCHIP") {
            Ok(BreakpointImpl::OnChip)
        } else if trimmed.eq_ignore_ascii_case("HARD") {
            Ok(BreakpointImpl::Hard)
        } else if trimmed.eq_ignore_ascii_case("MARK") {
            Ok(BreakpointImpl::Mark)
        } else {
            Err(Error::InvalidArgument(format!(
                "invalid breakpoint implementation '{value}' (expected AUTO, SOFT, ONCHIP, HARD or MARK)"
            )))
        }
    }

    /// The `T32_BP_IMPL_*` code written in the `IM` tag.
    fn wire(self) -> u32 {
        match self {
            BreakpointImpl::Auto => 0x00,
            BreakpointImpl::Soft => 0x01,
            BreakpointImpl::OnChip => 0x02,
            BreakpointImpl::Hard => 0x04,
            BreakpointImpl::Mark => 0x08,
        }
    }

    /// Map an `IM` code, rejecting values outside the defined constants.
    fn from_wire(code: u32) -> Option<Self> {
        match code {
            0x00 => Some(BreakpointImpl::Auto),
            0x01 => Some(BreakpointImpl::Soft),
            0x02 => Some(BreakpointImpl::OnChip),
            0x04 => Some(BreakpointImpl::Hard),
            0x08 => Some(BreakpointImpl::Mark),
            _ => None,
        }
    }
}

impl fmt::Display for BreakpointImpl {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            BreakpointImpl::Auto => "AUTO",
            BreakpointImpl::Soft => "SOFT",
            BreakpointImpl::OnChip => "ONCHIP",
            BreakpointImpl::Hard => "HARD",
            BreakpointImpl::Mark => "MARK",
        })
    }
}

/// A decoded breakpoint object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Breakpoint {
    /// Breakpoint address.
    pub address: Address,
    /// Breakpoint type.
    pub kind: BreakpointKind,
    /// Breakpoint implementation.
    pub imp: BreakpointImpl,
    /// Optional size in bytes; the wire always carries the `SZ` tag, with
    /// zero standing in for an absent size.
    pub size: Option<u64>,
    /// Action code (`T32_BP_ACTION_*`).
    pub action: u32,
    /// Whether the breakpoint is enabled.
    pub enabled: bool,
    /// Optional target core id.
    pub core: Option<u32>,
}

impl Breakpoint {
    /// Encode the breakpoint block (without the RCL message prefix).
    ///
    /// The `hh` placeholder is patched with the block length including the
    /// final `XX` tag, matching the official `streamBreakpointParams` encoder
    /// (which computes `index - startindex` after writing `XX`). `SZ` is
    /// always written; an absent `size` is encoded as zero. The optional `CO`
    /// tag is emitted only when `core` is present.
    pub fn encode(&self, writer: &mut Writer) -> Result<()> {
        // Build the block in a scratch writer so the `hh` offset can be
        // patched once the final length is known. A writer that already holds
        // bytes keeps them; the offset stays relative to the block start.
        let mut block = Writer::new();
        block.u16_le(TAG_HH);
        block.u16_le(0); // patched below

        block.u16_le(TAG_AD);
        self.address.encode(0, &mut block)?;

        block.u16_le(TAG_SZ);
        block.u64_le(self.size.unwrap_or(0));

        block.u16_le(TAG_TY);
        block.u32_le(self.kind.wire());

        block.u16_le(TAG_IM);
        block.u32_le(self.imp.wire());

        block.u16_le(TAG_CA);
        block.u32_le(self.action);

        block.u16_le(TAG_EN);
        block.u16_le(if self.enabled { 1 } else { 0 });

        if let Some(core) = self.core {
            block.u16_le(TAG_CO);
            block.u32_le(core);
        }

        block.u16_le(TAG_XX);

        let mut bytes = block.into_inner();
        // The value is the block length including the closing "XX" tag,
        // i.e. the official `index - startindex` computed after `XX`. The
        // whole object is bounded by the u16 length field, so an oversized
        // block (only reachable through a pathological access class) is
        // rejected rather than wrapped.
        let length = u16::try_from(bytes.len()).map_err(|_| {
            Error::InvalidArgument(format!(
                "breakpoint block too large to encode ({} bytes)",
                bytes.len()
            ))
        })?;
        bytes[2..4].copy_from_slice(&length.to_le_bytes());
        writer.bytes(&bytes);
        Ok(())
    }

    /// Decode a breakpoint block.
    ///
    /// `hh` is skipped, `AD` supplies the address, `SZ` the size, `TY` and
    /// `IM` the type and implementation, `CA` the action, `EN` the enabled
    /// flag, and `CO` the core. Unknown tags and unknown `TY`/`IM` codes are
    /// reported as `Error::InvalidArgument`; a missing `XX` at the end of the
    /// buffer is accepted for older TRACE32 versions.
    pub fn decode(reader: &mut Reader<'_>) -> Result<Self> {
        let mut address = None;
        let mut kind = None;
        let mut imp = None;
        let mut size = None;
        let mut action = 0;
        let mut enabled = true;
        let mut core = None;

        loop {
            // Older TRACE32 versions omit the "XX" end marker; stop cleanly
            // at end of input instead of failing.
            if reader.remaining() == 0 {
                break;
            }
            let tag = read_u16(reader)?;
            match tag {
                TAG_XX => break,
                TAG_HH => {
                    read_u16(reader)?;
                }
                TAG_AD => address = Some(Address::decode(reader)?),
                TAG_SZ => size = Some(read_u64(reader)?),
                TAG_TY => {
                    let code = read_u32(reader)?;
                    kind = Some(BreakpointKind::from_wire(code).ok_or_else(|| {
                        Error::InvalidArgument(format!(
                            "unsupported breakpoint type {code}: expected 1 (PROGRAM), 2 (READ), 4 (WRITE), or 6 (RW)"
                        ))
                    })?);
                }
                TAG_IM => {
                    let code = read_u32(reader)?;
                    imp = Some(BreakpointImpl::from_wire(code).ok_or_else(|| {
                        Error::InvalidArgument(format!(
                            "unsupported breakpoint implementation {code}: expected 0 (AUTO), 1 (SOFT), 2 (ONCHIP), 4 (HARD), or 8 (MARK)"
                        ))
                    })?);
                }
                TAG_CA => action = read_u32(reader)?,
                TAG_EN => enabled = read_u16(reader)? != 0,
                TAG_CO => core = Some(read_u32(reader)?),
                other => {
                    return Err(Error::InvalidArgument(format!(
                        "unknown breakpoint tag 0x{other:04x}"
                    )));
                }
            }
        }

        Ok(Self {
            address: address.ok_or_else(|| {
                Error::InvalidArgument("breakpoint block has no address tag".to_owned())
            })?,
            kind: kind.ok_or_else(|| {
                Error::InvalidArgument("breakpoint block has no type tag".to_owned())
            })?,
            imp: imp.ok_or_else(|| {
                Error::InvalidArgument("breakpoint block has no implementation tag".to_owned())
            })?,
            size,
            action,
            enabled,
            core,
        })
    }

    /// Render the frozen one-line display text.
    ///
    /// The format is `address: <addr>, size: <size|None>, type_: <TYPE>,
    /// impl: <IMPL>, action: NONE, core: <core|None>, enabled: <True|False>`.
    /// The action is always rendered as `NONE`; that spelling is part of the
    /// frozen `set_breakpoint` / `list_breakpoints` result text.
    pub fn display(&self) -> String {
        let size = match self.size {
            Some(size) => size.to_string(),
            None => "None".to_owned(),
        };
        let core = match self.core {
            Some(core) => core.to_string(),
            None => "None".to_owned(),
        };
        let enabled = if self.enabled { "True" } else { "False" };
        format!(
            "address: {}, size: {size}, type_: {}, impl: {}, action: NONE, core: {core}, enabled: {enabled}",
            self.address.display(),
            self.kind,
            self.imp
        )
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

fn read_u64(reader: &mut Reader<'_>) -> Result<u64> {
    reader.u64_le().map_err(cursor_error)
}
