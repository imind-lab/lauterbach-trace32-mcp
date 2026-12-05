// SPDX-License-Identifier: Apache-2.0

//! End-to-end tool tests: every tool through the real MCP dispatch path.
//!
//! Each test starts a scripted loopback TCP mock of TRACE32 (the
//! `tools_composite.rs` closure pattern), connects a real [`T32Server`] behind
//! an in-process rmcp client (`mcp_contract.rs` duplex pattern), and drives
//! `tools/call` through the public rmcp client API — the full
//! client → rmcp → dispatch → handler → RCL wire → mock chain. Results are
//! asserted as exact JSON shapes.
//!
//! Sessions are opened through the `connect` tool itself: the server's client
//! slot is private, so that is the only in-process way to point a session at
//! the mock's port. The server is built with [`T32Server::new`], which never
//! connects on construction and (unlike the CLI entry point) never spawns the
//! background autoconnect loop, so each test's explicit `connect` is the only
//! session that can exist.

use std::path::PathBuf;
use std::time::Duration;

use lauterbach_trace32_mcp::config::{Config, Protocol};
use lauterbach_trace32_mcp::mcp::T32Server;
use lauterbach_trace32_mcp::tools::connection::message_note;
use rmcp::model::{CallToolRequestParams, CallToolResult, ClientConfig};
use rmcp::service::RunningService;
use rmcp::{RoleClient, ServiceExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

// ---------------------------------------------------------------------------
// Wire-frame helpers (same shapes as tools_composite.rs / tools_docs.rs)
// ---------------------------------------------------------------------------

const CLIENT_TCP_VERSION: u32 = 0x0100_0000;
const CLIENT_RCL_VERSION: u32 = 0x0100_0000;
const INTF_RCL: u16 = 0x0001;

fn frame(body: lauterbach_trace32_mcp::wire::FrameBody, data: Vec<u8>) -> Vec<u8> {
    lauterbach_trace32_mcp::wire::Frame { body, data }
        .encode()
        .unwrap()
}

fn server_info_frame() -> Vec<u8> {
    let mut data = Vec::with_capacity(12);
    data.extend_from_slice(&CLIENT_TCP_VERSION.to_le_bytes());
    data.extend_from_slice(&INTF_RCL.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&CLIENT_RCL_VERSION.to_le_bytes());
    frame(lauterbach_trace32_mcp::wire::FrameBody::Other(0x0002), data)
}

async fn read_tcp_frame(stream: &mut TcpStream) -> std::io::Result<(u32, Vec<u8>)> {
    let mut header = [0u8; 8];
    stream.read_exact(&mut header).await?;
    let length = u32::from_le_bytes(header[0..4].try_into().unwrap()) as usize;
    let message_type = u32::from_le_bytes(header[4..8].try_into().unwrap());

    let mut data = vec![0u8; length];
    stream.read_exact(&mut data).await?;
    let padded = (8 + length + 7) & !7;
    let padding = padded - 8 - length;
    if padding > 0 {
        let mut pad = vec![0u8; padding];
        stream.read_exact(&mut pad).await?;
    }
    Ok((message_type, data))
}

async fn try_read_tcp_frame(stream: &mut TcpStream) -> Option<(u32, Vec<u8>)> {
    read_tcp_frame(stream).await.ok()
}

/// Response-frame payload: `[status, id, ...payload]` inside a `Response`
/// frame body (tools_composite.rs shape).
fn response_frame(id: u8, status: u8, payload: &[u8]) -> Vec<u8> {
    let mut data = Vec::with_capacity(payload.len() + 2);
    data.push(status);
    data.push(id);
    data.extend_from_slice(payload);
    frame(lauterbach_trace32_mcp::wire::FrameBody::Response, data)
}

async fn tcp_handshake(stream: &mut TcpStream) {
    let (message_type, body) = read_tcp_frame(stream).await.unwrap();
    assert_eq!(message_type, 0x0001, "client-info frame type");
    assert_eq!(body.len(), 32, "client-info payload is fixed at 32 bytes");
    assert_eq!(&body[0..4], &CLIENT_TCP_VERSION.to_le_bytes());
    assert_eq!(&body[4..6], &INTF_RCL.to_le_bytes());
    assert_eq!(&body[8..12], &CLIENT_RCL_VERSION.to_le_bytes());

    stream.write_all(&server_info_frame()).await.unwrap();
}

// ---------------------------------------------------------------------------
// Mock request decoding (same behavior as tools_composite.rs)
// ---------------------------------------------------------------------------

/// One decoded client request, enough for the e2e dispatchers.
///
/// `address`/`size` are decoded for the memory-read dispatchers that later
/// tasks install; `#[allow(dead_code)]` keeps the struct uniform across the
/// whole file instead of growing per-task field sets.
#[derive(Debug, Clone)]
struct Request {
    id: u8,
    command: u8,
    option: u8,
    text: String,
    #[allow(dead_code)]
    address: u32,
    #[allow(dead_code)]
    size: u16,
}

fn parse_request(body: &[u8]) -> Request {
    assert!(body.len() >= 4, "RCL request is too short: {body:?}");
    let command = body[1];
    let option = body[2];
    let id = body[3];
    let (text, address, size) = match command {
        0x72 => {
            let text_start = if body[0] == 0 && body.len() >= 10 {
                10
            } else {
                8
            };
            let bytes = &body[text_start..];
            let end = bytes
                .iter()
                .position(|byte| *byte == 0)
                .unwrap_or(bytes.len());
            (String::from_utf8_lossy(&bytes[..end]).into_owned(), 0, 0)
        }
        0x74 if option == 0x30 => {
            let address = u32::from_le_bytes(body[4..8].try_into().unwrap());
            let size = u16::from_le_bytes(body[10..12].try_into().unwrap());
            (String::new(), address, size)
        }
        _ => (String::new(), 0, 0),
    };
    Request {
        id,
        command,
        option,
        text,
        address,
        size,
    }
}

/// Hand-written `0x04`/`0x05` response payload.
fn function_payload(result_type: u32, text: &str) -> Vec<u8> {
    let mut payload = Vec::with_capacity(8 + text.len());
    payload.extend_from_slice(&result_type.to_le_bytes());
    payload.extend_from_slice(&(text.len() as u32).to_le_bytes());
    payload.extend_from_slice(text.as_bytes());
    payload
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

fn e2e_config(port: u16, t32_dir: PathBuf) -> Config {
    Config {
        host: "127.0.0.1".to_owned(),
        port,
        protocol: Protocol::Tcp,
        timeout: Duration::from_secs(2),
        t32_dir: t32_dir.clone(),
        hints: None,
        cache_dir: t32_dir,
        verbose: 0,
    }
}

/// A scratch directory for configs that do not need real installed content.
///
/// The path is unique per test process and port; nothing is cleaned up
/// automatically because the directory stays empty.
fn scratch_dir(port: u16) -> PathBuf {
    std::env::temp_dir().join(format!(
        "lauterbach-trace32-mcp-e2e-{}-{port}",
        std::process::id()
    ))
}

/// Start a real `T32Server` on one end of a duplex pipe and return a client
/// connected to the other end.
async fn connect_server(config: Config) -> RunningService<RoleClient, ClientConfig> {
    let (server_transport, client_transport) = tokio::io::duplex(4096);
    tokio::spawn(async move {
        if let Ok(server) = rmcp::serve_server(T32Server::new(config), server_transport).await {
            let _ = server.waiting().await;
        }
    });
    ClientConfig::default()
        .serve(client_transport)
        .await
        .expect("client should initialize")
}

/// Bind a loopback listener for one mock TRACE32.
async fn bind_mock() -> (TcpListener, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

/// Serve requests until the client disconnects, delegating each response.
///
/// The brief pins `spawn_mock(respond) -> (TcpListener, u16, JoinHandle)`; the
/// bind is split out so a test can hold the listener before spawning, but the
/// `bind_mock` + `spawn_mock(listener, ..)` pair keeps the pinned contract's
/// outputs (port + join handle) available at the call site.
async fn spawn_mock(
    listener: TcpListener,
    mut respond: impl FnMut(&Request) -> (u8, Vec<u8>) + Send + 'static,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        while let Some((_, body)) = try_read_tcp_frame(&mut stream).await {
            let request = parse_request(&body);
            let (status, payload) = respond(&request);
            stream
                .write_all(&response_frame(request.id, status, &payload))
                .await
                .unwrap();
        }
    })
}

fn text_of(result: &CallToolResult) -> String {
    result
        .content
        .first()
        .and_then(|block| block.as_text())
        .map(|text| text.text.to_owned())
        .expect("tool result must contain one text block")
}

/// Call a JSON-output tool and parse its text content block as JSON.
async fn call(client: &RunningService<RoleClient, ClientConfig>, name: &str, args: Value) -> Value {
    let result = call_raw(client, name, args).await;
    assert_ne!(result.is_error, Some(true), "tool call must succeed");
    serde_json::from_str(&text_of(&result)).expect("tool result must be valid JSON")
}

/// Call a tool and return the raw result (for Text-output tools).
async fn call_raw(
    client: &RunningService<RoleClient, ClientConfig>,
    name: &str,
    args: Value,
) -> CallToolResult {
    let request = CallToolRequestParams::new(name.to_owned())
        .with_arguments(args.as_object().cloned().unwrap_or_default());
    client
        .call_tool(request)
        .await
        .expect("tools/call must not fail at the protocol layer")
}

/// Open a session by calling the `connect` tool against the mock.
async fn connect_via_tool(client: &RunningService<RoleClient, ClientConfig>, port: u16) -> String {
    let _ = port; // the config already carries the mock's port
    text_of(&call_raw(client, "connect", json!({})).await)
}

/// Standard per-test setup: mock + rmcp client + a connected session.
///
/// Returns the client, the mock join handle, and the connected text.
async fn setup(
    respond: impl FnMut(&Request) -> (u8, Vec<u8>) + Send + 'static,
) -> (
    RunningService<RoleClient, ClientConfig>,
    tokio::task::JoinHandle<()>,
    String,
) {
    setup_in(scratch_dir, respond).await
}

/// [`setup`] with an explicit `t32_dir`, for tests that install real
/// files (pdf/per fixtures) into the config's directories.
async fn setup_in(
    t32_dir: impl Fn(u16) -> PathBuf,
    respond: impl FnMut(&Request) -> (u8, Vec<u8>) + Send + 'static,
) -> (
    RunningService<RoleClient, ClientConfig>,
    tokio::task::JoinHandle<()>,
    String,
) {
    let (listener, port) = bind_mock().await;
    let server = spawn_mock(listener, respond).await;
    let client = connect_server(e2e_config(port, t32_dir(port))).await;
    let connected = connect_via_tool(&client, port).await;
    (client, server, connected)
}

// ---------------------------------------------------------------------------
// Tests: connection + execution tools
// ---------------------------------------------------------------------------

#[tokio::test]
async fn connect_ping_disconnect_lifecycle() {
    let (client, server, connected) = setup(|request| match (request.command, request.option) {
        (0x73, 0x00) => (0, Vec::new()), // ping
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    assert_eq!(connected, "Connected to TRACE32 debugger.");

    let pinged = text_of(&call_raw(&client, "ping", json!({})).await);
    assert_eq!(pinged, "Ping successful — debugger is reachable.");

    let disconnected = text_of(&call_raw(&client, "disconnect", json!({})).await);
    assert_eq!(disconnected, "Disconnected from TRACE32 debugger.");

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn go_reports_running_status() {
    let (client, server, connected) = setup(|request| match (request.command, request.option) {
        (0x72, 0x04) if request.text == "Go" => (0, Vec::new()),
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;
    assert_eq!(connected, "Connected to TRACE32 debugger.");

    let value = call(&client, "go", json!({})).await;
    assert_eq!(value, json!({"action": "go", "status": "running"}));

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

/// Location queries shared by every run_and_locate-family test.
fn location_responses(request: &Request) -> Option<(u8, Vec<u8>)> {
    match request.text.as_str() {
        "Register(PC)" => Some((0, function_payload(0x0008, "389504"))),
        "sYmbol.FUNCTION(D:0x5f180)" => Some((0, function_payload(0, "main"))),
        "sYmbol.SOURCEFILE(D:0x5f180)" => Some((0, function_payload(0, "main.c"))),
        "sYmbol.SOURCELINE(D:0x5f180)" => Some((0, function_payload(0x0008, "42"))),
        _ => None,
    }
}

fn expected_halt_location(action: &str, status: &str) -> Value {
    json!({
        "action": action,
        "status": status,
        "pc": "0x5f180",
        "function": "main",
        "source_file": "main.c",
        "source_line": 42,
    })
}

#[tokio::test]
async fn break_reports_halt_location() {
    let (client, server, _connected) = setup(move |request| {
        if let Some(response) = location_responses(request) {
            return response;
        }
        match (request.command, request.option) {
            (0x72, 0x04) if request.text == "Break" => (0, Vec::new()),
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let value = call(&client, "break_", json!({})).await;
    assert_eq!(value, expected_halt_location("break", "halted"));

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn step_variants_share_the_location_shape() {
    let (client, server, _connected) = setup(move |request| {
        if let Some(response) = location_responses(request) {
            return response;
        }
        match (request.command, request.option) {
            (0x72, 0x04)
                if matches!(
                    request.text.as_str(),
                    "Step" | "Step.Asm" | "Step.Hll" | "Step.Over" | "Go.Up"
                ) =>
            {
                (0, Vec::new())
            }
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    for (tool, action) in [
        ("step", "step"),
        ("step_asm", "step_asm"),
        ("step_hll", "step_hll"),
        ("step_over", "step_over"),
        ("go_up", "go_up"),
    ] {
        let value = call(&client, tool, json!({})).await;
        assert_eq!(
            value,
            expected_halt_location(action, "completed"),
            "tool {tool}"
        );
    }

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn go_return_falls_back_to_go_up_with_note() {
    let (client, server, _connected) = setup(move |request| {
        if let Some(response) = location_responses(request) {
            return response;
        }
        match (request.command, request.option) {
            (0x72, 0x04) if request.text == "Go.Return" => {
                (90, function_payload(0, "no return points"))
            }
            (0x72, 0x04) if request.text == "Go.Up" => (0, Vec::new()),
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let value = call(&client, "go_return", json!({})).await;
    let mut expected = expected_halt_location("go_return", "completed");
    expected["fallback"] = json!("go_up");
    expected["note"] = value["note"].clone();
    assert_eq!(value, expected);
    assert!(
        value["note"]
            .as_str()
            .is_some_and(|note| note.starts_with("Go.Return was rejected")),
        "note must carry the frozen fallback explanation: {}",
        value["note"]
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn get_state_returns_state_code_and_frozen_label() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x74, 0x10) => (0, vec![2]),
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(&client, "get_state", json!({})).await;
    assert_eq!(value, json!({"state": 2, "state_name": "halted"}));

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn get_message_returns_text_type_and_breakpoint_note() {
    let text = "breakpoint configuration invalid";
    let mut payload = Vec::new();
    payload.extend_from_slice(&1u32.to_le_bytes());
    payload.extend_from_slice(text.as_bytes());
    payload.push(0);

    let (client, server, _connected) =
        setup(move |request| match (request.command, request.option) {
            (0x76, 0x00) => (0, payload.clone()),
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let value = call(&client, "get_message", json!({})).await;
    assert_eq!(
        value,
        json!({
            "text": text,
            "type": 1,
            "note": message_note(text).expect("the message text must match the note pattern"),
        })
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}
