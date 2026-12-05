// SPDX-License-Identifier: Apache-2.0

//! Bounds-checked byte cursors.
//!
//! `Reader` is the single entry point for decoding protocol bytes: every read
//! verifies that enough input remains and otherwise returns
//! [`CursorError::Truncated`] with the number of bytes required and the number
//! actually available. A failed read never advances the cursor, so a caller
//! can wait for more bytes and retry.
//!
//! `Writer` mirrors the same conventions for encoding: multi-byte integers are
//! little-endian (the Remote API converts host order to wire order with
//! `SETWORDVAR`/`SETLONGVAR`/`SETQUADVAR` before sending) and `pad_even`
//! appends the single zero byte required by the RCL envelope alignment.

use thiserror::Error;

/// A bounds-checked read failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum CursorError {
    /// The cursor did not hold as many bytes as the read required.
    #[error("truncated input: needed {needed} bytes, only {available} available")]
    Truncated {
        /// Number of bytes the read required.
        needed: usize,
        /// Number of bytes remaining when the read was attempted.
        available: usize,
    },
}

/// A read cursor over a borrowed byte slice.
///
/// The cursor advances only on successful reads; a `Truncated` error leaves
/// the position unchanged.
#[derive(Debug, Clone)]
pub struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    /// Creates a cursor positioned at the start of `data`.
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    /// Returns the number of bytes that have not been read yet.
    pub fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }

    /// Reads one byte.
    pub fn u8(&mut self) -> Result<u8, CursorError> {
        Ok(self.bytes(1)?[0])
    }

    /// Reads a little-endian `u16`.
    pub fn u16_le(&mut self) -> Result<u16, CursorError> {
        let bytes = self.bytes(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    /// Reads a little-endian `u32`.
    pub fn u32_le(&mut self) -> Result<u32, CursorError> {
        let bytes = self.bytes(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    /// Reads a little-endian `u64`.
    pub fn u64_le(&mut self) -> Result<u64, CursorError> {
        let bytes = self.bytes(8)?;
        Ok(u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    /// Reads exactly `n` bytes.
    ///
    /// A zero-length read always succeeds and consumes nothing; a read longer
    /// than the remaining input fails without consuming anything, including
    /// when `n` is absurdly large.
    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8], CursorError> {
        let available = self.remaining();
        if n > available {
            return Err(CursorError::Truncated {
                needed: n,
                available,
            });
        }
        let start = self.pos;
        self.pos += n;
        Ok(&self.data[start..self.pos])
    }

    /// Returns every remaining byte and consumes them all.
    pub fn rest(&mut self) -> &'a [u8] {
        let rest = &self.data[self.pos..];
        self.pos = self.data.len();
        rest
    }
}

/// A byte buffer writer with little-endian integer helpers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    /// Creates an empty writer.
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends one byte.
    pub fn u8(&mut self, value: u8) {
        self.buf.push(value);
    }

    /// Appends a little-endian `u16`.
    pub fn u16_le(&mut self, value: u16) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    /// Appends a little-endian `u32`.
    pub fn u32_le(&mut self, value: u32) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    /// Appends a little-endian `u64`.
    pub fn u64_le(&mut self, value: u64) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    /// Appends a slice verbatim.
    pub fn bytes(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// Appends one zero byte when the current length is odd.
    ///
    /// The RCL envelope uses 16-bit alignment, so this makes an odd-length
    /// message even. Calling it on an even-length buffer is a no-op.
    pub fn pad_even(&mut self) {
        if self.buf.len() % 2 == 1 {
            self.buf.push(0);
        }
    }

    /// Returns the number of bytes written so far.
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    /// Returns `true` when nothing has been written.
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// Consumes the writer and returns the accumulated bytes.
    pub fn into_inner(self) -> Vec<u8> {
        self.buf
    }
}
