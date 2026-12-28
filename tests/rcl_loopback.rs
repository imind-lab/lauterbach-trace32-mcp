// SPDX-License-Identifier: Apache-2.0

//! Loopback contract tests for [`lauterbach_trace32_mcp::rcl::RclClient`].
//!
//! Every test uses a real loopback TCP socket. The mock server performs the
//! same wire handshake TRACE32 performs and then scripts the RCL request
//! frames and responses the test needs. No hardware is involved.

use std::time::Duration;

use lauterbach_trace32_mcp::config::Protocol;
use lauterbach_trace32_mcp::error::Error;
use lauterbach_trace32_mcp::model::{
    Address, Breakpoint, BreakpointImpl, BreakpointKind, RegisterWidth,
};
use lauterbach_trace32_mcp::rcl::RclClient;
use lauterbach_trace32_mcp::wire::{Frame, FrameBody, Writer};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const CLIENT_TCP_VERSION: u32 = 0x0100_0000;
const CLIENT_RCL_VERSION: u32 = 0x0100_0000;
const INTF_RCL: u16 = 0x0001;

fn frame(body: FrameBody, data: Vec<u8>) -> Vec<u8> {
    Frame { body, data }.encode().unwrap()
}

fn response_frame(id: u8, status: u8, payload: &[u8]) -> Vec<u8> {
    let mut data = vec![status, id];
    data.extend_from_slice(payload);
    frame(FrameBody::Response, data)
}

fn server_info_frame() -> Vec<u8> {
    let mut data = Vec::with_capacity(12);
    data.extend_from_slice(&CLIENT_TCP_VERSION.to_le_bytes());
    data.extend_from_slice(&INTF_RCL.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&CLIENT_RCL_VERSION.to_le_bytes());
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

/// Performs the server half of the TCP handshake, asserting the client-info
/// layout on the way.
///
/// `RclClient::connect` sends `T32_Attach(T32_DEV_ICE)` immediately after
/// the handshake (protocol-spec §1.1 step 4), so the shared server script
/// accepts it here once; the id counter resets afterwards, which keeps every
/// test's 1-based request ids unchanged.
async fn tcp_handshake(stream: &mut TcpStream) {
    tcp_handshake_raw(stream).await;

    // T32_Attach(T32_DEV_ICE) with id 1 must be the first RCL request.
    let (message_type, body) = read_tcp_frame(stream).await;
    assert_eq!(message_type, 0x0010, "attach RCL request frame");
    assert_eq!(
        body,
        vec![0x02, 0x71, 0x01, 0x01],
        "T32_Attach(T32_DEV_ICE) request"
    );
    stream
        .write_all(&response_frame(0x01, 0, &[]))
        .await
        .unwrap();
}

/// The transport handshake only, without the attach exchange; for tests that
/// script the attach request themselves.
async fn tcp_handshake_raw(stream: &mut TcpStream) {
    let (message_type, body) = read_tcp_frame(stream).await;
    assert_eq!(message_type, 0x0001, "client-info frame type");
    assert_eq!(body.len(), 32, "client-info payload is fixed at 32 bytes");
    assert_eq!(&body[0..4], &CLIENT_TCP_VERSION.to_le_bytes());
    assert_eq!(&body[4..6], &INTF_RCL.to_le_bytes());
    assert_eq!(&body[8..12], &CLIENT_RCL_VERSION.to_le_bytes());

    stream.write_all(&server_info_frame()).await.unwrap();
}

async fn bind_tcp() -> (TcpListener, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

async fn connect_client(port: u16) -> RclClient {
    RclClient::connect("127.0.0.1", port, Protocol::Tcp, Duration::from_secs(2))
        .await
        .unwrap()
}

fn address(access: Option<&str>, value: u64) -> Address {
    Address {
        access: access.map(str::to_owned),
        machine: None,
        space: None,
        value,
    }
}

fn memory_request_body(id: u8, command: u8, address: u32, access: u8, size: u16) -> Vec<u8> {
    let mut body = Vec::with_capacity(12);
    body.extend_from_slice(&[0x0a, 0x74, command, id]);
    body.extend_from_slice(&address.to_le_bytes());
    body.push(access);
    body.push(0x00);
    body.extend_from_slice(&size.to_le_bytes());
    body
}

/// `0x74/0x82` GetTraceState request: `[len=4][74][82][id][tracetype][0]`.
fn trace_state_request_body(id: u8, tracetype: u8) -> Vec<u8> {
    vec![4, 0x74, 0x82, id, tracetype, 0]
}

/// `0x74/0x83` ReadTrace request: `[len=14][74][83][id][tracetype][0]`
/// followed by `start:u32 LE`, `mask:u32 LE`, `count:u16 LE`.
fn trace_read_request_body(id: u8, tracetype: u8, start: u32, mask: u32, count: u16) -> Vec<u8> {
    let mut body = Vec::with_capacity(18);
    body.extend_from_slice(&[14, 0x74, 0x83, id, tracetype, 0]);
    body.extend_from_slice(&start.to_le_bytes());
    body.extend_from_slice(&mask.to_le_bytes());
    body.extend_from_slice(&count.to_le_bytes());
    body
}

/// Hand-written compact request for `0x72/0x04` and `0x72/0x05`:
/// `[len][72][option][id][BufferSize:u32 = 2048][text][NUL][pad]`.
fn text_request_body(id: u8, option: u8, text: &str) -> Vec<u8> {
    let payload_len = 4 + text.len() + 1;
    let length = u8::try_from(payload_len + 2).unwrap();
    let mut body = vec![length, 0x72, option, id];
    body.extend_from_slice(&2048u32.to_le_bytes());
    body.extend_from_slice(text.as_bytes());
    body.push(0);
    if body.len() % 2 == 1 {
        body.push(0);
    }
    body
}

/// Hand-written `0x04`/`0x05` response payload:
/// `[result_type or unused:u32][text length:u32][text]`.
fn function_payload(result_type: u32, text: &str) -> Vec<u8> {
    let mut payload = Vec::with_capacity(8 + text.len());
    payload.extend_from_slice(&result_type.to_le_bytes());
    payload.extend_from_slice(&(text.len() as u32).to_le_bytes());
    payload.extend_from_slice(text.as_bytes());
    payload
}

/// The exact `Breakpoint::encode` block for the default delete breakpoint:
/// A64 address 0x1000, PROGRAM/AUTO, size absent, action 0, enabled.
fn default_breakpoint_block() -> Vec<u8> {
    vec![
        0x68, 0x68, 0x34, 0x00, // "hh" + block length including "XX" (52)
        0x41, 0x44, // "AD"
        0x03, 0x00, // A64
        0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // 0x1000
        0x58, 0x58, // address block "XX"
        0x53, 0x5a, // "SZ"
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // size absent -> 0
        0x54, 0x59, // "TY"
        0x01, 0x00, 0x00, 0x00, // PROGRAM
        0x49, 0x4d, // "IM"
        0x00, 0x00, 0x00, 0x00, // AUTO
        0x43, 0x41, // "CA"
        0x00, 0x00, 0x00, 0x00, // action 0
        0x45, 0x4e, // "EN"
        0x01, 0x00, // enabled
        0x58, 0x58, // "XX"
    ]
}

/// Hand-written request for `0x74/0x45`: `[msgsize][74][45][id][set][00][block]`.
fn breakpoint_request_body(id: u8, set: u8) -> Vec<u8> {
    let block = default_breakpoint_block();
    let total = 4 + 2 + block.len();
    let mut body = vec![u8::try_from(total).unwrap(), 0x74, 0x45, id, set, 0x00];
    body.extend_from_slice(&block);
    if body.len() % 2 == 1 {
        body.push(0);
    }
    body
}

/// Hand-written 13-byte breakpoint-list record.
fn breakpoint_record(address: u32, enabled: bool, kind: u32, aux: u32) -> Vec<u8> {
    let mut record = Vec::with_capacity(13);
    record.extend_from_slice(&address.to_le_bytes());
    record.push(u8::from(enabled));
    record.extend_from_slice(&kind.to_le_bytes());
    record.extend_from_slice(&aux.to_le_bytes());
    record
}

fn register_read_request_body(id: u8, width_type: u16) -> Vec<u8> {
    // Hand-written R32/R64 parameter block for the name "R0":
    // [type][NM][len 4]["R0\0\0"][XX], then the whole-message length byte.
    let mut body = vec![0x10, 0x74, 0x25, id];
    body.extend_from_slice(&width_type.to_le_bytes());
    body.extend_from_slice(&[0x4e, 0x4d, 0x04, 0x00]);
    body.extend_from_slice(b"R0\0\0");
    body.extend_from_slice(&[0x58, 0x58]);
    body
}

#[tokio::test]
async fn ping_round_trips_over_a_real_tcp_connection_and_disconnect_is_idempotent() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (message_type, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(message_type, 0x0010, "RCL request frame");
        assert_eq!(body, vec![0x02, 0x73, 0x00, 0x01], "first request id is 1");
        stream
            .write_all(&response_frame(0x01, 0, &[]))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    client.ping().await.unwrap();
    client.disconnect().await.unwrap();
    client.disconnect().await.unwrap();
    let error = client.ping().await.unwrap_err();
    assert!(matches!(error, Error::Connection(_)));
    server.await.unwrap();
}

/// `RclClient::connect` must send `T32_Attach(T32_DEV_ICE)` as the first RCL
/// request after the transport handshake (protocol-spec §1.1 step 4): without
/// it the session stays on the `"::"` basic-OS channel where every
/// `0x74` device command is disabled and never answered.
#[tokio::test]
async fn connect_sends_t32_attach_before_the_first_application_request() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake_raw(&mut stream).await;

        // First request after the handshake: T32_Attach, DeviceSpecifier 1.
        let (message_type, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(message_type, 0x0010, "RCL request frame");
        assert_eq!(
            body,
            vec![0x02, 0x71, 0x01, 0x01],
            "connect must send T32_Attach(T32_DEV_ICE) with id 1"
        );
        stream
            .write_all(&response_frame(0x01, 0, &[]))
            .await
            .unwrap();

        // The attach consumed id 1; the counter resets, so the first
        // application request (ping) is id 1 again.
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, vec![0x02, 0x73, 0x00, 0x01], "ping after attach");
        stream
            .write_all(&response_frame(0x01, 0, &[]))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    client.ping().await.unwrap();
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

/// A rejected attach must surface as a connection error from `connect`.
#[tokio::test]
async fn connect_fails_when_t32_attach_is_rejected() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake_raw(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, vec![0x02, 0x71, 0x01, 0x01], "T32_Attach request");
        stream
            .write_all(&response_frame(0x01, 0xff, &[]))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let error = RclClient::connect("127.0.0.1", port, Protocol::Tcp, Duration::from_secs(2))
        .await
        .unwrap_err();
    assert!(
        matches!(error, Error::Connection(_)),
        "expected a connection error, got {error:?}"
    );
    server.await.unwrap();
}

#[tokio::test]
async fn read_memory_splits_at_2048_bytes_and_advances_the_address() {
    let total = 2048u32 * 2 + 100;
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let sizes = [2048u16, 2048, 100];
        for (index, size) in sizes.into_iter().enumerate() {
            let id = (index + 1) as u8;
            let (message_type, body) = read_tcp_frame(&mut stream).await;
            assert_eq!(message_type, 0x0010);
            assert_eq!(body.len(), 12, "ReadMemory request is 12 bytes");
            let expected_address = 0x1000 + index as u32 * 2048;
            assert_eq!(
                body,
                memory_request_body(id, 0x30, expected_address, 0x00, size),
                "chunk {index}"
            );
            let payload = vec![(index + 1) as u8; usize::from(size)];
            stream
                .write_all(&response_frame(id, 0, &payload))
                .await
                .unwrap();
        }
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    let data = client
        .read_memory(&address(Some("D"), 0x1000), total)
        .await
        .unwrap();
    assert_eq!(data.len(), total as usize);
    assert!(data[..2048].iter().all(|byte| *byte == 1));
    assert!(data[2048..4096].iter().all(|byte| *byte == 2));
    assert!(data[4096..].iter().all(|byte| *byte == 3));

    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn read_memory_stops_after_a_short_response_without_erroring() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, memory_request_body(1, 0x30, 0x2000, 0x00, 16));

        // Only three bytes arrive although sixteen were requested.
        stream
            .write_all(&response_frame(1, 0, &[0xaa, 0xbb, 0xcc]))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    let data = client
        .read_memory(&address(None, 0x2000), 16)
        .await
        .unwrap();
    assert_eq!(data, vec![0xaa, 0xbb, 0xcc]);

    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn memory_access_p_maps_to_one_and_invalid_arguments_send_nothing() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(
            body,
            memory_request_body(1, 0x30, 0x1000, 0x01, 4),
            "P: access class is 1"
        );
        stream
            .write_all(&response_frame(1, 0, &[0x11, 0x22, 0x33, 0x44]))
            .await
            .unwrap();

        // The invalid access class and the out-of-range address must not send
        // anything; disconnect closes the socket instead.
        let mut buffer = [0u8; 8];
        assert_eq!(stream.read(&mut buffer).await.unwrap(), 0);
    });

    let mut client = connect_client(port).await;
    let data = client
        .read_memory(&address(Some("P"), 0x1000), 4)
        .await
        .unwrap();
    assert_eq!(data, vec![0x11, 0x22, 0x33, 0x44]);

    let error = client
        .read_memory(&address(Some("X"), 0x1000), 4)
        .await
        .unwrap_err();
    assert!(matches!(error, Error::InvalidArgument(_)));

    let error = client
        .read_memory(&address(None, u64::from(u32::MAX) + 1), 4)
        .await
        .unwrap_err();
    assert!(matches!(error, Error::InvalidArgument(_)));

    let error = client
        .write_memory(&address(None, u64::from(u32::MAX) + 1), &[0xaa])
        .await
        .unwrap_err();
    assert!(matches!(error, Error::InvalidArgument(_)));

    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn status_two_and_status_113_map_to_function_errors() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, vec![0x02, 0x74, 0x10, 0x01]);
        stream
            .write_all(&response_frame(1, 2, b"target is running\0"))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, vec![0x02, 0x73, 0x00, 0x02]);
        stream
            .write_all(&response_frame(2, 113, b"operation failed\0"))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;

    let error = client.target_state().await.unwrap_err();
    assert!(
        matches!(&error, Error::Function(text) if text == "target is running"),
        "unexpected error: {error:?}"
    );
    assert_eq!(error.category(), "FunctionError");

    let error = client.ping().await.unwrap_err();
    assert!(
        matches!(&error, Error::Function(text) if text == "operation failed"),
        "unexpected error: {error:?}"
    );
    assert_eq!(error.category(), "FunctionError");

    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn target_state_reads_the_first_byte_and_rejects_an_empty_payload() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, vec![0x02, 0x74, 0x10, 0x01]);
        stream.write_all(&response_frame(1, 0, &[2])).await.unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, vec![0x02, 0x74, 0x10, 0x02]);
        stream.write_all(&response_frame(2, 0, &[])).await.unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    let state = client.target_state().await.unwrap();
    assert_eq!(state.0, 2);
    assert_eq!(state.as_str(), "stopped");
    assert!(state.is_stopped());

    let error = client.target_state().await.unwrap_err();
    match error {
        Error::Api { code, detail } => {
            assert_eq!(code, 0);
            assert_eq!(detail.as_deref(), Some("empty get_state response"));
        }
        other => panic!("expected Api, got {other:?}"),
    }

    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn execute_error_text_is_read_from_the_structured_payload() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(1, 0x04, "Go"));
        // Real T32 shape: unused u32, length u32, then the error text.
        let payload = function_payload(0, "PRACTICE boom");
        stream
            .write_all(&response_frame(1, 90, &payload))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    let error = client.execute("Go").await.unwrap_err();
    match &error {
        Error::Command(text) => assert_eq!(text, "PRACTICE boom"),
        other => panic!("expected Command, got {other:?}"),
    }
    assert_eq!(error.category(), "CommandError");

    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn execute_success_text_is_read_from_payload_offset_four_and_eight() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(1, 0x04, "OK"));

        // Declared length is 4; trailing bytes after the text are ignored.
        let mut payload = function_payload(0, "done");
        payload.extend_from_slice(b"ignored");
        stream
            .write_all(&response_frame(1, 0, &payload))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    assert_eq!(client.execute("OK").await.unwrap(), "done");

    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn evaluate_decodes_the_typed_result_and_fn1_error_text() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(1, 0x05, "answer"));
        // 0x0004 = hex value; the text is the string representation.
        let payload = function_payload(0x0004, "0x2a");
        stream
            .write_all(&response_frame(1, 0, &payload))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(2, 0x05, "Register(ESR_EL1)"));
        let payload = function_payload(0, "unknown register name");
        stream
            .write_all(&response_frame(2, 90, &payload))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    assert_eq!(client.evaluate("answer").await.unwrap(), json!(42));

    let error = client.evaluate("Register(ESR_EL1)").await.unwrap_err();
    assert!(
        matches!(&error, Error::Function(text) if text == "unknown register name"),
        "unexpected error: {error:?}"
    );
    assert_eq!(error.category(), "FunctionError");

    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn a_keepalive_frame_before_the_response_does_not_change_the_result() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, vec![0x02, 0x73, 0x00, 0x01]);
        stream
            .write_all(&response_frame(1, 0xfe, b"keepalive"))
            .await
            .unwrap();
        stream
            .write_all(&response_frame(1, 0, b"real"))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    client.ping().await.unwrap();
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn read_register_uses_the_object_envelope_and_falls_back_through_widths() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        // First attempt: R64 (wire type 3), rejected with FN3 = 92.
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, register_read_request_body(1, 3));
        stream
            .write_all(&response_frame(1, 92, b"not found\0"))
            .await
            .unwrap();

        // Second attempt: R32 (wire type 2), answered with a register object.
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, register_read_request_body(2, 2));

        let mut payload = Writer::new();
        payload.u16_le(RegisterWidth::R32.wire_type());
        payload.u16_le(u16::from_le_bytes(*b"NM"));
        payload.u16_le(4);
        payload.bytes(b"R0\0\0");
        payload.u16_le(u16::from_le_bytes(*b"LA"));
        payload.bytes(&[0x78, 0x56, 0x34, 0x12]);
        payload.u16_le(u16::from_le_bytes(*b"XX"));
        stream
            .write_all(&response_frame(2, 0, &payload.into_inner()))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    let register = client.read_register("R0").await.unwrap();
    assert_eq!(register.name.as_deref(), Some("R0"));
    assert_eq!(register.width, RegisterWidth::R32);
    assert_eq!(register.bytes, vec![0x78, 0x56, 0x34, 0x12]);

    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn write_register_sends_the_parameter_block_then_raw_value_bytes() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(
            body,
            vec![
                0x14, 0x74, 0x26, 0x01, // total 20, RegisterObjWrite, id 1
                0x02, 0x00, // R32
                0x4e, 0x4d, 0x04, 0x00, b'R', b'0', 0x00, 0x00, // "NM" + "R0\0\0"
                0x58, 0x58, // "XX"
                0x78, 0x56, 0x34, 0x12, // raw value bytes
            ]
        );
        stream.write_all(&response_frame(1, 0, &[])).await.unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    client
        .write_register("R0", &[0x78, 0x56, 0x34, 0x12])
        .await
        .unwrap();
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn set_and_delete_breakpoints_send_the_set_byte_and_message_size() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, breakpoint_request_body(1, 1));
        stream.write_all(&response_frame(1, 0, &[])).await.unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, breakpoint_request_body(2, 0));
        stream.write_all(&response_frame(2, 0, &[])).await.unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    let bp = Breakpoint {
        address: address(None, 0x1000),
        kind: BreakpointKind::Program,
        imp: BreakpointImpl::Auto,
        size: None,
        action: 0,
        enabled: true,
        core: None,
    };
    client.set_breakpoint(&bp).await.unwrap();
    client
        .delete_breakpoint(&address(None, 0x1000), BreakpointKind::Program)
        .await
        .unwrap();
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn list_breakpoints_decodes_records_and_ignores_an_incomplete_tail() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, vec![0x04, 0x74, 0x64, 0x01, 0x77, 0x00]);

        let records = [
            breakpoint_record(0x1000, true, 1, 0),
            breakpoint_record(0x2000, false, 2, 1),
            breakpoint_record(0x3000, true, 4, 4),
            breakpoint_record(0x4000, false, 6, 2),
        ];
        let mut payload = vec![0x05, 0x00]; // count = 5
        for record in &records {
            payload.extend_from_slice(record);
        }
        payload.extend_from_slice(&[0xaa; 7]); // incomplete fifth record
        stream
            .write_all(&response_frame(1, 0, &payload))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    let breakpoints = client.list_breakpoints().await.unwrap();
    assert_eq!(breakpoints.len(), 4);

    let expected = [
        (
            0x1000u64,
            true,
            BreakpointKind::Program,
            BreakpointImpl::Auto,
        ),
        (0x2000, false, BreakpointKind::Read, BreakpointImpl::Soft),
        (0x3000, true, BreakpointKind::Write, BreakpointImpl::Hard),
        (
            0x4000,
            false,
            BreakpointKind::ReadWrite,
            BreakpointImpl::OnChip,
        ),
    ];
    for (bp, (value, enabled, kind, imp)) in breakpoints.iter().zip(expected) {
        assert_eq!(bp.address.value, value);
        assert_eq!(bp.enabled, enabled);
        assert_eq!(bp.kind, kind);
        assert_eq!(bp.imp, imp);
        assert_eq!(bp.size, None);
        assert_eq!(bp.action, 0);
        assert_eq!(bp.core, None);
    }

    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn symbol_by_name_uses_the_object_envelope_and_reports_missing() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(
            body,
            vec![
                0x02, 0x74, 0x68, 0x01, // fixed length byte 2, SymbolQueryObj, id 1
                0x12, 0x00, // msgsize = 18 = 6 + block length
                0x4e, 0x4d, 0x06, 0x00, b'm', b'a', b'i', b'n', 0x00, 0x00, 0x58, 0x58,
            ]
        );

        let payload = vec![
            0x41, 0x44, // "AD"
            0x02, 0x00, 0x00, 0x10, 0x00, 0x00, // A32 address 0x1000
            0x58, 0x58, // address "XX"
            0x4e, 0x4d, 0x06, 0x00, b'm', b'a', b'i', b'n', 0x00, 0x00, // name
            0x53, 0x5a, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // size 4
            0x58, 0x58,
        ];
        stream
            .write_all(&response_frame(1, 0, &payload))
            .await
            .unwrap();

        // Segment "missing": a payload holding only "XX" decodes to no tags.
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(
            body,
            vec![
                0x02, 0x74, 0x68, 0x02, 0x14, 0x00, 0x4e, 0x4d, 0x08, 0x00, b'm', b'i', b's', b's',
                b'i', b'n', b'g', 0x00, 0x58, 0x58,
            ]
        );
        stream
            .write_all(&response_frame(2, 0, &[0x58, 0x58]))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    let symbol = client.symbol_by_name("main").await.unwrap().unwrap();
    assert_eq!(symbol.name, "main");
    assert_eq!(
        symbol.address.as_ref().map(|address| address.value),
        Some(0x1000)
    );
    assert_eq!(symbol.size, Some(4));
    assert_eq!(symbol.path, None);

    assert!(client.symbol_by_name("missing").await.unwrap().is_none());

    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn symbol_by_address_sends_address_and_max_length_and_maps_empty_to_none() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(
            body,
            vec![
                0x0a, 0x74, 0x67, 0x01, 0x34, 0x12, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00
            ]
        );
        stream
            .write_all(&response_frame(1, 0, b"main\0ignored"))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(
            body,
            vec![
                0x0a, 0x74, 0x67, 0x02, 0x78, 0x56, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00
            ]
        );
        stream.write_all(&response_frame(2, 0, &[])).await.unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    let symbol = client
        .symbol_by_address(&address(None, 0x1234))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(symbol.name, "main");
    assert_eq!(
        symbol.address.as_ref().map(|address| address.value),
        Some(0x1234)
    );
    assert_eq!(symbol.size, None);
    assert_eq!(symbol.path, None);

    assert!(
        client
            .symbol_by_address(&address(None, 0x5678))
            .await
            .unwrap()
            .is_none()
    );

    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn read_and_write_variable_use_practice_text_and_the_variable_family() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(1, 0x05, "Var.VALUE(counter)"));
        stream
            .write_all(&response_frame(1, 0, &function_payload(0x0004, "0x2a")))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(2, 0x04, "Var.Assign counter=5"));
        stream.write_all(&response_frame(2, 0, &[])).await.unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(3, 0x05, "Var.VALUE(bad)"));
        stream
            .write_all(&response_frame(
                3,
                90,
                &function_payload(0, "unknown variable"),
            ))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(4, 0x04, "Var.Assign bad=1"));
        stream
            .write_all(&response_frame(
                4,
                90,
                &function_payload(0, "assignment failed"),
            ))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    assert_eq!(client.read_variable("counter").await.unwrap(), json!(42));
    client.write_variable("counter", "5").await.unwrap();

    let error = client.read_variable("bad").await.unwrap_err();
    assert!(
        matches!(&error, Error::Variable(text) if text == "unknown variable"),
        "unexpected error: {error:?}"
    );
    assert_eq!(error.category(), "VariableError");

    let error = client.write_variable("bad", "1").await.unwrap_err();
    assert!(
        matches!(&error, Error::Variable(text) if text == "assignment failed"),
        "unexpected error: {error:?}"
    );
    assert_eq!(error.category(), "VariableError");

    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn last_message_skips_the_four_byte_message_type() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, vec![0x02, 0x76, 0x00, 0x01]);

        let mut payload = vec![0x01, 0x00, 0x00, 0x00]; // message type 1
        payload.extend_from_slice(b"Breakpoint configuration invalid\0ignored");
        stream
            .write_all(&response_frame(1, 0, &payload))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    assert_eq!(
        client.last_message().await.unwrap(),
        "Breakpoint configuration invalid"
    );

    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn message_returns_the_truncated_type_and_handles_short_payloads() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        // The official C API stores the 32-bit wire type in a uint16_t, so
        // 0x0001_0002 is reported as 2.
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, vec![0x02, 0x76, 0x00, 0x01]);
        let mut payload = 0x0001_0002u32.to_le_bytes().to_vec();
        payload.extend_from_slice(b"halted\0ignored");
        stream
            .write_all(&response_frame(1, 0, &payload))
            .await
            .unwrap();

        // Fewer than four bytes: no type field, text starts at offset 0.
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, vec![0x02, 0x76, 0x00, 0x02]);
        stream
            .write_all(&response_frame(2, 0, b"hi"))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;

    let message = client.message().await.unwrap();
    assert_eq!(message.kind, 2);
    assert_eq!(message.text, "halted");

    let message = client.message().await.unwrap();
    assert_eq!(message.kind, 0);
    assert_eq!(message.text, "hi");

    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn write_memory_keeps_the_fixed_length_ten_and_pads_the_data() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (message_type, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(message_type, 0x0010);
        assert_eq!(
            body,
            vec![
                0x0a, 0x74, 0x31, 0x01, // fixed len 10, WriteMemory, id 1
                0x00, 0x20, 0x00, 0x00, // address 0x2000
                0x00, 0x00, // access D, reserved
                0x05, 0x00, // size 5
                b'h', b'e', b'l', b'l', b'o', // data, not counted by len
                0x00, // one pad byte for the odd total
            ]
        );
        stream.write_all(&response_frame(1, 0, &[])).await.unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    client
        .write_memory(&address(Some("D"), 0x2000), b"hello")
        .await
        .unwrap();
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn zero_length_reads_and_empty_writes_send_nothing() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        // No RCL request may arrive; disconnect closes the socket instead.
        let mut buffer = [0u8; 8];
        let read = stream.read(&mut buffer).await.unwrap();
        assert_eq!(read, 0, "expected EOF without any request frame");
    });

    let mut client = connect_client(port).await;
    assert!(
        client
            .read_memory(&address(Some("D"), 0x1000), 0)
            .await
            .unwrap()
            .is_empty()
    );
    client
        .write_memory(&address(Some("D"), 0x1000), &[])
        .await
        .unwrap();
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn trace_state_round_trip() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (message_type, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(message_type, 0x0010);
        assert_eq!(body, trace_state_request_body(1, 0), "tracetype 0");

        // 16-byte payload: state at [0], total/min/max at [4]/[8]/[12] as
        // u32 (official INBUFFER[n+4] = payload[n]).
        let mut payload = Vec::with_capacity(16);
        payload.push(2); // state = triggered
        payload.extend_from_slice(&[0, 0, 0]); // reserved padding
        payload.extend_from_slice(&65536u32.to_le_bytes());
        payload.extend_from_slice(&10u32.to_le_bytes());
        payload.extend_from_slice(&99u32.to_le_bytes());
        stream
            .write_all(&response_frame(1, 0, &payload))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    let (state, size, min, max) = client.trace_state(0).await.unwrap();
    assert_eq!((state, size, min, max), (2, 65536, 10, 99));

    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn trace_read_sends_chunked_requests() {
    const RECORD_LEN: usize = 64; // mask 0xFFFF → 16 bits × 4 bytes
    const PER_CHUNK: u16 = 64; // 4096 / 64 records per request
    let total = 3000u16;

    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let mut remaining = total;
        let mut start: u32 = 0;
        let mut index = 1u8;
        while remaining > 0 {
            let count = remaining.min(PER_CHUNK);
            let (message_type, body) = read_tcp_frame(&mut stream).await;
            assert_eq!(message_type, 0x0010);
            assert_eq!(
                body,
                trace_read_request_body(index, 0, start, 0xFFFF, count),
                "chunk at start {start}"
            );

            let payload = vec![index; usize::from(count) * RECORD_LEN];
            stream
                .write_all(&response_frame(index, 0, &payload))
                .await
                .unwrap();
            remaining -= count;
            start += u32::from(count);
            index += 1;
        }
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    let data = client.trace_read(0, 0, total, 0xFFFF).await.unwrap();
    assert_eq!(data.len(), usize::from(total) * RECORD_LEN);
    // 47 requests: 46 full chunks of 64 plus a trailing chunk of 56.
    assert_eq!(data[64..68], [1, 1, 1, 1], "first record bytes");
    let last = data.len() - RECORD_LEN;
    assert_eq!(data[last..last + 4], [47, 47, 47, 47], "last record bytes");

    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn reset_cpu_sends_zero_length_payload() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (message_type, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(message_type, 0x0010);
        assert_eq!(body, vec![2, 0x74, 0x11, 1], "4-byte reset request");
        stream.write_all(&response_frame(1, 0, &[])).await.unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    client.reset_cpu().await.unwrap();

    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn stop_practice_sends_execute_practice_zero_sub() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (message_type, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(message_type, 0x0010);
        assert_eq!(body, vec![2, 0x72, 0x00, 1]);
        stream.write_all(&response_frame(1, 0, &[])).await.unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    client.stop_practice().await.unwrap();

    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn practice_state_decodes_running_flag() {
    // Running: single payload byte 1.
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, vec![2, 0x72, 0x03, 1]);
        stream.write_all(&response_frame(1, 0, &[1])).await.unwrap();
        stream.shutdown().await.ok();
    });
    let mut client = connect_client(port).await;
    assert!(client.practice_state().await.unwrap());
    client.disconnect().await.unwrap();
    server.await.unwrap();

    // Not running: single payload byte 0.
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, vec![2, 0x72, 0x03, 1]);
        stream.write_all(&response_frame(1, 0, &[0])).await.unwrap();
        stream.shutdown().await.ok();
    });
    let mut client = connect_client(port).await;
    assert!(!client.practice_state().await.unwrap());
    client.disconnect().await.unwrap();
    server.await.unwrap();

    // Empty payload: typed API error, not a panic.
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        let (_, _) = read_tcp_frame(&mut stream).await;
        stream.write_all(&response_frame(1, 0, &[])).await.unwrap();
        stream.shutdown().await.ok();
    });
    let mut client = connect_client(port).await;
    let error = client.practice_state().await.unwrap_err();
    assert!(matches!(error, Error::Api { .. }), "{error:?}");
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn window_content_rejects_a_command_that_overflows_the_length_byte() {
    // The CompactLen envelope carries the request length in one byte; a
    // command past 240 bytes (15 + len > 255) must be an argument error
    // before anything reaches the wire, not a wrapped length that
    // desynchronizes the protocol.
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        // The argument error must return before anything reaches the wire;
        // the client disconnects without a request ever being written.
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    let long_command = "L".repeat(241);
    match client.window_content(&long_command, 4096, 0, 0x41).await {
        Err(Error::InvalidArgument(message)) => assert_eq!(
            message,
            "window command is too long (241 bytes; the RCL length byte allows at most 240)"
        ),
        Err(other) => panic!("expected InvalidArgument, got {other:?}"),
        Ok(_) => panic!("expected InvalidArgument, got success"),
    }

    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn window_content_round_trip() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (message_type, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(message_type, 0x0010);
        // len = 15 + strlen("List"); requested/offset/print_code as u32 LE.
        let mut expected = vec![19, 0x74, 0x70, 1];
        expected.extend_from_slice(&4096u32.to_le_bytes());
        expected.extend_from_slice(&0u32.to_le_bytes());
        expected.extend_from_slice(&0x41u32.to_le_bytes()); // ASCII
        expected.extend_from_slice(b"List\0");
        expected.push(0); // odd-length bodies are padded for frame alignment
        assert_eq!(body, expected);

        let mut payload = Vec::new();
        payload.extend_from_slice(&13u32.to_le_bytes()); // actual byte count
        payload.extend_from_slice(b"Hello, World!");
        stream
            .write_all(&response_frame(1, 0, &payload))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    let (text, bytes_read) = client.window_content("List", 4096, 0, 0x41).await.unwrap();
    assert_eq!(text, "Hello, World!");
    assert_eq!(bytes_read, 13);

    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn lua_execute_round_trip() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (message_type, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(message_type, 0x0010);
        let mut expected = vec![0x00, 0x74, 0xB0, 1];
        let filename = b"demo.lua";
        let input = b"Hi";
        expected.extend_from_slice(&(filename.len() as u16).to_le_bytes());
        expected.extend_from_slice(&(input.len() as u16).to_le_bytes());
        expected.extend_from_slice(&2048u16.to_le_bytes()); // output len
        expected.push(1); // mode: execute
        expected.push(0); // reserved byte (official OUTBUFFER[11], untransmitted value)
        expected.extend_from_slice(filename);
        expected.extend_from_slice(input);
        assert_eq!(body, expected);

        let output = b"out!";
        stream
            .write_all(&response_frame(1, 0, output))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    let output = client
        .lua_execute("demo.lua", 1, b"Hi", 2048)
        .await
        .unwrap();
    assert_eq!(output, b"out!");

    client.disconnect().await.unwrap();
    server.await.unwrap();
}

/// `0x74/0x37` AddressTranslate(64): the request carries the fixed header
/// `[len=2][74][37][id][queryid:u16][msgsize:u16][translation:u16]` followed
/// by the A64 address block; the response payload is the translated block.
#[tokio::test]
async fn address_translate_round_trip() {
    let input = address(Some("D"), 0x0800_4000);
    let address_block = {
        let mut writer = Writer::new();
        input.encode(0, &mut writer).unwrap();
        writer.into_inner()
    };
    let message_size = 10 + address_block.len();

    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        let mut expected = Vec::with_capacity(10 + address_block.len());
        expected.extend_from_slice(&[0x02, 0x74, 0x37, 0x01]);
        expected.extend_from_slice(&0u16.to_le_bytes()); // query id
        expected.extend_from_slice(&(message_size as u16).to_le_bytes());
        expected.extend_from_slice(&0x0001u16.to_le_bytes()); // physical
        expected.extend_from_slice(&address_block);
        assert_eq!(body, expected);

        // The translated address comes back as A64 block "D:0x08004000".
        let mut block = Writer::new();
        address(Some("D"), 0x0800_4000)
            .encode(0, &mut block)
            .unwrap();
        stream
            .write_all(&response_frame(1, 0, &block.into_inner()))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    let translated = client.address_translate(&input, 0x0001).await.unwrap();
    assert_eq!(translated.access.as_deref(), Some("D"));
    assert_eq!(translated.value, 0x0800_4000);

    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn window_content_tolerates_a_payload_shorter_than_four_bytes() {
    // A status-0 window-content response with fewer than four payload bytes
    // has no `actual` count field; it must yield an empty text, not panic.
    for payload in [
        &[][..],
        &[0xaa][..],
        &[0xaa, 0xbb][..],
        &[0xaa, 0xbb, 0xcc][..],
    ] {
        let (listener, port) = bind_tcp().await;
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            tcp_handshake(&mut stream).await;
            read_tcp_frame(&mut stream).await;
            stream
                .write_all(&response_frame(1, 0, payload))
                .await
                .unwrap();
            stream.shutdown().await.ok();
        });

        let mut client = connect_client(port).await;
        let (text, bytes_read) = client.window_content("List", 4096, 0, 0x41).await.unwrap();
        assert_eq!(text, "", "payload {payload:02x?}");
        assert_eq!(bytes_read, 0, "payload {payload:02x?}");
        client.disconnect().await.unwrap();
        server.await.unwrap();
    }
}

#[tokio::test]
async fn an_oversized_command_is_rejected_without_killing_the_connection() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        // Only the second (normal) command reaches the wire: the oversized
        // one is rejected client-side and sends nothing. The rejected call
        // still allocated its request id, so this one is id 2.
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(2, 0x04, "OK"));
        stream
            .write_all(&response_frame(2, 0, &function_payload(0, "done")))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    let error = client.execute(&"A".repeat(20000)).await.unwrap_err();
    match &error {
        Error::InvalidArgument(text) => assert!(text.contains("16000"), "{text}"),
        other => panic!("expected InvalidArgument, got {other:?}"),
    }

    // The same connection still serves the next call.
    assert_eq!(client.execute("OK").await.unwrap(), "done");
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn zero_timeout_still_transmits_and_returns_immediately() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        // The fire-and-forget command reaches the wire...
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(1, 0x04, "DO script.cmm"));
        stream.write_all(&response_frame(1, 0, &[])).await.unwrap();

        // ... and the next call still round-trips: the unread response for
        // the first request is discarded by id.
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(2, 0x04, "GO"));
        stream
            .write_all(&response_frame(2, 0, &function_payload(0, "went")))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    let result = client
        .execute_practice_with_timeout("DO script.cmm", Some(Duration::ZERO))
        .await
        .unwrap();
    assert_eq!(result, "", "fire-and-forget reports an empty result text");

    assert_eq!(client.execute("GO").await.unwrap(), "went");
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn zero_timeout_never_waits_for_a_response() {
    // A stalled server must not delay the fire-and-forget call, and the
    // zero-timeout call must not damage the connection for later calls.
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(1, 0x04, "DO silent.cmm"));
        // Never answer.
        tokio::time::sleep(Duration::from_secs(600)).await;
    });

    let mut client = connect_client(port).await;
    let started = std::time::Instant::now();
    let result = client
        .execute_practice_with_timeout("DO silent.cmm", Some(Duration::ZERO))
        .await
        .unwrap();
    assert_eq!(result, "");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "fire-and-forget must not wait for a response"
    );

    // The connection is still healthy: the follow-up call times out on the
    // response wait, it does not fail as a closed transport.
    let error = client.execute("GO").await.unwrap_err();
    assert!(
        matches!(&error, Error::Timeout(_)),
        "unexpected error: {error}"
    );

    client.disconnect().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn memory_ranges_crossing_the_u32_boundary_are_rejected_before_any_request() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        // Both calls must fail locally: no request frame may arrive before the
        // disconnect closes the socket.
        let mut buffer = [0u8; 8];
        let read = stream.read(&mut buffer).await.unwrap();
        assert_eq!(read, 0, "expected EOF without any request frame");
    });

    let mut client = connect_client(port).await;
    let start = u64::from(u32::MAX) - 1;
    match client.read_memory(&address(Some("D"), start), 4).await {
        Err(Error::InvalidArgument(message)) => {
            assert!(message.contains("32-bit"), "unexpected message: {message}");
        }
        other => panic!("expected InvalidArgument, got {other:?}"),
    }
    match client
        .write_memory(&address(Some("D"), start), &[1, 2, 3, 4])
        .await
    {
        Err(Error::InvalidArgument(message)) => {
            assert!(message.contains("32-bit"), "unexpected message: {message}");
        }
        other => panic!("expected InvalidArgument, got {other:?}"),
    }
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn read_memory_rejects_lengths_above_16_mib_without_sending() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        // No RCL request may arrive; disconnect closes the socket instead.
        let mut buffer = [0u8; 8];
        let read = stream.read(&mut buffer).await.unwrap();
        assert_eq!(read, 0, "expected EOF without any request frame");
    });

    let mut client = connect_client(port).await;
    let error = client
        .read_memory(&address(Some("D"), 0x1000), 16 * 1024 * 1024 + 1)
        .await
        .unwrap_err();
    match &error {
        Error::InvalidArgument(text) => assert!(text.contains("16777216"), "{text}"),
        other => panic!("expected InvalidArgument, got {other:?}"),
    }
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn trace_read_stops_on_a_short_response() {
    // mask 0xFFFF → 64-byte records, 64 per request. Request 96 records:
    // the first chunk comes back full, the second only ten — the buffer
    // has run out, so the client must keep the whole records that arrived
    // and stop, instead of advancing past records the server never sent.
    const RECORD_LEN: usize = 64;
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        let count = u16::from_le_bytes(body[14..16].try_into().unwrap());
        assert_eq!(count, 64, "first chunk requests 64 records");
        stream
            .write_all(&response_frame(1, 0, &vec![1u8; 64 * RECORD_LEN]))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        let count = u16::from_le_bytes(body[14..16].try_into().unwrap());
        assert_eq!(count, 32, "second chunk requests the remaining 32");
        let start = u32::from_le_bytes(body[6..10].try_into().unwrap());
        assert_eq!(start, 64, "start advances by the requested chunk");
        stream
            .write_all(&response_frame(2, 0, &vec![2u8; 10 * RECORD_LEN]))
            .await
            .unwrap();

        // No third request: the client must stop after the short chunk.
        let mut buffer = [0u8; 8];
        assert_eq!(
            stream.read(&mut buffer).await.unwrap(),
            0,
            "no third request may follow a short chunk"
        );
    });

    let mut client = connect_client(port).await;
    let data = client.trace_read(0, 0, 96, 0xFFFF).await.unwrap();
    assert_eq!(data.len(), 74 * RECORD_LEN, "64 full + 10 short records");
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn trace_read_keeps_every_response_frame_within_the_protocol_maximum() {
    // The `LINE_SBLOCK` chunk bound is a *record-data* bound: the response
    // payload is `status + id + TRACE_READ_BLOCK`, and the frame adds its own
    // 8-byte header plus the alignment padding. Assert the whole encoded frame
    // stays inside `MAX_FRAME_BODY` for every mask the tool layer accepts (a
    // non-empty mask means at least one selected bit, so 4 bytes of record
    // data at minimum and 128 at maximum) and for a small requested count.
    const FRAME_LIMIT: usize = lauterbach_trace32_mcp::wire::MAX_FRAME_BODY;
    for bits in 1..=32u32 {
        let mask = if bits == 32 {
            u32::MAX
        } else {
            (1u32 << bits) - 1
        };
        let record_bytes = lauterbach_trace32_mcp::model::trace_record_bytes(mask);
        assert_eq!(record_bytes, 4 * bits, "record size for mask {mask:#x}");

        let (listener, port) = bind_tcp().await;
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            tcp_handshake(&mut stream).await;

            let (message_type, body) = read_tcp_frame(&mut stream).await;
            assert_eq!(message_type, 0x0010);
            assert_eq!(
                body,
                trace_read_request_body(1, 0, 0, mask, 8),
                "request for mask {mask:#x}"
            );

            // Answer with the full chunk the request asked for, so the
            // response is as large as `trace_read` can ever produce.
            let count = u16::from_le_bytes(body[14..16].try_into().unwrap());
            let payload = vec![1u8; usize::from(count) * record_bytes as usize];
            stream
                .write_all(&response_frame(1, 0, &payload))
                .await
                .unwrap();
            let mut buffer = [0u8; 8];
            assert_eq!(
                stream.read(&mut buffer).await.unwrap(),
                0,
                "mask {mask:#x} needs exactly one request"
            );
        });

        let mut client = connect_client(port).await;
        let data = client.trace_read(0, 0, 8, mask).await.unwrap();
        assert_eq!(data.len(), 8 * record_bytes as usize);

        // Recompute the frame the mock server just sent: an 8-byte header plus
        // `[status][id]` plus the record data, padded to a multiple of eight.
        let body_len = 2 + 8 * record_bytes as usize;
        let padded = (8 + body_len + 7) & !7;
        assert!(
            padded <= FRAME_LIMIT,
            "mask {mask:#x} produces a {padded}-byte response frame, over the {FRAME_LIMIT}-byte protocol maximum"
        );

        client.disconnect().await.unwrap();
        server.await.unwrap();
    }
}

#[tokio::test]
async fn trace_read_truncates_an_overlong_response() {
    // A peer must not be able to inflate the record stream beyond the
    // requested count: extra payload bytes beyond chunk_count × record
    // bytes are dropped, exactly like read_memory ignores extra bytes.
    const RECORD_LEN: usize = 64; // mask 0xFFFF
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        let (_, body) = read_tcp_frame(&mut stream).await;
        let count = u16::from_le_bytes(body[14..16].try_into().unwrap());
        assert_eq!(count, 4, "per_chunk is capped by the requested count");
        // Six records arrive although only four were requested.
        stream
            .write_all(&response_frame(1, 0, &vec![7u8; 6 * RECORD_LEN]))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    let data = client.trace_read(0, 0, 4, 0xFFFF).await.unwrap();
    assert_eq!(data.len(), 4 * RECORD_LEN, "only the requested records");
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn lua_execute_rejects_sizes_that_do_not_fit_the_wire_fields() {
    // filename_len/input_len are u16 wire fields; sizes above must be
    // rejected before the request is built instead of silently wrapping.
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        let mut buffer = [0u8; 8];
        assert_eq!(
            stream.read(&mut buffer).await.unwrap(),
            0,
            "no request may be sent"
        );
    });

    let mut client = connect_client(port).await;
    let long_name = "a".repeat(u16::MAX as usize + 1);
    let error = client.lua_execute(&long_name, 1, b"Hi", 2048).await;
    match error {
        Err(Error::InvalidArgument(text)) => {
            assert!(text.contains("filename"), "{text}")
        }
        Err(other) => panic!("expected InvalidArgument, got {other:?}"),
        Ok(_) => panic!("an oversized filename must be rejected"),
    }
    let error = client
        .lua_execute("demo.lua", 1, &vec![0u8; u16::MAX as usize + 1], 2048)
        .await;
    match error {
        Err(Error::InvalidArgument(text)) => {
            assert!(text.contains("input"), "{text}")
        }
        Err(other) => panic!("expected InvalidArgument, got {other:?}"),
        Ok(_) => panic!("an oversized input must be rejected"),
    }
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn write_memory_rejects_a_total_above_the_read_cap() {
    // The write path chunks like the read path; a total above
    // MAX_MEMORY_READ_TOTAL would mean tens of thousands of round trips
    // while holding the instance lock, so it is rejected up front.
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        let mut buffer = [0u8; 8];
        assert_eq!(
            stream.read(&mut buffer).await.unwrap(),
            0,
            "no request may be sent"
        );
    });

    let mut client = connect_client(port).await;
    let oversized = vec![0u8; 16 * 1024 * 1024 + 1];
    let error = client
        .write_memory(&address(Some("D"), 0x1000), &oversized)
        .await
        .unwrap_err();
    match &error {
        Error::InvalidArgument(text) => assert!(text.contains("16777216"), "{text}"),
        other => panic!("expected InvalidArgument, got {other:?}"),
    }
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

/// MMU translation failure comes back as `Error::Api` with the FN1 status
/// and the official error text.
#[tokio::test]
async fn address_translate_fail_maps_to_0x10b0() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body[0], 0x02);
        assert_eq!(&body[1..3], &[0x74, 0x37]);
        stream
            .write_all(&response_frame(1, 0x5a, &[]))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let mut client = connect_client(port).await;
    let input = address(None, 0x1234);
    let error = client.address_translate(&input, 0x0001).await.unwrap_err();
    match error {
        Error::Api { code, detail } => {
            assert_eq!(code, 0x5a, "FN1 status is carried in the u8 code");
            assert_eq!(detail.as_deref(), Some("MMU translation failed"));
        }
        other => panic!("expected Api, got {other:?}"),
    }

    client.disconnect().await.unwrap();
    server.await.unwrap();
}
