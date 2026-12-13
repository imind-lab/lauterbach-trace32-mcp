// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the `run_lua_script` tool.
//!
//! A scripted mock RCL server drives the handler in-process. The tests pin
//! the frozen result shape (base64 output), the Raw request layout, the
//! size validations (script path, input, output size, total budget), and
//! the not-connected contract.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use base64::Engine as _;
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

async fn connected_context(port: u16) -> ToolContext {
    ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    }
}

// ---------------------------------------------------------------------------
// run_lua_script
// ---------------------------------------------------------------------------

#[tokio::test]
async fn run_lua_script_encodes_input_and_returns_output() {
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        assert_eq!((request.command, request.option), (0x74, 0xB0));
        assert_eq!(request.body[0], 0x00, "long form: no length byte");
        assert_eq!(&request.body[4..6], &8u16.to_le_bytes(), "script_path len");
        assert_eq!(&request.body[6..8], &2u16.to_le_bytes(), "input len");
        assert_eq!(&request.body[8..10], &2048u16.to_le_bytes(), "output len");
        assert_eq!(request.body[10], 1, "mode = execute");
        assert_eq!(
            request.body[11], 0,
            "reserved byte (official OUTBUFFER[11])"
        );
        assert_eq!(&request.body[12..20], b"demo.lua", "script path");
        assert_eq!(&request.body[20..22], b"Hi", "input bytes");
        Some((0, b"out!".to_vec()))
    })
    .await;

    let context = connected_context(port).await;
    let output = call(
        "run_lua_script",
        &context,
        json!({"script_path": "demo.lua", "input": "SGk="}), // base64("Hi")
    )
    .await
    .unwrap();
    assert_eq!(
        json_output(output),
        json!({
            "script_path": "demo.lua",
            "output": "b3V0IQ==", // base64("out!")
            "output_size": 2048,
        })
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn run_lua_script_passes_mode_through() {
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        assert_eq!(request.body[10], 7, "mode byte on the wire");
        Some((0, Vec::new()))
    })
    .await;

    let context = connected_context(port).await;
    let output = call(
        "run_lua_script",
        &context,
        json!({"script_path": "demo.lua", "mode": 7}),
    )
    .await
    .unwrap();
    assert_eq!(json_output(output)["output_size"], json!(2048));

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn run_lua_script_rejects_out_of_range_mode() {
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
        "run_lua_script",
        &context,
        json!({"script_path": "demo.lua", "mode": 256}),
    )
    .await;
    match result {
        Err(Error::InvalidArgument(message)) => {
            assert!(
                message.contains("'mode' must be between 0 and 255"),
                "unexpected message: {message}"
            );
        }
        Ok(_) => panic!("out-of-range mode must be rejected"),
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
async fn run_lua_script_without_input_sends_empty_input() {
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        assert_eq!(&request.body[6..8], &0u16.to_le_bytes(), "no input");
        Some((0, Vec::new()))
    })
    .await;

    let context = connected_context(port).await;
    call(
        "run_lua_script",
        &context,
        json!({"script_path": "demo.lua"}),
    )
    .await
    .unwrap();

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn run_lua_script_rejects_oversize_output_size() {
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
        "run_lua_script",
        &context,
        json!({"script_path": "demo.lua", "output_size": 4096}),
    )
    .await;
    assert!(matches!(result, Err(Error::InvalidArgument(_))));
    assert_eq!(requests.load(Ordering::SeqCst), 0);

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn run_lua_script_rejects_long_script_path() {
    let (listener, port) = bind_tcp().await;
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&requests);
    let server = run_server(listener, move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        None
    })
    .await;

    let context = connected_context(port).await;
    let script_path = "x".repeat(513);
    let result = call(
        "run_lua_script",
        &context,
        json!({"script_path": script_path}),
    )
    .await;
    match result {
        Err(Error::InvalidArgument(message)) => {
            assert!(
                message.contains("script_path"),
                "must name the script path: {message}"
            );
        }
        Ok(_) => panic!("expected InvalidArgument, got a result"),
        Err(other) => panic!("expected InvalidArgument, got {other:?}"),
    }
    assert_eq!(requests.load(Ordering::SeqCst), 0);

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn run_lua_script_rejects_huge_input() {
    let (listener, port) = bind_tcp().await;
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&requests);
    let server = run_server(listener, move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        None
    })
    .await;

    let context = connected_context(port).await;
    // base64 of 4096 zero bytes.
    let input = base64::engine::general_purpose::STANDARD.encode(vec![0u8; 4096]);
    let result = call(
        "run_lua_script",
        &context,
        json!({"script_path": "demo.lua", "input": input}),
    )
    .await;
    assert!(matches!(result, Err(Error::InvalidArgument(_))));
    assert_eq!(requests.load(Ordering::SeqCst), 0);

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn run_lua_script_reports_not_connected_without_a_session() {
    let result = call(
        "run_lua_script",
        &context_without_client(),
        json!({"script_path": "demo.lua"}),
    )
    .await;
    match result {
        Err(error) => {
            assert!(matches!(error, Error::NotConnected), "{error:?}");
            assert_eq!(error.category(), "RuntimeError");
        }
        Ok(_) => panic!("must fail without a connection"),
    }
}

#[tokio::test]
async fn run_lua_script_status_error_ignores_payload_bytes() {
    // The official `T32_ExecuteLua` reads only the status byte on failure;
    // the payload is script output, not error text, so it must not leak
    // into the error message as garbled detail.
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, move |_| {
        Some((90, b"\xde\xad\xbe\xef garbage\x00".to_vec()))
    })
    .await;

    let context = connected_context(port).await;
    let result = call(
        "run_lua_script",
        &context,
        json!({"script_path": "demo.lua"}),
    )
    .await;
    match result {
        Err(error) => {
            assert_eq!(error.category(), "ApiError");
            let message = error.to_string();
            assert!(
                !message.contains("garbage"),
                "payload bytes must not become error detail: {message}"
            );
            assert!(
                message.contains("90"),
                "the status byte must be reported: {message}"
            );
        }
        Ok(_) => panic!("status 90 must fail the call"),
    }

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}
