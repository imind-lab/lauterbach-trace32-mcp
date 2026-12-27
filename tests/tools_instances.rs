// SPDX-License-Identifier: Apache-2.0

//! Multi-instance dispatch tests: per-call `instance` selection, the
//! per-port registry, and lazy connections for non-default instances.
//!
//! Every dispatch-level test drives a real [`T32Server`] through an in-process
//! rmcp client (the `e2e_tools.rs` duplex pattern), because instance selection
//! happens in `call_tool`, not inside the handlers. Each scripted mock binds
//! its own loopback port and counts accepted connections, so the tests can
//! assert both "one session per instance" and "no connection was attempted".

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use lauterbach_trace32_mcp::config::{Config, Protocol};
use lauterbach_trace32_mcp::error::Error;
use lauterbach_trace32_mcp::mcp::T32Server;
use lauterbach_trace32_mcp::tools::instance::{ClientSlot, InstanceRegistry};
use lauterbach_trace32_mcp::tools::policy::ExecutionPolicy;
use lauterbach_trace32_mcp::tools::{self, ToolContext, ToolOutput};
use rmcp::model::{CallToolRequestParams, CallToolResult, ClientConfig};
use rmcp::service::RunningService;
use rmcp::{RoleClient, ServiceExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const NOT_CONNECTED: &str = "Not connected to a TRACE32 debugger. Call the 'connect' tool first.";

// ---------------------------------------------------------------------------
// Wire-frame helpers (same shapes as tests/e2e_tools.rs)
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

    // `RclClient::connect` sends T32_Attach(T32_DEV_ICE) right after the
    // handshake (protocol-spec §1.1 step 4).
    let (message_type, body) = read_tcp_frame(stream).await.unwrap();
    assert_eq!(message_type, 0x0010, "attach request frame");
    assert_eq!(body, vec![0x02, 0x71, 0x01, 0x01], "T32_Attach request");
    stream
        .write_all(&response_frame(0x01, 0, &[]))
        .await
        .unwrap();
}

/// The parts of one decoded RCL request the instance tests care about.
struct Request {
    id: u8,
    command: u8,
    option: u8,
}

fn parse_request(body: &[u8]) -> Request {
    assert!(body.len() >= 4, "RCL request is too short: {body:?}");
    Request {
        id: body[3],
        command: body[1],
        option: body[2],
    }
}

// ---------------------------------------------------------------------------
// Scripted multi-connection mock
// ---------------------------------------------------------------------------

type Responder = Arc<dyn Fn(&Request) -> (u8, Vec<u8>) + Send + Sync>;

/// A loopback TRACE32 mock that accepts any number of sessions.
struct Mock {
    port: u16,
    accepts: Arc<AtomicUsize>,
    handle: tokio::task::JoinHandle<()>,
}

impl Mock {
    fn accepts(&self) -> usize {
        self.accepts.load(Ordering::SeqCst)
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// Serve `respond` for every accepted connection, counting accepts.
async fn spawn_mock(respond: impl Fn(&Request) -> (u8, Vec<u8>) + Send + Sync + 'static) -> Mock {
    let respond: Responder = Arc::new(respond);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepts = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&accepts);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            seen.fetch_add(1, Ordering::SeqCst);
            let respond = Arc::clone(&respond);
            tokio::spawn(async move {
                tcp_handshake(&mut stream).await;
                while let Some((_, body)) = try_read_tcp_frame(&mut stream).await {
                    let request = parse_request(&body);
                    let (status, payload) = respond(&request);
                    stream
                        .write_all(&response_frame(request.id, status, &payload))
                        .await
                        .ok();
                }
            });
        }
    });

    Mock {
        port,
        accepts,
        handle,
    }
}

/// The standard `get_state` answer: stopped.
fn state_responder(request: &Request) -> (u8, Vec<u8>) {
    match (request.command, request.option) {
        (0x74, 0x10) => (0, vec![2]),
        _ => (90, b"unexpected request".to_vec()),
    }
}

// ---------------------------------------------------------------------------
// Config and MCP client harness
// ---------------------------------------------------------------------------

fn test_config(port: u16, instances: Vec<u16>) -> Config {
    Config {
        host: "127.0.0.1".to_owned(),
        port,
        instances,
        protocol: Protocol::Tcp,
        timeout: Duration::from_secs(2),
        execution_policy: lauterbach_trace32_mcp::tools::policy::ExecutionPolicy::Unrestricted,
        t32_dir: scratch_dir(port),
        hints: None,
        cache_dir: scratch_dir(port),
        skills: Vec::new(),
        bind: None,
        token: None,
        allow_origins: Vec::new(),
        verbose: 0,
    }
}

fn scratch_dir(port: u16) -> PathBuf {
    std::env::temp_dir().join(format!(
        "lauterbach-trace32-mcp-instances-{}-{port}",
        std::process::id()
    ))
}

/// Create `<root>/<skill>/SKILL.md` and `<root>/<skill>/scripts/<script>.cmm`.
fn write_skill_script(root: &Path, skill: &str, script: &str, body: &str) -> PathBuf {
    let dir = root.join(skill);
    std::fs::create_dir_all(dir.join("scripts")).expect("create skill directory");
    std::fs::write(dir.join("SKILL.md"), format!("# {skill}\n")).expect("write SKILL.md");
    std::fs::write(dir.join("scripts").join(format!("{script}.cmm")), body)
        .expect("write skill script");
    dir
}

/// Start a real `T32Server` on one end of a duplex pipe and return a client
/// connected to the other end. `T32Server::new` never connects and never
/// spawns the autoconnect loop, so only explicit calls create sessions.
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

fn text_of(result: &CallToolResult) -> String {
    result
        .content
        .first()
        .and_then(|block| block.as_text())
        .map(|text| text.text.to_owned())
        .expect("tool result must contain one text block")
}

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

async fn call(client: &RunningService<RoleClient, ClientConfig>, name: &str, args: Value) -> Value {
    let result = call_raw(client, name, args).await;
    assert_ne!(result.is_error, Some(true), "tool call must succeed");
    serde_json::from_str(&text_of(&result)).expect("tool result must be valid JSON")
}

async fn call_err(
    client: &RunningService<RoleClient, ClientConfig>,
    name: &str,
    args: Value,
) -> Value {
    let result = call_raw(client, name, args).await;
    assert_eq!(result.is_error, Some(true), "tool call must be an error");
    serde_json::from_str(&text_of(&result)).expect("error result must be valid JSON")
}

/// A port nothing listens on: bind an ephemeral listener and drop it.
async fn unused_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    listener.local_addr().unwrap().port()
}

// ---------------------------------------------------------------------------
// ClientSlot / InstanceRegistry unit behavior
// ---------------------------------------------------------------------------

#[tokio::test]
async fn standalone_slot_reports_not_connected() {
    // Default semantics stay unchanged: a slot without a session makes the
    // handler return the frozen RuntimeError envelope.
    let context = ToolContext {
        client: ClientSlot::standalone(20000),
        config: Arc::new(test_config(20000, Vec::new())),
        pdf_program: None,
    };
    let definition = tools::registry()
        .iter()
        .find(|definition| definition.name == "get_state")
        .expect("get_state must be registered");

    match (definition.handler)(context, json!({})).await {
        Err(Error::NotConnected) => {}
        Err(other) => panic!("expected NotConnected, got {other:?}"),
        Ok(_) => panic!("expected NotConnected, got success"),
    }
}

#[tokio::test]
async fn registry_ensure_slot_is_stable_and_lazy() {
    let mock = spawn_mock(state_responder).await;
    let config = test_config(20000, vec![mock.port]);
    let mut registry = InstanceRegistry::new(&config);

    assert_eq!(registry.default_port(), 20000);
    let mut expected = vec![20000u16, mock.port];
    expected.sort_unstable();
    assert_eq!(registry.ports(), expected);
    assert!(registry.is_configured(20000));
    assert!(registry.is_configured(mock.port));
    assert!(!registry.is_configured(20005));

    let first = registry.ensure_slot(mock.port);
    let second = registry.ensure_slot(mock.port);
    assert!(Arc::ptr_eq(&first, &second), "the slot Arc must be stable");

    let (host, protocol, timeout) = registry.target(mock.port);
    assert_eq!(host, "127.0.0.1");
    assert_eq!(protocol, Protocol::Tcp);
    assert_eq!(timeout, Duration::from_secs(2));

    // The registry never dials on its own.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(mock.accepts(), 0, "the registry must not connect lazily");
}

// ---------------------------------------------------------------------------
// Dispatch-level instance selection
// ---------------------------------------------------------------------------

#[tokio::test]
async fn non_default_instance_connects_lazily_on_first_tool_call() {
    let mock = spawn_mock(state_responder).await;
    let _mock_port = mock.port;
    let default_port = unused_port().await;
    let client = connect_server(test_config(default_port, vec![mock.port])).await;

    let value = call(&client, "get_state", json!({"instance": mock.port})).await;
    assert_eq!(value, json!({"state": 2, "state_name": "stopped"}));
    assert_eq!(mock.accepts(), 1, "the first call opens one session");

    // The second call reuses the session.
    let value = call(&client, "get_state", json!({"instance": mock.port})).await;
    assert_eq!(value, json!({"state": 2, "state_name": "stopped"}));
    assert_eq!(mock.accepts(), 1, "the second call must reuse the session");

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn strict_parameter_gates_run_before_the_lazy_connection() {
    // `get_system_info.include_registers` is a parameter-level strict gate.
    // A denied call must not dial a non-default instance only to be refused
    // after the session exists.
    let mock = spawn_mock(state_responder).await;
    let default_port = unused_port().await;
    let mut config = test_config(default_port, vec![mock.port]);
    config.execution_policy = ExecutionPolicy::Strict;
    let client = connect_server(config).await;

    let error = call_err(
        &client,
        "get_system_info",
        json!({"include_registers": true, "instance": mock.port}),
    )
    .await;
    assert_eq!(error["error"], json!("PolicyError"));
    assert_eq!(
        error["message"],
        json!(
            "tool 'get_system_info.include_registers' is disabled by the 'strict' execution policy"
        )
    );
    assert_eq!(
        mock.accepts(),
        0,
        "a policy-denied call must not open a session"
    );

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn strict_default_instance_keeps_not_connected_precedence() {
    // The default instance's *empty* slot never dials during dispatch, so
    // the dispatch preflight stays out of its way:
    // `RuntimeError(not connected)` still precedes every argument and policy
    // check. (A *dead* default session is redialed by ordinary calls, and a
    // strict refusal repeats its preflight before that redial -- see
    // `strict_policy_refusal_does_not_dial_a_dead_default_session` -- but
    // that path is untouched here.)
    let default_port = unused_port().await;
    let mut config = test_config(default_port, Vec::new());
    config.execution_policy = ExecutionPolicy::Strict;
    let client = connect_server(config).await;

    let error = call_err(
        &client,
        "get_system_info",
        json!({"include_registers": true}),
    )
    .await;
    assert_eq!(error["error"], json!("RuntimeError"));
    assert_eq!(error["message"], json!(NOT_CONNECTED));

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn strict_skill_header_gate_runs_before_the_lazy_connection() {
    // `run_skill_script` is strict-whitelisted, but a script without the
    // `"strict": true` header is denied by a gate that lives inside the
    // handler. The dispatch preflight repeats it before any lazy dial.
    let mock = spawn_mock(state_responder).await;
    let default_port = unused_port().await;
    let root = scratch_dir(mock.port).join("skills");
    write_skill_script(&root, "demo", "run", "PRINT \"x\"\r\nENDDO\r\n");
    let mut config = test_config(default_port, vec![mock.port]);
    config.execution_policy = ExecutionPolicy::Strict;
    config.skills = vec![root.clone()];
    let client = connect_server(config).await;

    let error = call_err(
        &client,
        "run_skill_script",
        json!({"skill_name": "demo", "script_name": "run", "instance": mock.port}),
    )
    .await;
    assert_eq!(error["error"], json!("PolicyError"));
    assert_eq!(
        error["message"],
        json!(
            "script 'demo/run' is disabled by the 'strict' execution policy: declare \
             \"strict\": true in its header"
        )
    );
    assert_eq!(
        mock.accepts(),
        0,
        "a policy-denied call must not open a session"
    );

    // A malformed header is a ValueError; the preflight must return it before
    // dialing too, not let the handler fail after opening a session.
    write_skill_script(
        &root,
        "demo",
        "broken",
        "; {\"interface\": 1,\r\nPRINT \"x\"\r\nENDDO\r\n",
    );
    let error = call_err(
        &client,
        "run_skill_script",
        json!({"skill_name": "demo", "script_name": "broken", "instance": mock.port}),
    )
    .await;
    assert_eq!(error["error"], json!("ValueError"));
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|message| { message.contains("script header is not valid JSON: ") }),
        "unexpected error: {error}"
    );
    assert_eq!(
        mock.accepts(),
        0,
        "a malformed script header must not open a session"
    );

    client.cancel().await.expect("cancel client");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn explicit_disconnect_cancels_a_dialing_autoconnect() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (accepted_tx, accepted_rx) = tokio::sync::oneshot::channel::<()>();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let accepts = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&accepts);
    let server_handle = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        seen.fetch_add(1, Ordering::SeqCst);
        accepted_tx.send(()).unwrap();
        let _ = release_rx.await;
        tcp_handshake(&mut stream).await;
        // Wait for the cancelled dialer to close the connection.
        let mut buffer = [0u8; 1];
        let _ = stream.read(&mut buffer).await;
    });

    let (server_transport, client_transport) = tokio::io::duplex(4096);
    let server = T32Server::new(test_config(port, Vec::new()));
    server.spawn_autoconnect();
    tokio::spawn(async move {
        if let Ok(server) = rmcp::serve_server(server, server_transport).await {
            let _ = server.waiting().await;
        }
    });
    let client = ClientConfig::default()
        .serve(client_transport)
        .await
        .expect("client initializes");

    accepted_rx
        .await
        .expect("autoconnect dials the default port");
    // The session is still in the handshake, so disconnect has nothing to
    // drop; it must still cancel the pending automatic connection.
    let result = call_raw(&client, "disconnect", json!({})).await;
    assert_ne!(result.is_error, Some(true), "disconnect must succeed");
    release_tx.send(()).unwrap();

    // The mock finishes only after the cancelled dialer closes the socket,
    // which happens after it observes the cancellation flag.
    server_handle.await.expect("mock server finished");
    let result = call_raw(&client, "get_state", json!({})).await;
    assert_eq!(
        result.is_error,
        Some(true),
        "no session may be installed after an explicit disconnect"
    );
    let body: Value = serde_json::from_str(&text_of(&result)).expect("error JSON");
    assert_eq!(body["error"], json!("RuntimeError"), "body: {body}");
    assert_eq!(
        accepts.load(Ordering::SeqCst),
        1,
        "the cancelled autoconnect must not retry"
    );

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn default_instance_redials_a_dead_session() {
    // An explicit `connect` on the default port installs the session (the
    // documented contract keeps dispatch from dialing an *empty* default
    // slot); the response of the first `get_state` then times out and
    // closes the transport, and the follow-up call must redial through the
    // dispatch layer instead of failing forever. The short client timeout
    // keeps the test fast.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let default_port = listener.local_addr().unwrap().port();
    let accepts = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&accepts);
    let drop_first = Arc::new(tokio::sync::Notify::new());
    let dropper = Arc::clone(&drop_first);
    let mock = tokio::spawn(async move {
        // First session: complete the handshake/attach, then go silent on
        // every request so the response timeout kills the session. The
        // stream is dropped only after the test consumed the timed-out
        // response, so the dead client stays in the slot until the redial.
        let (mut stream, _) = listener.accept().await.unwrap();
        seen.fetch_add(1, Ordering::SeqCst);
        tcp_handshake(&mut stream).await;
        while let Some((_, body)) = try_read_tcp_frame(&mut stream).await {
            let request = parse_request(&body);
            if request.command == 0x71 {
                stream
                    .write_all(&response_frame(request.id, 0, &[]))
                    .await
                    .ok();
                break;
            }
        }
        dropper.notified().await;
        drop(stream);

        // Replacement session for the dispatch redial.
        let (mut stream, _) = listener.accept().await.unwrap();
        seen.fetch_add(1, Ordering::SeqCst);
        tcp_handshake(&mut stream).await;
        while let Some((_, body)) = try_read_tcp_frame(&mut stream).await {
            let request = parse_request(&body);
            let (status, payload) = if request.command == 0x71 {
                (0, Vec::new())
            } else {
                state_responder(&request)
            };
            stream
                .write_all(&response_frame(request.id, status, &payload))
                .await
                .ok();
        }
    });

    let mut config = test_config(default_port, Vec::new());
    config.timeout = Duration::from_millis(300);
    let client = connect_server(config).await;

    // The explicit connect installs the default session (accept #1).
    let connected = text_of(&call_raw(&client, "connect", json!({})).await);
    assert_eq!(connected, "Connected to TRACE32 debugger.");
    assert_eq!(accepts.load(Ordering::SeqCst), 1);

    // The first `get_state` never gets an answer and fails; the exact
    // category depends on when the read notices the closure, but both
    // outcomes leave the dead client in the slot.
    let payload = call_err(&client, "get_state", json!({})).await;
    assert!(
        payload["error"] == json!("TimeoutError")
            || payload["error"] == json!("ApiConnectionError"),
        "{payload}"
    );

    // The dead default session is gone: let the mock drop it, then the next
    // call must redial through the dispatch layer and answer.
    drop_first.notify_one();
    let value = call(&client, "get_state", json!({})).await;
    assert_eq!(value, json!({"state": 2, "state_name": "stopped"}));
    assert_eq!(
        accepts.load(Ordering::SeqCst),
        2,
        "the default slot must be redialed after a dead session"
    );

    // The redialed session is reused like any live one.
    let value = call(&client, "get_state", json!({})).await;
    assert_eq!(value, json!({"state": 2, "state_name": "stopped"}));
    assert_eq!(accepts.load(Ordering::SeqCst), 2);

    client.cancel().await.expect("cancel client");
    mock.abort();
}

#[tokio::test]
async fn strict_policy_refusal_does_not_dial_a_dead_default_session() {
    // A dead default slot is redialed by ordinary calls, but a call the
    // `strict` policy will certainly refuse must not pay for that: no dial,
    // no `T32_Attach`, and the refusal is a `PolicyError` (docs/tool-spec.md:
    // a policy denial sends no RCL request; `get_system_info` side effect:
    // none). The empty-slot `RuntimeError`-first precedence stays untouched
    // (see `strict_default_instance_keeps_not_connected_precedence`).
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let default_port = listener.local_addr().unwrap().port();
    let accepts = Arc::new(AtomicUsize::new(0));
    let seen_accepts = Arc::clone(&accepts);
    let requests = Arc::new(AtomicUsize::new(0));
    let seen_requests = Arc::clone(&requests);
    let drop_first = Arc::new(tokio::sync::Notify::new());
    let dropper = Arc::clone(&drop_first);
    let mock = tokio::spawn(async move {
        // Session #1: complete the handshake/attach, answer nothing else
        // (the response timeout kills the session), then drop the stream so
        // the dead client stays in the default slot.
        let (mut stream, _) = listener.accept().await.unwrap();
        seen_accepts.fetch_add(1, Ordering::SeqCst);
        tcp_handshake(&mut stream).await;
        while let Some((_, body)) = try_read_tcp_frame(&mut stream).await {
            let request = parse_request(&body);
            // Every decoded request counts, including the post-handshake
            // `T32_Attach` (`0x71/0x01`): a refused call must add none.
            seen_requests.fetch_add(1, Ordering::SeqCst);
            if request.command == 0x71 {
                stream
                    .write_all(&response_frame(request.id, 0, &[]))
                    .await
                    .ok();
                continue;
            }
            // Any other request stays unanswered: the response timeout
            // kills the session.
        }
        dropper.notified().await;
        drop(stream);

        // Session #2 would be the refused call's dial: it must never happen.
        let (mut stream, _) = listener.accept().await.unwrap();
        seen_accepts.fetch_add(1, Ordering::SeqCst);
        tcp_handshake(&mut stream).await;
        while let Some((_, body)) = try_read_tcp_frame(&mut stream).await {
            let request = parse_request(&body);
            seen_requests.fetch_add(1, Ordering::SeqCst);
            let (status, payload) = state_responder(&request);
            stream
                .write_all(&response_frame(request.id, status, &payload))
                .await
                .ok();
        }
    });

    let mut config = test_config(default_port, Vec::new());
    config.execution_policy = ExecutionPolicy::Strict;
    // A short response timeout kills session #1 quickly; the connect and
    // dial timeouts stay generous so the handshake never races them.
    config.timeout = Duration::from_millis(300);
    let client = connect_server(config).await;

    // Install the default session explicitly (session #1).
    let connected = text_of(&call_raw(&client, "connect", json!({})).await);
    assert_eq!(connected, "Connected to TRACE32 debugger.");
    assert_eq!(accepts.load(Ordering::SeqCst), 1);

    // Kill the session: the next ordinary call would redial, but the
    // strict-refused call must not.
    drop_first.notify_one();
    let payload = call_err(&client, "get_state", json!({})).await;
    assert!(
        payload["error"] == json!("TimeoutError")
            || payload["error"] == json!("ApiConnectionError"),
        "{payload}"
    );
    assert_eq!(accepts.load(Ordering::SeqCst), 1, "no redial yet");

    // Every RCL request so far belongs to session #1 (its attach and the
    // timed-out `get_state`); the refused call must add none.
    let requests_before = requests.load(Ordering::SeqCst);
    assert!(requests_before >= 1, "session #1 must have been served");

    // The strict-refused call reports PolicyError without dialling: no
    // second accept and no RCL request (not even `T32_Attach`).
    let error = call_err(
        &client,
        "get_system_info",
        json!({"include_registers": true}),
    )
    .await;
    assert_eq!(error["error"], json!("PolicyError"), "{error}");
    assert_eq!(
        error["message"],
        json!(
            "tool 'get_system_info.include_registers' is disabled by the 'strict' execution policy"
        )
    );
    assert_eq!(
        accepts.load(Ordering::SeqCst),
        1,
        "a policy-denied call must not dial the default instance"
    );
    assert_eq!(
        requests.load(Ordering::SeqCst),
        requests_before,
        "a policy-denied call must send no RCL request"
    );

    client.cancel().await.expect("cancel client");
    mock.abort();
}

#[tokio::test]
async fn connect_rearms_autoconnect_after_an_explicit_disconnect() {
    // An explicit default-port `disconnect` cancels the background
    // autoconnect, and the flag is one-way: without a re-arm, an autoconnect
    // started later stays dead until the next process start. The explicit
    // default-port `connect` must clear it.
    //
    // Sequence: one autoconnect is cancelled by an explicit disconnect; a
    // second explicit connect re-arms; a *fresh* autoconnect task started
    // afterwards must survive (it only finds a live slot, which proves it
    // passed the cancellation checks and dialled).
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let default_port = listener.local_addr().unwrap().port();
    let accepts = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&accepts);
    let mock = tokio::spawn(async move {
        // Serve every accepted session with the standard responder.
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            seen.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                tcp_handshake(&mut stream).await;
                while let Some((_, body)) = try_read_tcp_frame(&mut stream).await {
                    let request = parse_request(&body);
                    let (status, payload) = state_responder(&request);
                    stream
                        .write_all(&response_frame(request.id, status, &payload))
                        .await
                        .ok();
                }
            });
        }
    });

    let (server_transport, client_transport) = tokio::io::duplex(4096);
    let server = T32Server::new(test_config(default_port, Vec::new()));
    // A second server handle keeps the autoconnect spawnable after the
    // first one is moved into the serve task.
    let reserver = server.clone();
    tokio::spawn(async move {
        if let Ok(server) = rmcp::serve_server(server, server_transport).await {
            let _ = server.waiting().await;
        }
    });
    let client = ClientConfig::default()
        .serve(client_transport)
        .await
        .expect("client initializes");

    // The background autoconnect installs the default session.
    reserver.spawn_autoconnect();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let result = call_raw(&client, "get_state", json!({})).await;
            if result.is_error != Some(true) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("autoconnect installs a session");

    // An explicit default-port disconnect cancels the autoconnect.
    let disconnected = text_of(&call_raw(&client, "disconnect", json!({})).await);
    assert_eq!(disconnected, "Disconnected from TRACE32 debugger.");

    // The explicit default-port connect re-arms the cancellation flag.
    let connected = text_of(&call_raw(&client, "connect", json!({})).await);
    assert_eq!(connected, "Connected to TRACE32 debugger.");
    let value = call(&client, "get_state", json!({})).await;
    assert_eq!(value, json!({"state": 2, "state_name": "stopped"}));

    // A fresh autoconnect task started after the re-arm must survive: it
    // dials the (still occupied) default slot, finds a live session, and
    // releases its duplicate. Reaching the mock at all proves the flag was
    // cleared -- with the stale cancellation the task exits at its first
    // check without dialling.
    let before = accepts.load(Ordering::SeqCst);
    reserver.spawn_autoconnect();
    tokio::time::timeout(Duration::from_secs(5), async {
        while accepts.load(Ordering::SeqCst) <= before {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the re-armed autoconnect must survive the cancelled flag");

    client.cancel().await.expect("cancel client");
    mock.abort();
}

#[tokio::test]
async fn connect_port_selects_the_instance_slot() {
    let mock = spawn_mock(state_responder).await;
    let default_port = unused_port().await;
    let client = connect_server(test_config(default_port, vec![mock.port])).await;

    let connected = text_of(&call_raw(&client, "connect", json!({"port": mock.port})).await);
    assert_eq!(connected, "Connected to TRACE32 debugger.");

    // The session lives in the 20001-style instance slot: `get_state` with
    // the same instance reuses it instead of dialing again.
    let value = call(&client, "get_state", json!({"instance": mock.port})).await;
    assert_eq!(value, json!({"state": 2, "state_name": "stopped"}));
    assert_eq!(mock.accepts(), 1, "the connected slot must be reused");

    let disconnected =
        text_of(&call_raw(&client, "disconnect", json!({"instance": mock.port})).await);
    assert_eq!(disconnected, "Disconnected from TRACE32 debugger.");

    // After the disconnect the slot is empty again: a further call lazily
    // opens a fresh session, proving the old one was closed and dropped.
    let value = call(&client, "get_state", json!({"instance": mock.port})).await;
    assert_eq!(value, json!({"state": 2, "state_name": "stopped"}));
    assert_eq!(mock.accepts(), 2, "a fresh lazy session after disconnect");

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn connect_conflicting_instance_and_port_is_rejected() {
    let mock = spawn_mock(state_responder).await;
    let default_port = unused_port().await;
    let client = connect_server(test_config(default_port, vec![mock.port])).await;

    let payload = call_err(
        &client,
        "connect",
        json!({"instance": default_port, "port": mock.port}),
    )
    .await;
    assert_eq!(payload["error"], json!("ValueError"));
    assert_eq!(
        payload["message"],
        json!("Invalid arguments: connect instance and port must match when both are given")
    );
    assert!(
        payload["suggestion"]
            .as_str()
            .is_some_and(|text| !text.is_empty()),
        "the error must carry a suggestion: {payload}"
    );
    assert_eq!(mock.accepts(), 0, "the conflict is rejected before dialing");

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn connect_instance_selects_the_dial_target() {
    // `connect {"instance": P}` without `port` dials P (the instance is also
    // the port) and stores the session in P's slot.
    let mock = spawn_mock(state_responder).await;
    let default_port = unused_port().await;
    let client = connect_server(test_config(default_port, vec![mock.port])).await;

    let connected = text_of(&call_raw(&client, "connect", json!({"instance": mock.port})).await);
    assert_eq!(connected, "Connected to TRACE32 debugger.");

    let value = call(&client, "get_state", json!({"instance": mock.port})).await;
    assert_eq!(value, json!({"state": 2, "state_name": "stopped"}));
    assert_eq!(mock.accepts(), 1);

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn failed_reconnect_keeps_the_live_session() {
    // `connect` dials before touching the slot ("replace only on success"), so
    // a failed attempt must leave the previous session usable. The mock drops
    // its listener as soon as the first connection is accepted, keeping only
    // that connection alive, so the second dial is refused deterministically.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepts = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&accepts);
    let closed = Arc::new(AtomicBool::new(false));
    let seen_closed = Arc::clone(&closed);
    let mock = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        seen.fetch_add(1, Ordering::SeqCst);
        // Stop listening before serving: every later dial is refused.
        drop(listener);
        tcp_handshake(&mut stream).await;
        while let Some((_, body)) = try_read_tcp_frame(&mut stream).await {
            let request = parse_request(&body);
            let (status, payload) = state_responder(&request);
            stream
                .write_all(&response_frame(request.id, status, &payload))
                .await
                .ok();
        }
        // EOF (or a read error): the accepted session was closed.
        seen_closed.store(true, Ordering::SeqCst);
    });

    let default_port = unused_port().await;
    // A local filter driver (observed 2026-12-14) delays loopback refusals
    // to ~2 s, racing the stock 2 s dial timeout into a TimeoutError. Give
    // the dials headroom so the OS refusal deterministically wins.
    let mut config = test_config(default_port, vec![port]);
    config.timeout = Duration::from_secs(10);
    let client = connect_server(config).await;

    let value = call(&client, "get_state", json!({"instance": port})).await;
    assert_eq!(value, json!({"state": 2, "state_name": "stopped"}));
    assert_eq!(accepts.load(Ordering::SeqCst), 1);

    // The reconnect is refused before the slot is touched.
    let payload = call_err(&client, "connect", json!({"port": port})).await;
    assert_eq!(payload["error"], json!("ApiConnectionError"), "{payload}");

    // The live session survived: it still answers, and its transport was
    // never closed (a replace would have closed the old session).
    let value = call(&client, "get_state", json!({"instance": port})).await;
    assert_eq!(value, json!({"state": 2, "state_name": "stopped"}));
    assert!(
        !closed.load(Ordering::SeqCst),
        "a failed reconnect must not close the live session"
    );

    client.cancel().await.expect("cancel client");
    mock.abort();
}

#[tokio::test]
async fn lazy_calls_redial_a_dead_session() {
    // A non-default instance's lazy connect path must treat a dead session
    // like an empty slot: the next call redials instead of failing forever
    // until an explicit 'connect' (docs/tool-spec.md: connected = an active
    // session on the port).
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_port = listener.local_addr().unwrap().port();
    let accepts = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&accepts);
    let drop_first = Arc::new(tokio::sync::Notify::new());
    let dropper = Arc::clone(&drop_first);
    let mock = tokio::spawn(async move {
        // First session: serve one state read, then hold the stream open
        // until the test consumed the response, and drop it (the session
        // dies while the listener stays ready for the redial).
        let (mut stream, _) = listener.accept().await.unwrap();
        seen.fetch_add(1, Ordering::SeqCst);
        tcp_handshake(&mut stream).await;
        if let Some((_, body)) = try_read_tcp_frame(&mut stream).await {
            let request = parse_request(&body);
            let (status, payload) = state_responder(&request);
            stream
                .write_all(&response_frame(request.id, status, &payload))
                .await
                .ok();
        }
        dropper.notified().await;
        drop(stream);

        // Replacement session for the lazy redial.
        let (mut stream, _) = listener.accept().await.unwrap();
        seen.fetch_add(1, Ordering::SeqCst);
        tcp_handshake(&mut stream).await;
        while let Some((_, body)) = try_read_tcp_frame(&mut stream).await {
            let request = parse_request(&body);
            let (status, payload) = state_responder(&request);
            stream
                .write_all(&response_frame(request.id, status, &payload))
                .await
                .ok();
        }
    });

    let default_port = unused_port().await;
    let client = connect_server(test_config(default_port, vec![mock_port])).await;

    // First lazy call opens the session.
    let value = call(&client, "get_state", json!({"instance": mock_port})).await;
    assert_eq!(value, json!({"state": 2, "state_name": "stopped"}));
    assert_eq!(accepts.load(Ordering::SeqCst), 1);

    // Kill the peer: the next call observes the connection-level failure
    // and closes the transport, but the dead client stays in its slot.
    drop_first.notify_one();
    let payload = call_err(&client, "get_state", json!({"instance": mock_port})).await;
    assert_eq!(payload["error"], json!("ApiConnectionError"), "{payload}");

    // The follow-up lazy call must redial and answer through the new
    // session instead of surfacing the dead client again.
    let value = call(&client, "get_state", json!({"instance": mock_port})).await;
    assert_eq!(value, json!({"state": 2, "state_name": "stopped"}));
    assert_eq!(
        accepts.load(Ordering::SeqCst),
        2,
        "the lazy path must dial again for a dead session"
    );

    client.cancel().await.expect("cancel client");
    mock.abort();
}

#[tokio::test]
async fn a_dead_session_is_listed_as_disconnected() {
    // A connection-level failure closes the transport but leaves the client
    // in its slot; `manage_instances` listing must not present that dead
    // session as connected (docs/tool-spec.md: connected = an active
    // session on the port).
    //
    // A one-connection mock whose serving task we can abort: dropping the
    // accepted stream resets the connection, which is what turns the next
    // call into a connection-level failure.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_port = listener.local_addr().unwrap().port();
    let mock = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        while let Some((_, body)) = try_read_tcp_frame(&mut stream).await {
            let request = parse_request(&body);
            let (status, payload) = state_responder(&request);
            stream
                .write_all(&response_frame(request.id, status, &payload))
                .await
                .ok();
        }
    });
    let default_port = unused_port().await;
    let client = connect_server(test_config(default_port, vec![mock_port])).await;

    let value = call(&client, "get_state", json!({"instance": mock_port})).await;
    assert_eq!(value, json!({"state": 2, "state_name": "stopped"}));

    let listed = call(&client, "manage_instances", json!({"action": "list"})).await;
    let entry = listed["instances"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["port"] == json!(mock_port))
        .cloned()
        .expect("instance entry");
    assert_eq!(entry["connected"], json!(true), "live session");

    // Kill the peer: aborting the serving task drops the stream, the next
    // call fails with a connection error and the transport closes, but the
    // dead client stays in the slot.
    mock.abort();
    let payload = call_err(&client, "get_state", json!({"instance": mock_port})).await;
    assert_eq!(payload["error"], json!("ApiConnectionError"), "{payload}");

    let listed = call(&client, "manage_instances", json!({"action": "list"})).await;
    let entry = listed["instances"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["port"] == json!(mock_port))
        .cloned()
        .expect("instance entry");
    assert_eq!(entry["connected"], json!(false), "dead session: {entry}");

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn manage_connect_redials_a_dead_session() {
    // A connection-level failure leaves a closed client in the slot. The
    // 'connect' action must not report that corpse as a live session: it
    // dials again — 'list' already reports the slot as disconnected — and
    // keeps the old slot only when the dial fails.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_port = listener.local_addr().unwrap().port();
    let accepts = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&accepts);
    let drop_first = Arc::new(tokio::sync::Notify::new());
    let dropper = Arc::clone(&drop_first);
    let mock = tokio::spawn(async move {
        // First session: serve one state read, then hold the stream open
        // until the test consumed the response, and drop it (the session
        // dies while the listener stays ready for the redial).
        let (mut stream, _) = listener.accept().await.unwrap();
        seen.fetch_add(1, Ordering::SeqCst);
        tcp_handshake(&mut stream).await;
        if let Some((_, body)) = try_read_tcp_frame(&mut stream).await {
            let request = parse_request(&body);
            let (status, payload) = state_responder(&request);
            stream
                .write_all(&response_frame(request.id, status, &payload))
                .await
                .ok();
        }
        dropper.notified().await;
        drop(stream);

        // Replacement session for the redial.
        let (mut stream, _) = listener.accept().await.unwrap();
        seen.fetch_add(1, Ordering::SeqCst);
        tcp_handshake(&mut stream).await;
        while let Some((_, body)) = try_read_tcp_frame(&mut stream).await {
            let request = parse_request(&body);
            let (status, payload) = state_responder(&request);
            stream
                .write_all(&response_frame(request.id, status, &payload))
                .await
                .ok();
        }
    });
    let default_port = unused_port().await;
    let client = connect_server(test_config(default_port, vec![mock_port])).await;

    let value = call(&client, "get_state", json!({"instance": mock_port})).await;
    assert_eq!(value, json!({"state": 2, "state_name": "stopped"}));
    assert_eq!(accepts.load(Ordering::SeqCst), 1);

    // The session dies; the next call fails but the dead client stays in
    // its slot (the documented failed-reconnect behavior).
    drop_first.notify_one();
    let payload = call_err(&client, "get_state", json!({"instance": mock_port})).await;
    assert_eq!(payload["error"], json!("ApiConnectionError"), "{payload}");

    let value = call(
        &client,
        "manage_instances",
        json!({"action": "connect", "port": mock_port}),
    )
    .await;
    assert_eq!(value, json!({"port": mock_port, "connected": true}));
    assert_eq!(
        accepts.load(Ordering::SeqCst),
        2,
        "the connect action must dial again for a dead session"
    );

    // The redialed session actually answers.
    let value = call(&client, "get_state", json!({"instance": mock_port})).await;
    assert_eq!(value, json!({"state": 2, "state_name": "stopped"}));

    client.cancel().await.expect("cancel client");
    mock.abort();
}

#[tokio::test]
async fn connect_port_zero_is_rejected_without_creating_a_slot() {
    // A sentinel `port: 0` is rejected before any slot exists, so it cannot
    // leave a phantom registry entry that survives until restart.
    let default_port = unused_port().await;
    let client = connect_server(test_config(default_port, Vec::new())).await;

    let payload = call_err(&client, "connect", json!({"port": 0})).await;
    assert_eq!(payload["error"], json!("ValueError"));
    assert_eq!(
        payload["message"],
        json!("Invalid arguments: invalid port: 0 (expected a port number 1-65535)")
    );

    let value = call(&client, "manage_instances", json!({"action": "list"})).await;
    let ports: Vec<u64> = value["instances"]
        .as_array()
        .expect("instances")
        .iter()
        .map(|entry| entry["port"].as_u64().expect("port"))
        .collect();
    assert_eq!(ports, vec![u64::from(default_port)]);

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn instance_rejects_zero_and_non_integer() {
    let default_port = unused_port().await;
    let client = connect_server(test_config(default_port, Vec::new())).await;

    for (value, rendered) in [
        (json!(0), "0"),
        (json!(70000), "70000"),
        (json!("20001"), "\"20001\""),
        (json!(null), "null"),
    ] {
        let payload = call_err(&client, "get_state", json!({"instance": value})).await;
        assert_eq!(payload["error"], json!("ValueError"), "instance {rendered}");
        assert_eq!(
            payload["message"],
            json!(format!(
                "Invalid arguments: invalid instance: {rendered} (expected a port number 1-65535)"
            )),
            "instance {rendered}"
        );
        assert!(
            payload["suggestion"]
                .as_str()
                .is_some_and(|text| !text.is_empty()),
            "the error must carry a suggestion: {payload}"
        );
    }

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn concurrent_first_calls_share_one_connection() {
    let mock = spawn_mock(state_responder).await;
    let default_port = unused_port().await;
    let client = connect_server(test_config(default_port, vec![mock.port])).await;

    let (first, second) = tokio::join!(
        call(&client, "get_state", json!({"instance": mock.port})),
        call(&client, "get_state", json!({"instance": mock.port})),
    );
    assert_eq!(first, json!({"state": 2, "state_name": "stopped"}));
    assert_eq!(second, json!({"state": 2, "state_name": "stopped"}));
    assert_eq!(
        mock.accepts(),
        1,
        "concurrent first calls must share one session"
    );

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn unconfigured_instance_port_works_dynamically() {
    let mock = spawn_mock(state_responder).await;
    let default_port = unused_port().await;
    // The port is deliberately *not* part of `Config.instances`.
    let config = test_config(default_port, Vec::new());
    assert!(
        !InstanceRegistry::new(&config).is_configured(mock.port),
        "the test port must be unconfigured"
    );

    let client = connect_server(config).await;
    let value = call(&client, "get_state", json!({"instance": mock.port})).await;
    assert_eq!(value, json!({"state": 2, "state_name": "stopped"}));
    assert_eq!(mock.accepts(), 1, "unconfigured ports connect lazily too");

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn default_instance_does_not_lazily_connect() {
    // The default port keeps today's semantics: no automatic dial, so an
    // unreachable default reports the frozen not-connected error instead of
    // a connection failure.
    let default_port = unused_port().await;
    let client = connect_server(test_config(default_port, Vec::new())).await;

    let payload = call_err(&client, "get_state", json!({})).await;
    assert_eq!(payload["error"], json!("RuntimeError"));
    assert_eq!(payload["message"], json!(NOT_CONNECTED));

    // Explicit selection of the default port behaves identically.
    let payload = call_err(&client, "get_state", json!({"instance": default_port})).await;
    assert_eq!(payload["error"], json!("RuntimeError"));
    assert_eq!(payload["message"], json!(NOT_CONNECTED));

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn lazy_connect_failure_returns_the_structured_connection_error() {
    // A non-default instance whose port is unreachable surfaces the same
    // structured connection error a `connect` call would.
    let unreachable = unused_port().await;
    let default_port = unused_port().await;
    // Same filter-driver latency as above: keep the refusal ahead of the
    // dial timeout so the error category stays deterministic.
    let mut config = test_config(default_port, vec![unreachable]);
    config.timeout = Duration::from_secs(10);
    let client = connect_server(config).await;

    let payload = call_err(&client, "get_state", json!({"instance": unreachable})).await;
    assert_eq!(payload["error"], json!("ApiConnectionError"), "{payload}");
    assert!(
        payload["suggestion"]
            .as_str()
            .is_some_and(|text| !text.is_empty()),
        "the error must carry a suggestion: {payload}"
    );

    client.cancel().await.expect("cancel client");
}

// ---------------------------------------------------------------------------
// manage_instances
// ---------------------------------------------------------------------------

#[tokio::test]
async fn manage_instances_list_reports_configured_and_connected() {
    let default_mock = spawn_mock(state_responder).await;
    let extra_mock = spawn_mock(state_responder).await;
    let client = connect_server(test_config(default_mock.port, vec![extra_mock.port])).await;

    let connected = text_of(&call_raw(&client, "connect", json!({})).await);
    assert_eq!(connected, "Connected to TRACE32 debugger.");

    let result = call_raw(&client, "manage_instances", json!({"action": "list"})).await;
    assert_ne!(result.is_error, Some(true), "list must succeed");

    let mut instances = vec![
        json!({"port": default_mock.port, "configured": true, "connected": true}),
        json!({"port": extra_mock.port, "configured": true, "connected": false}),
    ];
    instances.sort_by_key(|instance| instance["port"].as_u64().expect("port"));
    let expected = json!({
        "default_port": default_mock.port,
        "instances": instances,
    });

    // The result is a JSON object, so the server also exposes it as
    // structuredContent.
    assert_eq!(result.structured_content, Some(expected.clone()));
    let value: Value = serde_json::from_str(&text_of(&result)).expect("list is JSON");
    assert_eq!(value, expected);
    assert_eq!(
        extra_mock.accepts(),
        0,
        "listing must not connect unconnected instances"
    );

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn manage_instances_connect_and_disconnect_target_a_port() {
    let extra_mock = spawn_mock(state_responder).await;
    let default_port = unused_port().await;
    let client = connect_server(test_config(default_port, vec![extra_mock.port])).await;

    let value = call(
        &client,
        "manage_instances",
        json!({"action": "connect", "port": extra_mock.port}),
    )
    .await;
    assert_eq!(value, json!({"port": extra_mock.port, "connected": true}));
    assert_eq!(extra_mock.accepts(), 1, "connect opens one session");

    // The session lives in the port's slot: a selecting call reuses it.
    let value = call(&client, "get_state", json!({"instance": extra_mock.port})).await;
    assert_eq!(value, json!({"state": 2, "state_name": "stopped"}));
    assert_eq!(extra_mock.accepts(), 1, "the connected slot is reused");

    let value = call(
        &client,
        "manage_instances",
        json!({"action": "disconnect", "port": extra_mock.port}),
    )
    .await;
    assert_eq!(value, json!({"port": extra_mock.port, "connected": false}));

    // Disconnecting twice is not an error: nothing was open the second time.
    let value = call(
        &client,
        "manage_instances",
        json!({"action": "disconnect", "port": extra_mock.port}),
    )
    .await;
    assert_eq!(value, json!({"port": extra_mock.port, "connected": false}));

    // The slot is empty again, so a selecting call lazily dials a new session.
    let value = call(&client, "get_state", json!({"instance": extra_mock.port})).await;
    assert_eq!(value, json!({"state": 2, "state_name": "stopped"}));
    assert_eq!(
        extra_mock.accepts(),
        2,
        "a fresh lazy session after disconnect"
    );

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn manage_instances_connect_rearms_autoconnect_for_the_default_port() {
    // A default-port `manage_instances` connect must clear the one-way
    // autoconnect cancellation flag, exactly like the `connect` tool: a fresh
    // autoconnect task started afterwards must survive (it dials the still
    // occupied default slot and releases its duplicate).
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let default_port = listener.local_addr().unwrap().port();
    let accepts = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&accepts);
    let mock = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            seen.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                tcp_handshake(&mut stream).await;
                while let Some((_, body)) = try_read_tcp_frame(&mut stream).await {
                    let request = parse_request(&body);
                    let (status, payload) = state_responder(&request);
                    stream
                        .write_all(&response_frame(request.id, status, &payload))
                        .await
                        .ok();
                }
            });
        }
    });

    let (server_transport, client_transport) = tokio::io::duplex(4096);
    let server = T32Server::new(test_config(default_port, Vec::new()));
    let reserver = server.clone();
    tokio::spawn(async move {
        if let Ok(server) = rmcp::serve_server(server, server_transport).await {
            let _ = server.waiting().await;
        }
    });
    let client = ClientConfig::default()
        .serve(client_transport)
        .await
        .expect("client initializes");

    // The background autoconnect installs the default session.
    reserver.spawn_autoconnect();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let result = call_raw(&client, "get_state", json!({})).await;
            if result.is_error != Some(true) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("autoconnect installs a session");

    // A default-port `manage_instances` disconnect cancels the autoconnect.
    let disconnected = call(&client, "manage_instances", json!({"action": "disconnect"})).await;
    assert_eq!(
        disconnected,
        json!({"port": default_port, "connected": false})
    );

    // A default-port `manage_instances` connect re-arms the flag.
    let connected = call(&client, "manage_instances", json!({"action": "connect"})).await;
    assert_eq!(connected, json!({"port": default_port, "connected": true}));

    // A fresh autoconnect task started after the re-arm must survive: it dials
    // the (still occupied) default slot and releases its duplicate. Reaching
    // the mock proves the flag was cleared.
    let before = accepts.load(Ordering::SeqCst);
    reserver.spawn_autoconnect();
    tokio::time::timeout(Duration::from_secs(5), async {
        while accepts.load(Ordering::SeqCst) <= before {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the re-armed autoconnect must survive the cancelled flag");

    client.cancel().await.expect("cancel client");
    mock.abort();
}

#[tokio::test]
async fn manage_instances_ignores_an_undeclared_instance_argument() {
    // `manage_instances` declares no `instance` argument and addresses
    // instances through `port`; dispatch must ignore a stray `instance`
    // instead of rejecting an invalid one before the handler runs.
    let default_mock = spawn_mock(state_responder).await;
    let client = connect_server(test_config(default_mock.port, Vec::new())).await;

    let value = call(
        &client,
        "manage_instances",
        json!({"action": "list", "instance": 0}),
    )
    .await;
    assert_eq!(value["default_port"], json!(default_mock.port));
    assert_eq!(
        value["instances"],
        json!([{"port": default_mock.port, "configured": true, "connected": false}])
    );

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn manage_instances_list_does_not_create_a_slot_for_instance() {
    // An ignored `instance` selector must not create a phantom registry slot:
    // the list contains only the configured ports.
    let default_port = unused_port().await;
    let client = connect_server(test_config(default_port, Vec::new())).await;
    let phantom = 20005u16;
    assert_ne!(phantom, default_port);

    let value = call(
        &client,
        "manage_instances",
        json!({"action": "list", "instance": phantom}),
    )
    .await;
    let ports: Vec<u64> = value["instances"]
        .as_array()
        .expect("instances")
        .iter()
        .map(|entry| entry["port"].as_u64().expect("port"))
        .collect();
    assert_eq!(ports, vec![u64::from(default_port)]);
    assert!(
        !ports.contains(&u64::from(phantom)),
        "the ignored instance must not create a phantom entry"
    );

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn manage_instances_list_marks_dynamically_created_ports_unconfigured() {
    // A port first seen through a per-call slot (here `disconnect`, which
    // creates the slot without dialing) is listed with `configured: false`.
    let default_mock = spawn_mock(state_responder).await;
    let client = connect_server(test_config(default_mock.port, Vec::new())).await;

    let dynamic = unused_port().await;
    let value = call(
        &client,
        "manage_instances",
        json!({"action": "disconnect", "port": dynamic}),
    )
    .await;
    assert_eq!(value, json!({"port": dynamic, "connected": false}));

    let value = call(&client, "manage_instances", json!({"action": "list"})).await;
    let entry = value["instances"]
        .as_array()
        .expect("instances")
        .iter()
        .find(|entry| entry["port"] == json!(dynamic))
        .expect("the dynamically created port must be listed");
    assert_eq!(entry["configured"], json!(false));
    assert_eq!(entry["connected"], json!(false));

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn manage_instances_list_reports_a_busy_slot_as_disconnected() {
    // `list` must not wait for a slot lock: a handler holds it across its RCL
    // exchange (up to an hour), so a busy slot cannot prove a live session
    // and is conservatively reported as disconnected.
    let port = 20001u16;
    let slot = ClientSlot::standalone(port);
    let definition = tools::registry()
        .iter()
        .find(|definition| definition.name == "manage_instances")
        .expect("manage_instances must be registered");

    // Hold the slot the way a long-running handler would.
    let guard = slot.lock().await;
    let context = ToolContext {
        client: slot.clone(),
        config: Arc::new(test_config(port, Vec::new())),
        pdf_program: None,
    };
    let output = tokio::time::timeout(
        Duration::from_secs(1),
        (definition.handler)(context, json!({"action": "list"})),
    )
    .await
    .expect("list must not wait for a busy slot")
    .expect("list must succeed");
    let ToolOutput::Json(value) = output else {
        panic!("manage_instances must return JSON");
    };
    assert_eq!(
        value["instances"],
        json!([{"port": port, "configured": true, "connected": false}])
    );
    drop(guard);
}

#[tokio::test]
async fn manage_instances_rejects_unknown_action() {
    let default_port = unused_port().await;
    let client = connect_server(test_config(default_port, Vec::new())).await;

    let payload = call_err(&client, "manage_instances", json!({"action": "bogus"})).await;
    assert_eq!(payload["error"], json!("ValueError"));
    let message = payload["message"].as_str().expect("message");
    assert!(
        message.contains("bogus"),
        "the error must name the action: {message}"
    );
    assert!(
        payload["suggestion"]
            .as_str()
            .is_some_and(|text| !text.is_empty()),
        "the error must carry a suggestion: {payload}"
    );

    // A missing action and an invalid port are argument errors too.
    let payload = call_err(&client, "manage_instances", json!({})).await;
    assert_eq!(payload["error"], json!("ValueError"));
    for port in [json!(0), json!(70000), json!("20001")] {
        let payload = call_err(
            &client,
            "manage_instances",
            json!({"action": "connect", "port": port}),
        )
        .await;
        assert_eq!(payload["error"], json!("ValueError"), "port {port}");
        let message = payload["message"].as_str().expect("message");
        assert!(
            message.contains("port"),
            "the error must name the port: {message}"
        );
    }

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn handler_output_is_unchanged_for_a_default_selection() {
    // A connected default session behaves exactly as before: the JSON result
    // and its text serialization are untouched by the instance plumbing.
    let mock = spawn_mock(state_responder).await;
    let client = connect_server(test_config(mock.port, Vec::new())).await;
    let _ = text_of(&call_raw(&client, "connect", json!({})).await);

    let result = call_raw(&client, "get_state", json!({})).await;
    assert_eq!(result.is_error, Some(false));
    assert_eq!(
        result.structured_content,
        Some(json!({"state": 2, "state_name": "stopped"}))
    );
    assert_eq!(text_of(&result), r#"{"state":2,"state_name":"stopped"}"#);

    client.cancel().await.expect("cancel client");
}
