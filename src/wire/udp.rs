// SPDX-License-Identifier: Apache-2.0

//! UDP NETASSIST datagrams for the Remote API.
//!
//! TRACE32's NETASSIST driver exchanges fixed handshake packets and then
//! carries RCL messages in numbered fragments. Every UDP datagram starts with
//! a four-byte transport header:
//!
//! ```text
//! +---------+--------+---------+------------------+
//! | type:u8 | flags  | seq:u16 | payload ...      |
//! +---------+--------+---------+------------------+
//!   offset 0  offset 1 offset 2   offset 4
//! ```
//!
//! `flags == 0` marks the last fragment of a message; any non-zero value means
//! more fragments follow. `seq` is a per-direction counter that starts from
//! the value carried by the connect/sync handshake and wraps at 16 bits.
//!
//! The official C API keeps five zero bytes in front of every outgoing UDP
//! message and expects three adaptation bytes in front of every incoming RCL
//! response. The TCP adapter strips both. The incoming three-byte prefix is
//! listed as unverified in `docs/protocol-spec.md` §4.2/§4.8, so its handling
//! is isolated in [`split_response`].
//!
//! Nothing here touches a socket; the transport in [`crate::rcl`] owns the
//! I/O and drives these codecs.

use thiserror::Error;

/// Length of the UDP transport header preceding every fragment payload.
pub const UDP_HEADER_LEN: usize = 4;

/// Default `PACKLEN`: the largest UDP datagram sent or accepted.
pub const DEFAULT_PACKLEN: usize = 1024;

/// Hard upper bound on a UDP datagram (`PCKLEN_MAX` in the official driver).
pub const MAX_PACKLEN: usize = 0x4000;

/// Maximum size of one reassembled message (`LINE_MSIZE`).
pub const MAX_MESSAGE_LEN: usize = 16384 + 256;

/// Zero bytes the official client keeps in front of every outgoing message.
pub const CLIENT_MESSAGE_PREFIX: usize = 5;

/// Adaptation bytes preceding an incoming RCL response.
///
/// unverified: protocol-spec §4.2/§4.8 — the official receiver reads the RCL
/// response at driver-output offset +3, but the wire origin of those bytes is
/// not documented. Keep this constant and [`split_response`] as the single
/// tuning point for real-hardware integration.
pub const RESPONSE_PREFIX: usize = 3;

/// Connect request (`T32_API_CONNECTREQUEST`).
pub const TYPE_CONNECT_REQUEST: u8 = 0x03;
/// Client-to-server data fragment (`T32_API_TRANSMIT`).
pub const TYPE_TRANSMIT: u8 = 0x11;
/// Server-to-client data fragment (`T32_API_RECEIVE`).
pub const TYPE_RECEIVE: u8 = 0x01;
/// Sync request (`T32_API_SYNCREQUEST`).
pub const TYPE_SYNC_REQUEST: u8 = 0x02;
/// Sync acknowledgement (`T32_API_SYNCACKN`).
pub const TYPE_SYNC_ACK: u8 = 0x12;
/// Connect acknowledgement (`T32_API_SYNCACKN_BACK`).
pub const TYPE_CONNECT_ACK: u8 = 0x13;
/// Sync back (`T32_API_SYNCBACK`).
pub const TYPE_SYNC_BACK: u8 = 0x22;
/// Asynchronous notification (`T32_API_NOTIFICATION`).
pub const TYPE_NOTIFICATION: u8 = 0x06;

/// Protocol magic at offset 8 of every handshake packet.
pub const MAGIC: [u8; 8] = *b"TRACE32\0";

/// Handshake packet sent when a fragment carries `flags == 2`.
///
/// unverified: protocol-spec §4.3/§4.8 — the official source doubts that
/// PowerView ever sends `flags == 2`; the reply is reproduced verbatim.
pub const HANDSHAKE_SEVEN: [u8; 16] = [
    7, 0, 0, 0, 0, 0, 0, 0, b'T', b'R', b'A', b'C', b'E', b'3', b'2', 0,
];

/// A malformed UDP datagram or handshake packet.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum UdpError {
    /// The datagram did not hold as many bytes as the field required.
    #[error("truncated UDP datagram: needed {needed} bytes, only {available} available")]
    Truncated {
        /// Number of bytes the parse required.
        needed: usize,
        /// Number of bytes supplied.
        available: usize,
    },
    /// A handshake packet had the wrong length.
    #[error("unexpected UDP packet length {actual} (expected {expected})")]
    UnexpectedLength {
        /// Required length.
        expected: usize,
        /// Received length.
        actual: usize,
    },
    /// A packet carried an unexpected type byte.
    #[error("unexpected UDP packet type 0x{value:02x}")]
    UnexpectedType {
        /// Type byte read from offset 0.
        value: u8,
    },
    /// The handshake magic did not match `TRACE32\0`.
    #[error("UDP handshake magic mismatch")]
    BadMagic,
    /// The server refused the connection (`0x23` or `0x53`).
    #[error("TRACE32 refused the UDP connection (reply type 0x{value:02x})")]
    Refused {
        /// Type byte of the refusal packet.
        value: u8,
    },
    /// Reassembly would exceed [`MAX_MESSAGE_LEN`].
    #[error("reassembled UDP message exceeds the {max}-byte limit")]
    MessageTooLarge {
        /// Maximum message size.
        max: usize,
    },
    /// A packet length outside the legal range was requested.
    #[error("UDP packet length {length} is outside the legal range {min}..={max}")]
    InvalidPacketLen {
        /// Requested packet length.
        length: usize,
        /// Smallest legal length for this operation.
        min: usize,
        /// Hard upper bound.
        max: usize,
    },
}

/// One parsed UDP datagram.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Datagram<'a> {
    /// Packet type byte at offset 0.
    pub packet_type: u8,
    /// Fragment flags at offset 1; non-zero means more fragments follow.
    pub flags: u8,
    /// Per-direction fragment sequence number.
    pub seq: u16,
    /// Bytes after the four-byte header.
    pub payload: &'a [u8],
}

/// Parses the four-byte UDP transport header.
pub fn parse_datagram(bytes: &[u8]) -> Result<Datagram<'_>, UdpError> {
    if bytes.len() < UDP_HEADER_LEN {
        return Err(UdpError::Truncated {
            needed: UDP_HEADER_LEN,
            available: bytes.len(),
        });
    }
    Ok(Datagram {
        packet_type: bytes[0],
        flags: bytes[1],
        seq: u16::from_le_bytes([bytes[2], bytes[3]]),
        payload: &bytes[UDP_HEADER_LEN..],
    })
}

fn ensure_packet_len(packet_len: usize, min: usize) -> Result<(), UdpError> {
    if (min..=MAX_PACKLEN).contains(&packet_len) {
        Ok(())
    } else {
        Err(UdpError::InvalidPacketLen {
            length: packet_len,
            min,
            max: MAX_PACKLEN,
        })
    }
}

fn handshake_packet(packet_type: u8, seq: u16) -> [u8; 16] {
    let mut packet = [0u8; 16];
    packet[0] = packet_type;
    packet[2..4].copy_from_slice(&seq.to_le_bytes());
    packet[8..16].copy_from_slice(&MAGIC);
    packet
}

/// Encodes a connect request, zero-padded to `packet_len` bytes.
///
/// `transmit_port` is the TRACE32 port the client sends to; `receive_port` is
/// the client's own bound port. `packet_len` must be at least the 16 bytes the
/// fixed fields occupy.
pub fn encode_connect_request(
    transmit_port: u16,
    receive_port: u16,
    seq: u16,
    packet_len: usize,
) -> Result<Vec<u8>, UdpError> {
    ensure_packet_len(packet_len, 16)?;
    let mut packet = vec![0u8; packet_len];
    packet[0] = TYPE_CONNECT_REQUEST;
    packet[1] = 1; // protocol version information
    packet[2..4].copy_from_slice(&seq.to_le_bytes());
    packet[4..6].copy_from_slice(&transmit_port.to_le_bytes());
    packet[6..8].copy_from_slice(&receive_port.to_le_bytes());
    packet[8..16].copy_from_slice(&MAGIC);
    Ok(packet)
}

/// Encodes a 16-byte sync request.
pub fn encode_sync_request(seq: u16) -> [u8; 16] {
    handshake_packet(TYPE_SYNC_REQUEST, seq)
}

/// Encodes a 16-byte sync acknowledgement.
pub fn encode_sync_back(seq: u16) -> [u8; 16] {
    handshake_packet(TYPE_SYNC_BACK, seq)
}

/// A parsed connect acknowledgement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectAck {
    /// First sequence number the server will use for its data fragments.
    pub seq: u16,
    /// Datagram length actually received; becomes the negotiated `PACKLEN`.
    pub packet_len: usize,
}

/// Parses the connect acknowledgement.
///
/// `0x23` (connection refused) and `0x53` (legacy debug-unit reply) are
/// rejected explicitly. Their exact semantics are unverified
/// (protocol-spec §4.1/§4.8) and they are not normal-path replies.
pub fn parse_connect_ack(bytes: &[u8]) -> Result<ConnectAck, UdpError> {
    if bytes.len() < 16 {
        return Err(UdpError::Truncated {
            needed: 16,
            available: bytes.len(),
        });
    }
    if bytes[8..16] != MAGIC {
        return Err(UdpError::BadMagic);
    }
    match bytes[0] {
        TYPE_CONNECT_ACK => Ok(ConnectAck {
            seq: u16::from_le_bytes([bytes[2], bytes[3]]),
            packet_len: bytes.len(),
        }),
        0x23 | 0x53 => Err(UdpError::Refused { value: bytes[0] }),
        value => Err(UdpError::UnexpectedType { value }),
    }
}

/// Parses a sync acknowledgement and returns the server's first data sequence
/// number.
pub fn parse_sync_ack(bytes: &[u8]) -> Result<u16, UdpError> {
    if bytes.len() != 16 {
        return Err(UdpError::UnexpectedLength {
            expected: 16,
            actual: bytes.len(),
        });
    }
    if bytes[0] != TYPE_SYNC_ACK {
        return Err(UdpError::UnexpectedType { value: bytes[0] });
    }
    if bytes[8..16] != MAGIC {
        return Err(UdpError::BadMagic);
    }
    Ok(u16::from_le_bytes([bytes[2], bytes[3]]))
}

/// One outgoing data fragment, before the transport header is prepended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UdpDatagram {
    /// `0` for the last fragment, `1` when more fragments follow.
    pub flags: u8,
    /// Fragment sequence number.
    pub seq: u16,
    /// Fragment bytes (at most `packet_len - 4`).
    pub payload: Vec<u8>,
}

impl UdpDatagram {
    /// Encodes the datagram as `[0x11][flags][seq:u16][payload]`.
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(UDP_HEADER_LEN + self.payload.len());
        bytes.push(TYPE_TRANSMIT);
        bytes.push(self.flags);
        bytes.extend_from_slice(&self.seq.to_le_bytes());
        bytes.extend_from_slice(&self.payload);
        bytes
    }
}

/// Splits `message` into numbered data fragments.
///
/// Each datagram carries at most `packet_len - 4` payload bytes; `packet_len`
/// must be within `5..=`[`MAX_PACKLEN`] so that every fragment holds at least
/// one byte. An empty message still produces one datagram, so the peer
/// observes a complete (empty) message.
pub fn fragment_message(
    message: &[u8],
    packet_len: usize,
    first_seq: u16,
) -> Result<Vec<UdpDatagram>, UdpError> {
    ensure_packet_len(packet_len, UDP_HEADER_LEN + 1)?;
    let chunk = packet_len - UDP_HEADER_LEN;

    if message.is_empty() {
        return Ok(vec![UdpDatagram {
            flags: 0,
            seq: first_seq,
            payload: Vec::new(),
        }]);
    }

    let mut fragments = Vec::with_capacity(message.len().div_ceil(chunk));
    let mut seq = first_seq;
    let mut offset = 0;
    while offset < message.len() {
        let end = (offset + chunk).min(message.len());
        let more = end < message.len();
        fragments.push(UdpDatagram {
            flags: u8::from(more),
            seq,
            payload: message[offset..end].to_vec(),
        });
        seq = seq.wrapping_add(1);
        offset = end;
    }
    Ok(fragments)
}

/// Prepends the official client's five zero bytes to an encoded RCL request.
pub fn wrap_client_message(rcl: &[u8]) -> Vec<u8> {
    let mut message = vec![0u8; CLIENT_MESSAGE_PREFIX];
    message.extend_from_slice(rcl);
    message
}

/// Strips the UDP response adaptation prefix so the remainder starts at the
/// RCL response's `status` byte.
///
/// unverified: protocol-spec §4.2/§4.8 — the exact on-wire prefix is not
/// documented. This function is the one place to adjust it for real hardware.
pub fn split_response(message: &[u8]) -> Result<&[u8], UdpError> {
    if message.len() < RESPONSE_PREFIX {
        return Err(UdpError::Truncated {
            needed: RESPONSE_PREFIX,
            available: message.len(),
        });
    }
    Ok(&message[RESPONSE_PREFIX..])
}

/// The result of offering one fragment to [`Reassembler`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reassembly {
    /// The fragment was accepted and more fragments are required.
    Incomplete,
    /// The fragment completed a message; the bytes are the reassembled one.
    Complete(Vec<u8>),
    /// The fragment repeats the first sequence number of the last completed
    /// message, which asks the peer to retransmit its last message.
    Duplicate,
    /// The sequence number is not the expected one; the datagram is dropped.
    Stale,
}

/// Sequence-number-driven reassembler for server data fragments.
///
/// The reassembler advances on accepted fragments. A duplicate of the first
/// fragment of the last completed message is reported as
/// [`Reassembly::Duplicate`] so the transport can retransmit its previous
/// message, mirroring the official "message-level" retry mechanism.
///
/// Lost fragments are handled with forward progress (unlike the official
/// driver, which waits forever for the missing sequence): when a fragment
/// arrives out of sequence the partial assembly is unrecoverable and is
/// discarded, and a fragment ahead of the expectation is accepted as the
/// start of a new message. The expectation only ever moves forward: a
/// fragment behind it (a reordered/late datagram, or a stale sequence from
/// an older session) is reported [`Reassembly::Stale`] and dropped, so a
/// regressing sequence can never reopen the interrupted window or assemble
/// into a fake message. The transport additionally calls
/// [`Reassembler::reset`] when its receive deadline expires, so a session
/// always recovers by the next complete message even if one datagram was
/// lost. A lost fragment therefore costs only the current call.
#[derive(Debug, Clone)]
pub struct Reassembler {
    expected_seq: u16,
    message_start: u16,
    active: bool,
    buffer: Vec<u8>,
    last_message_start: Option<u16>,
}

/// Whether `seq` lies ahead of `expected` in the wrapping sequence space
/// (ahead by less than half a turn; exactly half a turn counts as late).
fn seq_is_ahead(seq: u16, expected: u16) -> bool {
    let ahead = seq.wrapping_sub(expected);
    ahead != 0 && ahead < 0x8000
}

impl Reassembler {
    /// Creates a reassembler that expects `expected_seq` next.
    pub fn new(expected_seq: u16) -> Self {
        Self {
            expected_seq,
            message_start: expected_seq,
            active: false,
            buffer: Vec::new(),
            last_message_start: None,
        }
    }

    /// Returns the next sequence number the reassembler accepts.
    pub fn expected_seq(&self) -> u16 {
        self.expected_seq
    }

    /// Drops any partial assembly without moving the expected sequence.
    ///
    /// Called when a receive deadline expires so the next call starts with a
    /// clean state; the next gap then resynchronises the expectation.
    pub fn reset(&mut self) {
        self.active = false;
        self.buffer.clear();
    }

    /// Offers one data fragment to the reassembler.
    pub fn accept(&mut self, seq: u16, flags: u8, payload: &[u8]) -> Result<Reassembly, UdpError> {
        if self.last_message_start == Some(seq) {
            return Ok(Reassembly::Duplicate);
        }
        if seq == self.expected_seq {
            // The expected fragment: continue the current assembly.
        } else if !seq_is_ahead(seq, self.expected_seq) {
            // Behind the expectation: a reordered or stale fragment. It can
            // never belong to the message being assembled and must not move
            // the expectation backwards, so it is dropped.
            return Ok(Reassembly::Stale);
        } else {
            // Ahead of the expectation: a lost fragment has desynchronised
            // the message being assembled, so its remaining fragments can
            // never complete it and the partial assembly is discarded
            // (forward progress).
            if self.active && flags == 0 {
                // A final fragment arriving ahead while a message is being
                // assembled cannot start a new message: it is the tail of
                // the interrupted message (its middle fragments were lost).
                // Completing it would fabricate a truncated response from
                // tail bytes, so drop it and keep waiting for a real start.
                self.active = false;
                self.buffer.clear();
                return Ok(Reassembly::Stale);
            }
            // The fragment begins a new message: jump the expectation
            // forward and accept it as the new start.
            self.active = false;
            self.buffer.clear();
            self.expected_seq = seq;
        }

        if !self.active {
            self.active = true;
            self.message_start = seq;
            self.buffer.clear();
        }

        let new_len = self.buffer.len() + payload.len();
        if new_len > MAX_MESSAGE_LEN {
            return Err(UdpError::MessageTooLarge {
                max: MAX_MESSAGE_LEN,
            });
        }
        self.buffer.extend_from_slice(payload);
        self.expected_seq = self.expected_seq.wrapping_add(1);

        if flags == 0 {
            self.active = false;
            self.last_message_start = Some(self.message_start);
            Ok(Reassembly::Complete(std::mem::take(&mut self.buffer)))
        } else {
            Ok(Reassembly::Incomplete)
        }
    }
}
