// SPDX-License-Identifier: Apache-2.0

//! RCL request and response envelopes.
//!
//! A request carries a command byte (`RAPI_CMD_*`), an option/sub-command byte
//! (`RAPI_DSCMD_*`), a one-byte message id, and a command-specific payload.
//! The official C API uses three wire forms:
//!
//! * [`RequestFormat::Compact`] — `[len:u8][command][option][id][payload...]`,
//!   where `len = 2 + payload.len()` counts command, option, and payload but
//!   neither the length byte nor the message id. This is the normal form for
//!   small requests.
//! * [`RequestFormat::CompactLen`] — the same layout with a caller-supplied
//!   length byte. Object subcommands and `T32_WriteMemory` use their own
//!   length conventions (a fixed `10` for memory writes, the whole message
//!   size for object writes, a fixed `2` for symbol queries), so the generic
//!   `2 + payload.len()` value would be wrong.
//! * [`RequestFormat::Long16`] — `[0x00][command][option][id][len:u16 LE]
//!   [payload...]`, where `len = 4 + payload.len()` counts command, option,
//!   id, and the `u16` length itself. Used by `T32_Cmd`-style commands when
//!   the compact length does not fit in one byte.
//! * [`RequestFormat::Raw`] — `[0x00][command][option][id][payload...]` with
//!   no generic length field. Used by commands whose payload carries its own
//!   framing, such as `T32_WriteMemoryEx`; the TCP frame length is the
//!   boundary.
//!
//! Every form is padded with a single zero byte when its total length is odd;
//! padding is never included in a length field. A response is
//! `[status:u8][id:u8][payload...]`, with its end given by the TCP frame. The
//! status `0xfe` is a keepalive and is decoded as an ordinary response so the
//! transport can discard it by status.

use thiserror::Error;

use super::cursor::{CursorError, Reader, Writer};

/// Wire form of a request envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestFormat {
    /// `[len:u8][command][option][id][payload...]` with `len = 2 + payload.len()`.
    Compact,
    /// `[len:u8][command][option][id][payload...]` with a caller-supplied
    /// length byte, for subcommands with their own length convention.
    CompactLen(u8),
    /// `[0x00][command][option][id][len:u16 LE][payload...]`.
    Long16,
    /// `[0x00][command][option][id][payload...]`, no generic length field.
    Raw,
}

/// An RCL request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// Command byte (`RAPI_CMD_*`).
    pub command: u8,
    /// Option/sub-command byte (`RAPI_DSCMD_*`).
    pub option: u8,
    /// One-byte message id, matched against the response id.
    pub id: u8,
    /// Command-specific payload, little-endian where applicable.
    pub payload: Vec<u8>,
}

impl Request {
    /// Encodes the request in the requested wire form.
    ///
    /// Returns [`PacketError::CompactTooLong`] when `2 + payload.len()` does
    /// not fit in the compact `u8` length, and [`PacketError::Long16TooLong`]
    /// when `4 + payload.len()` does not fit in the long16 `u16` length.
    pub fn encode(&self, format: RequestFormat) -> Result<Vec<u8>, PacketError> {
        let mut writer = Writer::new();
        match format {
            RequestFormat::Compact => {
                let total = self.payload.len().checked_add(2);
                let length = match total {
                    Some(total) => {
                        u8::try_from(total).map_err(|_| PacketError::CompactTooLong {
                            length: self.payload.len().saturating_add(2),
                        })?
                    }
                    // Unreachable: `payload.len()` would have to be near
                    // `usize::MAX`. Report the saturated length.
                    None => {
                        return Err(PacketError::CompactTooLong {
                            length: self.payload.len().saturating_add(2),
                        });
                    }
                };
                writer.u8(length);
                writer.u8(self.command);
                writer.u8(self.option);
                writer.u8(self.id);
            }
            RequestFormat::CompactLen(length) => {
                writer.u8(length);
                writer.u8(self.command);
                writer.u8(self.option);
                writer.u8(self.id);
            }
            RequestFormat::Long16 => {
                let total = self.payload.len().checked_add(4);
                let length = match total {
                    Some(total) => {
                        u16::try_from(total).map_err(|_| PacketError::Long16TooLong {
                            length: self.payload.len().saturating_add(4),
                        })?
                    }
                    // Unreachable: `payload.len()` would have to be near
                    // `usize::MAX`. Report the saturated length.
                    None => {
                        return Err(PacketError::Long16TooLong {
                            length: self.payload.len().saturating_add(4),
                        });
                    }
                };
                writer.u8(0);
                writer.u8(self.command);
                writer.u8(self.option);
                writer.u8(self.id);
                writer.u16_le(length);
            }
            RequestFormat::Raw => {
                writer.u8(0);
                writer.u8(self.command);
                writer.u8(self.option);
                writer.u8(self.id);
            }
        }
        writer.bytes(&self.payload);
        writer.pad_even();
        Ok(writer.into_inner())
    }
}

/// An RCL response.
///
/// The response has no length field of its own: the payload extends to the end
/// of the containing TCP frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// Status byte: `0` on success, an error code otherwise, `0xfe` for a
    /// keepalive.
    pub status: u8,
    /// Message id of the request this response answers.
    pub id: u8,
    /// Response payload; its layout is command-specific.
    pub payload: Vec<u8>,
}

impl Response {
    /// Decodes an RCL response from the bytes after the TCP frame header.
    ///
    /// `data` must start with `status` and `id`. At least two bytes are
    /// required; anything shorter is [`PacketError::Truncated`]. A keepalive
    /// (`status == 0xfe`) is returned like any other response; dropping it is
    /// the transport's responsibility.
    pub fn decode(data: &[u8]) -> Result<Response, PacketError> {
        let mut reader = Reader::new(data);
        // Status and id form one two-byte prefix; report the whole prefix as
        // the requirement rather than whichever field happened to be read.
        let prefix = reader.bytes(2).map_err(packet_truncated)?;
        let payload = reader.rest().to_vec();
        Ok(Response {
            status: prefix[0],
            id: prefix[1],
            payload,
        })
    }
}

/// A packet-layer failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum PacketError {
    /// The response was shorter than the two-byte status/id prefix.
    #[error("truncated packet: needed {needed} bytes, only {available} available")]
    Truncated {
        /// Number of bytes the decode required.
        needed: usize,
        /// Number of bytes supplied.
        available: usize,
    },
    /// The compact envelope length does not fit in its `u8` field.
    #[error("compact request length {length} exceeds the 8-bit length field")]
    CompactTooLong {
        /// The computed `2 + payload.len()` length.
        length: usize,
    },
    /// The long16 envelope length does not fit in its `u16` field.
    #[error("long16 request length {length} exceeds the 16-bit length field")]
    Long16TooLong {
        /// The computed `4 + payload.len()` length.
        length: usize,
    },
}

/// Converts a cursor truncation into the matching packet error.
fn packet_truncated(error: CursorError) -> PacketError {
    match error {
        CursorError::Truncated { needed, available } => {
            PacketError::Truncated { needed, available }
        }
    }
}
