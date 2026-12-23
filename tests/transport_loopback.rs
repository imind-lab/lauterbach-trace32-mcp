// SPDX-License-Identifier: Apache-2.0

//! Loopback contract tests for the TCP and UDP RCL transports.
//!
//! Every test uses real loopback sockets. A mock server performs the same
//! wire handshake TRACE32 performs and then scripts the frames or datagrams
//! the test needs. No hardware is involved.

use std::time::Duration;

use lauterbach_trace32_mcp::config::Protocol;
use lauterbach_trace32_mcp::error::Error;
use lauterbach_trace32_mcp::rcl::Transport;
use lauterbach_trace32_mcp::wire::udp::{
    DEFAULT_PACKLEN, MAX_PACKLEN, Reassembler, Reassembly, UdpError, encode_connect_request,
    fragment_message, parse_datagram, split_response,
};
use lauterbach_trace32_mcp::wire::{Frame, FrameBody, Request};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::time::Instant;

const CLIENT_TCP_VERSION: u32 = 0x0100_0000;
const CLIENT_RCL_VERSION: u32 = 0x0100_0000;
const INTF_RCL: u16 = 0x0001;
const MAGIC: &[u8; 8] = b"TRACE32\0";

fn ping(id: u8) -> Request {
    Request {
        command: 0x73,
        option: 0x00,
        id,
        payload: Vec::new(),
    }
}

fn frame(body: FrameBody, data: Vec<u8>) -> Vec<u8> {
    Frame { body, data }.encode().unwrap()
}

fn response_frame(id: u8, status: u8, payload: &[u8]) -> Vec<u8> {
    let mut data = vec![status, id];
    data.extend_from_slice(payload);
    frame(FrameBody::Response, data)
}

fn notify_frame(payload: &[u8]) -> Vec<u8> {
    frame(FrameBody::Notify, payload.to_vec())
}

fn server_info_frame(tcp_version: u32, interface: u16, rcl_version: u32) -> Vec<u8> {
    let mut data = Vec::with_capacity(12);
    data.extend_from_slice(&tcp_version.to_le_bytes());
    data.extend_from_slice(&interface.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&rcl_version.to_le_bytes());
    frame(FrameBody::Other(0x0002), data)
}

/// Reads one TCP frame from the server side and returns `(message_type, body)`.
async fn read_tcp_frame(stream: &mut TcpStream) -> (u32, Vec<u8>) {
    let mut header = [0u8; 8];
    stream.read_exact(&mut header).await.unwrap();
    let length = u32::from_le_bytes(header[0..4].try_into().unwrap()) as usize;
    let message_type = u32::from_le_bytes(header[4..8].try_into().unwrap());

    let mut data = vec![0u8; length];
    stream.read_exact(&mut data).await.unwrap();
    let padded = (8 + length + 7) & !7;
    let padding = padded - 8 - length;
    if padding > 0 {
        let mut pad = vec![0u8; padding];
        stream.read_exact(&mut pad).await.unwrap();
    }
    (message_type, data)
}

/// Performs the server half of the TCP handshake and returns the client-info
/// body after asserting its fixed layout.
async fn tcp_handshake(stream: &mut TcpStream) -> Vec<u8> {
    let (message_type, body) = read_tcp_frame(stream).await;
    assert_eq!(message_type, 0x0001, "client-info frame type");
    assert_eq!(body.len(), 32, "client-info payload is fixed at 32 bytes");
    assert_eq!(&body[0..4], &CLIENT_TCP_VERSION.to_le_bytes());
    assert_eq!(&body[4..6], &INTF_RCL.to_le_bytes());
    assert_eq!(&body[6..8], &[0, 0]);
    assert_eq!(&body[8..12], &CLIENT_RCL_VERSION.to_le_bytes());
    assert_eq!(&body[12..32], &[0u8; 20], "unused client-info bytes are 0");

    stream
        .write_all(&server_info_frame(
            CLIENT_TCP_VERSION,
            INTF_RCL,
            CLIENT_RCL_VERSION,
        ))
        .await
        .unwrap();
    body
}

async fn bind_tcp() -> (TcpListener, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

// ---------------------------------------------------------------------------
// TCP transport
// ---------------------------------------------------------------------------

#[tokio::test]
async fn tcp_round_trip_with_a_byte_by_byte_response() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (message_type, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(message_type, 0x0010, "RCL request frame");
        assert_eq!(body, vec![0x02, 0x73, 0x00, 0x2a], "compact PING envelope");

        for byte in response_frame(0x2a, 0, b"pong") {
            stream.write_all(&[byte]).await.unwrap();
            tokio::task::yield_now().await;
        }
        stream.shutdown().await.ok();
    });

    let mut transport = Transport::open("127.0.0.1", port, Protocol::Tcp, Duration::from_secs(2))
        .await
        .unwrap();
    transport.send_request(&ping(0x2a)).await.unwrap();
    let response = transport
        .recv_response(0x2a, Instant::now() + Duration::from_secs(2))
        .await
        .unwrap();

    assert_eq!(response.status, 0);
    assert_eq!(response.id, 0x2a);
    assert_eq!(response.payload, b"pong");

    transport.close().await;
    transport.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn udp_raw_response_with_a_buserror_status_wins_over_garbage() {
    // Status 16 (T32_ERR_STD_BUSERROR) is a live-verified reply code on real
    // targets: the raw candidate carrying it must be recognized, or a
    // payload-shifted garbage candidate falls through and is reported
    // instead of the genuine bus-error reply.
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server_port = socket.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let client = udp_handshake(&socket).await;
        udp_recv_message(&socket).await;

        // Raw form [0x10][0x07][...]: status 16, id 0x07. Stripped form
        // (skipping the unverified 3-byte prefix) [0x99][0x07][...]: an
        // undocumented status with a coincidentally matching id.
        let message = [0x10u8, 0x07, 0x11, 0x99, 0x07, b'b', b'u', b's'];
        let mut datagram = vec![0x01, 0x00, 0x00, 0x00];
        datagram[2..4].copy_from_slice(&1u16.to_le_bytes());
        datagram.extend_from_slice(&message);
        socket.send_to(&datagram, client).await.unwrap();
    });

    let mut transport = Transport::open(
        "127.0.0.1",
        server_port,
        Protocol::Udp,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    transport.send_request(&ping(0x07)).await.unwrap();
    let response = transport
        .recv_response(0x07, Instant::now() + Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(response.status, 16);
    assert_eq!(response.id, 0x07);
    assert_eq!(response.payload, vec![0x11, 0x99, 0x07, b'b', b'u', b's']);
    transport.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn tcp_open_falls_back_across_resolved_addresses() {
    // Bind an IPv4-only listener and connect by hostname. On this machine
    // (and typical macOS/Linux hosts) "localhost" resolves ::1 before
    // 127.0.0.1, so a first-address-only implementation fails here while a
    // fallback implementation reaches the listener through 127.0.0.1.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        stream.shutdown().await.ok();
    });

    let mut transport = Transport::open("localhost", port, Protocol::Tcp, Duration::from_secs(5))
        .await
        .expect("connect must fall back to a later resolved address");
    transport.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn tcp_open_reports_a_connection_error_when_every_resolved_address_is_refused() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener); // nothing listens on the port

    let error = Transport::open("localhost", port, Protocol::Tcp, Duration::from_secs(5))
        .await
        .expect_err("every address refuses the connection");
    assert!(
        matches!(error, Error::Connection(_)),
        "expected a connection error, got {error:?}"
    );
    assert!(
        error.to_string().contains("failed"),
        "unexpected error text: {error}"
    );
}

#[tokio::test]
async fn tcp_open_names_the_endpoint_when_the_handshake_fails() {
    // Live-observed 2026-12-16 (agent-feedback round): an HTTP listener on
    // the probe port accepted the TCP connection and answered text, and
    // the connect error surfaced the raw frame-length violation with no
    // endpoint context. The error must name host:port and say the endpoint
    // is not answering the TRACE32 Remote API protocol.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buffer = [0u8; 1024];
        let _ = stream.read(&mut buffer).await;
        let _ = stream
            .write_all(b"HTTP/1.0 501 Method Not Implemented\r\nServer: probe\r\n")
            .await;
        stream.shutdown().await.ok();
    });

    let error = Transport::open("localhost", port, Protocol::Tcp, Duration::from_secs(5))
        .await
        .expect_err("the handshake must fail against an HTTP listener");
    assert!(
        matches!(error, Error::Connection(_)),
        "expected a connection error, got {error:?}"
    );
    let message = error.to_string();
    assert!(message.contains("localhost"), "host missing: {message}");
    assert!(
        message.contains(&port.to_string()),
        "port missing: {message}"
    );
    assert!(
        message.contains("not answering the TRACE32 Remote API protocol"),
        "guidance missing: {message}"
    );
    server.await.unwrap();
}

#[tokio::test]
async fn tcp_round_trip_with_a_response_split_into_three_writes() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        read_tcp_frame(&mut stream).await;

        let wire = response_frame(0x05, 0, b"split response");
        let (first, rest) = wire.split_at(5);
        let (second, third) = rest.split_at(6);
        for chunk in [first, second, third] {
            stream.write_all(chunk).await.unwrap();
            tokio::task::yield_now().await;
        }
        stream.shutdown().await.ok();
    });

    let mut transport = Transport::open("127.0.0.1", port, Protocol::Tcp, Duration::from_secs(2))
        .await
        .unwrap();
    transport.send_request(&ping(0x05)).await.unwrap();
    let response = transport
        .recv_response(0x05, Instant::now() + Duration::from_secs(2))
        .await
        .unwrap();

    assert_eq!(response.status, 0);
    assert_eq!(response.id, 0x05);
    assert_eq!(response.payload, b"split response");
    transport.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn tcp_discards_stale_ids_notifications_and_keepalives() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        read_tcp_frame(&mut stream).await;

        let mut frames = Vec::new();
        frames.extend_from_slice(&response_frame(0x11, 0, b"stale"));
        frames.extend_from_slice(&notify_frame(&[0x01, 0x02]));
        frames.extend_from_slice(&response_frame(0x2a, 0xfe, b"keepalive"));
        frames.extend_from_slice(&response_frame(0x2a, 0, b"right"));
        stream.write_all(&frames).await.unwrap();
        stream.shutdown().await.ok();
    });

    let mut transport = Transport::open("127.0.0.1", port, Protocol::Tcp, Duration::from_secs(2))
        .await
        .unwrap();
    transport.send_request(&ping(0x2a)).await.unwrap();
    let response = transport
        .recv_response(0x2a, Instant::now() + Duration::from_secs(2))
        .await
        .unwrap();

    assert_eq!(response.status, 0);
    assert_eq!(response.id, 0x2a);
    assert_eq!(response.payload, b"right");
    transport.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn tcp_eof_while_waiting_is_a_connection_error() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        read_tcp_frame(&mut stream).await;
        stream.shutdown().await.ok();
    });

    let mut transport = Transport::open("127.0.0.1", port, Protocol::Tcp, Duration::from_secs(2))
        .await
        .unwrap();
    transport.send_request(&ping(0x09)).await.unwrap();
    let error = transport
        .recv_response(0x09, Instant::now() + Duration::from_secs(2))
        .await
        .unwrap_err();
    assert!(
        matches!(error, Error::Connection(_)),
        "unexpected error: {error}"
    );

    // The failed transport refuses further operations.
    let error = transport
        .recv_response(0x09, Instant::now() + Duration::from_secs(1))
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Connection(_)));
    transport.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn tcp_eof_inside_a_partial_frame_is_a_connection_error() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        read_tcp_frame(&mut stream).await;
        // Declare a 12-byte body but deliver only 5 bytes, then close.
        let header = [0x0c, 0x00, 0x00, 0x00, 0x11, 0x00, 0x00, 0x00];
        stream.write_all(&header).await.unwrap();
        stream
            .write_all(&[0x00, 0x2a, 0x00, 0x00, 0x00])
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let mut transport = Transport::open("127.0.0.1", port, Protocol::Tcp, Duration::from_secs(2))
        .await
        .unwrap();
    transport.send_request(&ping(0x2a)).await.unwrap();
    let error = transport
        .recv_response(0x2a, Instant::now() + Duration::from_secs(2))
        .await
        .unwrap_err();
    assert!(
        matches!(error, Error::Connection(_)),
        "unexpected error: {error}"
    );
    transport.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn tcp_unknown_frame_type_after_handshake_is_fatal() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        read_tcp_frame(&mut stream).await;
        stream
            .write_all(&frame(FrameBody::Other(0x0042), vec![0x00]))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let mut transport = Transport::open("127.0.0.1", port, Protocol::Tcp, Duration::from_secs(2))
        .await
        .unwrap();
    transport.send_request(&ping(0x01)).await.unwrap();
    let error = transport
        .recv_response(0x01, Instant::now() + Duration::from_secs(2))
        .await
        .unwrap_err();
    assert!(
        matches!(error, Error::Connection(_)),
        "unexpected error: {error}"
    );
    transport.close().await;
    server.await.unwrap();
}

async fn tcp_open_against(server_reply: Vec<u8>) -> Result<Transport, Error> {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        read_tcp_frame(&mut stream).await;
        stream.write_all(&server_reply).await.unwrap();
        stream.shutdown().await.ok();
    });
    let result = Transport::open("127.0.0.1", port, Protocol::Tcp, Duration::from_secs(2)).await;
    server.await.unwrap();
    result
}

#[tokio::test]
async fn tcp_handshake_rejects_invalid_server_info() {
    let cases: Vec<(&str, Vec<u8>)> = vec![
        (
            "short payload",
            frame(FrameBody::Other(0x0002), vec![0u8; 11]),
        ),
        (
            "wrong interface",
            server_info_frame(CLIENT_TCP_VERSION, 2, CLIENT_RCL_VERSION),
        ),
        (
            "wrong TCP major",
            server_info_frame(0x0200_0000, INTF_RCL, CLIENT_RCL_VERSION),
        ),
        (
            "wrong RCL major",
            server_info_frame(CLIENT_TCP_VERSION, INTF_RCL, 0x0200_0000),
        ),
        (
            "not server info",
            frame(FrameBody::Other(0x0001), vec![0u8; 12]),
        ),
        (
            "RCL response frame",
            frame(FrameBody::Response, vec![0x00, 0x01]),
        ),
    ];

    for (name, reply) in cases {
        let error = match tcp_open_against(reply).await {
            Ok(_) => panic!("handshake case '{name}' unexpectedly succeeded"),
            Err(error) => error,
        };
        assert!(
            matches!(error, Error::Connection(_)),
            "case '{name}' produced {error:?}"
        );
    }
}

#[tokio::test]
async fn tcp_handshake_accepts_a_longer_server_info_payload() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        read_tcp_frame(&mut stream).await;
        let mut body = Vec::new();
        body.extend_from_slice(&CLIENT_TCP_VERSION.to_le_bytes());
        body.extend_from_slice(&INTF_RCL.to_le_bytes());
        body.extend_from_slice(&0u16.to_le_bytes());
        body.extend_from_slice(&CLIENT_RCL_VERSION.to_le_bytes());
        body.extend_from_slice(&[0xaa; 8]);
        stream
            .write_all(&frame(FrameBody::Other(0x0002), body))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let transport = Transport::open("127.0.0.1", port, Protocol::Tcp, Duration::from_secs(2))
        .await
        .expect("server info above 12 bytes must be tolerated");
    drop(transport);
    server.await.unwrap();
}

#[tokio::test]
async fn tcp_timeout_closes_the_transport_to_prevent_desync() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        read_tcp_frame(&mut stream).await;
        // Deliberately send half a frame, then stay silent past the deadline:
        // the receiver buffers the partial frame, and a later response would
        // otherwise be stitched onto it.
        let header = [0x0c, 0x00, 0x00, 0x00, 0x11, 0x00, 0x00, 0x00];
        stream.write_all(&header).await.unwrap();
        stream.write_all(&[0x00, 0x2a]).await.unwrap();
        tokio::time::sleep(Duration::from_secs(60)).await;
    });

    let mut transport = Transport::open("127.0.0.1", port, Protocol::Tcp, Duration::from_secs(2))
        .await
        .unwrap();
    transport.send_request(&ping(0x2a)).await.unwrap();
    let error = transport
        .recv_response(0x2a, Instant::now() + Duration::from_millis(100))
        .await
        .unwrap_err();
    assert!(
        matches!(error, Error::Timeout(_)),
        "unexpected error: {error}"
    );
    assert!(
        transport.is_closed(),
        "a TCP timeout must close the transport so a partial frame cannot desync the next request"
    );
    let error = transport
        .send_request(&ping(0x2b))
        .await
        .expect_err("closed transport must reject the next request");
    assert!(
        matches!(error, Error::Connection(_)),
        "unexpected error: {error}"
    );
    transport.close().await;
    server.abort();
}

#[tokio::test]
async fn tcp_deadline_elapsed_returns_timeout() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        read_tcp_frame(&mut stream).await;
        // Keep the connection open but silent.
        tokio::time::sleep(Duration::from_secs(60)).await;
    });

    let mut transport = Transport::open("127.0.0.1", port, Protocol::Tcp, Duration::from_secs(2))
        .await
        .unwrap();
    transport.send_request(&ping(0x0c)).await.unwrap();

    // Freeze time only after the real loopback handshake has completed.
    tokio::time::pause();
    let error = transport
        .recv_response(0x0c, Instant::now() + Duration::from_secs(1))
        .await
        .unwrap_err();
    assert!(
        matches!(error, Error::Timeout(_)),
        "unexpected error: {error}"
    );
    transport.close().await;
    server.abort();
}

#[tokio::test]
async fn dropping_a_tcp_receive_future_does_not_lose_the_connection() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        read_tcp_frame(&mut stream).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        stream
            .write_all(&response_frame(0x07, 0, b"late"))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let mut transport = Transport::open("127.0.0.1", port, Protocol::Tcp, Duration::from_secs(2))
        .await
        .unwrap();
    transport.send_request(&ping(0x07)).await.unwrap();

    let deadline = Instant::now() + Duration::from_secs(2);
    tokio::select! {
        result = transport.recv_response(0x07, deadline) => {
            panic!("unexpected early response: {result:?}");
        }
        _ = tokio::time::sleep(Duration::from_millis(10)) => {}
    }

    let response = transport.recv_response(0x07, deadline).await.unwrap();
    assert_eq!(response.payload, b"late");
    transport.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn tcp_handshake_partial_frame_flood_respects_the_open_deadline() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        read_tcp_frame(&mut stream).await;
        // Declare the largest legal body but never finish it: keep drip-
        // feeding bytes so the receiver never sees a complete frame.
        let mut header = Vec::new();
        header.extend_from_slice(&0x40f8u32.to_le_bytes());
        header.extend_from_slice(&0x0002u32.to_le_bytes());
        stream.write_all(&header).await.unwrap();
        loop {
            if stream.write_all(&[0x01]).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_micros(100)).await;
        }
    });

    let started = std::time::Instant::now();
    let error =
        match Transport::open("127.0.0.1", port, Protocol::Tcp, Duration::from_millis(50)).await {
            Ok(_) => panic!("a never-completing handshake must not succeed"),
            Err(error) => error,
        };
    assert!(matches!(error, Error::Timeout(_)), "got {error}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "open must honour its own deadline, took {:?}",
        started.elapsed()
    );
    server.abort();
}

#[tokio::test]
async fn tcp_flood_of_notifications_cannot_outlive_the_deadline() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        read_tcp_frame(&mut stream).await;
        loop {
            if stream
                .write_all(&notify_frame(&[0x01, 0x00]))
                .await
                .is_err()
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    });

    let mut transport = Transport::open("127.0.0.1", port, Protocol::Tcp, Duration::from_secs(2))
        .await
        .unwrap();
    transport.send_request(&ping(0x01)).await.unwrap();
    tokio::time::pause();

    let deadline = Instant::now() + Duration::from_secs(1);
    let receive = transport.recv_response(0x01, deadline);
    let advance = async {
        tokio::time::advance(Duration::from_secs(2)).await;
    };
    let (result, ()) = tokio::join!(receive, advance);
    assert!(
        matches!(result, Err(Error::Timeout(_))),
        "unexpected result: {result:?}"
    );
    transport.close().await;
    server.abort();
}

#[tokio::test]
async fn tcp_flood_of_stale_responses_cannot_outlive_the_deadline() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        read_tcp_frame(&mut stream).await;
        loop {
            if stream
                .write_all(&response_frame(0x11, 0, b"stale"))
                .await
                .is_err()
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    });

    let mut transport = Transport::open("127.0.0.1", port, Protocol::Tcp, Duration::from_secs(2))
        .await
        .unwrap();
    transport.send_request(&ping(0x01)).await.unwrap();
    tokio::time::pause();

    let deadline = Instant::now() + Duration::from_secs(1);
    let receive = transport.recv_response(0x01, deadline);
    let advance = async {
        tokio::time::advance(Duration::from_secs(2)).await;
    };
    let (result, ()) = tokio::join!(receive, advance);
    assert!(
        matches!(result, Err(Error::Timeout(_))),
        "unexpected result: {result:?}"
    );
    transport.close().await;
    server.abort();
}

// ---------------------------------------------------------------------------
// UDP transport
// ---------------------------------------------------------------------------

/// Runs the NETASSIST connect/sync handshake from the server side and returns
/// the client's socket address.
async fn udp_handshake(socket: &UdpSocket) -> std::net::SocketAddr {
    udp_handshake_with_packlen(socket, DEFAULT_PACKLEN).await
}

/// Like [`udp_handshake`] but replies with a connect ack of `packet_len` bytes,
/// which becomes the client's negotiated PACKLEN.
async fn udp_handshake_with_packlen(socket: &UdpSocket, packet_len: usize) -> std::net::SocketAddr {
    let mut buffer = vec![0u8; MAX_PACKLEN];

    let (length, client) = socket.recv_from(&mut buffer).await.unwrap();
    assert_eq!(
        length, DEFAULT_PACKLEN,
        "connect request is padded to PACKLEN"
    );
    assert_eq!(buffer[0], 0x03, "connect request type");
    assert_eq!(buffer[1], 1, "connect protocol version");
    assert_eq!(u16::from_le_bytes([buffer[2], buffer[3]]), 1);
    let server_port = socket.local_addr().unwrap().port();
    assert_eq!(
        u16::from_le_bytes([buffer[4], buffer[5]]),
        server_port,
        "transmit port is the server port"
    );
    assert_eq!(
        u16::from_le_bytes([buffer[6], buffer[7]]),
        client.port(),
        "receive port is the client's source port"
    );
    assert_eq!(&buffer[8..16], MAGIC);
    assert!(buffer[16..].iter().all(|&byte| byte == 0));

    let mut ack = vec![0u8; packet_len];
    ack[0] = 0x13;
    ack[2..4].copy_from_slice(&1u16.to_le_bytes());
    ack[8..16].copy_from_slice(MAGIC);
    socket.send_to(&ack, client).await.unwrap();

    let (length, _) = socket.recv_from(&mut buffer).await.unwrap();
    assert_eq!(length, 16, "sync request length");
    assert_eq!(buffer[0], 0x02, "sync request type");
    assert_eq!(u16::from_le_bytes([buffer[2], buffer[3]]), 1);
    assert_eq!(&buffer[8..16], MAGIC);

    let mut sync_ack = [0u8; 16];
    sync_ack[0] = 0x12;
    sync_ack[2..4].copy_from_slice(&1u16.to_le_bytes());
    sync_ack[8..16].copy_from_slice(MAGIC);
    socket.send_to(&sync_ack, client).await.unwrap();

    let (length, _) = socket.recv_from(&mut buffer).await.unwrap();
    assert_eq!(length, 16, "sync back length");
    assert_eq!(buffer[0], 0x22, "sync back type");
    assert_eq!(&buffer[8..16], MAGIC);

    client
}

/// Receives one complete client data message and returns `(first_seq, rcl)`.
async fn udp_recv_message(socket: &UdpSocket) -> (u16, Vec<u8>) {
    let (first_seq, rcl, _) = udp_recv_message_counted(socket).await;
    (first_seq, rcl)
}

/// Like [`udp_recv_message`] but also reports the number of datagrams.
async fn udp_recv_message_counted(socket: &UdpSocket) -> (u16, Vec<u8>, usize) {
    let mut buffer = vec![0u8; MAX_PACKLEN];
    let mut payload = Vec::new();
    let mut first_seq = 0;
    let mut fragments = 0;
    loop {
        let (length, _) = socket.recv_from(&mut buffer).await.unwrap();
        assert!(length >= 4, "UDP header");
        assert_eq!(buffer[0], 0x11, "client data packet type");
        let flags = buffer[1];
        let seq = u16::from_le_bytes([buffer[2], buffer[3]]);
        if payload.is_empty() {
            first_seq = seq;
        }
        fragments += 1;
        payload.extend_from_slice(&buffer[4..length]);
        if flags == 0 {
            break;
        }
    }
    assert!(payload.len() >= 5, "client message carries a 5-byte prefix");
    assert_eq!(&payload[..5], &[0u8; 5], "client prefix is zeroed");
    (first_seq, payload[5..].to_vec(), fragments)
}

/// Sends one complete server data message, fragmenting it at `packet_len`.
async fn udp_send_message(
    socket: &UdpSocket,
    client: &std::net::SocketAddr,
    first_seq: u16,
    status: u8,
    id: u8,
    payload: &[u8],
    packet_len: usize,
) {
    let mut message = vec![0u8; 3]; // adaptation prefix before [status][id]
    message.push(status);
    message.push(id);
    message.extend_from_slice(payload);

    let chunk = packet_len - 4;
    let mut seq = first_seq;
    let mut offset = 0;
    loop {
        let end = (offset + chunk).min(message.len());
        let more = end < message.len();
        let mut datagram = vec![0x01, u8::from(more), 0, 0];
        datagram[2..4].copy_from_slice(&seq.to_le_bytes());
        datagram.extend_from_slice(&message[offset..end]);
        socket.send_to(&datagram, client).await.unwrap();
        seq = seq.wrapping_add(1);
        offset = end;
        if !more {
            break;
        }
    }
}

#[tokio::test]
async fn udp_round_trip_after_connect_and_sync() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server_port = socket.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let client = udp_handshake(&socket).await;
        let (seq, rcl) = udp_recv_message(&socket).await;
        assert_eq!(seq, 1, "first data fragment uses the initial transmit seq");
        assert_eq!(rcl, vec![0x02, 0x73, 0x00, 0x2a], "compact PING envelope");
        udp_send_message(&socket, &client, 1, 0, 0x2a, b"pong", DEFAULT_PACKLEN).await;
    });

    let mut transport = Transport::open(
        "127.0.0.1",
        server_port,
        Protocol::Udp,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    transport.send_request(&ping(0x2a)).await.unwrap();
    let response = transport
        .recv_response(0x2a, Instant::now() + Duration::from_secs(2))
        .await
        .unwrap();

    assert_eq!(response.status, 0);
    assert_eq!(response.id, 0x2a);
    assert_eq!(response.payload, b"pong");

    transport.close().await;
    transport.close().await;
    let error = transport
        .recv_response(0x2a, Instant::now() + Duration::from_secs(1))
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Connection(_)));
    server.await.unwrap();
}

#[tokio::test]
async fn udp_requests_are_fragmented_at_the_negotiated_packlen() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server_port = socket.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        // A 64-byte connect ack makes the client's PACKLEN 64, so a RCL
        // message larger than 60 bytes must span several datagrams.
        let client = udp_handshake_with_packlen(&socket, 64).await;

        let (seq, rcl, fragments) = udp_recv_message_counted(&socket).await;
        assert_eq!(seq, 1);
        // Compact envelope: 4-byte header + 100-byte payload = 104 bytes;
        // with the 5-byte client prefix that is 109 bytes over a 60-byte chunk.
        assert_eq!(rcl.len(), 104);
        assert_eq!(fragments, 2, "the request spans two datagrams");

        udp_send_message(&socket, &client, 1, 0, 0x01, b"ok", DEFAULT_PACKLEN).await;
    });

    let mut transport = Transport::open(
        "127.0.0.1",
        server_port,
        Protocol::Udp,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    let request = Request {
        command: 0x73,
        option: 0x00,
        id: 0x01,
        payload: vec![0x5a; 100],
    };
    transport.send_request(&request).await.unwrap();
    let response = transport
        .recv_response(0x01, Instant::now() + Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(response.payload, b"ok");
    transport.close().await;
    server.await.unwrap();
}

#[test]
fn udp_fragmentation_respects_packlen_boundaries() {
    for (length, expected_fragments, first_len, first_flags, last_len) in [
        (1019usize, 1usize, 1019usize, 0u8, 1019usize),
        (1020, 1, 1020, 0, 1020),
        (1021, 2, 1020, 1, 1),
    ] {
        let fragments = fragment_message(&vec![0u8; length], DEFAULT_PACKLEN, 7).unwrap();
        assert_eq!(fragments.len(), expected_fragments, "length {length}");
        assert_eq!(fragments[0].payload.len(), first_len);
        assert_eq!(fragments[0].flags, first_flags);
        assert_eq!(fragments[0].seq, 7);
        if expected_fragments > 1 {
            assert_eq!(fragments[1].payload.len(), last_len);
            assert_eq!(fragments[1].flags, 0);
            assert_eq!(fragments[1].seq, 8);
        }
    }

    // The hard cap is PCKLEN_MAX = 0x4000; above it fragmentation is refused.
    let at_cap = fragment_message(&vec![0u8; MAX_PACKLEN - 4], MAX_PACKLEN, 1).unwrap();
    assert_eq!(at_cap.len(), 1);
    assert_eq!(at_cap[0].payload.len(), MAX_PACKLEN - 4);
    let over_chunk = fragment_message(&vec![0u8; MAX_PACKLEN], MAX_PACKLEN, 1).unwrap();
    assert_eq!(over_chunk.len(), 2);
    assert!(
        over_chunk
            .iter()
            .all(|f| f.payload.len() <= MAX_PACKLEN - 4)
    );
    assert!(matches!(
        fragment_message(&[0u8], MAX_PACKLEN + 1, 1),
        Err(UdpError::InvalidPacketLen { .. })
    ));
    // A packet length of 4 leaves no room for payload and must not divide by
    // zero; a connect request below 16 bytes cannot hold its fixed fields.
    assert!(matches!(
        fragment_message(&[0u8], 4, 1),
        Err(UdpError::InvalidPacketLen { .. })
    ));
    assert!(matches!(
        encode_connect_request(20000, 50000, 1, 15),
        Err(UdpError::InvalidPacketLen { .. })
    ));
}

#[test]
fn udp_datagram_and_response_prefix_parsing() {
    let datagram = [0x11, 0x01, 0x34, 0x12, 0xaa, 0xbb];
    let parsed = parse_datagram(&datagram).unwrap();
    assert_eq!(parsed.packet_type, 0x11);
    assert_eq!(parsed.flags, 1);
    assert_eq!(parsed.seq, 0x1234);
    assert_eq!(parsed.payload, &[0xaa, 0xbb]);

    assert!(matches!(
        parse_datagram(&[0x11, 0x00]),
        Err(UdpError::Truncated { .. })
    ));

    // unverified: protocol-spec §4.2/§4.8 leaves the 3-byte UDP response
    // prefix undefined; the parser isolates it.
    assert_eq!(
        split_response(&[0, 0, 0, 0x00, 0x2a, 0xaa]).unwrap(),
        &[0x00, 0x2a, 0xaa]
    );
    assert!(matches!(
        split_response(&[0, 0]),
        Err(UdpError::Truncated { .. })
    ));
}

#[tokio::test]
async fn udp_missing_fragment_times_out() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server_port = socket.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let client = udp_handshake(&socket).await;
        udp_recv_message(&socket).await;

        // Only the first fragment of a two-fragment response.
        let mut message = vec![0u8; 3];
        message.push(0x00);
        message.push(0x03);
        message.extend_from_slice(&[0x5a; 1200]);
        let mut datagram = vec![0x01, 0x01, 0x00, 0x00];
        datagram[2..4].copy_from_slice(&1u16.to_le_bytes());
        datagram.extend_from_slice(&message[..1020]);
        socket.send_to(&datagram, client).await.unwrap();
        tokio::time::sleep(Duration::from_secs(2)).await;
    });

    let mut transport = Transport::open(
        "127.0.0.1",
        server_port,
        Protocol::Udp,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    transport.send_request(&ping(0x03)).await.unwrap();
    let error = transport
        .recv_response(0x03, Instant::now() + Duration::from_millis(200))
        .await
        .unwrap_err();
    assert!(
        matches!(error, Error::Timeout(_)),
        "unexpected error: {error}"
    );
    transport.close().await;
    server.abort();
}

#[tokio::test]
async fn udp_an_oversized_reassembly_costs_only_the_current_call() {
    // A fragment stream whose reassembly would exceed MAX_MESSAGE_LEN must
    // cost the current call (it can never complete), not the session: the
    // transport drops the partial assembly and keeps waiting within the
    // receive deadline, and a later request still completes.
    use lauterbach_trace32_mcp::wire::udp::MAX_MESSAGE_LEN;

    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server_port = socket.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let client = udp_handshake(&socket).await;
        udp_recv_message(&socket).await;

        // Far more fragment data than MAX_MESSAGE_LEN, with "more" flags
        // and no final fragment, so the assembly can never complete.
        let fragments = (MAX_MESSAGE_LEN / 1000) + 8;
        for seq in 1..=(fragments as u16) {
            let mut datagram = vec![0x01, 0x01, 0, 0];
            datagram[2..4].copy_from_slice(&seq.to_le_bytes());
            datagram.extend_from_slice(&[0x5a; 1000]);
            socket.send_to(&datagram, client).await.unwrap();
        }

        // The session must still answer a later request. The response
        // starts far ahead of the aborted expectation so the reassembler
        // accepts it as a fresh message.
        let (_, rcl) = udp_recv_message(&socket).await;
        assert_eq!(rcl, vec![0x02, 0x73, 0x00, 0x2b]);
        udp_send_message(&socket, &client, 100, 0, 0x2b, b"pong", DEFAULT_PACKLEN).await;
    });

    let mut transport = Transport::open(
        "127.0.0.1",
        server_port,
        Protocol::Udp,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    transport.send_request(&ping(0x03)).await.unwrap();
    let error = transport
        .recv_response(0x03, Instant::now() + Duration::from_millis(500))
        .await
        .unwrap_err();
    assert!(
        matches!(error, Error::Timeout(_)),
        "an oversized reassembly must cost the call, not the session: {error}"
    );

    // The same session answers the next request.
    transport.send_request(&ping(0x2b)).await.unwrap();
    let response = transport
        .recv_response(0x2b, Instant::now() + Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(response.status, 0);
    assert_eq!(response.id, 0x2b);
    assert_eq!(response.payload, b"pong");

    transport.close().await;
    server.abort();
}

#[tokio::test]
async fn udp_duplicate_fragments_are_ignored() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server_port = socket.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let client = udp_handshake(&socket).await;
        udp_recv_message(&socket).await;

        let mut message = vec![0u8; 3];
        message.push(0x00);
        message.push(0x04);
        message.extend_from_slice(&[0xab; 1500]);

        let first = &message[..1020];
        let second = &message[1020..];

        let mut fragment = vec![0x01, 0x01, 0x00, 0x00];
        fragment[2..4].copy_from_slice(&1u16.to_le_bytes());
        fragment.extend_from_slice(first);
        socket.send_to(&fragment, client).await.unwrap();
        socket.send_to(&fragment, client).await.unwrap(); // duplicate

        let mut fragment = vec![0x01, 0x00, 0x00, 0x00];
        fragment[2..4].copy_from_slice(&2u16.to_le_bytes());
        fragment.extend_from_slice(second);
        socket.send_to(&fragment, client).await.unwrap();
    });

    let mut transport = Transport::open(
        "127.0.0.1",
        server_port,
        Protocol::Udp,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    transport.send_request(&ping(0x04)).await.unwrap();
    let response = transport
        .recv_response(0x04, Instant::now() + Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(response.status, 0);
    assert_eq!(response.id, 0x04);
    assert_eq!(response.payload, vec![0xab; 1500]);
    transport.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn udp_notification_midway_through_a_multifragment_response_keeps_the_message() {
    // A notification arriving between fragments of a multi-fragment response
    // must not discard the fragments already received: the official receiver
    // restarts reception but the message in progress keeps its data
    // (protocol-spec §4.3). Dropping it would splice a truncated message.
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server_port = socket.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let client = udp_handshake(&socket).await;
        udp_recv_message(&socket).await;

        let mut message = vec![0u8; 3];
        message.push(0x00);
        message.push(0x05);
        message.extend_from_slice(&[0xcd; 1500]);

        let mut fragment = vec![0x01, 0x01, 0x00, 0x00];
        fragment[2..4].copy_from_slice(&1u16.to_le_bytes());
        fragment.extend_from_slice(&message[..1020]);
        socket.send_to(&fragment, client).await.unwrap();

        // Out-of-band notification in the middle of the message.
        let notification = [0x06, 0x00, 0x00, 0x00, 0x01, 0x00];
        socket.send_to(&notification, client).await.unwrap();

        let mut fragment = vec![0x01, 0x00, 0x00, 0x00];
        fragment[2..4].copy_from_slice(&2u16.to_le_bytes());
        fragment.extend_from_slice(&message[1020..]);
        socket.send_to(&fragment, client).await.unwrap();
    });

    let mut transport = Transport::open(
        "127.0.0.1",
        server_port,
        Protocol::Udp,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    transport.send_request(&ping(0x05)).await.unwrap();
    let response = transport
        .recv_response(0x05, Instant::now() + Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(response.status, 0);
    assert_eq!(response.id, 0x05);
    assert_eq!(response.payload, vec![0xcd; 1500]);
    transport.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn udp_notification_is_discarded_without_disturbing_the_response() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server_port = socket.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let client = udp_handshake(&socket).await;
        udp_recv_message(&socket).await;

        let notification = [0x06, 0x00, 0x00, 0x00, 0x01, 0x00];
        socket.send_to(&notification, client).await.unwrap();
        udp_send_message(
            &socket,
            &client,
            1,
            0,
            0x06,
            b"after-notify",
            DEFAULT_PACKLEN,
        )
        .await;
    });

    let mut transport = Transport::open(
        "127.0.0.1",
        server_port,
        Protocol::Udp,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    transport.send_request(&ping(0x06)).await.unwrap();
    let response = transport
        .recv_response(0x06, Instant::now() + Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(response.payload, b"after-notify");
    transport.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn udp_raw_response_is_used_when_the_stripped_form_is_a_keepalive() {
    // The 3-byte adaptation prefix is unverified (protocol-spec §4.2): if the
    // stripped bytes decode to a keepalive while the raw bytes decode to a
    // valid response for this request, the raw form must win.
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server_port = socket.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let client = udp_handshake(&socket).await;
        udp_recv_message(&socket).await;

        // message[0..3] is the (unverified) prefix; [0xfe][0x07] means the
        // stripped form decodes as a keepalive while the raw form decodes as
        // status 0, id 0x07.
        let message = [0x00u8, 0x07, 0x11, 0xfe, 0x07, b'p', b'o', b'n', b'g'];
        let mut datagram = vec![0x01, 0x00, 0x00, 0x00];
        datagram[2..4].copy_from_slice(&1u16.to_le_bytes());
        datagram.extend_from_slice(&message);
        socket.send_to(&datagram, client).await.unwrap();
    });

    let mut transport = Transport::open(
        "127.0.0.1",
        server_port,
        Protocol::Udp,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    transport.send_request(&ping(0x07)).await.unwrap();
    let response = transport
        .recv_response(0x07, Instant::now() + Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(response.status, 0);
    assert_eq!(response.id, 0x07);
    assert_eq!(
        response.payload,
        vec![0x11, 0xfe, 0x07, b'p', b'o', b'n', b'g']
    );
    transport.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn udp_raw_response_is_used_when_the_stripped_status_is_unknown() {
    // `Response::decode` accepts almost any buffer, so a stripped decode can
    // coincidentally carry the requested id with a payload-shifted status
    // byte. A candidate with a documented status (here the raw layout's
    // success) must win over one whose status the client cannot interpret.
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server_port = socket.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let client = udp_handshake(&socket).await;
        udp_recv_message(&socket).await;

        // message[0..3] is the (unverified) prefix. The stripped form is
        // [0x99][0x07][...]: matching id 0x07 with an undocumented status.
        // The raw form is [0x00][0x07][0x11][0x99][0x07]...: status 0,
        // id 0x07, and a text payload.
        let message = [0x00u8, 0x07, 0x11, 0x99, 0x07, b'o', b'k'];
        let mut datagram = vec![0x01, 0x00, 0x00, 0x00];
        datagram[2..4].copy_from_slice(&1u16.to_le_bytes());
        datagram.extend_from_slice(&message);
        socket.send_to(&datagram, client).await.unwrap();
    });

    let mut transport = Transport::open(
        "127.0.0.1",
        server_port,
        Protocol::Udp,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    transport.send_request(&ping(0x07)).await.unwrap();
    let response = transport
        .recv_response(0x07, Instant::now() + Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(response.status, 0);
    assert_eq!(response.id, 0x07);
    assert_eq!(response.payload, vec![0x11, 0x99, 0x07, b'o', b'k']);
    transport.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn udp_duplicate_replays_are_throttled_and_recover() {
    // A peer that bounces our own message start back at us must not drive a
    // resend livelock: a burst of duplicates triggers at most one replay,
    // and a later duplicate (after the throttle window) triggers another.
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server_port = socket.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let client = udp_handshake(&socket).await;
        udp_recv_message(&socket).await; // initial request

        // Complete response A (seq 1) with a *different* id so the client
        // keeps waiting, then five instant duplicates of it: the first
        // triggers one replay, the burst must not trigger five.
        udp_send_message(&socket, &client, 1, 0, 0x50, b"other", DEFAULT_PACKLEN).await;
        let duplicate = {
            let mut message = vec![0u8; 3];
            message.push(0x00);
            message.push(0x50);
            message.extend_from_slice(b"other");
            let mut datagram = vec![0x01, 0x00, 0x00, 0x00];
            datagram[2..4].copy_from_slice(&1u16.to_le_bytes());
            datagram.extend_from_slice(&message);
            datagram
        };
        for _ in 0..5 {
            socket.send_to(&duplicate, client).await.unwrap();
        }

        // The first duplicate triggers one replay (arrives quickly).
        let replay = udp_recv_message(&socket).await;
        assert_eq!(
            replay.0, 1,
            "the replayed request must carry the original sequence"
        );
        // Nothing more may arrive inside the throttle window.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut probe = [0u8; 2048];
        while let Ok((len, _)) = socket.try_recv_from(&mut probe) {
            assert_eq!(
                len, 0,
                "unexpected extra replays while the throttle window is open"
            );
        }

        // After the window, one more duplicate triggers the next replay.
        socket.send_to(&duplicate, client).await.unwrap();
        udp_recv_message(&socket).await;

        // Finally deliver the real response.
        udp_send_message(&socket, &client, 2, 0, 0x08, b"done", DEFAULT_PACKLEN).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    });

    let mut transport = Transport::open(
        "127.0.0.1",
        server_port,
        Protocol::Udp,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    transport.send_request(&ping(0x08)).await.unwrap();
    let response = transport
        .recv_response(0x08, Instant::now() + Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(response.status, 0);
    assert_eq!(response.id, 0x08);
    assert_eq!(response.payload, b"done");
    transport.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn udp_flood_of_notifications_cannot_outlive_the_deadline() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server_port = socket.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let client = udp_handshake(&socket).await;
        udp_recv_message(&socket).await;
        let notification = [0x06, 0x00, 0x00, 0x00, 0x01, 0x00];
        loop {
            if socket.send_to(&notification, client).await.is_err() {
                break;
            }
            tokio::task::yield_now().await;
        }
    });

    let mut transport = Transport::open(
        "127.0.0.1",
        server_port,
        Protocol::Udp,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    transport.send_request(&ping(0x07)).await.unwrap();
    tokio::time::pause();

    let deadline = Instant::now() + Duration::from_secs(1);
    let receive = transport.recv_response(0x07, deadline);
    let advance = async {
        tokio::time::advance(Duration::from_secs(2)).await;
    };
    let (result, ()) = tokio::join!(receive, advance);
    assert!(
        matches!(result, Err(Error::Timeout(_))),
        "unexpected result: {result:?}"
    );
    transport.close().await;
    server.abort();
}

#[tokio::test]
async fn udp_duplicate_of_the_last_message_start_retransmits_the_last_request() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server_port = socket.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let client = udp_handshake(&socket).await;

        // Request A and its single-fragment response (server seq 1).
        let (seq_a, rcl_a) = udp_recv_message(&socket).await;
        assert_eq!(seq_a, 1);
        assert_eq!(rcl_a, vec![0x02, 0x73, 0x00, 0x01]);
        udp_send_message(&socket, &client, 1, 0, 0x01, b"a", DEFAULT_PACKLEN).await;

        // Request B.
        let (seq_b, rcl_b) = udp_recv_message(&socket).await;
        assert_eq!(seq_b, 2, "second request starts after the first fragment");
        assert_eq!(rcl_b, vec![0x02, 0x73, 0x00, 0x02]);

        // Replay the first fragment of response A: its seq equals the start
        // sequence of the last completed message, which asks the client to
        // retransmit its last message (protocol-spec §4.3).
        let mut duplicate = vec![0x01, 0x00, 0x00, 0x00];
        duplicate[2..4].copy_from_slice(&1u16.to_le_bytes());
        duplicate.extend_from_slice(&[0u8; 3]);
        duplicate.extend_from_slice(&[0x00, 0x01, b'a']);
        socket.send_to(&duplicate, client).await.unwrap();

        let (retransmitted_seq, retransmitted) = udp_recv_message(&socket).await;
        assert_eq!(
            retransmitted_seq, seq_b,
            "retransmission keeps its sequence"
        );
        assert_eq!(retransmitted, rcl_b, "retransmission repeats the message");

        udp_send_message(&socket, &client, 2, 0, 0x02, b"b", DEFAULT_PACKLEN).await;
    });

    let mut transport = Transport::open(
        "127.0.0.1",
        server_port,
        Protocol::Udp,
        Duration::from_secs(2),
    )
    .await
    .unwrap();

    transport.send_request(&ping(0x01)).await.unwrap();
    let first = transport
        .recv_response(0x01, Instant::now() + Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(first.payload, b"a");

    transport.send_request(&ping(0x02)).await.unwrap();
    let second = transport
        .recv_response(0x02, Instant::now() + Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(second.payload, b"b");
    transport.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn udp_connect_refusal_is_a_connection_error() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server_port = socket.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let mut buffer = vec![0u8; MAX_PACKLEN];
        let (_, client) = socket.recv_from(&mut buffer).await.unwrap();
        let mut reply = [0u8; 16];
        reply[0] = 0x23;
        reply[8..16].copy_from_slice(MAGIC);
        socket.send_to(&reply, client).await.unwrap();
    });

    let error = match Transport::open(
        "127.0.0.1",
        server_port,
        Protocol::Udp,
        Duration::from_secs(2),
    )
    .await
    {
        Ok(_) => panic!("a 0x23 connect reply must be refused"),
        Err(error) => error,
    };
    assert!(matches!(error, Error::Connection(_)), "got {error}");
    server.await.unwrap();
}

#[tokio::test]
async fn udp_bad_connect_magic_is_a_connection_error() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server_port = socket.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let mut buffer = vec![0u8; MAX_PACKLEN];
        let (_, client) = socket.recv_from(&mut buffer).await.unwrap();
        let mut reply = [0u8; 16];
        reply[0] = 0x13;
        reply[8..16].copy_from_slice(b"WRONG\0\0\0");
        socket.send_to(&reply, client).await.unwrap();
    });

    let error = match Transport::open(
        "127.0.0.1",
        server_port,
        Protocol::Udp,
        Duration::from_secs(2),
    )
    .await
    {
        Ok(_) => panic!("a bad connect magic must be refused"),
        Err(error) => error,
    };
    assert!(matches!(error, Error::Connection(_)), "got {error}");
    server.await.unwrap();
}

#[tokio::test]
async fn udp_connect_skips_stray_datagrams_and_keeps_retrying() {
    // A garbage datagram arriving in the connect window (an old packet, a
    // notification, or noise) must not abort the retry loop: the real ACK
    // may follow on a later attempt, exactly as udp_sync tolerates.
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server_port = socket.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let mut buffer = vec![0u8; MAX_PACKLEN];

        // Attempt 1: answered with a well-formed packet of the wrong type.
        let (_, client) = socket.recv_from(&mut buffer).await.unwrap();
        let mut stray = [0u8; 16];
        stray[0] = 0x99;
        stray[8..16].copy_from_slice(MAGIC);
        socket.send_to(&stray, client).await.unwrap();

        // Attempt 2: answered with the right type but a wrong magic.
        let (_, client) = socket.recv_from(&mut buffer).await.unwrap();
        let mut stray = [0u8; 16];
        stray[0] = 0x13;
        stray[8..16].copy_from_slice(b"WRONG\0\0\0");
        socket.send_to(&stray, client).await.unwrap();

        // Attempt 3: the real ACK, then the normal sync exchange.
        let (length, client) = socket.recv_from(&mut buffer).await.unwrap();
        assert_eq!(length, DEFAULT_PACKLEN, "connect request is padded");
        assert_eq!(buffer[0], 0x03, "retried connect request");
        let mut ack = vec![0u8; DEFAULT_PACKLEN];
        ack[0] = 0x13;
        ack[2..4].copy_from_slice(&1u16.to_le_bytes());
        ack[8..16].copy_from_slice(MAGIC);
        socket.send_to(&ack, client).await.unwrap();

        let (_, _) = socket.recv_from(&mut buffer).await.unwrap();
        let mut sync_ack = [0u8; 16];
        sync_ack[0] = 0x12;
        sync_ack[2..4].copy_from_slice(&1u16.to_le_bytes());
        sync_ack[8..16].copy_from_slice(MAGIC);
        socket.send_to(&sync_ack, client).await.unwrap();
        let (_, _) = socket.recv_from(&mut buffer).await.unwrap();

        // A normal round trip proves the connection is healthy.
        let (_, rcl) = udp_recv_message(&socket).await;
        assert_eq!(rcl, vec![0x02, 0x73, 0x00, 0x2a]);
        udp_send_message(&socket, &client, 1, 0, 0x2a, b"ok", DEFAULT_PACKLEN).await;
    });

    let mut transport = Transport::open(
        "127.0.0.1",
        server_port,
        Protocol::Udp,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    transport.send_request(&ping(0x2a)).await.unwrap();
    let response = transport
        .recv_response(0x2a, Instant::now() + Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(response.payload, b"ok");
    transport.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn udp_a_lost_middle_fragment_costs_only_the_current_call() {
    // A lost fragment of a multi-fragment response desynchronises the
    // reassembler; the affected call times out, but the next call's
    // response must reassemble normally (forward progress, no wedge).
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server_port = socket.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let client = udp_handshake(&socket).await;
        udp_recv_message(&socket).await;

        // Response 1 spans fragments 1, 2, 3; fragment 2 is never sent.
        // The 1-byte tail fragment cannot decode as a response even after
        // the reassembler absorbs it, and must be skipped, not fatal.
        let mut message = vec![0u8; 3]; // adaptation prefix
        message.push(0x00); // status
        message.push(0x01); // id 1
        message.extend_from_slice(&[0x11; 2036]); // payload

        let mut fragment = vec![0x01, 0x01, 0x00, 0x00];
        fragment[2..4].copy_from_slice(&1u16.to_le_bytes());
        fragment.extend_from_slice(&message[..1020]);
        socket.send_to(&fragment, client).await.unwrap();
        // fragment 2 (seq 2) is lost

        let mut fragment = vec![0x01, 0x00, 0x00, 0x00];
        fragment[2..4].copy_from_slice(&3u16.to_le_bytes());
        fragment.extend_from_slice(&message[2040..]);
        socket.send_to(&fragment, client).await.unwrap();

        // Call 2's response: two fragments starting at server seq 4.
        let (seq, rcl) = udp_recv_message(&socket).await;
        assert_eq!(seq, 2, "client transmit sequence advances per message");
        assert_eq!(rcl, vec![0x02, 0x73, 0x00, 0x02]);
        udp_send_message(&socket, &client, 4, 0, 0x02, &[0x22; 1500], DEFAULT_PACKLEN).await;
    });

    let mut transport = Transport::open(
        "127.0.0.1",
        server_port,
        Protocol::Udp,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    transport.send_request(&ping(0x01)).await.unwrap();
    let error = transport
        .recv_response(0x01, Instant::now() + Duration::from_millis(200))
        .await
        .unwrap_err();
    assert!(
        matches!(error, Error::Timeout(_)),
        "the lost fragment must cost this call: {error}"
    );

    transport.send_request(&ping(0x02)).await.unwrap();
    let response = transport
        .recv_response(0x02, Instant::now() + Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(response.status, 0);
    assert_eq!(response.id, 0x02);
    assert_eq!(response.payload, vec![0x22; 1500]);
    transport.close().await;
    server.await.unwrap();
}

#[test]
fn reassembler_drops_an_ahead_tail_fragment_instead_of_completing_it() {
    // A final fragment arriving ahead while a message is partially assembled
    // is the tail of the interrupted message whose middle fragments were lost.
    // It must not complete into a fabricated message; the next genuine
    // message still reassembles.
    let mut reassembler = Reassembler::new(1);
    assert!(matches!(
        reassembler.accept(1, 0x01, b"head").unwrap(),
        Reassembly::Incomplete
    ));
    assert!(matches!(
        reassembler.accept(3, 0x00, b"tail").unwrap(),
        Reassembly::Stale
    ));
    assert!(matches!(
        reassembler.accept(4, 0x00, b"next").unwrap(),
        Reassembly::Complete(bytes) if bytes == b"next"
    ));
}

#[test]
fn reassembler_never_moves_its_expectation_backwards() {
    // A stale sequence behind the expectation (a reordered datagram, a late
    // fragment of the interrupted message, or garbage from an older session)
    // must be dropped without moving the expectation backwards: regressing
    // the expectation could let such fragments assemble into a fake message
    // or reopen the interrupted-message window.
    let mut reassembler = Reassembler::new(1);
    // Message fragments 1, 2 are interrupted: 1 arrives, then 3 jumps the
    // expectation forward over the gap at 2.
    assert!(matches!(
        reassembler.accept(1, 0x01, b"one").unwrap(),
        Reassembly::Incomplete
    ));
    assert!(matches!(
        reassembler.accept(3, 0x01, b"three").unwrap(),
        Reassembly::Incomplete
    ));
    assert_eq!(reassembler.expected_seq(), 4);

    // 0 is behind the expectation and 2 is the late fragment of the
    // interrupted message; both are dropped, expectation stays at 4.
    assert!(matches!(
        reassembler.accept(0, 0x00, b"zero").unwrap(),
        Reassembly::Stale
    ));
    assert_eq!(reassembler.expected_seq(), 4);
    assert!(matches!(
        reassembler.accept(2, 0x00, b"two").unwrap(),
        Reassembly::Stale
    ));
    assert_eq!(reassembler.expected_seq(), 4);

    // The real next message (3 was already accepted as its start, 4, 5
    // follow) still assembles cleanly.
    assert!(matches!(
        reassembler.accept(4, 0x01, b"four").unwrap(),
        Reassembly::Incomplete
    ));
    assert!(matches!(
        reassembler.accept(5, 0x00, b"five").unwrap(),
        Reassembly::Complete(bytes) if bytes == b"threefourfive"
    ));
}

#[tokio::test]
async fn udp_late_fragments_of_an_interrupted_message_are_dropped() {
    // Fragments of the interrupted message arriving after the reassembler
    // has detected the gap (reordered datagrams) must be dropped and must
    // not corrupt the next message.
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server_port = socket.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let client = udp_handshake(&socket).await;
        udp_recv_message(&socket).await;

        // Response 1: fragments 1, 2, 3; fragment 2 is delayed until after
        // fragment 3, i.e. it arrives after the client has detected the
        // gap. The 5-byte tail fragment decodes only to a foreign id.
        let mut message = vec![0u8; 3];
        message.push(0x00);
        message.push(0x01);
        message.extend_from_slice(&[0x33; 2040]);

        let mut fragment = vec![0x01, 0x01, 0x00, 0x00];
        fragment[2..4].copy_from_slice(&1u16.to_le_bytes());
        fragment.extend_from_slice(&message[..1020]);
        socket.send_to(&fragment, client).await.unwrap();

        let mut fragment = vec![0x01, 0x00, 0x00, 0x00];
        fragment[2..4].copy_from_slice(&3u16.to_le_bytes());
        fragment.extend_from_slice(&message[2040..]);
        socket.send_to(&fragment, client).await.unwrap();

        let mut fragment = vec![0x01, 0x01, 0x00, 0x00];
        fragment[2..4].copy_from_slice(&2u16.to_le_bytes());
        fragment.extend_from_slice(&message[1020..2040]);
        socket.send_to(&fragment, client).await.unwrap();

        // Call 2's response starts at server seq 4.
        let (_, rcl) = udp_recv_message(&socket).await;
        assert_eq!(rcl, vec![0x02, 0x73, 0x00, 0x02]);
        udp_send_message(&socket, &client, 4, 0, 0x02, &[0x44; 1500], DEFAULT_PACKLEN).await;
    });

    let mut transport = Transport::open(
        "127.0.0.1",
        server_port,
        Protocol::Udp,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    transport.send_request(&ping(0x01)).await.unwrap();
    let error = transport
        .recv_response(0x01, Instant::now() + Duration::from_millis(200))
        .await
        .unwrap_err();
    assert!(
        matches!(error, Error::Timeout(_)),
        "the interrupted message must cost this call: {error}"
    );

    transport.send_request(&ping(0x02)).await.unwrap();
    let response = transport
        .recv_response(0x02, Instant::now() + Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(response.status, 0);
    assert_eq!(response.id, 0x02);
    assert_eq!(response.payload, vec![0x44; 1500]);
    transport.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn udp_response_without_the_adaptation_prefix_still_decodes() {
    // The 3-byte UDP response prefix is unverified (protocol-spec §4.2 and
    // §4.8): a scripted response that omits it must still decode through
    // the raw-datagram fallback.
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server_port = socket.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let client = udp_handshake(&socket).await;
        udp_recv_message(&socket).await;

        // [status][id][payload] directly, without the 3-byte prefix.
        let message = [0x00, 0x2a, 0xaa];
        let mut datagram = vec![0x01, 0x00, 0x00, 0x00];
        datagram[2..4].copy_from_slice(&1u16.to_le_bytes());
        datagram.extend_from_slice(&message);
        socket.send_to(&datagram, client).await.unwrap();
    });

    let mut transport = Transport::open(
        "127.0.0.1",
        server_port,
        Protocol::Udp,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    transport.send_request(&ping(0x2a)).await.unwrap();
    let response = transport
        .recv_response(0x2a, Instant::now() + Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(response.status, 0);
    assert_eq!(response.id, 0x2a);
    assert_eq!(response.payload, vec![0xaa]);
    transport.close().await;
    server.await.unwrap();
}
