// SPDX-License-Identifier: Apache-2.0

//! Bounded TCP and UDP transports for the TRACE32 Remote API.
//!
//! [`Transport::open`] performs the protocol handshake and returns a session
//! that sends one RCL request per call and waits for the matching response.
//! TCP uses the eight-byte frame protocol from [`crate::wire::frame`]; UDP uses
//! the NETASSIST handshake and numbered fragments from [`crate::wire::udp`].
//!
//! Both transports are deadline-aware:
//!
//! * TCP connections and handshakes are bounded by the `timeout` passed to
//!   [`Transport::open`]; response waits are bounded by the caller's
//!   [`Instant`] deadline.
//! * UDP connect/sync retries and fragment reception are bounded by the same
//!   budgets and report [`Error::Timeout`] when the budget is exhausted.
//!
//! A protocol violation (invalid frame, unexpected type, desynchronised
//! stream) is a connection-level failure: the transport marks itself closed
//! and every later call fails with [`Error::Connection`].

use std::net::SocketAddr;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket, lookup_host};
use tokio::time::{Instant, timeout_at};

use crate::config::Protocol;
use crate::error::{Error, Result};
use crate::rcl::deadline_after;
use crate::wire::udp::{self, Reassembler, Reassembly, UdpError};
use crate::wire::{
    Frame, FrameBody, FrameDecoder, FrameError, MAX_FRAME_BODY, Request, RequestFormat, Response,
};

/// TCP client-info frame type (`T32_NETTCP_CLIENT_INFO`).
const TCP_CLIENT_INFO: u32 = 0x0001;
/// TCP server-info frame type (`T32_NETTCP_SERVER_INFO`).
const TCP_SERVER_INFO: u32 = 0x0002;
/// TCP protocol version advertised by this client (`0x01000000`).
const TCP_VERSION: u32 = 0x0100_0000;
/// RCL protocol version advertised by this client (`0x01000000`).
const RCL_VERSION: u32 = 0x0100_0000;
/// Interface type for the Remote API (`T32_NETTCP_INTFTYPE_RCL`).
const INTERFACE_RCL: u16 = 0x0001;
/// Fixed client-info payload length (offsets 12..31 are unused zeros).
const CLIENT_INFO_LEN: usize = 32;
/// Minimum accepted server-info payload length.
const SERVER_INFO_MIN_LEN: usize = 12;
/// RCL keepalive status; not an error and never matched to a request.
const KEEPALIVE_STATUS: u8 = 0xfe;

/// Sequence number of the first UDP data fragment.
const UDP_INITIAL_SEQ: u16 = 1;
/// Connect attempts before giving up (protocol-spec §4.1).
const UDP_CONNECT_ATTEMPTS: usize = 10;
/// Sync polls per handshake (protocol-spec §4.1).
const UDP_SYNC_POLLS: usize = 20;
/// Short wait between handshake send attempts (protocol-spec §4.1).
const UDP_HANDSHAKE_WAIT: Duration = Duration::from_millis(500);

/// Bound on transmitting one request: a peer that stops reading (TCP) or
/// whose send queue is full (UDP) must not hang the tool forever — the whole
/// `--timeout` only ever applied to the receive phase before.
const SEND_GRACE: Duration = Duration::from_secs(10);

/// Whether `status` is a status code the client can interpret.
///
/// `Response::decode` accepts any 2+ byte buffer, so an unverified UDP
/// adaptation prefix can shift a payload into a coincidental id match with
/// an arbitrary status byte. Only documented codes (success, the standard
/// errors, the FN families, and the fatal code) make a candidate trustworthy;
/// anything else is still usable when no better candidate exists.
fn known_status(status: u8) -> bool {
    // Every status documented in protocol-spec §6 (the T32_ERR_STD_* table)
    // plus the function-specific FN1..FN4 codes. 4 (RESET) and 16
    // (BUSERROR) are additionally live-verified on real targets; leaving any
    // documented code out lets a payload-shifted candidate with a
    // coincidental status win the UDP arbitration over the real reply.
    // 254 is the protocol's T32_ERR_STD_ATTACH and also this client's
    // keepalive status; keepalive responses are filtered before arbitration.
    matches!(
        status,
        0 | 1 | 2 | 3 | 4 | 6 | 10 | 14 | 15 | 16 | 22 | 48 | 49 | 57 | 60 | 64 | 67 | 83 | 90
            ..=93 | 113 | 123 | 128 | 140 | 144 | 147 | 161 | 162 | 164 | 254 | 255
    )
}

/// Minimum spacing between duplicate-triggered request replays, so a peer
/// bouncing our own message back cannot drive the calls into a resend
/// livelock at network speed.
const DUPLICATE_RESEND_INTERVAL: Duration = Duration::from_millis(250);

/// An open RCL transport.
#[derive(Debug)]
pub struct Transport {
    inner: Inner,
    closed: bool,
}

#[derive(Debug)]
enum Inner {
    Tcp(TcpTransport),
    Udp(UdpTransport),
}

#[derive(Debug)]
struct TcpTransport {
    stream: TcpStream,
    decoder: FrameDecoder,
    /// Scratch buffer for socket reads, allocated once per connection and
    /// reused across every response instead of per-read stack space.
    recv_buffer: Box<[u8; 8192]>,
}

#[derive(Debug)]
struct UdpTransport {
    socket: UdpSocket,
    /// Negotiated `PACKLEN`: maximum datagram size including the 4-byte header.
    packet_size: usize,
    /// Reassembles numbered server data fragments.
    receive: Reassembler,
    /// Next sequence number for a data fragment sent by this client.
    transmit_seq: u16,
    /// Encoded datagrams of the last transmitted message, replayed when the
    /// peer signals a duplicate fragment (protocol-spec §4.3).
    last_sent: Option<Vec<Vec<u8>>>,
    /// When the last duplicate-triggered replay happened; throttles replays
    /// so a mirroring peer cannot force a resend livelock.
    last_resend: Option<Instant>,
    /// Scratch buffer for `recv`, sized once for the largest legal
    /// datagram and reused across calls.
    recv_buffer: Vec<u8>,
}

impl Transport {
    /// Opens a transport and completes the protocol handshake.
    ///
    /// `timeout` bounds TCP connection establishment and the TCP handshake, as
    /// well as the whole UDP connect/sync exchange.
    pub async fn open(
        host: &str,
        port: u16,
        protocol: Protocol,
        timeout: Duration,
    ) -> Result<Self> {
        let inner = match protocol {
            Protocol::Tcp => Inner::Tcp(TcpTransport::open(host, port, timeout).await?),
            Protocol::Udp => Inner::Udp(UdpTransport::open(host, port, timeout).await?),
        };
        Ok(Self {
            inner,
            closed: false,
        })
    }

    /// Sends one RCL request in the compact envelope.
    pub async fn send_request(&mut self, request: &Request) -> Result<()> {
        self.send_request_as(request, RequestFormat::Compact).await
    }

    /// Sends one RCL request in the requested wire form.
    ///
    /// [`RequestFormat::CompactLen`] carries a command-specific length byte;
    /// both transports encode the request exactly as given and pad the total
    /// message to an even length without touching that byte.
    ///
    /// A request too large for one Remote API frame is a local argument
    /// error; it is rejected here, before any socket work, so the transport
    /// stays usable for the next call.
    pub async fn send_request_as(
        &mut self,
        request: &Request,
        format: RequestFormat,
    ) -> Result<()> {
        if self.closed {
            return Err(Error::Connection("transport is closed".to_owned()));
        }
        // The encoded request defines both the TCP frame body and the UDP
        // message size, so one bound covers both transports. Encoding once
        // here also feeds the transport senders below: the request is never
        // encoded twice.
        let encoded = request.encode(format).map_err(|error| {
            Error::InvalidArgument(format!("cannot encode RCL request: {error}"))
        })?;
        let encoded_len = encoded.len();
        if encoded_len > MAX_FRAME_BODY {
            return Err(Error::InvalidArgument(format!(
                "request too large for the Remote API frame ({encoded_len} bytes, maximum {MAX_FRAME_BODY}); keep commands under 16000 bytes"
            )));
        }
        let result = match &mut self.inner {
            Inner::Tcp(tcp) => tcp.send_request(&encoded).await,
            Inner::Udp(udp) => udp.send_request(&encoded).await,
        };
        self.note_send(&result);
        result
    }

    /// Waits for the response whose message id is `id`, discarding notifications,
    /// keepalives, and responses that belong to another request.
    ///
    /// Returns [`Error::Timeout`] when `deadline` passes first.
    pub async fn recv_response(&mut self, id: u8, deadline: Instant) -> Result<Response> {
        if self.closed {
            return Err(Error::Connection("transport is closed".to_owned()));
        }
        let is_tcp = matches!(&self.inner, Inner::Tcp(_));
        let result = match &mut self.inner {
            Inner::Tcp(tcp) => tcp.recv_response(id, deadline).await,
            Inner::Udp(udp) => udp.recv_response(id, deadline).await,
        };
        self.note_receive(&result);
        // A TCP timeout may have left a partial frame in the decoder or a
        // late response still arriving on the stream; the next request would
        // otherwise read those bytes as its own reply (desync). Closing the
        // TCP stream lets the client reconnect. UDP is datagram-based and
        // already resets its reassembly state on timeout, so it stays usable.
        if is_tcp && matches!(result, Err(Error::Timeout(_))) {
            self.close().await;
        }
        result
    }

    /// Marks the transport unusable after a cancelled send without awaiting
    /// a graceful shutdown (`Drop` cannot run async work).
    pub(crate) fn mark_closed(&mut self) {
        self.closed = true;
    }

    /// Closes the transport. Calling it more than once is a no-op.
    pub async fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        if let Inner::Tcp(tcp) = &mut self.inner {
            // Shutting down both directions also wakes a pending read.
            let _ = tcp.stream.shutdown().await;
        }
    }

    /// Whether a connection-level failure already closed this transport.
    ///
    /// A closed transport still has an open socket object, but every further
    /// request fails with "transport is closed"; callers that report session
    /// state (such as `manage_instances` listing) must not present it as a
    /// live session.
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Marks the transport closed after a connection-level send failure.
    fn note_send(&mut self, result: &Result<()>) {
        if matches!(result, Err(Error::Connection(_))) {
            self.closed = true;
        }
    }

    /// Marks the transport closed after a connection-level receive failure.
    fn note_receive(&mut self, result: &Result<Response>) {
        if matches!(result, Err(Error::Connection(_))) {
            self.closed = true;
        }
    }
}

// ---------------------------------------------------------------------------
// TCP
// ---------------------------------------------------------------------------

impl TcpTransport {
    async fn open(host: &str, port: u16, timeout: Duration) -> Result<Self> {
        let deadline = deadline_after(Some(timeout));
        // Resolve the hostname first, inside the same deadline: the OS
        // resolver can stall far past it, and `TcpStream::connect` on a
        // hostname resolves synchronously on the async worker, which the
        // timeout timer cannot interrupt.
        let addresses = match timeout_at(deadline, lookup_host((host, port))).await {
            Err(_) => {
                return Err(Error::Timeout(format!("resolving {host}:{port} timed out")));
            }
            Ok(Err(error)) => {
                return Err(Error::Connection(format!(
                    "cannot resolve {host}:{port}: {error}"
                )));
            }
            Ok(Ok(addresses)) => addresses,
        };
        // Try every resolved address in order: a hostname such as
        // "localhost" commonly resolves ::1 ahead of 127.0.0.1, and TRACE32
        // may listen on the IPv4 loopback only. The whole resolution-and-
        // connect phase shares one deadline.
        let mut last_error: Option<String> = None;
        let mut timed_out = false;
        let mut stream = None;
        let addresses: Vec<std::net::SocketAddr> = addresses.collect();
        let total = addresses.len();
        for (index, address) in addresses.iter().enumerate() {
            // Each address gets an equal share of the remaining deadline:
            // one unreachable address (a filtered host that delays instead
            // of refusing) must not consume the budget of the addresses
            // behind it — "localhost" commonly lists ::1 first, and only
            // the IPv4 loopback may have a listener.
            let share = u128::from((total - index) as u32);
            let budget = Duration::from_nanos(
                deadline
                    .saturating_duration_since(Instant::now())
                    .as_nanos()
                    .div_ceil(share) as u64,
            );
            let per_address = Instant::now().checked_add(budget).unwrap_or(deadline);
            match timeout_at(per_address, TcpStream::connect(address)).await {
                Ok(Ok(connected)) => {
                    stream = Some(connected);
                    break;
                }
                Ok(Err(error)) => last_error = Some(error.to_string()),
                Err(_) => timed_out = true,
            }
        }
        if stream.is_none() && timed_out {
            return Err(Error::Timeout(format!(
                "TCP connection to {host}:{port} timed out"
            )));
        }
        let Some(stream) = stream else {
            let detail = last_error.unwrap_or_else(|| "no connectable address".to_owned());
            return Err(Error::Connection(format!(
                "TCP connection to {host}:{port} failed: {detail}"
            )));
        };

        let mut transport = Self {
            stream,
            decoder: FrameDecoder::new(),
            recv_buffer: Box::new([0u8; 8192]),
        };
        if let Err(error) = transport.handshake(deadline).await {
            let _ = transport.stream.shutdown().await;
            // A port that accepts TCP but speaks another protocol
            // (live-observed 2026-12-16: an HTTP listener answered the
            // client-info frame with a 501 status line) surfaces as a raw
            // frame-length violation; name the endpoint so the caller can
            // tell a wrong port from a lost connection. A deadline
            // overrun stays a timeout — the endpoint may just be slow.
            let error = match error {
                timeout @ Error::Timeout(_) => return Err(timeout),
                Error::Connection(detail) => detail,
                other => other.to_string(),
            };
            return Err(Error::Connection(format!(
                "TCP handshake with {host}:{port} failed — the endpoint is not \
                 answering the TRACE32 Remote API protocol: {error}"
            )));
        }
        Ok(transport)
    }

    /// Sends the client-info frame and validates the server-info frame.
    async fn handshake(&mut self, deadline: Instant) -> Result<()> {
        let mut body = Vec::with_capacity(CLIENT_INFO_LEN);
        body.extend_from_slice(&TCP_VERSION.to_le_bytes());
        body.extend_from_slice(&INTERFACE_RCL.to_le_bytes());
        body.extend_from_slice(&0u16.to_le_bytes());
        body.extend_from_slice(&RCL_VERSION.to_le_bytes());
        body.resize(CLIENT_INFO_LEN, 0);

        let wire = Frame {
            body: FrameBody::Other(TCP_CLIENT_INFO),
            data: body,
        }
        .encode()
        .map_err(|error| Error::Connection(format!("cannot encode TCP client info: {error}")))?;

        timeout_at(deadline, self.stream.write_all(&wire))
            .await
            .map_err(|_| Error::Timeout("TCP handshake write timed out".to_owned()))?
            .map_err(|error| Error::Connection(format!("TCP handshake write failed: {error}")))?;

        let frame = read_handshake_frame(&mut self.stream, &mut self.decoder, deadline).await?;
        validate_server_info(&frame)
    }

    async fn send_request(&mut self, encoded: &[u8]) -> Result<()> {
        let wire = Frame {
            body: FrameBody::Request,
            data: encoded.to_vec(),
        }
        .encode()
        .map_err(|error| match error {
            // A local size violation is an invalid argument, never a
            // connection failure: the transport must survive it.
            FrameError::BodyTooLarge { length, max } => Error::InvalidArgument(format!(
                "request too large for the Remote API frame ({length} bytes, maximum {max}); keep commands under 16000 bytes"
            )),
            other => Error::Connection(format!("cannot encode TCP frame: {other}")),
        })?;

        // A peer that stops reading fills the TCP send buffer and `write_all`
        // would otherwise await forever; the grace bound converts that stall
        // into a connection failure so the transport closes and the caller
        // gets a real error instead of a hanging tool call.
        timeout_at(Instant::now() + SEND_GRACE, self.stream.write_all(&wire))
            .await
            .map_err(|_| {
                Error::Connection("TCP write timed out after 10s (peer stalled)".to_owned())
            })?
            .map_err(|error| Error::Connection(format!("TCP write failed: {error}")))?;
        Ok(())
    }

    async fn recv_response(&mut self, id: u8, deadline: Instant) -> Result<Response> {
        loop {
            // A per-read timeout does not bound a loop whose reads are always
            // ready (for example a peer flooding notifications or stale
            // responses), so enforce the total deadline here as well.
            if Instant::now() >= deadline {
                return Err(Error::Timeout(format!(
                    "no TCP response for message id {id} before the deadline"
                )));
            }

            match self.decoder.next() {
                Ok(Some(frame)) => match frame.body {
                    FrameBody::Notify => continue,
                    FrameBody::Response => {
                        let response = Response::decode(&frame.data).map_err(|error| {
                            Error::Connection(format!("malformed RCL response: {error}"))
                        })?;
                        if response.status == KEEPALIVE_STATUS || response.id != id {
                            continue;
                        }
                        return Ok(response);
                    }
                    // After the handshake only 0x0011 responses and 0x0012
                    // notifications are legal (protocol-spec §1.3).
                    other => {
                        return Err(Error::Connection(format!(
                            "unexpected TCP frame type {other:?} after the handshake"
                        )));
                    }
                },
                // Fewer bytes than a frame header, or a frame still arriving.
                Ok(None) | Err(FrameError::Truncated { .. }) => {}
                Err(error) => {
                    return Err(Error::Connection(format!("invalid TCP frame: {error}")));
                }
            }

            let length = timeout_at(deadline, self.stream.read(self.recv_buffer.as_mut()))
                .await
                .map_err(|_| {
                    Error::Timeout(format!(
                        "no TCP response for message id {id} before the deadline"
                    ))
                })?
                .map_err(|error| Error::Connection(format!("TCP read failed: {error}")))?;
            if length == 0 {
                return Err(Error::Connection(
                    "TRACE32 closed the TCP connection".to_owned(),
                ));
            }
            self.decoder.push(&self.recv_buffer[..length]);
        }
    }
}

/// Reads one complete frame within the handshake deadline.
async fn read_handshake_frame(
    stream: &mut TcpStream,
    decoder: &mut FrameDecoder,
    deadline: Instant,
) -> Result<Frame> {
    loop {
        // Bound the whole handshake, not just each individual read: a peer
        // that keeps the socket readable must not delay `open` past its
        // timeout.
        if Instant::now() >= deadline {
            return Err(Error::Timeout(
                "timed out waiting for the TCP server info frame".to_owned(),
            ));
        }

        match decoder.next() {
            Ok(Some(frame)) => return Ok(frame),
            Ok(None) | Err(FrameError::Truncated { .. }) => {}
            Err(error) => {
                return Err(Error::Connection(format!("invalid TCP frame: {error}")));
            }
        }

        let mut buffer = [0u8; 4096];
        let length = timeout_at(deadline, stream.read(&mut buffer))
            .await
            .map_err(|_| {
                Error::Timeout("timed out waiting for the TCP server info frame".to_owned())
            })?
            .map_err(|error| Error::Connection(format!("TCP handshake read failed: {error}")))?;
        if length == 0 {
            return Err(Error::Connection(
                "TRACE32 closed the TCP connection during the handshake".to_owned(),
            ));
        }
        decoder.push(&buffer[..length]);
    }
}

/// Checks the server-info frame type, interface, and version compatibility.
fn validate_server_info(frame: &Frame) -> Result<()> {
    match frame.body {
        FrameBody::Other(TCP_SERVER_INFO) => {}
        other => {
            return Err(Error::Connection(format!(
                "expected a TCP server-info frame (0x0002) during the handshake, got {other:?}"
            )));
        }
    }

    let data = &frame.data;
    if data.len() < SERVER_INFO_MIN_LEN {
        return Err(Error::Connection(format!(
            "TCP server info is {} bytes, at least {SERVER_INFO_MIN_LEN} are required",
            data.len()
        )));
    }

    let server_tcp = u32::from_le_bytes(data[0..4].try_into().expect("length checked"));
    let interface = u16::from_le_bytes([data[4], data[5]]);
    let server_rcl = u32::from_le_bytes(data[8..12].try_into().expect("length checked"));

    if interface != INTERFACE_RCL {
        return Err(Error::Connection(format!(
            "TRACE32 server does not offer the RCL interface (interface type {interface})"
        )));
    }
    check_version("TCP", TCP_VERSION, server_tcp)?;
    check_version("RCL", RCL_VERSION, server_rcl)?;
    Ok(())
}

/// Validates a version word: same major, and a server minor no older than the
/// client minor when the client advertises a non-zero minor.
fn check_version(layer: &str, client: u32, server: u32) -> Result<()> {
    fn major(version: u32) -> u32 {
        (version >> 24) & 0xff
    }
    fn minor(version: u32) -> u32 {
        // The 12-bit minor layout is an unverified reconstruction from the
        // observed version words (protocol-spec §1.2); only the major byte
        // is officially documented.
        (version >> 12) & 0x0fff
    }

    if major(client) != major(server) {
        return Err(Error::Connection(format!(
            "{layer} major version mismatch: client 0x{client:08x}, server 0x{server:08x}"
        )));
    }
    if minor(client) != 0 && minor(server) < minor(client) {
        return Err(Error::Connection(format!(
            "{layer} server version 0x{server:08x} is older than the client's 0x{client:08x}"
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// UDP
// ---------------------------------------------------------------------------

impl UdpTransport {
    async fn open(host: &str, port: u16, timeout: Duration) -> Result<Self> {
        let deadline = deadline_after(Some(timeout));
        let remote = resolve_udp(host, port, deadline).await?;

        let bind_address = if remote.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        };
        let socket = UdpSocket::bind(bind_address)
            .await
            .map_err(|error| Error::Connection(format!("cannot bind a UDP socket: {error}")))?;
        socket.connect(remote).await.map_err(|error| {
            Error::Connection(format!(
                "cannot connect the UDP socket to {remote}: {error}"
            ))
        })?;
        let local_port = socket
            .local_addr()
            .map_err(|error| Error::Connection(format!("cannot read the UDP local port: {error}")))?
            .port();

        let connect =
            udp::encode_connect_request(port, local_port, UDP_INITIAL_SEQ, udp::DEFAULT_PACKLEN)
                .map_err(|error| {
                    Error::Connection(format!("cannot encode UDP connect request: {error}"))
                })?;
        let ack = udp_connect(&socket, &connect, remote, deadline).await?;

        // The connect acknowledgement length becomes PACKLEN (protocol-spec
        // §4.1 step 3); it is bounded by the receive buffer and the hard cap.
        let packet_size = ack
            .packet_len
            .clamp(udp::UDP_HEADER_LEN + 1, udp::MAX_PACKLEN);
        let receive_seq = udp_sync(&socket, UDP_INITIAL_SEQ, deadline).await?;

        Ok(Self {
            socket,
            packet_size,
            receive: Reassembler::new(receive_seq),
            transmit_seq: UDP_INITIAL_SEQ,
            last_sent: None,
            last_resend: None,
            recv_buffer: vec![0u8; udp::MAX_PACKLEN],
        })
    }

    async fn send_request(&mut self, encoded: &[u8]) -> Result<()> {
        let message = udp::wrap_client_message(encoded);
        let fragments = udp::fragment_message(&message, self.packet_size, self.transmit_seq)
            .map_err(|error| Error::Connection(format!("cannot fragment RCL request: {error}")))?;

        let mut datagrams = Vec::with_capacity(fragments.len());
        for fragment in &fragments {
            let wire = fragment.encode();
            // A full send queue blocks `send` the same way a stalled TCP peer
            // blocks `write_all`; bound it with the same grace period.
            timeout_at(Instant::now() + SEND_GRACE, self.socket.send(&wire))
                .await
                .map_err(|_| {
                    Error::Connection("UDP send timed out after 10s (peer stalled)".to_owned())
                })?
                .map_err(|error| Error::Connection(format!("UDP send failed: {error}")))?;
            self.transmit_seq = self.transmit_seq.wrapping_add(1);
            datagrams.push(wire);
        }
        self.last_sent = Some(datagrams);
        Ok(())
    }

    async fn recv_response(&mut self, id: u8, deadline: Instant) -> Result<Response> {
        loop {
            // Enforce the total deadline even when datagrams arrive
            // continuously (notifications, stale fragments, or a flood of
            // mismatched responses).
            if Instant::now() >= deadline {
                // An unfinished message costs only this call: reset the
                // assembly state so the next call starts clean instead of
                // inheriting a partial buffer and a stale expectation.
                self.receive.reset();
                return Err(Error::Timeout(format!(
                    "no UDP response for message id {id} before the deadline"
                )));
            }

            let length = timeout_at(deadline, self.socket.recv(&mut self.recv_buffer))
                .await
                .map_err(|_| {
                    self.receive.reset();
                    Error::Timeout(format!(
                        "no UDP response for message id {id} before the deadline"
                    ))
                })?
                .map_err(|error| Error::Connection(format!("UDP receive failed: {error}")))?;

            let datagram = udp::parse_datagram(&self.recv_buffer[..length])
                .map_err(|error| Error::Connection(format!("invalid UDP datagram: {error}")))?;

            match datagram.packet_type {
                udp::TYPE_NOTIFICATION => {
                    // Notifications are out of band and never participate in
                    // reassembly (protocol-spec §4.3). The expected sequence
                    // and any partially assembled message stay intact: the
                    // notification changes no reassembly state.
                    continue;
                }
                udp::TYPE_RECEIVE => {}
                other => {
                    return Err(Error::Connection(format!(
                        "unexpected UDP packet type 0x{other:02x} while waiting for a response"
                    )));
                }
            }

            let reassembly =
                match self
                    .receive
                    .accept(datagram.seq, datagram.flags, datagram.payload)
                {
                    Ok(reassembly) => reassembly,
                    // A fragment stream whose assembly would exceed the
                    // message limit can never complete; it costs the current
                    // call, not the session. Drop the partial assembly (the
                    // same cleanup a receive deadline performs) and keep
                    // waiting within this call's deadline.
                    Err(UdpError::MessageTooLarge { .. }) => {
                        self.receive.reset();
                        continue;
                    }
                    Err(error) => {
                        return Err(Error::Connection(format!("UDP reassembly failed: {error}")));
                    }
                };

            match reassembly {
                Reassembly::Stale => continue,
                Reassembly::Duplicate => {
                    // The peer echoed our last message's start back at us.
                    // Replaying the request helps a peer that missed it —
                    // but only at a throttled rate: a mirroring peer (one
                    // that answers every replay by replaying its response
                    // again) would otherwise pin both sides in a resend
                    // livelock at network speed.
                    let now = Instant::now();
                    let due = self.last_resend.is_none_or(|earlier| {
                        now.duration_since(earlier) >= DUPLICATE_RESEND_INTERVAL
                    });
                    if due {
                        self.last_resend = Some(now);
                        self.resend_last().await?;
                    }
                    continue;
                }
                Reassembly::Incomplete => {
                    if datagram.flags == 2 {
                        // unverified: protocol-spec §4.3/§4.8.
                        self.send_handshake_seven().await?;
                    }
                    continue;
                }
                Reassembly::Complete(message) => {
                    // `accept` only reports `Complete` for a final fragment
                    // (`flags == 0`), so the handshake-7 reply for
                    // `flags == 2` belongs to the `Incomplete` arm above.
                    // The 3-byte adaptation prefix on the wire is
                    // unverified (protocol-spec §4.2/§4.8): try the stripped
                    // form and the raw datagram. A stripped form that
                    // decodes to a wrong id or a keepalive must not be
                    // trusted over the raw bytes, so both candidates get a
                    // chance before the message is discarded. `Response`
                    // accepts almost any 2+ byte buffer, and a shifted
                    // payload can coincidentally carry the requested id; a
                    // candidate whose status is a documented code therefore
                    // wins over one with an undecodable status byte, and the
                    // stripped (protocol-default) form breaks ties.
                    let stripped = udp::split_response(&message)
                        .ok()
                        .and_then(|stripped| Response::decode(stripped).ok())
                        .filter(|response| {
                            response.status != KEEPALIVE_STATUS && response.id == id
                        });
                    let raw = Response::decode(&message).ok().filter(|response| {
                        response.status != KEEPALIVE_STATUS && response.id == id
                    });
                    let mut candidates: Vec<Response> =
                        [stripped, raw].into_iter().flatten().collect();
                    let chosen = candidates
                        .iter()
                        .position(|response| known_status(response.status))
                        .map(|index| candidates.swap_remove(index))
                        .or_else(|| candidates.into_iter().next());
                    if let Some(response) = chosen {
                        return Ok(response);
                    }
                    // Reassembly artifacts — tail fragments of a message
                    // interrupted by a lost datagram — may not decode as a
                    // response at all, or only as a wrong id. A lost
                    // datagram must cost the current call, never the
                    // session.
                    continue;
                }
            }
        }
    }

    /// Replays the last transmitted message after a duplicate fragment.
    ///
    /// The replay and the handshake-7 are sent from the receive loop, where
    /// the caller's deadline has no influence over the send: a peer whose
    /// receive window is full would otherwise make these sends block without
    /// bound, so they share the same [`SEND_GRACE`] as request writes.
    async fn resend_last(&self) -> Result<()> {
        if let Some(datagrams) = &self.last_sent {
            for datagram in datagrams {
                timeout_at(Instant::now() + SEND_GRACE, self.socket.send(datagram))
                    .await
                    .map_err(|_| {
                        Error::Timeout("UDP retransmission timed out (peer stalled)".to_owned())
                    })?
                    .map_err(|error| {
                        Error::Connection(format!("UDP message retransmission failed: {error}"))
                    })?;
            }
        }
        Ok(())
    }

    async fn send_handshake_seven(&self) -> Result<()> {
        timeout_at(
            Instant::now() + SEND_GRACE,
            self.socket.send(&udp::HANDSHAKE_SEVEN),
        )
        .await
        .map_err(|_| Error::Timeout("UDP handshake-7 send timed out".to_owned()))?
        .map_err(|error| Error::Connection(format!("UDP handshake-7 send failed: {error}")))?;
        Ok(())
    }
}

/// Resolves `host:port` to one socket address within `deadline`.
///
/// IPv4 is preferred when the resolver returns both families, matching the
/// official client's IPv4-oriented NETASSIST configuration.
async fn resolve_udp(host: &str, port: u16, deadline: Instant) -> Result<SocketAddr> {
    let addresses: Vec<SocketAddr> = timeout_at(deadline, lookup_host((host, port)))
        .await
        .map_err(|_| Error::Timeout(format!("resolving {host}:{port} timed out")))?
        .map_err(|error| Error::Connection(format!("cannot resolve {host}:{port}: {error}")))?
        .collect();
    addresses
        .iter()
        .find(|address| address.is_ipv4())
        .or_else(|| addresses.first())
        .copied()
        .ok_or_else(|| {
            Error::Connection(format!("no address found for the UDP host {host}:{port}"))
        })
}

/// Sends the connect request until an acknowledgement arrives.
async fn udp_connect(
    socket: &UdpSocket,
    request: &[u8],
    remote: SocketAddr,
    deadline: Instant,
) -> Result<udp::ConnectAck> {
    let mut buffer = vec![0u8; udp::MAX_PACKLEN];
    for _ in 0..UDP_CONNECT_ATTEMPTS {
        timeout_at(deadline, socket.send(request))
            .await
            .map_err(|_| Error::Timeout("UDP connect request timed out".to_owned()))?
            .map_err(|error| Error::Connection(format!("UDP connect request failed: {error}")))?;

        let wait_until = earlier(Instant::now() + UDP_HANDSHAKE_WAIT, deadline);
        match timeout_at(wait_until, socket.recv(&mut buffer)).await {
            Err(_) => {
                if Instant::now() >= deadline {
                    return Err(Error::Timeout(format!(
                        "TRACE32 at {remote} did not answer the UDP connect request in time"
                    )));
                }
                continue;
            }
            Ok(Err(error)) => {
                return Err(Error::Connection(format!(
                    "UDP connect receive failed: {error}"
                )));
            }
            Ok(Ok(length)) => {
                return match udp::parse_connect_ack(&buffer[..length]) {
                    Ok(ack) => Ok(ack),
                    Err(UdpError::Refused { value }) => Err(Error::Connection(format!(
                        "TRACE32 refused the UDP connection (reply type 0x{value:02x})"
                    ))),
                    // A stray datagram in the connect window (an old sync
                    // packet, a notification, or noise) is skipped: the
                    // acknowledgement may arrive with the next attempt,
                    // exactly as `udp_sync` tolerates non-ACK datagrams.
                    // Only the bounded retry loop gives up in the end.
                    Err(_) => continue,
                };
            }
        }
    }
    Err(Error::Connection(format!(
        "TRACE32 at {remote} did not answer the UDP connect request"
    )))
}

/// Performs the sync exchange and returns the first server data sequence.
async fn udp_sync(socket: &UdpSocket, transmit_seq: u16, deadline: Instant) -> Result<u16> {
    let request = udp::encode_sync_request(transmit_seq);
    let mut buffer = vec![0u8; udp::MAX_PACKLEN];
    let mut send_request = true;

    for _ in 0..UDP_SYNC_POLLS {
        if send_request {
            timeout_at(deadline, socket.send(&request))
                .await
                .map_err(|_| Error::Timeout("UDP sync request timed out".to_owned()))?
                .map_err(|error| Error::Connection(format!("UDP sync request failed: {error}")))?;
            send_request = false;
        }

        let wait_until = earlier(Instant::now() + UDP_HANDSHAKE_WAIT, deadline);
        match timeout_at(wait_until, socket.recv(&mut buffer)).await {
            Err(_) => {
                if Instant::now() >= deadline {
                    return Err(Error::Timeout(
                        "timed out waiting for the UDP sync acknowledgement".to_owned(),
                    ));
                }
                continue;
            }
            Ok(Err(error)) => {
                return Err(Error::Connection(format!(
                    "UDP sync receive failed: {error}"
                )));
            }
            Ok(Ok(length)) => {
                let bytes = &buffer[..length];
                // The official driver resends the sync request when a legacy
                // packet of type 5 arrives; its semantics are unverified.
                if bytes.len() == 16 && bytes[0] == 0x05 {
                    send_request = true;
                    continue;
                }
                let Ok(receive_seq) = udp::parse_sync_ack(bytes) else {
                    continue;
                };

                let back = udp::encode_sync_back(transmit_seq);
                timeout_at(deadline, socket.send(&back))
                    .await
                    .map_err(|_| Error::Timeout("UDP sync back timed out".to_owned()))?
                    .map_err(|error| Error::Connection(format!("UDP sync back failed: {error}")))?;
                return Ok(receive_seq);
            }
        }
    }

    Err(Error::Connection(
        "TRACE32 did not acknowledge the UDP sync".to_owned(),
    ))
}

/// Returns the earlier of two instants.
fn earlier(first: Instant, second: Instant) -> Instant {
    if first < second { first } else { second }
}

#[cfg(test)]
mod tests {
    use super::known_status;

    #[test]
    fn known_status_covers_the_documented_standard_errors() {
        for status in [
            0u8, 1, 2, 3, 4, 6, 10, 14, 15, 16, 22, 48, 49, 57, 60, 64, 67, 83, 90, 91, 92, 93,
            113, 123, 128, 140, 144, 147, 161, 162, 164, 254, 255,
        ] {
            assert!(known_status(status), "status {status} is documented");
        }
        assert!(!known_status(7));
        assert!(!known_status(200));
    }
}
