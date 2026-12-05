// SPDX-License-Identifier: Apache-2.0

//! TCP framing for the Remote API.
//!
//! After the client/server information handshake, every TCP frame is:
//!
//! ```text
//! +----------------+----------------+------------------+
//! | payload_len:u32| message_type:u32| payload ...      |
//! +----------------+----------------+------------------+
//!        offset 0       offset 4         offset 8
//! ```
//!
//! Both header fields are little-endian. `payload_len` does not include the
//! 8-byte header or the alignment padding; the next frame starts at
//! `align8(8 + payload_len)`. A payload may be empty. The maximum payload is
//! [`MAX_FRAME_BODY`] (`0x4100 - 8`), because `TCP2_MAX_BLOCK_SZ = 0x4100`
//! bounds payload plus header.
//!
//! [`FrameDecoder`] consumes a byte stream: callers [`push`](FrameDecoder::push)
//! every received chunk and drain complete frames with [`next`](FrameDecoder::next).
//! While a frame is arriving the decoder reports:
//!
//! * `Ok(None)` — fewer than [`FRAME_HEADER`] bytes are buffered (and the
//!   readable length prefix is legal), so the frame cannot be decoded yet;
//! * `Err(FrameError::Truncated { .. })` — a full header has been read and
//!   declares a frame larger than the buffered bytes; nothing is consumed, so
//!   the caller can push more and retry;
//! * `Err(FrameError::BodyTooLarge { .. })` — the declared body length exceeds
//!   the protocol maximum. The length cannot be trusted to locate the next
//!   frame, so this is a connection-level error; no memory is allocated;
//! * `Err(FrameError::InvalidType { .. })` — the message type is below `1`,
//!   which the official receiver rejects as a protocol error. Types `>= 1`
//!   other than the three RCL types are delivered as [`FrameBody::Other`] so
//!   callers can decide (the TCP transport treats them as fatal after the
//!   handshake).

use thiserror::Error;

use super::cursor::{CursorError, Reader, Writer};

/// Number of bytes in a frame header (`payload_len` plus `message_type`).
pub const FRAME_HEADER: usize = 8;

/// Maximum legal frame body length.
///
/// `TCP2_MAX_BLOCK_SZ` is `0x4100` for payload plus the 8-byte header, so the
/// largest body that fits is `0x4100 - 8 = 0x40f8` bytes.
pub const MAX_FRAME_BODY: usize = 0x4100 - 8;

/// Rounds a byte count up to the next multiple of eight.
fn align8(len: usize) -> usize {
    (len + 7) & !7
}

/// The message type carried by a frame header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameBody {
    /// RCL request (`0x0010`).
    Request,
    /// RCL response (`0x0011`).
    Response,
    /// Asynchronous RCL notification (`0x0012`).
    Notify,
    /// Any other type `>= 1`, preserved verbatim (for example the
    /// `0x0001`/`0x0002` handshake frames). Type `0` is rejected by the
    /// decoder with [`FrameError::InvalidType`].
    Other(u32),
}

impl FrameBody {
    /// Returns the wire value for this body type.
    fn wire_type(self) -> u32 {
        match self {
            Self::Request => 0x0010,
            Self::Response => 0x0011,
            Self::Notify => 0x0012,
            Self::Other(value) => value,
        }
    }

    /// Maps a wire type to a `FrameBody`.
    fn from_wire(value: u32) -> Self {
        match value {
            0x0010 => Self::Request,
            0x0011 => Self::Response,
            0x0012 => Self::Notify,
            other => Self::Other(other),
        }
    }
}

/// A decoded TCP frame: its message type and the exact body bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// Frame message type.
    pub body: FrameBody,
    /// Body bytes, excluding header and alignment padding.
    pub data: Vec<u8>,
}

impl Frame {
    /// Encodes the frame for the wire, zero-filling the alignment padding.
    ///
    /// Returns [`FrameError::BodyTooLarge`] when the body exceeds
    /// [`MAX_FRAME_BODY`].
    pub fn encode(&self) -> Result<Vec<u8>, FrameError> {
        if self.data.len() > MAX_FRAME_BODY {
            return Err(FrameError::BodyTooLarge {
                length: self.data.len(),
                max: MAX_FRAME_BODY,
            });
        }

        let wire_len = align8(FRAME_HEADER + self.data.len());
        let mut writer = Writer::new();
        writer.u32_le(self.data.len() as u32);
        writer.u32_le(self.body.wire_type());
        writer.bytes(&self.data);
        while writer.len() < wire_len {
            writer.u8(0);
        }
        Ok(writer.into_inner())
    }
}

/// A frame-layer failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum FrameError {
    /// The header declared a frame that is not fully buffered yet.
    #[error("truncated frame: needed {needed} bytes, only {available} available")]
    Truncated {
        /// Aligned wire length required for the frame.
        needed: usize,
        /// Bytes currently buffered.
        available: usize,
    },
    /// The header declared a body longer than the protocol maximum.
    #[error("frame body length {length} exceeds the maximum of {max} bytes")]
    BodyTooLarge {
        /// Declared body length from the frame header.
        length: usize,
        /// Protocol maximum, [`MAX_FRAME_BODY`].
        max: usize,
    },
    /// The header declared a message type below the legal minimum.
    #[error("invalid frame message type {value}")]
    InvalidType {
        /// Declared message type from the frame header.
        value: u32,
    },
}

/// Converts a cursor truncation into the matching frame error.
fn frame_truncated(error: CursorError) -> FrameError {
    match error {
        CursorError::Truncated { needed, available } => FrameError::Truncated { needed, available },
    }
}

/// Incremental decoder for a stream of TCP frames.
///
/// Received chunks are accumulated with [`push`](Self::push); complete frames
/// are removed one at a time with [`next`](Self::next). The decoder never
/// assumes that one read equals one frame, so sticky (multiple frames in one
/// chunk) and fragmented (one frame across several chunks) input are handled
/// identically.
#[derive(Debug, Default)]
pub struct FrameDecoder {
    buffer: Vec<u8>,
}

impl FrameDecoder {
    /// Creates an empty decoder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends bytes received from the transport.
    pub fn push(&mut self, chunk: &[u8]) {
        self.buffer.extend_from_slice(chunk);
    }

    /// Returns the number of buffered bytes not yet delivered as a frame.
    pub fn buffered(&self) -> usize {
        self.buffer.len()
    }

    /// Returns the next complete frame, if one is buffered.
    ///
    /// See the module documentation for the meaning of `Ok(None)` and
    /// `Err(Truncated)` while a frame is still arriving. On `Ok(Some(..))`
    /// the frame and its padding are removed from the buffer; on every error
    /// the buffer is left untouched.
    // The method name is part of the frozen wire-layer interface; this type
    // is not an iterator, it pulls frames from a byte stream on demand.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Option<Frame>, FrameError> {
        if self.buffer.len() < 4 {
            // The length field itself is not readable yet.
            return Ok(None);
        }

        let mut reader = Reader::new(&self.buffer);
        let payload_len = reader.u32_le().map_err(frame_truncated)?;

        if payload_len > MAX_FRAME_BODY as u32 {
            // Do not allocate or skip: the next frame boundary is unknown.
            return Err(FrameError::BodyTooLarge {
                length: payload_len as usize,
                max: MAX_FRAME_BODY,
            });
        }
        let payload_len = payload_len as usize;

        if self.buffer.len() < FRAME_HEADER {
            // Length is known but the message type has not arrived yet.
            return Ok(None);
        }
        let message_type = reader.u32_le().map_err(frame_truncated)?;
        if message_type < 1 {
            // The official receiver treats type < 1 as a protocol error; the
            // next frame boundary is untrustworthy, so surface it as fatal.
            return Err(FrameError::InvalidType {
                value: message_type,
            });
        }

        // The next frame starts after the alignment padding, so wait for the
        // whole aligned block before delivering the body.
        let wire_len = align8(FRAME_HEADER + payload_len);
        if self.buffer.len() < wire_len {
            return Err(FrameError::Truncated {
                needed: wire_len,
                available: self.buffer.len(),
            });
        }

        let data = self.buffer[FRAME_HEADER..FRAME_HEADER + payload_len].to_vec();
        self.buffer.drain(..wire_len);
        Ok(Some(Frame {
            body: FrameBody::from_wire(message_type),
            data,
        }))
    }
}
