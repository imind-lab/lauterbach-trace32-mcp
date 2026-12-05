// SPDX-License-Identifier: Apache-2.0

//! Wire-level codecs for the TRACE32 Remote API.
//!
//! The module is deliberately layered and state-free apart from the byte
//! stream buffer:
//!
//! * [`cursor`] provides bounds-checked byte readers and little-endian writers;
//! * [`frame`] implements the TCP framing (`payload_len`, `message_type`,
//!   8-byte alignment) used after the version handshake;
//! * [`packet`] implements the RCL request envelopes (compact, long16, raw)
//!   and the response layout;
//! * [`udp`] implements the NETASSIST handshake packets, numbered fragments,
//!   reassembly, and the unverified response prefix.
//!
//! Nothing in this module allocates based on an untrusted length before that
//! length has been validated against the protocol limit, and no read panics on
//! truncated or malformed input.

pub mod cursor;
pub mod frame;
pub mod packet;
pub mod udp;

pub use cursor::{CursorError, Reader, Writer};
pub use frame::{FRAME_HEADER, Frame, FrameBody, FrameDecoder, FrameError, MAX_FRAME_BODY};
pub use packet::{PacketError, Request, RequestFormat, Response};
