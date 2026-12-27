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
//! Sessions are opened through the `connect` tool or through the `connect`
//! action of `manage_instances`; the server's client slots are private, so
//! those are the only in-process ways to point a session at the mock's port.
//! The server is built with [`T32Server::new`], which never connects on
//! construction and (unlike the CLI entry point) never spawns the background
//! autoconnect loop, so a test's explicit connect is the only session that
//! can exist.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use lauterbach_trace32_mcp::config::{Config, Protocol};
use lauterbach_trace32_mcp::mcp::T32Server;
use lauterbach_trace32_mcp::model::{Breakpoint, BreakpointKind};
use lauterbach_trace32_mcp::skills::t32_path_text;
use lauterbach_trace32_mcp::tools::connection::message_note;
use lauterbach_trace32_mcp::wire::Reader;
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

    // `RclClient::connect` sends T32_Attach(T32_DEV_ICE) right after
    // the handshake (protocol-spec §1.1 step 4); accept it here so the
    // test's scripted traffic and 1-based request ids stay unchanged.
    let (message_type, body) = read_tcp_frame(stream).await.unwrap();
    assert_eq!(message_type, 0x0010, "attach request frame");
    assert_eq!(body, vec![0x02, 0x71, 0x01, 0x01], "T32_Attach request");
    stream
        .write_all(&response_frame(0x01, 0, &[]))
        .await
        .unwrap();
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
    address: u32,
    size: u16,
    width: u16,
    data: Vec<u8>,
    /// Register name carried by a `0x74/0x25` read (decoded from the `NM` tag
    /// at body offset 8); empty for other requests.
    register_name: String,
    /// The raw RCL request body, for payload-level assertions (trace reads,
    /// Lua, window content).
    body: Vec<u8>,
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
            // Empty-payload requests (e.g. stop/get_practice_state) have no
            // text field; clamp the start so the slice stays in range.
            let text_start = if body[0] == 0 && body.len() >= 10 {
                10
            } else {
                8
            }
            .min(body.len());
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
    let register_name = if command == 0x74 && matches!(option, 0x25 | 0x26) {
        // body: [len][74][25/26][id][width u16][NM u16][padded_len u16][name...]
        let padded = body
            .get(8..10)
            .and_then(|bytes| bytes.try_into().ok())
            .map(u16::from_le_bytes)
            .unwrap_or(0) as usize;
        let raw = body.get(10..10 + padded).unwrap_or(&[]);
        let end = raw.iter().position(|byte| *byte == 0).unwrap_or(raw.len());
        String::from_utf8_lossy(&raw[..end]).into_owned()
    } else {
        String::new()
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
        register_name,
        body: body.to_vec(),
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

/// Hand-written `0x76` GETMSG response payload: `[message type:u32][text NUL]`.
fn message_payload(kind: u32, text: &str) -> Vec<u8> {
    let mut payload = Vec::with_capacity(4 + text.len() + 1);
    payload.extend_from_slice(&kind.to_le_bytes());
    payload.extend_from_slice(text.as_bytes());
    payload.push(0);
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
        execution_policy: lauterbach_trace32_mcp::tools::policy::ExecutionPolicy::Unrestricted,
        t32_dir: t32_dir.clone(),
        hints: None,
        cache_dir: t32_dir,
        skills: Vec::new(),
        bind: None,
        token: None,
        allow_origins: Vec::new(),
        instances: Vec::new(),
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

/// [`setup`] that also returns the mock port, for tests asserting `instance`.
async fn setup_with_port(
    respond: impl FnMut(&Request) -> (u8, Vec<u8>) + Send + 'static,
) -> (
    RunningService<RoleClient, ClientConfig>,
    tokio::task::JoinHandle<()>,
    u16,
) {
    let (listener, port) = bind_mock().await;
    let server = spawn_mock(listener, respond).await;
    let client = connect_server(e2e_config(port, scratch_dir(port))).await;
    let _ = connect_via_tool(&client, port).await;
    (client, server, port)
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
/// Layout (src/rcl/op/breakpoint.rs `decode_breakpoint_list`): `[count u16]` followed by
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
async fn delete_breakpoint_degraded_by_a_failed_prelist_still_deletes_every_kind() {
    // Without the pre-list the call cannot know which kinds exist at the
    // address, so it must delete every kind: a PROGRAM-only fallback would
    // report success while leaving a READ/WRITE/RW data breakpoint in place
    // (a delete object for a kind that does not exist is TRACE32's harmless
    // fake success).
    let kinds = Arc::new(std::sync::Mutex::new(Vec::<BreakpointKind>::new()));
    let server_kinds = Arc::clone(&kinds);
    let (client, server, _connected) =
        setup(move |request| match (request.command, request.option) {
            (0x74, 0x64) => (90, b"list unavailable".to_vec()),
            (0x74, 0x45) => {
                let mut reader = Reader::new(&request.data[2..]);
                let breakpoint = Breakpoint::decode(&mut reader).expect("decode delete object");
                server_kinds.lock().unwrap().push(breakpoint.kind);
                (0, Vec::new())
            }
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let text = text_of(&call_raw(&client, "delete_breakpoint", json!({"address": "0x1000"})).await);
    assert_eq!(text, "Breakpoint at 0x1000 deleted.");

    let mut got = kinds.lock().unwrap().clone();
    got.sort_by_key(|kind| match kind {
        BreakpointKind::Program => 0,
        BreakpointKind::Read => 1,
        BreakpointKind::Write => 2,
        BreakpointKind::ReadWrite => 3,
    });
    assert_eq!(
        got,
        vec![
            BreakpointKind::Program,
            BreakpointKind::Read,
            BreakpointKind::Write,
            BreakpointKind::ReadWrite,
        ],
        "the degraded path must target every kind"
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn run_command_device_prompt_end_to_end() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x72, 0x04) if request.text == "B::Symbol.SYmbol" => (0, Vec::new()),
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let text = text_of(
        &call_raw(
            &client,
            "run_command",
            json!({"command": "Symbol.SYmbol", "device_prompt": "B::"}),
        )
        .await,
    );
    assert_eq!(text, "Command executed: B::Symbol.SYmbol");

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn run_command_rejects_an_invalid_device_prompt_end_to_end() {
    // The whitelist check runs before any RCL request: the mock answers
    // every command frame with an error, so a leaked request would surface
    // as a CommandError instead of the frozen ValueError envelope.
    let (client, server, _connected) = setup(|_request| (90, b"unexpected request".to_vec())).await;

    let payload = call_err(
        &client,
        "run_command",
        json!({"command": "Symbol.SYmbol", "device_prompt": "B::;"}),
    )
    .await;
    assert_eq!(payload["error"], json!("ValueError"));
    assert_eq!(
        payload["message"],
        json!(
            "Invalid arguments: device_prompt may contain only ASCII letters, digits, and '::' pairs (max 10 characters)"
        )
    );
    assert!(
        payload["suggestion"]
            .as_str()
            .is_some_and(|text| !text.is_empty()),
        "the error must carry a suggestion: {payload}"
    );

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
    // Waiting mode pushes a unique sentinel line (`PRINT "mcp-script-…"`),
    // runs the DO, then drains the message area: the sentinel line first,
    // then the FIFO-empty line. The pump captures the sentinel from the
    // PRINT request because the per-process counter is unpredictable.
    let sentinel = std::cell::Cell::new(String::new());
    let pumps = std::cell::Cell::new(0usize);
    let (client, server, _connected) =
        setup(move |request| match (request.command, request.option) {
            (0x72, 0x04) if request.text.starts_with("PRINT \"mcp-script-sentinel-") => {
                let inner = request
                    .text
                    .strip_prefix("PRINT \"")
                    .and_then(|rest| rest.strip_suffix('"'))
                    .unwrap_or_default();
                sentinel.set(inner.to_owned());
                (0, Vec::new())
            }
            (0x72, 0x04) if request.text == r"DO C:\tmp\s.cmm" => (0, Vec::new()),
            (0x76, 0x00) => {
                let pump = pumps.get();
                pumps.set(pump + 1);
                match pump {
                    0 => (0, message_payload(64, &sentinel.take())),
                    _ => (0, message_payload(0, "")),
                }
            }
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
async fn run_practice_script_reports_script_abort_as_an_error() {
    // A DO whose script aborts answers with an RCL success; the abort only
    // surfaces as error-typed message lines (type 2 = Error), which the tool
    // must report as a PracticeError instead of a false completion.
    let sentinel = std::cell::Cell::new(String::new());
    let pumps = std::cell::Cell::new(0usize);
    let (client, server, _connected) =
        setup(move |request| match (request.command, request.option) {
            (0x72, 0x04) if request.text.starts_with("PRINT \"mcp-script-sentinel-") => {
                let inner = request
                    .text
                    .strip_prefix("PRINT \"")
                    .and_then(|rest| rest.strip_suffix('"'))
                    .unwrap_or_default();
                sentinel.set(inner.to_owned());
                (0, Vec::new())
            }
            (0x72, 0x04) if request.text == r"DO C:\tmp\bad.cmm" => (0, Vec::new()),
            // The abort cleanup: a top-level ENDDO closes the aborted
            // script's leftover PRACTICE stack frame.
            (0x72, 0x04) if request.text == "ENDDO" => (0, Vec::new()),
            (0x76, 0x00) => {
                let pump = pumps.get();
                pumps.set(pump + 1);
                match pump {
                    0 => (0, message_payload(64, &sentinel.take())),
                    1 => (0, message_payload(2, "      ^ unknown command")),
                    _ => (0, message_payload(0, "")),
                }
            }
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let value = call_err(
        &client,
        "run_practice_script",
        json!({"script_path": r"C:\tmp\bad.cmm"}),
    )
    .await;
    assert_eq!(value["error"], json!("PracticeError"));
    assert_eq!(
        value["message"],
        json!("TRACE32 PRACTICE error: script aborted: ^ unknown command")
    );
    assert!(
        value["suggestion"]
            .as_str()
            .is_some_and(|text| !text.is_empty()),
        "the error must carry a suggestion: {value}"
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn run_practice_script_validates_header_arguments_end_to_end() {
    // P0-2/P0-3 end to end: a real script header is parsed by the server,
    // the call is validated, and the values ride the DO line in declaration
    // order — all through the MCP client and the mock RCL server.
    let script =
        std::env::temp_dir().join(format!("t32-mcp-e2e-header-{}.cmm", std::process::id()));
    std::fs::write(
        &script,
        concat!(
            "; {\"interface\": 1, \"strict\": true, \"arguments\": {",
            " \"addr\": {\"type\": \"address\"}, \"n\": {\"type\": \"number\", \"optional\": true}}}",
            "\r\nPRINT \"x\"\r\nENDDO\r\n"
        ),
    )
    .expect("write script");
    let expected_do = format!("DO {} addr=D:0x10 n=7.", script.display());

    let sentinel = std::cell::Cell::new(String::new());
    let pumps = std::cell::Cell::new(0usize);
    let (client, server, _connected) =
        setup(move |request| match (request.command, request.option) {
            (0x72, 0x04) if request.text.starts_with("PRINT \"mcp-script-sentinel-") => {
                let inner = request
                    .text
                    .strip_prefix("PRINT \"")
                    .and_then(|rest| rest.strip_suffix('"'))
                    .unwrap_or_default();
                sentinel.set(inner.to_owned());
                (0, Vec::new())
            }
            (0x72, 0x04) if request.text == expected_do => (0, Vec::new()),
            (0x76, 0x00) => {
                let pump = pumps.get();
                pumps.set(pump + 1);
                match pump {
                    0 => (0, message_payload(64, &sentinel.take())),
                    _ => (0, message_payload(0, "")),
                }
            }
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let result = call_raw(
        &client,
        "run_practice_script",
        json!({
            "script_path": script.display().to_string(),
            "timeout": 5,
            "script_args": {"n": "7.", "addr": "D:0x10"},
        }),
    )
    .await;
    assert_ne!(
        result.is_error,
        Some(true),
        "call failed: {}",
        text_of(&result)
    );
    assert_eq!(
        text_of(&result),
        format!("Script completed: {}", script.display())
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
    let _ = std::fs::remove_file(&script);
}

#[tokio::test]
async fn run_practice_script_rejects_invalid_header_arguments_end_to_end() {
    // Header and call failures surface as the structured ValueError envelope
    // before any RCL request is sent: the mock only answers the handshake.
    let reject =
        std::env::temp_dir().join(format!("t32-mcp-e2e-reject-{}.cmm", std::process::id()));
    let bad_interface =
        std::env::temp_dir().join(format!("t32-mcp-e2e-interface-{}.cmm", std::process::id()));
    std::fs::write(
        &reject,
        concat!(
            "; {\"interface\": 1, \"arguments\": {",
            " \"addr\": {\"type\": \"address\"}}}",
            "\r\nPRINT \"x\"\r\nENDDO\r\n"
        ),
    )
    .expect("write script");
    std::fs::write(
        &bad_interface,
        "; {\"interface\": 2}\r\nPRINT \"x\"\r\nENDDO\r\n",
    )
    .expect("write script");

    let (client, server, _connected) = setup(|_request| (90, b"unexpected request".to_vec())).await;

    let payload = call_err(
        &client,
        "run_practice_script",
        json!({
            "script_path": reject.display().to_string(),
            "script_args": {"bogus": "x"},
        }),
    )
    .await;
    assert_eq!(payload["error"], json!("ValueError"));
    assert_eq!(
        payload["message"],
        json!("Invalid arguments: unknown script argument: bogus")
    );
    assert!(
        payload["suggestion"]
            .as_str()
            .is_some_and(|text| !text.is_empty()),
        "the error must carry a suggestion: {payload}"
    );

    let payload = call_err(
        &client,
        "run_practice_script",
        json!({
            "script_path": bad_interface.display().to_string(),
            "script_args": {},
        }),
    )
    .await;
    assert_eq!(payload["error"], json!("ValueError"));
    assert_eq!(
        payload["message"],
        json!(
            "Invalid arguments: script header interface 2 exceeds the supported interface v1; \
             upgrade the server or remove script_args"
        )
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
    let _ = std::fs::remove_file(&reject);
    let _ = std::fs::remove_file(&bad_interface);
}

#[tokio::test]
async fn readonly_policy_allows_read_tools_and_denies_writes_end_to_end() {
    use lauterbach_trace32_mcp::tools::policy::ExecutionPolicy;

    // The policy gate runs before the handler: a denied write never reaches
    // the mock, while a Read-class tool works through the whole stack.
    let (listener, port) = bind_mock().await;
    let server = spawn_mock(listener, |request| {
        match (request.command, request.option) {
            (0x74, 0x10) => (0, vec![2]),
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;
    let mut config = e2e_config(port, scratch_dir(port));
    config.execution_policy = ExecutionPolicy::Readonly;
    let client = connect_server(config).await;
    let _connected = connect_via_tool(&client, port).await;

    let state = call(&client, "get_state", json!({})).await;
    assert_eq!(state, json!({"state": 2, "state_name": "stopped"}));

    let payload = call_err(&client, "write_memory", json!({})).await;
    assert_eq!(payload["error"], json!("PolicyError"));
    assert_eq!(
        payload["message"],
        json!("tool 'write_memory' is disabled by the 'readonly' execution policy")
    );
    assert!(
        payload["suggestion"]
            .as_str()
            .is_some_and(|text| text.contains("--execution-policy")),
        "the policy suggestion must name the switch: {payload}"
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn strict_get_system_info_rejects_include_registers_end_to_end() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use lauterbach_trace32_mcp::tools::policy::ExecutionPolicy;

    let requests = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&requests);
    let (listener, port) = bind_mock().await;
    let server = spawn_mock(listener, move |_request| {
        seen.fetch_add(1, Ordering::SeqCst);
        (90, b"unexpected request".to_vec())
    })
    .await;

    let mut config = e2e_config(port, scratch_dir(port));
    config.execution_policy = ExecutionPolicy::Strict;
    let client = connect_server(config).await;
    let _ = connect_via_tool(&client, port).await;

    let before = requests.load(Ordering::SeqCst);
    let value = call_err(
        &client,
        "get_system_info",
        json!({"include_registers": true}),
    )
    .await;
    assert_eq!(value["error"], json!("PolicyError"));
    assert_eq!(
        value["message"],
        json!(
            "tool 'get_system_info.include_registers' is disabled by the 'strict' execution policy"
        )
    );
    assert_eq!(
        requests.load(Ordering::SeqCst),
        before,
        "no RCL request may precede the policy gate"
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn get_and_set_practice_macro_round_trip() {
    // R.2023.02 live verification: the single-line command channel does not
    // substitute PRACTICE macro references, so `get_practice_macro` clears
    // the message line with a bare `PRINT` (the official "delete previous
    // outputs" pattern), DOs a generated CRLF reader script, and polls the
    // message line for the `mcp-macro=` prefix.
    let pumps = std::cell::Cell::new(0usize);
    let (client, server, _connected) =
        setup(move |request| match (request.command, request.option) {
            (0x72, 0x04) if request.text == "PRINT" => (0, Vec::new()),
            (0x72, 0x04) if request.text.starts_with("DO ") => (0, Vec::new()),
            (0x76, 0x00) => {
                let pump = pumps.get();
                pumps.set(pump + 1);
                if pump == 0 {
                    (0, message_payload(0, "mcp-macro=7"))
                } else {
                    (0, message_payload(0, ""))
                }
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
async fn read_register_echoes_the_requested_name_when_the_target_returns_none() {
    // Live R.2023.02 (agent-feedback round, 2026-12-16): register-object
    // reads carry no NM name tag, so every read_register /
    // read_all_registers result lacked `name`. The result must fall back
    // to the requested name instead of omitting the field.
    let named = register_object_payload(b"R0", &[0x78, 0x56, 0x34, 0x12]);
    // Strip the NM block ("NM" + u16 length + 4 padded name bytes).
    let mut unnamed = named[..2].to_vec();
    unnamed.extend_from_slice(&named[10..]);
    let (client, server, _connected) =
        setup(move |request| match (request.command, request.option) {
            (0x74, 0x25) if request.width == 3 => (92, b"not found\0".to_vec()),
            (0x74, 0x25) => (0, unnamed.clone()),
            (0x72, 0x05) => (90, b"probe failed\0".to_vec()),
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let value = call(&client, "read_register", json!({"name": "R0"})).await;
    assert_eq!(
        value,
        json!({"name": "R0", "unit": "CPU", "value": 305419896})
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn read_register_never_probes_a_non_identifier_name() {
    // The unit probe interpolates the name into a `FPU(name)`/`VPU(name)`
    // expression, and read_register is a Read-class tool: a name that is not
    // a plain identifier must skip the probe entirely. A probe that
    // "succeeds" here would classify the unit as FPU and fail the test.
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x74, 0x25) if request.width == 3 => (92, b"not found\0".to_vec()),
        (0x74, 0x25) => (0, register_object_payload(b"XY", &[0x78, 0x56, 0x34, 0x12])),
        (0x72, 0x05) => (0, Vec::new()),
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(&client, "read_register", json!({"name": "X0)&GO"})).await;
    // The result name comes from the decoded register object; the assertion
    // that matters is the unit: no probe was sent, so it stays CPU.
    assert_eq!(
        value,
        json!({"name": "XY", "unit": "CPU", "value": 305419896})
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
async fn write_register_echoes_the_requested_name_when_the_target_returns_none() {
    let named = register_object_payload(b"R0", &[0x78, 0x56, 0x34, 0x12]);
    let mut unnamed = named[..2].to_vec();
    unnamed.extend_from_slice(&named[10..]);
    let (client, server, _connected) =
        setup(move |request| match (request.command, request.option) {
            (0x74, 0x25) if request.width == 3 => (92, b"not found\0".to_vec()),
            (0x74, 0x25) => (0, unnamed.clone()),
            (0x74, 0x26) => (0, Vec::new()),
            (0x72, 0x05) => (90, b"probe failed\0".to_vec()),
            _ => (90, b"unexpected request".to_vec()),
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
async fn transient_unit_probe_failures_are_not_cached() {
    // A probe rejected because the target is running is not an answer about
    // the register's unit; the next call must probe again instead of sticking
    // with the misclassified CPU unit for the whole session.
    use std::sync::atomic::{AtomicUsize, Ordering};
    let probes = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&probes);
    let (client, server, _connected) =
        setup(move |request| match (request.command, request.option) {
            (0x74, 0x25) if request.width == 3 => (92, b"not found\0".to_vec()),
            (0x74, 0x25) => (0, register_object_payload(b"R0", &[0x78, 0x56, 0x34, 0x12])),
            (0x72, 0x05)
                if request.text.starts_with("FPU(R0)") || request.text.starts_with("VPU(R0)") =>
            {
                let nth = seen.fetch_add(1, Ordering::SeqCst);
                if nth < 2 {
                    (2, function_payload(0, "target running"))
                } else {
                    (0, function_payload(0x0008, "1"))
                }
            }
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let first = call(&client, "read_register", json!({"name": "R0"})).await;
    assert_eq!(first["unit"], json!("CPU"));
    assert_eq!(
        probes.load(Ordering::SeqCst),
        2,
        "a transient failure still runs FPU() then VPU() for this call"
    );

    let second = call(&client, "read_register", json!({"name": "R0"})).await;
    assert_eq!(
        second["unit"],
        json!("FPU"),
        "the next call must re-probe after the transient failure cleared"
    );
    assert_eq!(
        probes.load(Ordering::SeqCst),
        3,
        "the successful FPU probe is definitive and skips VPU"
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn transient_aarch64_probe_failures_are_not_cached() {
    // A transient target-running error while probing X29 must not be
    // remembered as "not AArch64": the next call probes again and enables
    // the alias fallback once the target answers.
    use std::sync::atomic::{AtomicBool, Ordering};
    let ready = Arc::new(AtomicBool::new(false));
    let server_ready = Arc::clone(&ready);
    let (client, server, _connected) =
        setup(move |request| match (request.command, request.option) {
            (0x74, 0x25) if request.register_name == "X29" => {
                if server_ready.load(Ordering::SeqCst) {
                    (0, register_object_payload(b"X3", &[0, 0, 0, 0]))
                } else {
                    (2, b"target running\0".to_vec())
                }
            }
            (0x74, 0x25) => (92, b"register not found\0".to_vec()),
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let first = call_err(&client, "read_register", json!({"name": "FP"})).await;
    assert_eq!(first["error"], json!("RegisterError"), "first: {first}");
    assert!(
        first["message"]
            .as_str()
            .is_some_and(|message| message.contains("not found")),
        "first call keeps the original register error: {first}"
    );

    ready.store(true, Ordering::SeqCst);
    let second = call(&client, "read_register", json!({"name": "FP"})).await;
    assert_eq!(
        second["alias_of"],
        json!("X29"),
        "the retry must re-probe X29 and use the FP alias: {second}"
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn read_all_registers_propagates_connection_errors() {
    // A dropped connection while reading one enumerated register is not a
    // single failed register: returning a `null` slot would report a partial
    // enumeration instead of a broken session.
    let (listener, port) = bind_mock().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        while let Some((_, body)) = try_read_tcp_frame(&mut stream).await {
            let request = parse_request(&body);
            match (request.command, request.option, request.text.as_str()) {
                (0x72, 0x05, r#"Register.LIST("")"#) => {
                    stream
                        .write_all(&response_frame(request.id, 0, &function_payload(0, "R0")))
                        .await
                        .unwrap();
                }
                (0x72, 0x05, r#"Register.LIST("R0")"#) => {
                    stream
                        .write_all(&response_frame(
                            request.id,
                            0,
                            &function_payload(0x8000, ""),
                        ))
                        .await
                        .unwrap();
                }
                (0x74, 0x25, _) => {
                    // Close the socket without answering the register read.
                    return;
                }
                _ => return,
            }
        }
    });
    let client = connect_server(e2e_config(port, scratch_dir(port))).await;
    let _ = connect_via_tool(&client, port).await;

    let result = call_raw(&client, "read_all_registers", json!({})).await;
    assert_eq!(
        result.is_error,
        Some(true),
        "connection failure must be an error"
    );
    let body: Value = serde_json::from_str(&text_of(&result)).expect("error JSON");
    assert_eq!(body["error"], json!("ApiConnectionError"), "body: {body}");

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
async fn register_unit_probes_are_cached_across_calls() {
    // The FPU()/VPU() classification is a property of the connected
    // target, so it is remembered for the session: the first
    // read_all_registers spends two evaluate probes on R0, and a second
    // call answers from the cache with zero further probes and the same
    // result.
    use std::sync::atomic::{AtomicUsize, Ordering};
    static PROBES: AtomicUsize = AtomicUsize::new(0);
    let (client, server, _connected) = setup(move |request| {
        match (request.command, request.option) {
            (0x72, 0x05) if request.text == r#"Register.LIST("")"# => {
                (0, function_payload(0, "R0"))
            }
            (0x72, 0x05) if request.text == r#"Register.LIST("R0")"# => {
                // Empty-result type code: JSON null, no next name, stop.
                (0, function_payload(0x8000, ""))
            }
            (0x72, 0x05)
                if request.text.starts_with("FPU(") || request.text.starts_with("VPU(") =>
            {
                // Both probes fail: R0 is a CPU register.
                PROBES.fetch_add(1, Ordering::SeqCst);
                (90, b"not a window register\0".to_vec())
            }
            (0x74, 0x25) => register_responses(b"R0", &[0x01, 0x02, 0x03, 0x04])(request),
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let expected = json!([{"name": "R0", "unit": "CPU", "value": 0x04030201}]);
    let first = call(&client, "read_all_registers", json!({})).await;
    assert_eq!(first, expected);
    let after_first = PROBES.load(Ordering::SeqCst);
    let second = call(&client, "read_all_registers", json!({})).await;
    assert_eq!(second, expected);
    assert_eq!(
        after_first, 2,
        "the first call probes FPU() and VPU() exactly once each"
    );
    assert_eq!(
        PROBES.load(Ordering::SeqCst),
        2,
        "the second call answers from the session probe cache"
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn read_all_registers_keeps_a_failed_entry_as_null() {
    // A listed register whose read fails must still appear, as null, so a
    // partial enumeration is distinguishable from a complete one
    // (docs/tool-spec.md: the failed element is null).
    let (client, server, _connected) =
        setup(move |request| match (request.command, request.option) {
            (0x72, 0x05) if request.text == r#"Register.LIST("")"# => {
                (0, function_payload(0, "R0"))
            }
            (0x72, 0x05) if request.text == r#"Register.LIST("R0")"# => {
                (0, function_payload(0, "R1"))
            }
            (0x72, 0x05) if request.text == r#"Register.LIST("R1")"# => {
                (0, function_payload(0x8000, ""))
            }
            (0x74, 0x25) => {
                if request.register_name == "R1" {
                    // Every width attempt for R1 reports not-found.
                    (92, b"register not found\0".to_vec())
                } else if request.width == 3 {
                    (92, b"not found\0".to_vec())
                } else {
                    (0, register_object_payload(b"R0", &[1, 2, 3, 4]))
                }
            }
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let value = call(&client, "read_all_registers", json!({})).await;
    assert_eq!(
        value,
        json!([
            {"name": "R0", "unit": "CPU", "value": 0x04030201},
            null,
        ])
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn read_all_registers_omits_failed_entries_when_filtering_by_unit() {
    // A failed read's unit is unknown, so it cannot be attributed to the
    // requested unit: a filtered result contains register objects only,
    // while the unfiltered result keeps the null slot for partial
    // enumeration (see the test above).
    let (client, server, _connected) =
        setup(move |request| match (request.command, request.option) {
            (0x72, 0x05) if request.text == r#"Register.LIST("")"# => {
                (0, function_payload(0, "R0"))
            }
            (0x72, 0x05) if request.text == r#"Register.LIST("R0")"# => {
                (0, function_payload(0, "R1"))
            }
            (0x72, 0x05) if request.text == r#"Register.LIST("R1")"# => {
                (0, function_payload(0x8000, ""))
            }
            (0x74, 0x25) => {
                if request.register_name == "R1" {
                    (92, b"register not found\0".to_vec())
                } else if request.width == 3 {
                    (92, b"not found\0".to_vec())
                } else {
                    (0, register_object_payload(b"R0", &[1, 2, 3, 4]))
                }
            }
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let value = call(&client, "read_all_registers", json!({"unit": "CPU"})).await;
    assert_eq!(
        value,
        json!([
            {"name": "R0", "unit": "CPU", "value": 0x04030201},
        ])
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn read_register_echoes_negative_core_without_sending_it() {
    // A negative core means "no explicit core": the wire carries no `CO`
    // tag, but the argument is still echoed by the result.
    let (client, server, _connected) = setup(move |request| {
        if (request.command, request.option) == (0x74, 0x25) {
            assert!(
                !request.body.windows(2).any(|window| window == b"CO"),
                "a negative core must not reach the wire: {:?}",
                request.body
            );
        }
        register_responses(b"R0", &[0x78, 0x56, 0x34, 0x12])(request)
    })
    .await;

    let value = call(&client, "read_register", json!({"name": "R0", "core": -1})).await;
    assert_eq!(
        value,
        json!({"core": -1, "name": "R0", "unit": "CPU", "value": 305419896})
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn read_register_sends_the_resolved_core_tag() {
    // core=32767 (i16::MAX) is the largest accepted value and is sent as the
    // `CO` tag on every width attempt.
    let (client, server, _connected) = setup(move |request| {
        if (request.command, request.option) == (0x74, 0x25) && request.width == 2 {
            let co: Vec<u8> = b"CO"
                .iter()
                .chain(&32767u16.to_le_bytes())
                .copied()
                .collect();
            assert!(
                request
                    .body
                    .windows(4)
                    .any(|window| window == co.as_slice()),
                "core 32767 must reach the wire as the CO tag: {:?}",
                request.body
            );
        }
        register_responses(b"R0", &[0x78, 0x56, 0x34, 0x12])(request)
    })
    .await;

    let value = call(
        &client,
        "read_register",
        json!({"name": "R0", "core": 32767}),
    )
    .await;
    assert_eq!(
        value,
        json!({"core": 32767, "name": "R0", "unit": "CPU", "value": 305419896})
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn read_register_rejects_cores_above_i16_max() {
    // Values above 32767 must be a ValueError instead of the old silent `as`
    // truncation (70000 → 4464); nothing reaches the wire.
    let (client, server, _connected) =
        setup(register_responses(b"R0", &[0x78, 0x56, 0x34, 0x12])).await;

    for core in [70000i64, 32768, 65536] {
        let value = call_err(
            &client,
            "read_register",
            json!({"name": "R0", "core": core}),
        )
        .await;
        assert_eq!(value["error"], json!("ValueError"), "core {core}");
        assert_eq!(
            value["message"],
            json!("Invalid arguments: register tools require 'core' between 0 and 32767"),
            "core {core}"
        );
    }

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn read_register_skips_aarch64_fallbacks_when_the_cpu_is_not_aarch64() {
    // On a non-AArch64 target the SPR/alias fallbacks must not fire, even
    // when the register-window read reports "register not found": the
    // original error is returned instead of retrying an AArch64-only
    // expression such as Register(X29) or d.l(spr:...). The ISA probe is a
    // register-object read of X29 — X-named registers only exist on AArch64,
    // and the probe uses the same API the fallback retries. (The earlier
    // Register(CurrentEL) evaluate probe is rejected by real R.2023.02
    // targets — "unknown register name: CURRENTEL" — which made the
    // fallbacks unreachable on live hardware.)
    let (client, server, _connected) =
        setup(move |request| match (request.command, request.option) {
            (0x74, 0x25) => (92, b"register not found\0".to_vec()),
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let value = call_err(&client, "read_register", json!({"name": "FP"})).await;
    let message = value["message"].as_str().expect("error message");
    assert!(
        message.contains("not found"),
        "the original error must surface: {message}"
    );
    assert!(
        !message.contains("X29"),
        "no alias fallback may run on a non-AArch64 target: {message}"
    );
    assert!(
        !message.contains("spr"),
        "no SPR fallback may run on a non-AArch64 target: {message}"
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn read_register_runs_aarch64_fallbacks_even_outside_the_cpu_name_list() {
    // The SPR fallback must fire on any AArch64 target: ESR_EL1 is not in
    // the register window, so the read fails and the d.l(spr:...) path
    // resolves the value. The ISA is probed by reading X29 through the
    // register-object API (X-named registers only exist on AArch64), so
    // mainstream cores that a CPU() name list missed (Cortex-A73/A77,
    // X-series, Neoverse, Apple M-series) still fall back — and unlike the
    // previous Register(CurrentEL) evaluate probe, the X29 read works on
    // real R.2023.02 targets. No CPU() request may appear on the wire.
    let (client, server, _connected) =
        setup(move |request| match (request.command, request.option) {
            (0x74, 0x25) if request.register_name == "X29" => {
                (0, register_object_payload(b"X3", &[0, 0, 0, 0]))
            }
            (0x72, 0x05) if request.text == "d.l(spr:0x30520)" => {
                (0, function_payload(0x0008, "16"))
            }
            (0x74, 0x25) => (92, b"register not found\0".to_vec()),
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let value = call(&client, "read_register", json!({"name": "ESR_EL1"})).await;
    assert_eq!(value["spr"], json!("0x30520"));
    assert_eq!(value["value"], json!(16));
    assert_eq!(value["unit"], json!("SPR"));
    assert_eq!(value["name"], json!("ESR_EL1"));

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn read_register_spr_fallback_switches_the_core_focus_and_restores_it() {
    // Live-verified behavior driving this contract (bug #9): SPR access-class
    // expressions (d.l/d.q(spr:...)) follow PowerView's *current* core focus —
    // the register object's CO tag has no effect on that path. An explicit
    // `core` must therefore query the focus (CORE()), switch (CORE n.),
    // evaluate, and restore the focus (CORE m.), in that order.
    let log = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen = Arc::clone(&log);
    let (client, server, _connected) = setup(move |request| {
        if request.command == 0x72 {
            seen.lock().unwrap().push(request.text.clone());
        }
        match (request.command, request.option) {
            (0x74, 0x25) if request.register_name == "X29" => {
                (0, register_object_payload(b"X3", &[0, 0, 0, 0]))
            }
            (0x74, 0x25) => (92, b"register not found\0".to_vec()),
            (0x72, 0x05) if request.text == "CORE()" => (0, function_payload(0x0008, "0.")),
            (0x72, 0x04) if request.text == "CORE 1." => (0, Vec::new()),
            (0x72, 0x04) if request.text == "CORE 0." => (0, Vec::new()),
            (0x72, 0x05) if request.text == "d.l(spr:0x30100)" => {
                (0, function_payload(0x0008, "1395"))
            }
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let value = call(
        &client,
        "read_register",
        json!({"name": "SCTLR_EL1", "core": 1}),
    )
    .await;
    assert_eq!(value["value"], json!(1395), "SPR result: {value}");
    assert_eq!(value["spr"], json!("0x30100"));
    assert_eq!(value["core"], json!(1));
    assert_eq!(value["unit"], json!("SPR"));
    assert!(
        value["note"]
            .as_str()
            .unwrap_or_default()
            .contains("temporarily switching the focus"),
        "note must describe the focus switch: {value}"
    );

    let texts = log.lock().unwrap().clone();
    let core_traffic: Vec<&String> = texts.iter().filter(|t| t.starts_with("CORE")).collect();
    assert_eq!(
        core_traffic,
        vec!["CORE()", "CORE 1.", "CORE 0."],
        "focus must be queried, switched, and restored in order: {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t == "d.l(spr:0x30100)"),
        "the SPR read must run between the switch and the restore: {texts:?}"
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn read_register_spr_fallback_without_core_never_touches_the_focus() {
    // Without an explicit core the SPR read follows the focus as before:
    // no CORE()/CORE n. request may appear on the wire.
    let (client, server, _connected) =
        setup(move |request| match (request.command, request.option) {
            (0x74, 0x25) if request.register_name == "X29" => {
                (0, register_object_payload(b"X3", &[0, 0, 0, 0]))
            }
            (0x74, 0x25) => (92, b"register not found\0".to_vec()),
            (0x72, 0x05) if request.text == "d.l(spr:0x30100)" => {
                (0, function_payload(0x0008, "1395"))
            }
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let value = call(&client, "read_register", json!({"name": "SCTLR_EL1"})).await;
    assert_eq!(value["value"], json!(1395), "SPR result: {value}");
    assert!(
        value["note"]
            .as_str()
            .unwrap_or_default()
            .contains("pass `core` to read a specific core"),
        "note must invite the caller to pass core: {value}"
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn read_register_spr_fallback_restores_the_focus_even_when_the_read_fails() {
    // The focus must return to the original core even when the SPR read
    // fails; the read error still surfaces to the caller.
    let log = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen = Arc::clone(&log);
    let (client, server, _connected) = setup(move |request| {
        if request.command == 0x72 {
            seen.lock().unwrap().push(request.text.clone());
        }
        match (request.command, request.option) {
            (0x74, 0x25) if request.register_name == "X29" => {
                (0, register_object_payload(b"X3", &[0, 0, 0, 0]))
            }
            (0x74, 0x25) => (92, b"register not found\0".to_vec()),
            (0x72, 0x05) if request.text == "CORE()" => (0, function_payload(0x0008, "0.")),
            (0x72, 0x04) if request.text == "CORE 1." => (0, Vec::new()),
            (0x72, 0x04) if request.text == "CORE 0." => (0, Vec::new()),
            (0x72, 0x05) if request.text == "d.l(spr:0x30100)" => {
                (90, function_payload(0, "bus error at address SPR:0x30100"))
            }
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let value = call_err(
        &client,
        "read_register",
        json!({"name": "SCTLR_EL1", "core": 1}),
    )
    .await;
    assert_eq!(value["error"], json!("RegisterError"), "error: {value}");
    assert!(
        value["message"]
            .as_str()
            .unwrap_or_default()
            .contains("SPR fallback"),
        "the SPR failure must surface: {value}"
    );
    let texts = log.lock().unwrap().clone();
    assert!(
        texts.iter().any(|t| t == "CORE 0."),
        "the focus must be restored after the failure: {texts:?}"
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn write_register_spr_fallback_switches_the_core_focus_and_restores_it() {
    // The SPR write follows the same focus discipline as the read.
    let log = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen = Arc::clone(&log);
    let (client, server, _connected) = setup(move |request| {
        if request.command == 0x72 {
            seen.lock().unwrap().push(request.text.clone());
        }
        match (request.command, request.option) {
            (0x74, 0x25) if request.register_name == "X29" => {
                (0, register_object_payload(b"X3", &[0, 0, 0, 0]))
            }
            (0x74, 0x25) => (92, b"register not found\0".to_vec()),
            (0x72, 0x05) if request.text == "CORE()" => (0, function_payload(0x0008, "0.")),
            (0x72, 0x04) if request.text == "CORE 1." => (0, Vec::new()),
            (0x72, 0x04) if request.text == "CORE 0." => (0, Vec::new()),
            (0x72, 0x04) if request.text == "d.l(spr:0x30520):0x2A" => (0, Vec::new()),
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let value = call(
        &client,
        "write_register",
        json!({"name": "ESR_EL1", "value": 42, "core": 1}),
    )
    .await;
    assert_eq!(value["value"], json!(42), "SPR write result: {value}");
    assert_eq!(value["spr"], json!("0x30520"));
    assert_eq!(value["core"], json!(1));
    let texts = log.lock().unwrap().clone();
    let core_traffic: Vec<&String> = texts.iter().filter(|t| t.starts_with("CORE")).collect();
    assert_eq!(
        core_traffic,
        vec!["CORE()", "CORE 1.", "CORE 0."],
        "focus must be queried, switched, and restored: {texts:?}"
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn read_register_out_of_range_core_reports_the_core_range() {
    // Live-verified on a dual-core Cortex-A53 (bug #9): a core id that does
    // not exist makes every register width answer FN2/status 91 (official
    // T32_ERR_READREGOBJ_MAXCORE). The error must explain the core range
    // instead of hinting at a halt.
    let (client, server, _connected) =
        setup(move |request| match (request.command, request.option) {
            (0x74, 0x25) => (91, b"\0".to_vec()),
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let value = call_err(&client, "read_register", json!({"name": "PC", "core": 2})).await;
    assert_eq!(value["error"], json!("RegisterError"), "error: {value}");
    let message = value["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("exceeds the number of cores"),
        "message must name the core-range cause: {value}"
    );
    let suggestion = value["suggestion"].as_str().unwrap_or_default();
    assert!(
        suggestion.contains("core") && !suggestion.contains("break_"),
        "suggestion must point at the core range, not a halt: {value}"
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn write_register_runs_aarch64_fallbacks() {
    // `write_register` mirrors `read_register`: a window read that fails
    // with "register not found" retries the write through the AArch64
    // fallbacks — the `FP` alias as `X29`, and known SPR names through the
    // SPR access class — gated on the X29 register-object ISA probe. No
    // CPU() request may appear on the wire.
    let (client, server, _connected) =
        setup(move |request| match (request.command, request.option) {
            (0x74, 0x25) if request.register_name == "X29" => {
                (0, register_object_payload(b"X3", &[0, 0, 0, 0]))
            }
            (0x74, 0x25) if request.register_name == "FP" => (92, b"register not found\0".to_vec()),
            (0x74, 0x25) if request.register_name == "ESR_EL1" => {
                (92, b"register not found\0".to_vec())
            }
            // The alias write lands on X29 through the register window and
            // the SPR write through the DATA command (0x72/0x04).
            (0x74, 0x26) if request.register_name == "X29" => (0, Vec::new()),
            (0x72, 0x04) if request.text == "d.l(spr:0x30520):0x2A" => (0, Vec::new()),
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    // SPR write through the access class.
    let spr = call(
        &client,
        "write_register",
        json!({"name": "ESR_EL1", "value": 42}),
    )
    .await;
    assert_eq!(spr["name"], json!("ESR_EL1"));
    assert_eq!(spr["spr"], json!("0x30520"));
    assert_eq!(spr["unit"], json!("SPR"));
    assert_eq!(spr["value"], json!(42));
    assert_eq!(spr["width"], json!(32));
    assert!(
        spr["note"]
            .as_str()
            .unwrap_or_default()
            .contains("written via the SPR access class"),
        "note should describe the SPR write: {spr}"
    );

    // Alias write through X29.
    let alias = call(&client, "write_register", json!({"name": "FP", "value": 7})).await;
    assert_eq!(alias["alias_of"], json!("X29"));
    assert_eq!(alias["unit"], json!("CPU"));
    assert_eq!(alias["value"], json!(7));
    assert!(
        alias["note"]
            .as_str()
            .unwrap_or_default()
            .contains("alias of X29"),
        "note should describe the alias write: {alias}"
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

#[tokio::test]
async fn connect_to_another_instance_leaves_the_default_session_intact() {
    // Multi-instance semantics: `connect {"port": P}` targets P's instance
    // slot. A session already open on the default instance must stay live and
    // keep serving instance-less calls, while the new session serves
    // `{"instance": P}` calls and nothing else.
    use std::sync::atomic::{AtomicUsize, Ordering};

    let default_pings = Arc::new(AtomicUsize::new(0));
    let seen_default = Arc::clone(&default_pings);
    let (client, server_one, _connected) =
        setup(move |request| match (request.command, request.option) {
            (0x73, 0x00) => {
                seen_default.fetch_add(1, Ordering::SeqCst);
                (0, Vec::new())
            }
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let instance_pings = Arc::new(AtomicUsize::new(0));
    let seen_instance = Arc::clone(&instance_pings);
    let (listener_two, port_two) = bind_mock().await;
    let server_two = spawn_mock(listener_two, move |request| {
        match (request.command, request.option) {
            (0x73, 0x00) => {
                seen_instance.fetch_add(1, Ordering::SeqCst);
                (0, Vec::new())
            }
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let second = text_of(&call_raw(&client, "connect", json!({"port": port_two})).await);
    assert_eq!(second, "Connected to TRACE32 debugger.");

    // The new instance session answers calls selecting it, and only it.
    let pinged = text_of(&call_raw(&client, "ping", json!({"instance": port_two})).await);
    assert_eq!(pinged, "Ping successful — debugger is reachable.");
    assert_eq!(
        instance_pings.load(Ordering::SeqCst),
        1,
        "the instance session must answer the instance ping"
    );
    assert_eq!(
        default_pings.load(Ordering::SeqCst),
        0,
        "the default session must not answer an instance ping"
    );

    // The default session was neither closed nor replaced.
    let pinged = text_of(&call_raw(&client, "ping", json!({})).await);
    assert_eq!(pinged, "Ping successful — debugger is reachable.");
    assert_eq!(
        default_pings.load(Ordering::SeqCst),
        1,
        "the default session must still answer instance-less calls"
    );
    assert_eq!(instance_pings.load(Ordering::SeqCst), 1);

    client.cancel().await.expect("cancel client");
    server_one.await.unwrap();
    server_two.await.unwrap();
}

#[tokio::test]
async fn connect_replaces_a_session_in_the_same_instance_slot() {
    // Same-slot replacement: a second `connect` on the same instance must
    // close the first session (while holding that instance's slot) and leave
    // the second session live. The mock accepts both connections, records
    // which one serves the ping, and observes the first stream closing.
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port_two = listener.local_addr().unwrap().port();
    let accepts = Arc::new(AtomicUsize::new(0));
    let pings_first = Arc::new(AtomicUsize::new(0));
    let pings_second = Arc::new(AtomicUsize::new(0));
    let first_closed = Arc::new(AtomicBool::new(false));

    let server = tokio::spawn({
        let accepts = Arc::clone(&accepts);
        let pings_first = Arc::clone(&pings_first);
        let pings_second = Arc::clone(&pings_second);
        let first_closed = Arc::clone(&first_closed);
        async move {
            // Serve both connections concurrently: the replacement dials the
            // second connection *before* closing the first one.
            for index in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                accepts.fetch_add(1, Ordering::SeqCst);
                let pings_first = Arc::clone(&pings_first);
                let pings_second = Arc::clone(&pings_second);
                let first_closed = Arc::clone(&first_closed);
                tokio::spawn(async move {
                    tcp_handshake(&mut stream).await;
                    while let Some((_, body)) = try_read_tcp_frame(&mut stream).await {
                        let request = parse_request(&body);
                        let (status, payload) = match (request.command, request.option) {
                            (0x73, 0x00) => {
                                let counter = if index == 0 {
                                    &pings_first
                                } else {
                                    &pings_second
                                };
                                counter.fetch_add(1, Ordering::SeqCst);
                                (0, Vec::new())
                            }
                            _ => (90, b"unexpected request".to_vec()),
                        };
                        stream
                            .write_all(&response_frame(request.id, status, &payload))
                            .await
                            .ok();
                    }
                    // EOF: the client closed this session.
                    if index == 0 {
                        first_closed.store(true, Ordering::SeqCst);
                    }
                });
            }
        }
    });

    let client = connect_server(e2e_config(1, scratch_dir(port_two))).await;

    // Two connects to the same instance: the second replaces the first.
    let first = text_of(&call_raw(&client, "connect", json!({"port": port_two})).await);
    assert_eq!(first, "Connected to TRACE32 debugger.");
    let second = text_of(&call_raw(&client, "connect", json!({"port": port_two})).await);
    assert_eq!(second, "Connected to TRACE32 debugger.");
    assert_eq!(accepts.load(Ordering::SeqCst), 2, "each connect dials once");

    // Replacing the session closes the old transport.
    tokio::time::timeout(Duration::from_secs(2), async {
        while !first_closed.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the replaced session must be closed");

    // The second session is the live one: the ping is answered on it.
    let pinged = text_of(&call_raw(&client, "ping", json!({"instance": port_two})).await);
    assert_eq!(pinged, "Ping successful — debugger is reachable.");
    assert_eq!(pings_second.load(Ordering::SeqCst), 1);
    assert_eq!(
        pings_first.load(Ordering::SeqCst),
        0,
        "the replaced session must not serve calls"
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn manage_instances_lifecycle_end_to_end() {
    // `manage_instances` through the full MCP path: list, connect, reuse via
    // per-call selection, disconnect. The second port is deliberately not part
    // of `Config.instances`, so it is listed with `configured: false`.
    let (client, server_one, port_one) =
        setup_with_port(|request| match (request.command, request.option) {
            (0x74, 0x10) => (0, vec![2]), // get_state: stopped
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let (listener_two, port_two) = bind_mock().await;
    let server_two = spawn_mock(listener_two, |request| {
        match (request.command, request.option) {
            (0x74, 0x10) => (0, vec![2]),
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let list = call(&client, "manage_instances", json!({"action": "list"})).await;
    assert_eq!(list["default_port"], json!(port_one));
    assert_eq!(
        list["instances"],
        json!([{"port": port_one, "configured": true, "connected": true}]),
        "only the connected default instance is registered before the connect"
    );

    let value = call(
        &client,
        "manage_instances",
        json!({"action": "connect", "port": port_two}),
    )
    .await;
    assert_eq!(value, json!({"port": port_two, "connected": true}));

    let list = call(&client, "manage_instances", json!({"action": "list"})).await;
    let mut instances = vec![
        json!({"port": port_one, "configured": true, "connected": true}),
        json!({"port": port_two, "configured": false, "connected": true}),
    ];
    instances.sort_by_key(|entry| entry["port"].as_u64().expect("port"));
    assert_eq!(list["instances"], json!(instances));

    // The session opened by `manage_instances` serves per-call selection; a
    // second dial would never handshake because `spawn_mock` accepts once.
    let state = call(&client, "get_state", json!({"instance": port_two})).await;
    assert_eq!(state, json!({"state": 2, "state_name": "stopped"}));

    let value = call(
        &client,
        "manage_instances",
        json!({"action": "disconnect", "port": port_two}),
    )
    .await;
    assert_eq!(value, json!({"port": port_two, "connected": false}));

    let list = call(&client, "manage_instances", json!({"action": "list"})).await;
    let entry = list["instances"]
        .as_array()
        .expect("instances")
        .iter()
        .find(|entry| entry["port"] == json!(port_two))
        .expect("the disconnected port stays listed");
    assert_eq!(entry["configured"], json!(false));
    assert_eq!(entry["connected"], json!(false));

    client.cancel().await.expect("cancel client");
    server_one.await.unwrap();
    server_two.await.unwrap();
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
async fn set_breakpoint_with_access_class_resolves_the_normalized_location() {
    // The symbol lookups must use the parsed address value (`D:0x5f180`),
    // never the raw input text (which would produce the invalid
    // `sYmbol.FUNCTION(D:D:0x5f180)` and silently null every location field).
    let (client, server, _connected) = setup(move |request| {
        if let Some(response) = location_responses(request) {
            return response;
        }
        match (request.command, request.option) {
            (0x74, 0x45) => (0, Vec::new()),
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let value = call(&client, "set_breakpoint", json!({"address": "D:0x5f180"})).await;
    assert_eq!(
        value,
        json!({
            "address": "D:0x5f180",
            "breakpoint": "address: D:0x0005f180, size: None, type_: PROGRAM, impl: AUTO, action: NONE, core: None, enabled: True",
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

    let result = call_raw(&client, "list_breakpoints", json!({})).await;
    assert_eq!(
        result.structured_content, None,
        "top-level JSON arrays stay text-only"
    );
    let value: Value =
        serde_json::from_str(&text_of(&result)).expect("list_breakpoints text is JSON");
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
async fn delete_breakpoint_deletes_every_kind_at_the_address() {
    // A PROGRAM and a READ breakpoint can coexist at one address. TRACE32
    // matches the deletion against the type of the delete object, so the
    // call must delete every kind the pre-list reports.
    let kinds = Arc::new(std::sync::Mutex::new(Vec::<BreakpointKind>::new()));
    let server_kinds = Arc::clone(&kinds);
    let lists = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let server_lists = Arc::clone(&lists);
    let (client, server, _connected) =
        setup(move |request| match (request.command, request.option) {
            (0x74, 0x64) => {
                let nth = server_lists.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if nth == 0 {
                    (
                        0,
                        breakpoint_list_payload(&[(0x1000, true, 1, 0), (0x1000, true, 2, 0)]),
                    )
                } else {
                    (0, breakpoint_list_payload(&[]))
                }
            }
            (0x74, 0x45) => {
                let mut reader = Reader::new(&request.data[2..]);
                let breakpoint = Breakpoint::decode(&mut reader).expect("decode delete object");
                server_kinds.lock().unwrap().push(breakpoint.kind);
                (0, Vec::new())
            }
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let text = text_of(&call_raw(&client, "delete_breakpoint", json!({"address": "0x1000"})).await);
    assert_eq!(text, "Breakpoint at 0x1000 deleted.");

    let got = kinds.lock().unwrap().clone();
    assert_eq!(got.len(), 2, "one delete per kind: {got:?}");
    assert!(got.contains(&BreakpointKind::Program), "{got:?}");
    assert!(got.contains(&BreakpointKind::Read), "{got:?}");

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
async fn break_retries_a_transiently_rejected_halt() {
    // Bug #8 live-observed failure mode (now applying to plain break_): T32
    // can reject a Break with a "target running" FN1 error once and accept
    // the next attempt. break_ must retry with a bound instead of surfacing
    // the first rejection.
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = Arc::clone(&attempts);
    let (client, server, _connected) = setup(move |request| {
        if let Some(response) = location_responses(request) {
            return response;
        }
        match (request.command, request.option) {
            (0x72, 0x04) if request.text == "Break" => {
                let count = seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if count < 2 {
                    (90, function_payload(0, "target running"))
                } else {
                    (0, Vec::new())
                }
            }
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let value = call(&client, "break_", json!({})).await;
    assert_eq!(
        value,
        expected_halt_location("break", "halted"),
        "the third attempt must halt and report the location: {value}"
    );
    assert_eq!(
        attempts.load(std::sync::atomic::Ordering::SeqCst),
        3,
        "exactly three Break requests (two rejections + one success)"
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn break_reports_a_halt_specific_envelope_when_the_rejection_persists() {
    // Bug #11: in a wedged running state (a previous session left the target
    // running on a degraded debug link), T32 rejects every Break with a
    // "target running" error. The generic suggestion for that text ("Call
    // 'break_' first") contradicts the failing action, so the final error
    // must be rewritten into the halt-specific envelope.
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = Arc::clone(&attempts);
    let (client, server, _connected) =
        setup(move |request| match (request.command, request.option) {
            (0x72, 0x04) if request.text == "Break" => {
                seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                (90, function_payload(0, "target running"))
            }
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let value = call_err(&client, "break_", json!({})).await;
    assert_eq!(value["error"], json!("CommandError"), "error: {value}");
    let message = value["message"].as_str().expect("message string");
    assert!(
        message.starts_with("halt was rejected while the target is running:"),
        "message must use the halt-specific prefix: {message}"
    );
    assert!(
        message.contains("target running"),
        "message must keep the T32 detail: {message}"
    );
    let suggestion = value["suggestion"].as_str().expect("suggestion string");
    assert!(
        suggestion.contains("power-cycle") && suggestion.contains("SYStem.Up"),
        "suggestion must point at recovery, not reconnecting: {suggestion}"
    );
    assert!(
        suggestion.contains("snoop_pc"),
        "suggestion must offer the SNOOPer diagnosis path: {suggestion}"
    );
    assert!(
        !suggestion.contains("break_' first"),
        "a failing halt must not recommend calling break_: {suggestion}"
    );
    assert_eq!(
        attempts.load(std::sync::atomic::Ordering::SeqCst),
        3,
        "the bounded retry must run all three attempts"
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn break_does_not_retry_other_errors() {
    // Only the "target running" rejection class is retried; anything else
    // (including transport-shaped failures) must surface immediately without
    // burning the retry budget.
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = Arc::clone(&attempts);
    let (client, server, _connected) =
        setup(move |request| match (request.command, request.option) {
            (0x72, 0x04) if request.text == "Break" => {
                seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                (90, function_payload(0, "some other failure"))
            }
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let value = call_err(&client, "break_", json!({})).await;
    assert_eq!(value["error"], json!("CommandError"), "error: {value}");
    let message = value["message"].as_str().expect("message string");
    assert!(
        message.contains("some other failure") && !message.contains("halt was rejected"),
        "the original error must surface unchanged: {message}"
    );
    assert_eq!(
        attempts.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "non-rejection errors must not be retried"
    );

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
    assert_eq!(value, json!({"state": 2, "state_name": "stopped"}));

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn json_object_results_carry_structured_content() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x74, 0x10) => (0, vec![2]),
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let result = call_raw(&client, "get_state", json!({})).await;
    assert_eq!(result.is_error, Some(false));
    assert_eq!(
        result.structured_content,
        Some(json!({"state": 2, "state_name": "stopped"}))
    );
    assert_eq!(text_of(&result), r#"{"state":2,"state_name":"stopped"}"#);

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

// ---------------------------------------------------------------------------
// Tests: composite / docs / peripheral tools
// ---------------------------------------------------------------------------

/// Halt-location answers keyed to the PC `0x5f180` (see [`location_responses`]).
fn composite_location(request: &Request) -> Option<(u8, Vec<u8>)> {
    match request.text.as_str() {
        "Register(PC)" => Some((0, function_payload(0x0008, "389504"))),
        "Register(SP)" => Some((90, function_payload(0, "unknown register name"))),
        "Register(LR)" => Some((0, function_payload(0x0008, "389376"))),
        "CPU()" => Some((0, function_payload(0, "Cortex-A53"))),
        text if text.starts_with("sYmbol.FUNCTION(") => Some((0, function_payload(0, "main"))),
        text if text.starts_with("sYmbol.SOURCEFILE(") => Some((0, function_payload(0, "main.c"))),
        text if text.starts_with("sYmbol.SOURCELINE(") => Some((0, function_payload(0x0008, "42"))),
        _ => None,
    }
}

#[tokio::test]
async fn get_context_returns_state_location_fields() {
    let (client, server, _connected) = setup(move |request| {
        if let Some(response) = composite_location(request) {
            return response;
        }
        match (request.command, request.option) {
            (0x74, 0x10) => (0, vec![2]),
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let value = call(&client, "get_context", json!({})).await;
    assert_eq!(
        value,
        json!({
            "cpu": "Cortex-A53",
            "function": "main",
            "lr": "0x5f100",
            "pc": "0x5f180",
            "source_file": "main.c",
            "source_line": 42,
            "sp": null,
            "state": 2,
            "state_name": "stopped",
        })
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn get_source_location_resolves_a_given_address() {
    let (client, server, _connected) = setup(move |request| {
        if let Some(response) = composite_location(request) {
            return response;
        }
        (90, b"unexpected request".to_vec())
    })
    .await;

    let value = call(&client, "get_source_location", json!({"address": "0x1000"})).await;
    assert_eq!(
        value,
        json!({"address": "0x1000", "function": "main", "source_file": "main.c", "source_line": 42})
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn evaluate_expression_reports_success_without_error_key() {
    let (client, server, _connected) = setup(|request| match request.text.as_str() {
        "Var.VALUE(v.f)" => (0, function_payload(0x0008, "42")),
        "Var.TYPEOF(v.f)" => (0, function_payload(0, "int")),
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(&client, "evaluate_expression", json!({"expression": "v.f"})).await;
    assert_eq!(
        value,
        json!({"expression": "v.f", "type": "int", "value": 42})
    );
    assert!(value.get("error").is_none());
    assert!(value.get("hex").is_none(), "decimal format adds no hex key");

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn get_system_info_degrades_nulls_and_fills_fields() {
    let (client, server, port) =
        setup_with_port(|request| match (request.command, request.option) {
            (0x74, 0x10) => (0, vec![2]),
            (0x72, _) => match request.text.as_str() {
                "CPU()" => (0, function_payload(0, "Cortex-A53")),
                "CPUFAMILY()" => (90, function_payload(0, "family failed")),
                "SYSTEM.BIGENDIAN()" => (0, function_payload(0x0001, "FALSE()")),
                "CORE()" => (0, function_payload(0x0008, "0.")),
                "STATE.TARGET()" => (90, function_payload(0, "state line failed")),
                _ => (90, b"unexpected request".to_vec()),
            },
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let value = call(&client, "get_system_info", json!({})).await;
    assert_eq!(
        value,
        json!({
            "big_endian": false,
            "core": 0,
            "cpu": "Cortex-A53",
            "cpu_family": null,
            "instance": {
                "host": "127.0.0.1",
                "name": "default",
                "port": port,
                "protocol": "TCP",
            },
            "state": 2,
            "state_name": "stopped",
            "state_line": null,
        })
    );
    assert!(value.get("registers").is_none());

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn get_system_info_reports_the_full_structured_status_end_to_end() {
    let (client, server, port) =
        setup_with_port(|request| match (request.command, request.option) {
            (0x74, 0x10) => (0, vec![2]),
            (0x72, _) => match request.text.as_str() {
                "CPU()" => (0, function_payload(0, "Cortex-A53")),
                "CPUFAMILY()" => (0, function_payload(0, "ARM Cortex-A")),
                "SYSTEM.BIGENDIAN()" => (0, function_payload(0x0001, "TRUE()")),
                "CORE()" => (0, function_payload(0x0008, "1.")),
                "STATE.TARGET()" => (0, function_payload(0, "stopped at main")),
                _ => (90, b"unexpected request".to_vec()),
            },
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let value = call(&client, "get_system_info", json!({})).await;
    assert_eq!(
        value,
        json!({
            "big_endian": true,
            "core": 1,
            "cpu": "Cortex-A53",
            "cpu_family": "ARM Cortex-A",
            "instance": {
                "host": "127.0.0.1",
                "name": "default",
                "port": port,
                "protocol": "TCP",
            },
            "state": 2,
            "state_name": "stopped",
            "state_line": "stopped at main",
        })
    );
    let keys: Vec<&str> = value
        .as_object()
        .expect("result must be an object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        vec![
            "big_endian",
            "cpu",
            "cpu_family",
            "instance",
            "core",
            "state",
            "state_name",
            "state_line",
        ]
    );
    assert!(value.get("registers").is_none());

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn get_system_info_include_registers_end_to_end() {
    let (client, server, _port) =
        setup_with_port(|request| match (request.command, request.option) {
            (0x74, 0x10) => (0, vec![2]),
            (0x72, _) => match request.text.as_str() {
                "CPU()" => (0, function_payload(0, "Cortex-A53")),
                "CPUFAMILY()" => (0, function_payload(0, "ARM")),
                "SYSTEM.BIGENDIAN()" => (0, function_payload(0x0001, "FALSE()")),
                "CORE()" => (0, function_payload(0x0008, "0.")),
                "STATE.TARGET()" => (0, function_payload(0, "stopped")),
                r#"Register.LIST("")"# => (0, function_payload(0x8000, "")),
                _ => (90, b"unexpected request".to_vec()),
            },
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let value = call(
        &client,
        "get_system_info",
        json!({"include_registers": true}),
    )
    .await;
    assert_eq!(value["registers"], json!([]));
    assert_eq!(value["core"], json!(0));
    assert_eq!(value["state"], json!(2));
    assert_eq!(value["state_line"], json!("stopped"));

    let keys: Vec<&str> = value
        .as_object()
        .expect("result must be an object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        vec![
            "big_endian",
            "cpu",
            "cpu_family",
            "instance",
            "core",
            "state",
            "state_name",
            "state_line",
            "registers",
        ]
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn get_system_info_include_registers_is_bool_only_end_to_end() {
    // Only a JSON boolean enables the snapshot; the string "true" must leave
    // the key absent and send no enumeration request. The mock answers any
    // `Register.LIST` with an error, so a wrongly present key would surface
    // as `registers: null` and fail the assertion.
    let (client, server, _port) =
        setup_with_port(|request| match (request.command, request.option) {
            (0x74, 0x10) => (0, vec![2]),
            (0x72, _) => match request.text.as_str() {
                "CPU()" => (0, function_payload(0, "Cortex-A53")),
                "CPUFAMILY()" => (0, function_payload(0, "ARM")),
                "SYSTEM.BIGENDIAN()" => (0, function_payload(0x0001, "FALSE()")),
                "CORE()" => (0, function_payload(0x0008, "0.")),
                "STATE.TARGET()" => (0, function_payload(0, "stopped")),
                _ => (90, b"unexpected request".to_vec()),
            },
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let value = call(
        &client,
        "get_system_info",
        json!({"include_registers": "true"}),
    )
    .await;
    assert!(
        value.get("registers").is_none(),
        "a string must not enable registers: {value}"
    );
    assert_eq!(value["cpu"], json!("Cortex-A53"));
    assert_eq!(value["state"], json!(2));

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn get_system_info_include_registers_degrades_to_null_end_to_end() {
    // A failed enumeration keeps the key and nulls only that field.
    let (client, server, _port) =
        setup_with_port(|request| match (request.command, request.option) {
            (0x74, 0x10) => (0, vec![2]),
            (0x72, _) => match request.text.as_str() {
                "CPU()" => (0, function_payload(0, "Cortex-A53")),
                "CPUFAMILY()" => (0, function_payload(0, "ARM")),
                "SYSTEM.BIGENDIAN()" => (0, function_payload(0x0001, "FALSE()")),
                "CORE()" => (0, function_payload(0x0008, "0.")),
                "STATE.TARGET()" => (0, function_payload(0, "stopped")),
                r#"Register.LIST("")"# => (90, function_payload(0, "enumeration failed")),
                _ => (90, b"unexpected request".to_vec()),
            },
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let value = call(
        &client,
        "get_system_info",
        json!({"include_registers": true}),
    )
    .await;
    assert_eq!(value["registers"], json!(null));
    assert_eq!(value["cpu"], json!("Cortex-A53"));
    assert_eq!(value["state"], json!(2));

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn get_system_info_registers_match_read_all_registers_end_to_end() {
    // One enumerated register: the embedded array must carry the same object
    // shape read_all_registers returns (width fallback R64 → R32, unit probes
    // FPU/VPU fail → CPU).
    let (client, server, _port) =
        setup_with_port(|request| match (request.command, request.option) {
            (0x74, 0x10) => (0, vec![2]),
            (0x74, 0x25) if request.width == 3 => (92, b"not found\0".to_vec()),
            (0x74, 0x25) => (0, register_object_payload(b"R0", &[1, 2, 3, 4])),
            (0x72, _) => match request.text.as_str() {
                "CPU()" => (0, function_payload(0, "Cortex-A53")),
                "CPUFAMILY()" => (0, function_payload(0, "ARM")),
                "SYSTEM.BIGENDIAN()" => (0, function_payload(0x0001, "FALSE()")),
                "CORE()" => (0, function_payload(0x0008, "0.")),
                "STATE.TARGET()" => (0, function_payload(0, "stopped")),
                r#"Register.LIST("")"# => (0, function_payload(0, "R0")),
                r#"Register.LIST("R0")"# => (0, function_payload(0x8000, "")),
                "FPU(R0)" => (90, b"probe failed\0".to_vec()),
                "VPU(R0)" => (90, b"probe failed\0".to_vec()),
                _ => (90, b"unexpected request".to_vec()),
            },
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let value = call(
        &client,
        "get_system_info",
        json!({"include_registers": true}),
    )
    .await;
    assert_eq!(
        value["registers"],
        json!([{"name": "R0", "unit": "CPU", "value": 0x04030201}])
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn get_system_info_instance_reports_the_selected_instance_end_to_end() {
    // `instance` describes the selected slot, not the configured default: the
    // mock port intentionally differs from the configured port 1, so the
    // descriptor reports the selected port with the `instance-<port>` name.
    //
    // `connect {"port": P}` dials P *and* selects P's instance slot (the port
    // argument doubles as the instance selector), so the follow-up call must
    // select the same instance to find the session.
    let (listener, port) = bind_mock().await;
    let server = spawn_mock(listener, |request| {
        match (request.command, request.option) {
            (0x74, 0x10) => (0, vec![2]),
            (0x72, _) => match request.text.as_str() {
                "CPU()" => (0, function_payload(0, "Cortex-A53")),
                "CPUFAMILY()" => (0, function_payload(0, "ARM")),
                "SYSTEM.BIGENDIAN()" => (0, function_payload(0x0001, "FALSE()")),
                "CORE()" => (0, function_payload(0x0008, "0.")),
                "STATE.TARGET()" => (0, function_payload(0, "stopped")),
                _ => (90, b"unexpected request".to_vec()),
            },
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;
    let client = connect_server(e2e_config(1, scratch_dir(port))).await;
    assert_eq!(
        text_of(&call_raw(&client, "connect", json!({"port": port})).await),
        "Connected to TRACE32 debugger."
    );

    let value = call(&client, "get_system_info", json!({"instance": port})).await;
    assert_eq!(
        value["instance"],
        json!({
            "host": "127.0.0.1",
            "name": format!("instance-{port}"),
            "port": port,
            "protocol": "TCP",
        }),
        "instance must report the selected slot, not the configured default"
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn read_string_truncates_by_scalars() {
    let (client, server, _connected) = setup(|request| match request.text.as_str() {
        "Data.STRing(D:0x20000000)" => (0, function_payload(0, "héllo")),
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(
        &client,
        "read_string",
        json!({"address": "D:0x20000000", "max_length": 4}),
    )
    .await;
    // "héllo" truncated to 4 chars is "héll"; the length counts UTF-8 bytes (5).
    assert_eq!(
        value,
        json!({"address": "D:0x20000000", "length": 5, "string": "héll"})
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn backtrace_with_depth_zero_walks_nothing_and_reports_no_truncation() {
    // depth 0 requests no frames, so nothing can have been cut off: an
    // empty frame list must not report truncated (0 >= 0 without the
    // guard), and no request may reach the wire.
    let (client, server, _connected) = setup(move |request| {
        let _ = (request.command, request.option);
        (90, b"unexpected request".to_vec())
    })
    .await;

    let value = call(&client, "backtrace", json!({"depth": 0})).await;
    assert_eq!(value, json!({"depth": 0, "frames": [], "truncated": false}));

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn dump_memory_formatted_renders_rows() {
    let (client, server, _connected) =
        setup(move |request| match (request.command, request.option) {
            (0x74, 0x30) => {
                assert_eq!(request.address, 0x1000);
                assert_eq!(request.size, 20);
                (0, b"0123456789abcdefwxyz".to_vec())
            }
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let value = call(
        &client,
        "dump_memory_formatted",
        json!({"address": "0x1000", "length": 20}),
    )
    .await;
    assert_eq!(value["address"], json!("0x1000"));
    assert_eq!(value["length"], json!(20));

    // The dump shape is pinned by tools_composite.rs:96; assert the two rows
    // structurally instead of retyping the full string.
    let dump = value["dump"].as_str().expect("dump must be a string");
    let lines: Vec<&str> = dump.split('\n').collect();
    assert_eq!(lines.len(), 2, "20 bytes need two rows: {dump:?}");
    assert!(lines[0].starts_with("00001000  "));
    assert!(lines[0].ends_with("|0123456789abcdef|"));
    assert_eq!(lines[0].find("  |").unwrap(), 8 + 2 + 48);
    assert!(lines[1].starts_with("00001010  "));
    assert!(lines[1].ends_with("|wxyz|"));
    assert_eq!(lines[1].find("  |").unwrap(), 8 + 2 + 48);

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn backtrace_walks_one_frame_and_stops_on_frame_up_failure() {
    let (client, server, _connected) = setup(move |request| {
        if let Some(response) = composite_location(request) {
            return response;
        }
        match request.text.as_str() {
            "Frame.Up" => (90, function_payload(0, "no more frames")),
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let value = call(&client, "backtrace", json!({})).await;
    assert_eq!(
        value,
        json!({
            "depth": 1,
            "frames": [{
                "address": "0x5f180",
                "frame": 0,
                "function": "main",
                "source_file": "main.c",
                "source_line": 42,
            }],
            "truncated": false,
        })
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn disassemble_decodes_aarch64_with_text() {
    use lauterbach_trace32_mcp::tools::composite::DISASSEMBLE_NOTE;

    let (client, server, _connected) =
        setup(move |request| match (request.command, request.option) {
            (0x74, 0x30) => {
                assert_eq!(request.address, 389140);
                assert_eq!(request.size, 40);
                (0, vec![0x1f, 0x20, 0x03, 0xd5, 0xc0, 0x03, 0x5f, 0xd6])
            }
            _ => match request.text.as_str() {
                "Register(PC)" => (0, function_payload(0x0008, "389140")),
                "CPU()" => (0, function_payload(0, "Cortex-A53")),
                _ => (90, b"unexpected request".to_vec()),
            },
        })
        .await;

    let value = call(&client, "disassemble", json!({})).await;
    assert_eq!(
        value,
        json!({
            "count": 2,
            "cpu": "\"Cortex-A53\"",
            "instructions": [
                {"address": "0x5f014", "hex": "1f2003d5", "text": "nop"},
                {"address": "0x5f018", "hex": "c0035fd6", "text": "ret"},
            ],
            "note": DISASSEMBLE_NOTE,
            "start_address": "0x5f014",
        })
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn run_until_reaches_target_on_the_first_poll() {
    let (client, server, _connected) = setup(move |request| {
        if let Some(response) = composite_location(request) {
            return response;
        }
        match (request.command, request.option) {
            (0x72, 0x04) if request.text == "Go.direct 0x5f180" => (0, Vec::new()),
            (0x74, 0x10) => (0, vec![2]), // first poll: halted at the requested address
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let value = call(&client, "run_until", json!({"target": "0x5f180"})).await;
    assert_eq!(
        value,
        json!({
            "function": "main",
            "pc": "0x5f180",
            "reached": true,
            "source_file": "main.c",
            "source_line": 42,
            "target": "0x5f180",
        })
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn snapshot_composites_four_sections() {
    let (client, server, _connected) = setup(move |request| {
        if let Some(response) = composite_location(request) {
            return response;
        }
        match (request.command, request.option) {
            (0x74, 0x10) => (0, vec![2]),
            (0x74, 0x64) => (90, b"list failed".to_vec()),
            (0x74, 0x25) => (92, b"not found\0".to_vec()),
            (0x72, 0x05) if request.text == r#"Register.LIST("")"# => {
                (0, function_payload(0x8000, ""))
            }
            (0x72, 0x04) if request.text == "Frame.Up" => {
                (90, function_payload(0, "no more frames"))
            }
            (0x72, 0x05) if request.text == "CPUFAMILY()" => (0, function_payload(0, "ARM")),
            (0x72, 0x05) if request.text == "SYSTEM.BIGENDIAN()" => {
                (0, function_payload(0x0001, "FALSE()"))
            }
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let value = call(&client, "snapshot", json!({"include_registers": true})).await;
    assert_eq!(value["breakpoints"], json!(null));
    assert_eq!(value["context"]["pc"], json!("0x5f180"));
    assert_eq!(value["context"]["state"], json!(2));
    assert_eq!(value["backtrace"]["depth"], json!(1));
    assert_eq!(value["backtrace"]["truncated"], json!(false));
    assert_eq!(value["system_info"]["cpu"], json!("Cortex-A53"));
    assert_eq!(value["system_info"]["cpu_family"], json!("ARM"));
    assert_eq!(value["system_info"]["big_endian"], json!(false));
    assert_eq!(value["registers"], json!([]));

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn list_functions_counts_and_carries_the_note() {
    use lauterbach_trace32_mcp::tools::composite::symbol_count_note;

    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x72, 0x05) if request.text == "sYmbol.COUNT(\"g_*\")" => {
            (0, function_payload(0x0008, "5"))
        }
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(&client, "list_functions", json!({"filter": "g_*"})).await;
    assert_eq!(
        value,
        json!({
            "count": 5,
            "filter": "g_*",
            "items": [],
            "note": symbol_count_note("g_*", "functions"),
        })
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn list_global_variables_uses_the_variable_kind() {
    use lauterbach_trace32_mcp::tools::composite::symbol_count_note;

    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x72, 0x05) if request.text == "sYmbol.COUNT(\"g_*\")" => {
            (0, function_payload(0x0008, "5"))
        }
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(&client, "list_global_variables", json!({"filter": "g_*"})).await;
    assert_eq!(
        value,
        json!({
            "count": 5,
            "filter": "g_*",
            "items": [],
            "note": symbol_count_note("g_*", "global variables"),
        })
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn search_memory_finds_the_pattern_in_one_chunk() {
    let mut chunk = vec![0u8; 14];
    chunk.extend_from_slice(&[0xca, 0xfe]);
    let (client, server, _connected) =
        setup(move |request| match (request.command, request.option) {
            (0x74, 0x30) => {
                assert_eq!(request.address, 0x1000);
                assert_eq!(request.size, 16);
                (0, chunk.clone())
            }
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let value = call(
        &client,
        "search_memory",
        json!({"start_address": "0x1000", "end_address": "0x1010", "pattern": "cafe"}),
    )
    .await;
    assert_eq!(
        value,
        json!({
            "address": "0x100e",
            "found": true,
            "pattern": "cafe",
            "search_range": "0x1000--0x1010",
        })
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

// ---------------------------------------------------------------------------
// Tests: docs / peripheral tools (fixture directories)
// ---------------------------------------------------------------------------

/// A unique temp directory removed on drop (tools_docs.rs shape).
struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let unique = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "lauterbach-trace32-mcp-e2e-{label}-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A fake `pdftotext` whose "extraction" is the PDF file content itself
/// (tools_docs.rs:68 pattern).
///
/// Unix: an executable `sh` script. Windows: a `.cmd` batch file that `type`s
/// its second argument (the PDF path, matching `$2` of the shell script);
/// `Command::new` runs `.cmd` files through `cmd.exe /c`, so there is no
/// executable bit to set and no chmod step is needed.
fn fake_pdftotext(dir: &std::path::Path) -> std::path::PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let path = dir.join("fake-pdftotext");
        std::fs::write(&path, "#!/bin/sh\ncat \"$2\"\n").expect("write fake pdftotext");
        let mut permissions = std::fs::metadata(&path)
            .expect("stat fake pdftotext")
            .permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&path, permissions).expect("make fake pdftotext executable");
        path
    }
    #[cfg(windows)]
    {
        let path = dir.join("fake-pdftotext.cmd");
        std::fs::write(&path, "@echo off\r\ntype \"%~2\"\r\n").expect("write fake pdftotext");
        path
    }
}

/// A [`connect_server`] variant whose server carries a custom `pdftotext`.
async fn connect_server_with_pdftotext(
    config: Config,
    program: std::path::PathBuf,
) -> RunningService<RoleClient, ClientConfig> {
    let (server_transport, client_transport) = tokio::io::duplex(4096);
    tokio::spawn(async move {
        let server = T32Server::new(config).with_pdftotext(program);
        if let Ok(server) = rmcp::serve_server(server, server_transport).await {
            let _ = server.waiting().await;
        }
    });
    ClientConfig::default()
        .serve(client_transport)
        .await
        .expect("client should initialize")
}

#[tokio::test]
async fn list_trace32_docs_lists_and_filters() {
    let temp = TempDir::new("docs");
    let pdf_dir = temp.path().join("pdf");
    std::fs::create_dir_all(&pdf_dir).expect("create pdf dir");
    std::fs::write(pdf_dir.join("api_remote_c.pdf"), vec![b'x'; 30]).expect("write pdf");

    let (listener, port) = bind_mock().await;
    let server = spawn_mock(listener, |request| {
        match (request.command, request.option) {
            (0x73, 0x00) => (0, Vec::new()),
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;
    let config = e2e_config(port, temp.path().to_path_buf());
    let client = connect_server(config).await;
    connect_via_tool(&client, port).await;

    let value = call(&client, "list_trace32_docs", json!({"category": "api"})).await;
    assert_eq!(
        value,
        json!({
            "docs": [{
                "category": "api",
                "name": "api_remote_c.pdf",
                "pdf_path": pdf_dir.join("api_remote_c.pdf").to_string_lossy().into_owned(),
                "size_kb": 0,
            }],
            "total": 1,
        })
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn search_trace32_docs_returns_snippets() {
    let temp = TempDir::new("docs-search");
    let pdf_dir = temp.path().join("pdf");
    std::fs::create_dir_all(&pdf_dir).expect("create pdf dir");
    let pdf = pdf_dir.join("api_remote_c.pdf");
    std::fs::write(&pdf, "The breakpoint command reference.\nSecond line.\n").expect("write pdf");

    let (listener, port) = bind_mock().await;
    let server = spawn_mock(listener, |request| {
        match (request.command, request.option) {
            (0x73, 0x00) => (0, Vec::new()),
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;
    let config = e2e_config(port, temp.path().to_path_buf());
    let client = connect_server_with_pdftotext(config, fake_pdftotext(temp.path())).await;
    connect_via_tool(&client, port).await;

    let value = call(
        &client,
        "search_trace32_docs",
        json!({"query": "breakpoint"}),
    )
    .await;
    assert_eq!(value["total"], json!(1));
    assert_eq!(value["docs"].as_array().map_or(0, Vec::len), 0);
    let results = value["results"].as_array().expect("results array");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["name"], json!("api_remote_c.pdf"));
    let snippets = results[0]["snippets"].as_array().expect("snippets array");
    assert!(
        !snippets.is_empty()
            && snippets.iter().all(|snippet| snippet
                .as_str()
                .is_some_and(|text| text.contains("breakpoint"))),
        "snippets must be non-empty strings containing the query: {snippets:?}"
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn list_per_files_finds_and_filters_per_files() {
    let temp = TempDir::new("per");
    let demo = temp.path().join("demo");
    std::fs::create_dir_all(&demo).expect("create demo dir");
    std::fs::write(demo.join("lauterbach.per"), b"PER content").expect("write per");

    let (listener, port) = bind_mock().await;
    let server = spawn_mock(listener, |request| {
        match (request.command, request.option) {
            (0x73, 0x00) => (0, Vec::new()),
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;
    let config = e2e_config(port, temp.path().to_path_buf());
    let client = connect_server(config).await;
    connect_via_tool(&client, port).await;

    let value = call(&client, "list_per_files", json!({"filter": "lauterbach"})).await;
    assert_eq!(
        value,
        json!({
            "files": [{
                "name": "lauterbach.per",
                "path": demo.join("lauterbach.per").to_string_lossy().into_owned(),
                "size_kb": 0,
                "title": "",
            }],
            "total": 1,
        })
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn load_per_file_loads_an_existing_file() {
    let temp = TempDir::new("per-load");
    let demo = temp.path().join("demo");
    std::fs::create_dir_all(&demo).expect("create demo dir");
    let per = demo.join("lauterbach.per");
    std::fs::write(&per, b"PER content").expect("write per");

    let expected = format!("PER.Program \"{}\"", per.display());
    let (client, server, _connected) = setup_in(
        |_| temp.path().to_path_buf(),
        move |request| match (request.command, request.option) {
            (0x72, 0x04) => {
                assert_eq!(request.text, expected);
                (0, Vec::new())
            }
            _ => (90, b"unexpected request".to_vec()),
        },
    )
    .await;

    let value = call(
        &client,
        "load_per_file",
        json!({"file_path": "demo/lauterbach.per"}),
    )
    .await;
    assert_eq!(
        value,
        json!({"file": per.to_string_lossy().into_owned(), "loaded": true})
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn per_read_register_reads_one_long() {
    let (client, server, _connected) =
        setup(move |request| match (request.command, request.option) {
            (0x74, 0x30) => {
                assert_eq!(request.address, 0x40000000);
                assert_eq!(request.size, 4);
                (0, vec![0x78, 0x56, 0x34, 0x12])
            }
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let value = call(
        &client,
        "per_read_register",
        json!({"address": "P:0x40000000"}),
    )
    .await;
    assert_eq!(
        value,
        json!({"access_width": "long", "address": "P:0x40000000", "hex": "0x12345678", "value": 305419896})
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

// ---------------------------------------------------------------------------
// Tests: isError error envelopes
// ---------------------------------------------------------------------------

/// Call a tool expected to fail and parse its `isError` JSON envelope.
async fn call_err(
    client: &RunningService<RoleClient, ClientConfig>,
    name: &str,
    args: Value,
) -> Value {
    let result = call_raw(client, name, args).await;
    assert_eq!(result.is_error, Some(true), "tool call must be an error");
    serde_json::from_str(&text_of(&result)).expect("error result must be valid JSON")
}

#[tokio::test]
async fn not_connected_error_carries_the_runtimeerror_envelope() {
    // A client whose config points at a closed port and never connected.
    let (server_transport, client_transport) = tokio::io::duplex(4096);
    tokio::spawn(async move {
        if let Ok(server) = rmcp::serve_server(
            T32Server::new(e2e_config(1, scratch_dir(1))),
            server_transport,
        )
        .await
        {
            let _ = server.waiting().await;
        }
    });
    let client = ClientConfig::default()
        .serve(client_transport)
        .await
        .expect("client should initialize");

    let value = call_err(&client, "ping", json!({})).await;
    assert_eq!(
        value,
        json!({
            "error": "RuntimeError",
            "message": "Not connected to a TRACE32 debugger. Call the 'connect' tool first.",
            "suggestion": "Call the 'connect' tool first.",
        })
    );

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn invalid_argument_yields_valueerror_envelope() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x73, 0x00) => (0, Vec::new()),
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call_err(&client, "read_memory", json!({"address": "0x1000"})).await;
    assert_eq!(value["error"], json!("ValueError"));
    // InvalidArgument Display wraps the detail with "Invalid arguments: ".
    assert_eq!(
        value["message"],
        json!("Invalid arguments: read_memory requires integer 'length'")
    );
    assert_eq!(
        value["suggestion"],
        json!("Check the tool's input schema and retry.")
    );

    let value = call_err(
        &client,
        "set_breakpoint",
        json!({"address": "0x1000", "type": "EXEC"}),
    )
    .await;
    assert_eq!(value["error"], json!("ValueError"));
    let message = value["message"].as_str().expect("message string");
    assert!(
        message.contains("invalid breakpoint type 'EXEC'"),
        "message must carry the frozen invalid-type text: {message}"
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn target_running_rejection_carries_the_structured_suggestion() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x72, 0x04) if request.text == "Go" => (90, function_payload(0, "target running")),
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call_err(&client, "go", json!({})).await;
    assert_eq!(value["error"], json!("CommandError"));
    let message = value["message"].as_str().expect("message string");
    assert!(
        message.contains("target running"),
        "message must carry the target detail: {message}"
    );
    assert_eq!(
        value["suggestion"],
        json!(
            "The target is already running. Call 'break_' first (run_until now stops a running target automatically)."
        )
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

// ---------------------------------------------------------------------------
// Gap tools through the full MCP stack
// ---------------------------------------------------------------------------

/// An A64 address block with an access-class tag, matching `Address::encode`.
fn a64_block(access: &str, value: u64) -> Vec<u8> {
    let mut block = Vec::new();
    block.extend_from_slice(&3u16.to_le_bytes()); // ADDRTYPE_A64
    block.extend_from_slice(&value.to_le_bytes());
    block.extend_from_slice(&0x4341u16.to_le_bytes()); // "AC"
    let length = access.len() + 1;
    let padded = length + (length % 2);
    block.extend_from_slice(&(padded as u16).to_le_bytes());
    block.extend_from_slice(access.as_bytes());
    block.push(0);
    if padded > length {
        block.push(0);
    }
    block.extend_from_slice(&0x5858u16.to_le_bytes()); // "XX"
    block
}

#[tokio::test]
async fn get_trace_state_through_mcp() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x74, 0x82) => {
            let mut payload = vec![2, 0, 0, 0]; // state = 2 (triggered)
            payload.extend_from_slice(&65536u32.to_le_bytes());
            payload.extend_from_slice(&10u32.to_le_bytes());
            payload.extend_from_slice(&99u32.to_le_bytes());
            (0, payload)
        }
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(&client, "get_trace_state", json!({})).await;
    assert_eq!(
        value,
        json!({"tracetype": 0, "state": 2, "state_name": "triggered",
               "size": 65536, "record_min": 10, "record_max": 99})
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn read_trace_through_mcp() {
    // Two records under the default mask 0xFFFF (64 bytes each): status and
    // external_data distinguishable, the rest zero.
    let mut records = Vec::new();
    for status in [2u32, 3u32] {
        let mut record = vec![0u8; 64];
        record[0..4].copy_from_slice(&status.to_le_bytes());
        record[4..8].copy_from_slice(&[9u8; 4]);
        records.extend_from_slice(&record);
    }

    let (client, server, _connected) =
        setup(move |request| match (request.command, request.option) {
            (0x74, 0x83) => (0, records.clone()),
            _ => (90, b"unexpected request".to_vec()),
        })
        .await;

    let value = call(&client, "read_trace", json!({"count": 2})).await;
    assert_eq!(value["tracetype"], json!(0));
    assert_eq!(value["start_record"], json!(0));
    assert_eq!(value["count"], json!(2));
    let list = value["records"].as_array().expect("records array");
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["status"], json!(2));
    assert_eq!(list[0]["external_data"], json!([9, 9, 9, 9]));
    assert_eq!(list[1]["status"], json!(3));
    assert_eq!(list[1]["external_data"], json!([9, 9, 9, 9]));

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn reset_cpu_through_mcp() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x74, 0x11) => (0, Vec::new()),
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(&client, "reset_cpu", json!({})).await;
    assert_eq!(value, json!({"ok": true}));

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn stop_practice_script_through_mcp() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x72, 0x00) => (0, Vec::new()),
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(&client, "stop_practice_script", json!({})).await;
    assert_eq!(value, json!({"ok": true}));

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn get_practice_state_through_mcp() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x72, 0x03) => (0, vec![1]),
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(&client, "get_practice_state", json!({})).await;
    assert_eq!(value, json!({"running": true}));

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn get_window_content_through_mcp() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x74, 0x70) => {
            let mut payload = (5u32).to_le_bytes().to_vec(); // actual = 5
            payload.extend_from_slice(b"hello");
            (0, payload)
        }
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(&client, "get_window_content", json!({"command": "List"})).await;
    assert_eq!(value["text"], json!("hello"));
    assert_eq!(value["bytes_read"], json!(5));
    assert_eq!(value["truncated"], json!(false));
    assert_eq!(value["print_code"], json!("ascii"));

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn get_window_content_clamps_the_request_to_one_frame() {
    // One Remote API frame carries at most ~16.6 KB of window text; a
    // request beyond that is clamped to 16000 on the wire instead of asking
    // for a single oversized reply, and `truncated` keeps driving paging.
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x74, 0x70) => {
            assert_eq!(
                u32::from_le_bytes(request.body[4..8].try_into().unwrap()),
                16000,
                "the wire request must be clamped to what one frame can carry"
            );
            let mut payload = (5u32).to_le_bytes().to_vec(); // actual = 5
            payload.extend_from_slice(b"hello");
            (0, payload)
        }
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(
        &client,
        "get_window_content",
        json!({"command": "List", "requested": 65535}),
    )
    .await;
    assert_eq!(value["bytes_read"], json!(5));
    assert_eq!(value["truncated"], json!(false));

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn run_lua_script_through_mcp() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x74, 0xB0) => (0, b"out!".to_vec()),
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(
        &client,
        "run_lua_script",
        json!({"script_path": "demo.lua", "input": "SGk="}),
    )
    .await;
    assert_eq!(value["script_path"], json!("demo.lua"));
    assert_eq!(value["output"], json!("b3V0IQ=="));
    assert_eq!(value["output_size"], json!(2048));

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn address_translate_through_mcp() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x74, 0x37) => (0, a64_block("D", 0x0800_4000)),
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(
        &client,
        "address_translate",
        json!({"address": "D:0x08004000", "translation": "physical"}),
    )
    .await;
    assert_eq!(value["input"], json!("D:0x08004000"));
    assert_eq!(value["translation"], json!("physical"));
    assert_eq!(value["output"]["address"], json!("D:0x08004000"));
    assert_eq!(value["output"]["access_class"], json!("D"));

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

// ---------------------------------------------------------------------------
// Gap tools: error paths and edge behavior through the full MCP stack
// ---------------------------------------------------------------------------

fn trace_chunk_payload(records: usize, status: u32) -> Vec<u8> {
    let mut chunk = vec![0u8; records * 64];
    for record in chunk.as_chunks_mut::<64>().0 {
        record[0..4].copy_from_slice(&status.to_le_bytes());
        record[4..8].copy_from_slice(&[9u8; 4]);
    }
    chunk
}

#[tokio::test]
async fn get_trace_state_short_response_is_api_error() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x74, 0x82) => (0, vec![2]), // one byte, not the required 16
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call_err(&client, "get_trace_state", json!({})).await;
    assert_eq!(value["error"], json!("ApiError"));
    assert_eq!(
        value["message"],
        json!("TRACE32 API error 0: short get_trace_state response")
    );
    assert_eq!(
        value["suggestion"],
        json!("Connection state may be stale. Try calling 'ping' or reconnecting.")
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn get_trace_state_rejects_out_of_range_tracetype() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&requests);
    let (client, server, _connected) = setup(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        (90, b"unexpected request".to_vec())
    })
    .await;

    let value = call_err(&client, "get_trace_state", json!({"tracetype": 300})).await;
    assert_eq!(value["error"], json!("ValueError"));
    assert_eq!(
        value["message"],
        json!("Invalid arguments: tracetype must be between 0 and 255")
    );
    assert_eq!(
        value["suggestion"],
        json!("Check the tool's input schema and retry.")
    );
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "no RCL request may be sent"
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn read_trace_rejects_a_mask_wider_than_the_record_fields() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&requests);
    let (client, server, _connected) = setup(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        (90, b"unexpected request".to_vec())
    })
    .await;

    let value = call_err(&client, "read_trace", json!({"mask": 0x1_0000_0000u64})).await;
    assert_eq!(value["error"], json!("ValueError"));
    assert_eq!(
        value["message"],
        json!("Invalid arguments: read_trace 'mask' must fit the 32 record field bits")
    );
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "no RCL request may be sent"
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn read_trace_chunks_large_counts_across_requests() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&requests);
    let (client, server, _connected) = setup(move |request| {
        assert_eq!((request.command, request.option), (0x74, 0x83));
        let index = seen.fetch_add(1, Ordering::SeqCst);
        // Payload after the [len][74][83][id] header: tracetype, 0,
        // start u32, mask u32, count u16.
        assert_eq!(request.body[4], 0, "tracetype must pass through");
        let start = u32::from_le_bytes(request.body[6..10].try_into().unwrap());
        let count = u16::from_le_bytes(request.body[14..16].try_into().unwrap());
        match index {
            0 => {
                assert_eq!(start, (-10i32) as u32, "start_record must pass through");
                assert_eq!(count, 64, "first chunk fits the 4096-byte budget");
                (0, trace_chunk_payload(64, 0x11))
            }
            1 => {
                assert_eq!(start, 54, "next chunk resumes after wrapped start + 64");
                assert_eq!(count, 36, "last chunk carries the remainder");
                (0, trace_chunk_payload(36, 0x22))
            }
            other => panic!("unexpected third request {other}"),
        }
    })
    .await;

    let value = call(
        &client,
        "read_trace",
        json!({"count": 100, "start_record": -10}),
    )
    .await;
    assert_eq!(value["start_record"], json!(-10));
    assert_eq!(value["count"], json!(100));
    let list = value["records"].as_array().expect("records array");
    assert_eq!(list.len(), 100, "records from both chunks are assembled");
    assert_eq!(list[0]["status"], json!(0x11));
    assert_eq!(list[63]["status"], json!(0x11));
    assert_eq!(list[64]["status"], json!(0x22));
    assert_eq!(list[99]["status"], json!(0x22));
    assert_eq!(requests.load(Ordering::SeqCst), 2);

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn reset_cpu_rejection_carries_the_api_error_envelope() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x74, 0x11) => (90, Vec::new()), // FN1: decimal 90 (0x5a)
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call_err(&client, "reset_cpu", json!({})).await;
    assert_eq!(value["error"], json!("ApiError"));
    assert_eq!(
        value["message"],
        json!("TRACE32 API error 90: TRACE32 function-specific error FN1 (status 90)")
    );
    assert_eq!(
        value["suggestion"],
        json!("Connection state may be stale. Try calling 'ping' or reconnecting.")
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn stop_practice_script_rejection_carries_the_api_error_envelope() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x72, 0x00) => (90, Vec::new()), // FN1: decimal 90 (0x5a)
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call_err(&client, "stop_practice_script", json!({})).await;
    assert_eq!(value["error"], json!("ApiError"));
    assert_eq!(
        value["message"],
        json!("TRACE32 API error 90: TRACE32 function-specific error FN1 (status 90)")
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn get_practice_state_empty_response_is_api_error() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x72, 0x03) => (0, Vec::new()),
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call_err(&client, "get_practice_state", json!({})).await;
    assert_eq!(value["error"], json!("ApiError"));
    assert_eq!(
        value["message"],
        json!("TRACE32 API error 0: empty practice_state response")
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn get_window_content_rejects_out_of_range_requested() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&requests);
    let (client, server, _connected) = setup(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        (90, b"unexpected request".to_vec())
    })
    .await;

    let value = call_err(
        &client,
        "get_window_content",
        json!({"command": "List", "requested": 70000}),
    )
    .await;
    assert_eq!(value["error"], json!("ValueError"));
    assert_eq!(
        value["message"],
        json!("Invalid arguments: get_window_content requires 'requested' between 1 and 65535")
    );
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "no RCL request may be sent"
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn get_window_content_reports_truncation() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x74, 0x70) => {
            let mut payload = (15u32).to_le_bytes().to_vec(); // actual = requested - 1
            payload.extend_from_slice(&[b'x'; 15]);
            (0, payload)
        }
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(
        &client,
        "get_window_content",
        json!({"command": "List", "requested": 16}),
    )
    .await;
    assert_eq!(value["text"], json!("xxxxxxxxxxxxxxx"));
    assert_eq!(value["bytes_read"], json!(15));
    assert_eq!(value["truncated"], json!(true));

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn snoop_pc_through_mcp() {
    // The documented SNOOPer workflow on the wire: Mode PC, Arm, OFF as
    // PRACTICE commands (0x72/0x04), then the SNOOPer.List window read
    // (0x74/0x70), parsed into structured records.
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x72, 0x04) if request.text == "SNOOPer.Mode PC" => (0, Vec::new()),
        (0x72, 0x04) if request.text == "SNOOPer.Arm" => (0, Vec::new()),
        (0x72, 0x04) if request.text == "SNOOPer.OFF" => (0, Vec::new()),
        (0x74, 0x70) => {
            let text = "B::SNOOPer.List\r\n     record*run*address*cycle*data*symbol*ti.back\r\n-*****\r\n        1*RUN*0x40048C*4231*0x0*main*0x400480\r\n";
            let mut payload = (text.len() as u32).to_le_bytes().to_vec();
            payload.extend_from_slice(text.as_bytes());
            (0, payload)
        }
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(&client, "snoop_pc", json!({"duration": 0.1})).await;
    assert_eq!(value["mode"], json!("PC"));
    assert_eq!(value["duration_ms"], json!(100));
    assert_eq!(
        value["columns"],
        json!([
            "record", "run", "address", "cycle", "data", "symbol", "ti.back"
        ])
    );
    assert_eq!(value["records"][0]["fields"]["symbol"], json!("main"));
    assert_eq!(value["records"][0]["fields"]["address"], json!("0x40048C"));
    assert_eq!(value["truncated"], json!(false));
    assert!(value.get("note").is_none());

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn run_lua_script_rejects_out_of_range_mode() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&requests);
    let (client, server, _connected) = setup(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        (90, b"unexpected request".to_vec())
    })
    .await;

    let value = call_err(
        &client,
        "run_lua_script",
        json!({"script_path": "demo.lua", "mode": 256}),
    )
    .await;
    assert_eq!(value["error"], json!("ValueError"));
    assert_eq!(
        value["message"],
        json!("Invalid arguments: run_lua_script 'mode' must be between 0 and 255")
    );
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "no RCL request may be sent"
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn run_lua_script_truncates_output_to_output_size() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x74, 0xB0) => (0, vec![b'A'; 3000]),
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call(
        &client,
        "run_lua_script",
        json!({"script_path": "demo.lua", "output_size": 2048}),
    )
    .await;
    assert_eq!(value["output_size"], json!(2048));
    // 2048 'A' bytes: 682 full base64 groups ("QUFB") plus a two-byte tail.
    assert_eq!(
        value["output"],
        json!(format!("{}QUE=", "QUFB".repeat(682)))
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn address_translate_mmu_failure_carries_the_api_error_envelope() {
    let (client, server, _connected) = setup(|request| match (request.command, request.option) {
        (0x74, 0x37) => (0x5a, Vec::new()),
        _ => (90, b"unexpected request".to_vec()),
    })
    .await;

    let value = call_err(
        &client,
        "address_translate",
        json!({"address": "D:0x08004000", "translation": "physical"}),
    )
    .await;
    assert_eq!(value["error"], json!("ApiError"));
    assert_eq!(
        value["message"],
        json!("TRACE32 API error 90: MMU translation failed")
    );
    assert_eq!(
        value["suggestion"],
        json!("Connection state may be stale. Try calling 'ping' or reconnecting.")
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}

#[tokio::test]
async fn run_skill_script_runs_a_strict_skill_script_end_to_end() {
    // Full stack for the skill-runner tool: real MCP dispatch under the
    // `strict` policy (the tool is whitelisted), the handler-side header
    // gate, and the shared practice runner over the mock RCL wire. The DO
    // must carry the canonical skill script path as one quoted argument.
    use std::fs;

    let root = std::env::temp_dir().join(format!(
        "lauterbach-trace32-mcp-e2e-skills-{}",
        std::process::id()
    ));
    let skill = root.join("demo");
    fs::create_dir_all(skill.join("scripts")).expect("create skill directory");
    fs::write(skill.join("SKILL.md"), "# demo\n").expect("write SKILL.md");
    let script = skill.join("scripts").join("echo.cmm");
    fs::write(
        &script,
        "; {\"interface\": 1, \"strict\": true}\r\nPRINT \"ok\"\r\nENDDO\r\n",
    )
    .expect("write skill script");
    let canonical = script.canonicalize().expect("canonical script");
    // The tool strips Windows extended-length prefixes before quoting.
    let expected_do = format!("DO \"{}\"", t32_path_text(&canonical.display().to_string()));

    let sentinel = std::cell::Cell::new(String::new());
    let pumps = std::cell::Cell::new(0usize);
    let (listener, port) = bind_mock().await;
    let server = spawn_mock(listener, move |request| {
        match (request.command, request.option) {
            (0x72, 0x04) if request.text.starts_with("PRINT \"mcp-script-sentinel-") => {
                let inner = request
                    .text
                    .strip_prefix("PRINT \"")
                    .and_then(|rest| rest.strip_suffix('"'))
                    .unwrap_or_default();
                sentinel.set(inner.to_owned());
                (0, Vec::new())
            }
            (0x72, 0x04) if request.text == expected_do => (0, Vec::new()),
            (0x76, 0x00) => {
                let pump = pumps.get();
                pumps.set(pump + 1);
                match pump {
                    0 => (0, message_payload(64, &sentinel.take())),
                    _ => (0, message_payload(0, "")),
                }
            }
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let mut config = e2e_config(port, scratch_dir(port));
    config.execution_policy = lauterbach_trace32_mcp::tools::policy::ExecutionPolicy::Strict;
    config.skills = vec![root.clone()];
    let client = connect_server(config).await;
    let _ = connect_via_tool(&client, port).await;

    let result = call_raw(
        &client,
        "run_skill_script",
        json!({"skill_name": "demo", "script_name": "echo"}),
    )
    .await;
    assert_ne!(
        result.is_error,
        Some(true),
        "call failed: {}",
        text_of(&result)
    );
    assert_eq!(text_of(&result), "Script completed: demo/echo");

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn address_translate_rejects_unknown_translation() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&requests);
    let (client, server, _connected) = setup(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        (90, b"unexpected request".to_vec())
    })
    .await;

    let value = call_err(
        &client,
        "address_translate",
        json!({"address": "D:0x08004000", "translation": "virtual"}),
    )
    .await;
    assert_eq!(value["error"], json!("ValueError"));
    assert_eq!(
        value["message"],
        json!(
            "Invalid arguments: address_translate 'translation' must be one of physical, logical, linear"
        )
    );
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "no RCL request may be sent"
    );

    client.cancel().await.expect("cancel client");
    server.await.unwrap();
}
