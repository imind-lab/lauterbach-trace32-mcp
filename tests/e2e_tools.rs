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
/// `address`/`size` decode memory-read headers (0x74/0x30); `width` decodes
/// the register-read width (0x74/0x25, `body[4..6]`); `data` decodes the
/// trailing bytes of a memory-write request (0x74/0x31, everything past the
/// 12-byte fixed header) or the set byte plus block of a breakpoint write
/// (0x74/0x45, from `body[4]`).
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
    #[allow(dead_code)]
    width: u16,
    #[allow(dead_code)]
    data: Vec<u8>,
}

fn parse_request(body: &[u8]) -> Request {
    assert!(body.len() >= 4, "RCL request is too short: {body:?}");
    let command = body[1];
    let option = body[2];
    let id = body[3];
    let width = if command == 0x74 && option == 0x25 {
        u16::from_le_bytes(body.get(4..6).unwrap_or(&[0, 0]).try_into().unwrap())
    } else {
        0
    };
    let (text, address, size, data) = match command {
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
            (
                String::from_utf8_lossy(&bytes[..end]).into_owned(),
                0,
                0,
                Vec::new(),
            )
        }
        0x74 if option == 0x30 => {
            let address = u32::from_le_bytes(body[4..8].try_into().unwrap());
            let size = u16::from_le_bytes(body[10..12].try_into().unwrap());
            (String::new(), address, size, Vec::new())
        }
        0x74 if option == 0x45 => {
            // Breakpoint write: body[4] is the set/delete byte, then the block.
            (String::new(), 0, 0, body.get(4..).unwrap_or(&[]).to_vec())
        }
        0x74 => (String::new(), 0, 0, body.get(12..).unwrap_or(&[]).to_vec()),
        _ => (String::new(), 0, 0, Vec::new()),
    };
    Request {
        id,
        command,
        option,
        text,
        address,
        size,
        width,
        data,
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
// Object payload builders (Task 2)
// ---------------------------------------------------------------------------

/// An R32 register-object payload for `name` with `value` bytes.
///
/// Layout (tests/rcl_loopback.rs:560): `[width u16]["NM" u16][len u16]
/// [padded name]["LA" u16][value]["XX" u16]`.
fn register_object_payload(name: &[u8; 2], value: &[u8]) -> Vec<u8> {
    let width = match value.len() {
        4 => 2u16, // R32
        8 => 3u16, // R64
        other => panic!("unsupported register width {other}"),
    };
    let mut payload = Vec::new();
    payload.extend_from_slice(&width.to_le_bytes());
    payload.extend_from_slice(b"NM");
    payload.extend_from_slice(&4u16.to_le_bytes());
    payload.extend_from_slice(&[name[0], name[1], 0, 0]);
    payload.extend_from_slice(b"LA");
    payload.extend_from_slice(value);
    payload.extend_from_slice(b"XX");
    payload
}

/// A symbol-object payload resolving "main" at A32 0x1000 with size 4.
///
/// Layout (tests/rcl_loopback.rs:733): "AD" + A32 block + "XX", "NM" +
/// padded name, "SZ" + bare u64 size (no length prefix), "XX".
fn symbol_object_payload() -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(b"AD");
    payload.extend_from_slice(&[0x02, 0x00, 0x00, 0x10, 0x00, 0x00]); // A32 0x1000
    payload.extend_from_slice(b"XX");
    payload.extend_from_slice(b"NM");
    payload.extend_from_slice(&6u16.to_le_bytes());
    payload.extend_from_slice(b"main\0\0");
    payload.extend_from_slice(b"SZ");
    payload.extend_from_slice(&4u64.to_le_bytes());
    payload.extend_from_slice(b"XX");
    payload
}

/// A breakpoint-list payload from `(address, enabled, kind, aux)` records.
///
/// Layout (src/rcl/op.rs `decode_breakpoint_list`): `[count u16]` followed by
/// 13-byte records `[addr u32][enabled u8][kind u32][aux u32]`.
fn breakpoint_list_payload(records: &[(u32, bool, u32, u32)]) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&(records.len() as u16).to_le_bytes());
    for &(address, enabled, kind, aux) in records {
        payload.extend_from_slice(&address.to_le_bytes());
        payload.push(u8::from(enabled));
        payload.extend_from_slice(&kind.to_le_bytes());
        payload.extend_from_slice(&aux.to_le_bytes());
    }
    payload
}

// ---------------------------------------------------------------------------
// Tests: practice / memory / register / breakpoint / variable / symbol tools
// ---------------------------------------------------------------------------

#[tokio::test]
async fn run_command_echoes_the_command_text() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x72, 0x04) if request.text == "Symbol.SYmbol" => (0, Vec::new()),
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let text =
        text_of(&call_raw(&client, "run_command", json!({"command": "Symbol.SYmbol"})).await);
    assert_eq!(text, "Command executed: Symbol.SYmbol");

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn evaluate_function_decodes_the_boolean_result() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x72, 0x05) if request.text == "BOOLEAN(TRUE())" => {
            (0, function_payload(0x0001, "TRUE()"))
        }
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(
        &client,
        "evaluate_function",
        json!({"function": "BOOLEAN(TRUE())"}),
    )
    .await;
    assert_eq!(
        value,
        json!({"function": "BOOLEAN(TRUE())", "result": true})
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn run_practice_script_reports_completion() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x72, 0x04) if request.text == r"DO C:\tmp\s.cmm" => (0, Vec::new()),
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let text = text_of(
        &call_raw(
            &client,
            "run_practice_script",
            json!({"script_path": r"C:\tmp\s.cmm"}),
        )
        .await,
    );
    assert_eq!(text, r"Script completed: C:\tmp\s.cmm");

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn get_and_set_practice_macro_round_trip() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x72, 0x05) if request.text == r#"PRACTICE.GLOBAL.VALUE("g_cnt")"# => {
            (0, function_payload(0, "7"))
        }
        (0x72, 0x04) if request.text == "GLOBAL &g_cnt" || request.text == r#"&g_cnt="v""# => {
            (0, Vec::new())
        }
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(&client, "get_practice_macro", json!({"name": "g_cnt"})).await;
    assert_eq!(value, json!({"name": "g_cnt", "value": "7"}));

    let value = call(
        &client,
        "set_practice_macro",
        json!({"name": "g_cnt", "value": "v"}),
    )
    .await;
    assert_eq!(value, json!({"name": "g_cnt", "value": "v"}));

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn read_memory_returns_hex_ascii_length() {
    let bytes: [u8; 8] = [0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x00, 0x7f];
    let (client, server, _connected) =
        setup(move |request| match (request.command, request.option) {
            (0x74, 0x30) => {
                assert_eq!(request.address, 0x1000);
                assert_eq!(request.size, 8);
                (0, bytes.to_vec())
            }
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let value = call(
        &client,
        "read_memory",
        json!({"address": "0x1000", "length": 8}),
    )
    .await;
    assert_eq!(
        value,
        json!({
            "address": "0x1000",
            "ascii": lauterbach_trace32_mcp::util::ascii_repr(&bytes),
            "hex": "414243444546007f",
            "length": 8,
        })
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn read_memory_typed_decodes_one_scalar() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x74, 0x30) => {
            assert_eq!(request.address, 0x2000);
            assert_eq!(request.size, 8);
            (0, 0x1234u64.to_le_bytes().to_vec())
        }
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(
        &client,
        "read_memory_typed",
        json!({"address": "0x2000", "type": "uint64"}),
    )
    .await;
    assert_eq!(
        value,
        json!({"address": "0x2000", "type": "uint64", "value": 4660})
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn write_memory_typed_writes_and_echoes() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x74, 0x31) => {
            assert_eq!(request.data, vec![0x78, 0x56, 0x34, 0x12]);
            (0, Vec::new())
        }
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(
        &client,
        "write_memory_typed",
        json!({"address": "0x2000", "type": "uint32", "value": 305419896}),
    )
    .await;
    assert_eq!(
        value,
        json!({"address": "0x2000", "status": "written", "type": "uint32", "value": 305419896})
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn write_memory_writes_hex_bytes() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x74, 0x31) => {
            assert_eq!(request.data, vec![0xde, 0xad, 0xbe, 0xef]);
            (0, Vec::new())
        }
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(
        &client,
        "write_memory",
        json!({"address": "D:0x1000", "data": "deadbeef"}),
    )
    .await;
    assert_eq!(
        value,
        json!({"address": "D:0x1000", "data_written": "deadbeef", "length": 4})
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

/// CPU-unit register answers shared by the register tests: the width
/// fallback tries R64 first (rejected), then R32 succeeds with the object;
/// the unit probes FPU/VPU both fail with the function-family error.
fn register_responses(name: &[u8; 2], value: &[u8]) -> impl FnMut(&Request) -> (u8, Vec<u8>) {
    let r32 = register_object_payload(name, value);
    move |request| match (request.command, request.option) {
        // Width fallback order: R64 first (rejected with the not-found
        // family error 92), then R32 succeeds with the object.
        (0x74, 0x25) if request.width == 3 => (92, b"not found\0".to_vec()),
        (0x74, 0x25) => {
            assert_eq!(request.width, 2, "fallback reaches R32");
            (0, r32.clone())
        }
        (0x72, 0x05) if request.text == format!("FPU({})", String::from_utf8_lossy(name)) => {
            (90, b"probe failed\0".to_vec())
        }
        (0x72, 0x05) if request.text == format!("VPU({})", String::from_utf8_lossy(name)) => {
            (90, b"probe failed\0".to_vec())
        }
        _ => (90, b"unexpected request".to_vec()),
    }
}

#[tokio::test]
async fn read_register_returns_the_object_with_unit_classification() {
    let (client, server, _connected) =
        setup(register_responses(b"R0", &[0x78, 0x56, 0x34, 0x12])).await;

    let value = call(&client, "read_register", json!({"name": "R0"})).await;
    assert_eq!(
        value,
        json!({"name": "R0", "unit": "CPU", "value": 305419896})
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn write_register_writes_after_probing() {
    let (client, server, _connected) = setup(move |request| {
        if (request.command, request.option) == (0x74, 0x26) {
            // `data` carries everything past the 12-byte header; the write
            // request is [header][R32 object block]["XX"][value], so the raw
            // value bytes end the body.
            assert!(request.data.ends_with(&[0x78, 0x56, 0x34, 0x12]));
            return (0, Vec::new());
        }
        register_responses(b"R0", &[0x00, 0x00, 0x00, 0x00])(request)
    })
    .await;

    let value = call(
        &client,
        "write_register",
        json!({"name": "R0", "value": 305419896}),
    )
    .await;
    assert_eq!(
        value,
        json!({"name": "R0", "unit": "CPU", "value": 305419896})
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn read_all_registers_enumerates_two_names_then_stops() {
    // Requests arrive in a fixed order (enumerate R0 → read R0 → enumerate
    // R1 → read R1 → enumerate stop), so a counter routes the register reads.
    let (client, server, _connected) = setup(move |request| {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static READS: AtomicUsize = AtomicUsize::new(0);
        match (request.command, request.option) {
            (0x72, 0x05) if request.text == r#"Register.LIST("")"# => {
                (0, function_payload(0, "R0"))
            }
            (0x72, 0x05) if request.text == r#"Register.LIST("R0")"# => {
                (0, function_payload(0, "R1"))
            }
            (0x72, 0x05) if request.text == r#"Register.LIST("R1")"# => {
                // Empty-result type code: JSON null, no next name, stop.
                (0, function_payload(0x8000, ""))
            }
            (0x74, 0x25) => {
                // Each read issues two attempts (R64 rejected, R32 answers),
                // so pairs of requests belong to one register.
                let nth = READS.fetch_add(1, Ordering::SeqCst);
                let name: &[u8; 2] = if nth / 2 == 0 { b"R0" } else { b"R1" };
                register_responses(name, &[0x01, 0x02, 0x03, 0x04])(request)
            }
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let value = call(&client, "read_all_registers", json!({})).await;
    assert_eq!(
        value,
        json!([
            {"name": "R0", "unit": "CPU", "value": 0x04030201},
            {"name": "R1", "unit": "CPU", "value": 0x04030201},
        ])
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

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

/// The frozen breakpoint display text for the tests' PROGRAM/AUTO objects.
fn expected_breakpoint_display(address: &str) -> String {
    format!(
        "address: {address}, size: None, type_: PROGRAM, impl: AUTO, action: NONE, core: None, enabled: True"
    )
}

#[tokio::test]
async fn set_breakpoint_writes_object_and_resolves_location() {
    let (client, server, _connected) = setup(move |request| {
        if let Some(response) = location_responses(request) {
            return response;
        }
        match (request.command, request.option) {
            (0x74, 0x45) => {
                assert_eq!(request.data.first().copied(), Some(1), "set byte must be 1");
                (0, Vec::new())
            }
            // set_breakpoint resolves the location for D:0x1000.
            (0x72, 0x05) if request.text == "sYmbol.FUNCTION(D:0x1000)" => {
                (0, function_payload(0, "main"))
            }
            (0x72, 0x05) if request.text == "sYmbol.SOURCEFILE(D:0x1000)" => {
                (0, function_payload(0, "main.c"))
            }
            (0x72, 0x05) if request.text == "sYmbol.SOURCELINE(D:0x1000)" => {
                (0, function_payload(0x0008, "42"))
            }
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let value = call(&client, "set_breakpoint", json!({"address": "0x1000"})).await;
    assert_eq!(
        value,
        json!({
            "address": "0x1000",
            "breakpoint": expected_breakpoint_display("0x00001000"),
            "function": "main",
            "impl": "AUTO",
            "source_file": "main.c",
            "source_line": 42,
            "type": "PROGRAM",
        })
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn set_breakpoint_at_symbol_resolves_then_writes() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x74, 0x68) => (0, symbol_object_payload()),
        (0x74, 0x45) => (0, Vec::new()),
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(
        &client,
        "set_breakpoint_at_symbol",
        json!({"symbol": "main"}),
    )
    .await;
    assert_eq!(
        value,
        json!({
            "address": "0x00001000",
            "breakpoint": expected_breakpoint_display("0x00001000"),
            "enabled": true,
            "impl": "AUTO",
            "symbol": "main",
            "type": "PROGRAM",
        })
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn list_breakpoints_returns_records_with_location() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x74, 0x64) => (0, breakpoint_list_payload(&[(0x1000, true, 1, 0)])),
        (0x72, 0x05) if request.text == "sYmbol.FUNCTION(D:0x1000)" => {
            (0, function_payload(0, "main"))
        }
        // SOURCEFILE/SOURCELINE fail → nulls.
        (0x72, 0x05) if request.text.starts_with("sYmbol.SOURCE") => (90, b"no source\0".to_vec()),
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(&client, "list_breakpoints", json!({})).await;
    assert_eq!(
        value,
        json!([{
            "breakpoint": expected_breakpoint_display("0x00001000"),
            "function": "main",
            "source_file": null,
            "source_line": null,
        }])
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn delete_breakpoint_verifies_before_and_after() {
    let (client, server, _connected) =
        setup(move |request| match (request.command, request.option) {
            (0x74, 0x64) => {
                // Two list requests in order: the pre-check finds the breakpoint,
                // the post-check finds it gone. This test is the only one that
                // issues both, so a per-call flag distinguishes them.
                use std::sync::atomic::{AtomicUsize, Ordering};
                static LISTS: AtomicUsize = AtomicUsize::new(0);
                let nth = LISTS.fetch_add(1, Ordering::SeqCst);
                assert_eq!(nth, LISTS.load(Ordering::SeqCst) - 1);
                if nth == 0 {
                    (0, breakpoint_list_payload(&[(0x1000, true, 1, 0)]))
                } else {
                    (0, breakpoint_list_payload(&[]))
                }
            }
            (0x74, 0x45) => {
                assert_eq!(
                    request.data.first().copied(),
                    Some(0),
                    "delete set byte is 0"
                );
                (0, Vec::new())
            }
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let text = text_of(&call_raw(&client, "delete_breakpoint", json!({"address": "0x1000"})).await);
    assert_eq!(text, "Breakpoint at 0x1000 deleted.");

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn read_variable_decodes_the_value() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x72, 0x05) if request.text == "Var.VALUE(counter)" => (0, function_payload(0x0008, "7")),
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(&client, "read_variable", json!({"name": "counter"})).await;
    assert_eq!(value, json!({"name": "counter", "value": 7}));

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn write_variable_normalizes_and_assigns() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x72, 0x04) if request.text == "Var.Assign counter=9" => (0, Vec::new()),
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(
        &client,
        "write_variable",
        json!({"name": "counter", "value": "9"}),
    )
    .await;
    assert_eq!(value, json!({"name": "counter", "value": 9}));

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn query_symbol_by_name_returns_object() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x74, 0x68) => (0, symbol_object_payload()),
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(&client, "query_symbol_by_name", json!({"name": "main"})).await;
    assert_eq!(
        value,
        json!({"address": "0x00001000", "name": "main", "path": null, "size": 4})
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn query_symbol_by_address_resolves_name() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x74, 0x67) => (0, b"main\0ignored".to_vec()),
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(
        &client,
        "query_symbol_by_address",
        json!({"address": "0x1234"}),
    )
    .await;
    assert_eq!(
        value,
        json!({"address": "0x1234", "name": "main", "path": null, "size": null})
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn query_symbol_by_address_unresolved_carries_client_note() {
    use lauterbach_trace32_mcp::tools::symbol::CLIENT_NOTE;

    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x74, 0x67) => (0, Vec::new()),
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(
        &client,
        "query_symbol_by_address",
        json!({"address": "0x1234"}),
    )
    .await;
    assert_eq!(
        value,
        json!({
            "address": "0x1234",
            "name": "",
            "client_note": CLIENT_NOTE,
            "path": null,
            "size": null,
        })
    );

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
