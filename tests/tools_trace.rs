// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the trace analysis tools `get_trace_state` and
//! `read_trace`.
//!
//! A scripted mock RCL server drives the handlers in-process. The tests pin
//! the frozen result shapes (state name text, record field rendering), the
//! default parameter encoding (`tracetype=0`), the `count` range check, and
//! the not-connected contract.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use lauterbach_trace32_mcp::config::{Config, Protocol};
use lauterbach_trace32_mcp::error::Error;
use lauterbach_trace32_mcp::rcl::RclClient;
use lauterbach_trace32_mcp::tools::instance::ClientSlot;
use lauterbach_trace32_mcp::tools::{self, ToolContext, ToolOutput};
use lauterbach_trace32_mcp::wire::{Frame, FrameBody};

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

/// Read one frame, returning `None` once the peer closes the connection.
async fn try_read_tcp_frame(stream: &mut TcpStream) -> Option<(u32, Vec<u8>)> {
    let mut header = [0u8; 8];
    if stream.read_exact(&mut header).await.is_err() {
        return None;
    }
    let length = u32::from_le_bytes(header[0..4].try_into().unwrap()) as usize;
    let message_type = u32::from_le_bytes(header[4..8].try_into().unwrap());

    let mut data = vec![0u8; length];
    if stream.read_exact(&mut data).await.is_err() {
        return None;
    }
    let padded = (8 + length + 7) & !7;
    let padding = padded - 8 - length;
    if padding > 0 {
        let mut pad = vec![0u8; padding];
        if stream.read_exact(&mut pad).await.is_err() {
            return None;
        }
    }
    Some((message_type, data))
}

async fn tcp_handshake(stream: &mut TcpStream) {
    let (message_type, body) = read_tcp_frame(stream).await;
    assert_eq!(message_type, 0x0001, "client-info frame type");
    assert_eq!(body.len(), 32, "client-info payload is fixed at 32 bytes");
    assert_eq!(&body[0..4], &CLIENT_TCP_VERSION.to_le_bytes());
    assert_eq!(&body[4..6], &INTF_RCL.to_le_bytes());
    assert_eq!(&body[8..12], &CLIENT_RCL_VERSION.to_le_bytes());

    stream.write_all(&server_info_frame()).await.unwrap();

    // `RclClient::connect` sends T32_Attach(T32_DEV_ICE) right after
    // the handshake (protocol-spec §1.1 step 4); accept it here so the
    // test's scripted traffic and 1-based request ids stay unchanged.
    let (message_type, body) = read_tcp_frame(stream).await;
    assert_eq!(message_type, 0x0010, "attach request frame");
    assert_eq!(body, vec![0x02, 0x71, 0x01, 0x01], "T32_Attach request");
    stream
        .write_all(&response_frame(0x01, 0, &[]))
        .await
        .unwrap();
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

fn test_config() -> Config {
    Config {
        host: "localhost".to_owned(),
        port: 20000,
        protocol: Protocol::Tcp,
        timeout: Duration::from_secs(60),
        execution_policy: lauterbach_trace32_mcp::tools::policy::ExecutionPolicy::Unrestricted,
        t32_dir: "~/t32".into(),
        hints: None,
        cache_dir: "~/.cache/lauterbach-trace32-mcp".into(),
        skills: Vec::new(),
        bind: None,
        token: None,
        allow_origins: Vec::new(),
        instances: Vec::new(),
        verbose: 0,
    }
}

fn context_without_client() -> ToolContext {
    ToolContext {
        client: ClientSlot::standalone(20000),
        config: Arc::new(test_config()),
        pdf_program: None,
    }
}

async fn call(name: &str, context: &ToolContext, arguments: Value) -> Result<ToolOutput, Error> {
    let definition = tools::registry()
        .iter()
        .find(|definition| definition.name == name)
        .expect("tool must be registered");
    let fresh = ToolContext {
        client: context.client.clone(),
        config: Arc::clone(&context.config),
        pdf_program: None,
    };
    (definition.handler)(fresh, arguments).await
}

fn json_output(output: ToolOutput) -> Value {
    match output {
        ToolOutput::Json(value) => value,
        ToolOutput::Text(text) => panic!("expected a JSON result, got text {text:?}"),
    }
}

/// Raw decoded client request, enough to assert the trace payload layout.
#[derive(Debug, Clone)]
struct Request {
    id: u8,
    command: u8,
    option: u8,
    body: Vec<u8>,
}

fn parse_request(body: &[u8]) -> Request {
    assert!(body.len() >= 4, "RCL request is too short: {body:?}");
    Request {
        id: body[3],
        command: body[1],
        option: body[2],
        body: body.to_vec(),
    }
}

/// Serve requests until the client disconnects, delegating each response.
/// The closure sees every request body so tests can assert the wire layout.
async fn run_server(
    listener: TcpListener,
    mut respond: impl FnMut(&Request) -> Option<(u8, Vec<u8>)> + Send + 'static,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        while let Some((_, body)) = try_read_tcp_frame(&mut stream).await {
            let request = parse_request(&body);
            match respond(&request) {
                Some((status, payload)) => {
                    stream
                        .write_all(&response_frame(request.id, status, &payload))
                        .await
                        .unwrap();
                }
                None => break,
            }
        }
    })
}

async fn disconnect(context: &ToolContext) -> RclClient {
    context
        .client
        .lock()
        .await
        .take()
        .expect("client must still be connected")
}

/// The `0x74/0x82` get-trace-state response payload: state byte, three
/// reserved bytes, then the total size and min/max record numbers as `u32`.
fn trace_state_payload(state: u8, size: u32, min: u32, max: u32) -> Vec<u8> {
    let mut payload = Vec::with_capacity(16);
    payload.push(state);
    payload.extend_from_slice(&[0, 0, 0]);
    payload.extend_from_slice(&size.to_le_bytes());
    payload.extend_from_slice(&min.to_le_bytes());
    payload.extend_from_slice(&max.to_le_bytes());
    payload
}

/// Two 64-byte records for mask 0xFFFF: record 0's chunk for bit `b` holds
/// `[b, 0, 0, 0]` (realistic values); record 1's chunks are all
/// `[0xFF; 4]` (status `-1`, every field saturated), so the two records are
/// distinguishable and the decoder's record walk is exercised.
fn two_records_mask_ffff() -> Vec<u8> {
    let mut data = Vec::with_capacity(128);
    for bit in 0..16u8 {
        data.extend_from_slice(&[bit, 0, 0, 0]);
    }
    for _ in 0..16 {
        data.extend_from_slice(&[0xFF; 4]);
    }
    data
}

// ---------------------------------------------------------------------------
// get_trace_state
// ---------------------------------------------------------------------------

#[tokio::test]
async fn get_trace_state_returns_frozen_shape() {
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        assert_eq!((request.command, request.option), (0x74, 0x82));
        assert_eq!(request.body.len(), 6, "fixed request size");
        assert_eq!(&request.body[4..6], &[0, 0], "tracetype and padding");
        Some((0, trace_state_payload(1, 65536, 10, 99)))
    })
    .await;

    let context = connected_context(port).await;
    let output = call("get_trace_state", &context, json!({})).await.unwrap();
    assert_eq!(
        json_output(output),
        json!({
            "tracetype": 0,
            "state": 1,
            "state_name": "armed",
            "size": 65536,
            "record_min": 10,
            "record_max": 99,
        })
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn get_trace_state_sends_the_requested_tracetype() {
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        assert_eq!((request.command, request.option), (0x74, 0x82));
        assert_eq!(request.body[4], 5, "tracetype 5 = PowerProbe");
        Some((0, trace_state_payload(0, 0, 0, 0)))
    })
    .await;

    let context = connected_context(port).await;
    let output = call("get_trace_state", &context, json!({"tracetype": 5}))
        .await
        .unwrap();
    assert_eq!(json_output(output)["tracetype"], json!(5));

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

// ---------------------------------------------------------------------------
// read_trace
// ---------------------------------------------------------------------------

#[tokio::test]
async fn read_trace_rejects_mask_bits_above_31() {
    let (listener, port) = bind_tcp().await;
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&requests);
    let server = run_server(listener, move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        None
    })
    .await;

    let context = connected_context(port).await;
    let result = call("read_trace", &context, json!({"mask": 0x1_0000_0001i64})).await;
    match result {
        Err(Error::InvalidArgument(message)) => {
            assert!(
                message.contains("'mask' must fit the 32 record field bits"),
                "unexpected message: {message}"
            );
        }
        Ok(_) => panic!("64-bit masks with bits above 31 must be rejected"),
        Err(other) => panic!("expected InvalidArgument, got {other:?}"),
    }
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "no RCL request may be sent"
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn read_trace_rejects_mask_zero_without_a_request() {
    // mask 0 selects no record field: every record would decode to zero
    // bytes and the tool would answer 'records: []' while the trace buffer
    // has data — silently useless. Reject it like the out-of-range masks.
    let (listener, port) = bind_tcp().await;
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&requests);
    let server = run_server(listener, move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        None
    })
    .await;

    let context = connected_context(port).await;
    let result = call("read_trace", &context, json!({"mask": 0})).await;
    match result {
        Err(Error::InvalidArgument(message)) => {
            assert!(
                message.contains("'mask' must select at least one record field bit"),
                "unexpected message: {message}"
            );
        }
        Ok(_) => panic!("mask 0 must be rejected"),
        Err(other) => panic!("expected InvalidArgument, got {other:?}"),
    }
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "no RCL request may be sent"
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn read_trace_decodes_records_and_keeps_the_status_field() {
    let (listener, port) = bind_tcp().await;
    let facts = Arc::new(StdMutex::new(Vec::new()));
    let seen_facts = Arc::clone(&facts);
    let server = run_server(listener, move |request| {
        assert_eq!((request.command, request.option), (0x74, 0x83));
        assert_eq!(request.body.len(), 16, "fixed request size");
        assert_eq!(&request.body[5..6], &[0], "padding");
        // start_record at [6..10] is followed by the mask at [10..14].
        let start = u32::from_le_bytes(request.body[6..10].try_into().unwrap());
        let mask = u32::from_le_bytes(request.body[10..14].try_into().unwrap());
        let count = u16::from_le_bytes(request.body[14..16].try_into().unwrap());
        seen_facts.lock().unwrap().push((start, mask, count));
        Some((0, two_records_mask_ffff()))
    })
    .await;

    let context = connected_context(port).await;
    let output = call("read_trace", &context, json!({"count": 2}))
        .await
        .unwrap();
    let value = json_output(output);

    assert_eq!(value["tracetype"], json!(0));
    assert_eq!(value["start_record"], json!(0));
    assert_eq!(value["count"], json!(2));
    let records = value["records"].as_array().expect("records array");
    assert_eq!(records.len(), 2, "two records requested and returned");
    assert_eq!(records[0]["status"], json!(0));
    assert_eq!(
        records[0]["timestamp"],
        json!(0x0000_0003_0000_0002u64),
        "timestamp = bit2 low, bit3 high"
    );
    assert_eq!(
        records[0]["logical_addr"],
        json!("0x0000000900000008"),
        "logical address = bits 8+9"
    );
    assert_eq!(
        records[0]["data"],
        json!([12, 0, 0, 0, 13, 0, 0, 0]),
        "data = bits 12+13 chunks"
    );
    assert_eq!(records[1]["status"], json!(-1), "status block keeps -1");
    assert_eq!(
        records[1]["timestamp"],
        json!(u64::MAX),
        "saturated second record"
    );

    let (start, mask, count) = facts.lock().unwrap()[0];
    assert_eq!((start, mask, count), (0u32, 0xFFFFu32, 2));

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn read_trace_reports_a_fewer_records_when_the_response_is_short() {
    // `count` echoes what the caller asked for; a short response means the
    // trace buffer ran out. The tool must not error and must not claim the
    // missing records: `records` simply carries fewer entries. Asserting the
    // exact result shape pins the "no truncation signal" contract that
    // docs/tool-spec.md's `read_trace` section states normatively.
    let (listener, port) = bind_tcp().await;
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&requests);
    let server = run_server(listener, move |request| {
        assert_eq!((request.command, request.option), (0x74, 0x83));
        seen.fetch_add(1, Ordering::SeqCst);
        // 16-byte records (mask 0x3, bits 0+1 → status + external data).
        // Two whole records arrive; a partial third is dropped.
        let mut payload = Vec::new();
        payload.extend_from_slice(&[0x01, 0, 0, 0]);
        payload.extend_from_slice(&[0xEE, 0x00, 0x00, 0x00]);
        payload.extend_from_slice(&[0x02, 0, 0, 0]);
        payload.extend_from_slice(&[0xDD, 0x00, 0x00, 0x00]);
        payload.extend_from_slice(&[0x03, 0]);
        Some((0, payload))
    })
    .await;

    let context = connected_context(port).await;
    let output = call("read_trace", &context, json!({"count": 8, "mask": 0x3}))
        .await
        .expect("a short response is not an error");
    let value = json_output(output);

    assert_eq!(value["count"], json!(8), "count echoes the request");
    assert_eq!(value["start_record"], json!(0));
    assert_eq!(value["tracetype"], json!(0));
    let records = value["records"].as_array().expect("records array");
    assert_eq!(
        records.len(),
        2,
        "only the whole records that arrived are kept"
    );
    assert_eq!(records[0]["status"], json!(1));
    assert_eq!(
        records[1]["external_data"],
        json!([0xDD, 0, 0, 0]),
        "the second record keeps its selected field"
    );
    assert_eq!(
        value.get("truncated"),
        None,
        "the result carries no truncation signal"
    );
    assert_eq!(
        value.get("note"),
        None,
        "the result carries no note about the short read"
    );
    // A single request sufficed: the client stops on the short chunk instead
    // of issuing another one.
    assert_eq!(requests.load(Ordering::SeqCst), 1);

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn read_trace_rejects_count_out_of_range_without_a_request() {
    for invalid in [json!(0), json!(65536)] {
        let (listener, port) = bind_tcp().await;
        let requests = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&requests);
        let server = run_server(listener, move |_| {
            seen.fetch_add(1, Ordering::SeqCst);
            None
        })
        .await;

        let context = connected_context(port).await;
        let result = call(
            "read_trace",
            &context,
            json!({"count": invalid, "tracetype": 0}),
        )
        .await;
        match result {
            Err(Error::InvalidArgument(message)) => {
                assert!(
                    message.contains("count"),
                    "must name the count argument: {message}"
                );
            }
            Err(other) => panic!("count={invalid}: expected InvalidArgument, got {other:?}"),
            Ok(_) => panic!("count={invalid}: expected InvalidArgument, got a result"),
        }
        assert_eq!(
            requests.load(Ordering::SeqCst),
            0,
            "count={invalid}: no request may be sent"
        );

        let mut client = disconnect(&context).await;
        client.disconnect().await.unwrap();
        server.await.unwrap();
    }
}

// ---------------------------------------------------------------------------
// connection contract
// ---------------------------------------------------------------------------

#[tokio::test]
async fn trace_tools_report_not_connected_without_a_session() {
    for name in ["get_trace_state", "read_trace"] {
        let result = call(name, &context_without_client(), json!({})).await;
        match result {
            Err(error) => {
                assert!(
                    matches!(error, Error::NotConnected),
                    "{name} returned {error:?}"
                );
                assert_eq!(error.category(), "RuntimeError", "{name}");
                assert_eq!(
                    error.to_string(),
                    "Not connected to a TRACE32 debugger. Call the 'connect' tool first.",
                    "{name}"
                );
            }
            Ok(_) => panic!("{name} must fail without a connection"),
        }
    }
}

async fn connected_context(port: u16) -> ToolContext {
    ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    }
}
