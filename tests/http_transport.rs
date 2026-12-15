// SPDX-License-Identifier: Apache-2.0

//! End-to-end Streamable HTTP transport tests with a real rmcp client.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::http::{HeaderName, HeaderValue, header::ORIGIN};
use lauterbach_trace32_mcp::config::{Config, Protocol};
use lauterbach_trace32_mcp::mcp::T32Server;
use lauterbach_trace32_mcp::mcp::http::serve_http_on;
use lauterbach_trace32_mcp::tools::policy::ExecutionPolicy;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HOST};
use rmcp::model::{CallToolRequestParams, CallToolResult, ClientConfig};
use rmcp::service::RunningService;
use rmcp::transport::streamable_http_client::{
    StreamableHttpClientTransport, StreamableHttpClientTransportConfig,
};
use rmcp::{RoleClient, ServiceExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn config() -> Config {
    let dir = std::env::temp_dir().join(format!(
        "lauterbach-trace32-mcp-http-{}",
        std::process::id()
    ));
    Config {
        host: "127.0.0.1".to_owned(),
        port: 1,
        protocol: Protocol::Tcp,
        timeout: Duration::from_millis(50),
        execution_policy: ExecutionPolicy::Unrestricted,
        t32_dir: dir.join("t32"),
        hints: None,
        cache_dir: dir.join("cache"),
        skills: Vec::new(),
        verbose: 0,
        bind: None,
        token: None,
        allow_origins: Vec::new(),
        instances: Vec::new(),
    }
}

async fn spawn_server(token: Option<&str>, origins: &[&str]) -> (SocketAddr, String) {
    spawn_server_with(config(), token, origins).await
}

async fn spawn_server_with(
    config: Config,
    token: Option<&str>,
    origins: &[&str],
) -> (SocketAddr, String) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = T32Server::new(config);
    tokio::spawn(serve_http_on(
        listener,
        server,
        token.map(str::to_owned),
        origins.iter().map(|origin| (*origin).to_owned()).collect(),
    ));
    (address, format!("http://{address}/mcp"))
}

fn http_client(uri: String, token: Option<&str>) -> StreamableHttpClientTransport<reqwest::Client> {
    let mut config = StreamableHttpClientTransportConfig::with_uri(uri);
    if let Some(token) = token {
        config = config.auth_header(token);
    }
    StreamableHttpClientTransport::with_client(reqwest::Client::new(), config)
}

fn origin_headers(origin: &str) -> HashMap<HeaderName, HeaderValue> {
    let mut headers = HashMap::new();
    headers.insert(
        ORIGIN,
        HeaderValue::from_str(origin).expect("origin header"),
    );
    headers
}

// ---------------------------------------------------------------------------
// Scripted TRACE32 mock (loopback TCP, same shapes as e2e_tools.rs)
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

async fn tcp_handshake(stream: &mut TcpStream) -> Result<(), String> {
    let (message_type, body) = read_tcp_frame(stream)
        .await
        .map_err(|error| format!("reading the client-info frame: {error}"))?;
    if message_type != 0x0001 {
        return Err(format!(
            "expected the client-info frame (0x0001), got {message_type:#06x}"
        ));
    }
    if body.len() != 32 {
        return Err(format!(
            "client-info payload must be 32 bytes, got {}",
            body.len()
        ));
    }
    if body[0..4] != CLIENT_TCP_VERSION.to_le_bytes() {
        return Err(format!("client TCP version mismatch: {:?}", &body[0..4]));
    }
    if body[4..6] != INTF_RCL.to_le_bytes() {
        return Err(format!("client RCL interface mismatch: {:?}", &body[4..6]));
    }
    if body[8..12] != CLIENT_RCL_VERSION.to_le_bytes() {
        return Err(format!("client RCL version mismatch: {:?}", &body[8..12]));
    }

    stream
        .write_all(&server_info_frame())
        .await
        .map_err(|error| format!("writing the server-info frame: {error}"))?;

    // `RclClient::connect` sends T32_Attach(T32_DEV_ICE) right after the
    // handshake; accept it so the scripted traffic starts at the tools.
    let (message_type, body) = read_tcp_frame(stream)
        .await
        .map_err(|error| format!("reading the attach request: {error}"))?;
    if message_type != 0x0010 {
        return Err(format!(
            "expected the attach request frame (0x0010), got {message_type:#06x}"
        ));
    }
    if body != [0x02, 0x71, 0x01, 0x01] {
        return Err(format!("unexpected T32_Attach request: {body:?}"));
    }
    stream
        .write_all(&response_frame(0x01, 0, &[]))
        .await
        .map_err(|error| format!("writing the attach response: {error}"))?;
    Ok(())
}

/// A loopback TRACE32 mock that serves the frozen "stopped" state.
///
/// Handshake and framing failures happen inside detached connection tasks, so
/// they are recorded here and surfaced by the tests instead of degrading into
/// an unrelated client timeout.
struct StateMock {
    port: u16,
    accepts: Arc<AtomicUsize>,
    failures: Arc<std::sync::Mutex<Option<String>>>,
    handle: tokio::task::JoinHandle<()>,
}

impl StateMock {
    fn accepts(&self) -> usize {
        self.accepts.load(Ordering::SeqCst)
    }

    fn failure(&self) -> Option<String> {
        self.failures.lock().unwrap().clone()
    }

    /// Fail with the recorded mock failure, if any connection task broke.
    fn assert_clean(&self) {
        if let Some(failure) = self.failure() {
            panic!("mock TRACE32 failed: {failure}");
        }
    }
}

impl Drop for StateMock {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn spawn_state_mock() -> StateMock {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepts = Arc::new(AtomicUsize::new(0));
    let failures = Arc::new(std::sync::Mutex::new(None));
    let seen = Arc::clone(&accepts);
    let recorded = Arc::clone(&failures);
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            seen.fetch_add(1, Ordering::SeqCst);
            let recorded = Arc::clone(&recorded);
            tokio::spawn(async move {
                if let Err(failure) = tcp_handshake(&mut stream).await {
                    *recorded.lock().unwrap() = Some(failure);
                    return;
                }
                while let Some((_, body)) = try_read_tcp_frame(&mut stream).await {
                    if body.len() < 4 {
                        *recorded.lock().unwrap() = Some(format!("short RCL request: {body:?}"));
                        return;
                    }
                    let (status, payload) = match (body[1], body[2]) {
                        (0x74, 0x10) => (0, vec![2u8]), // get_state: stopped
                        _ => (90, b"unexpected request".to_vec()),
                    };
                    stream
                        .write_all(&response_frame(body[3], status, &payload))
                        .await
                        .ok();
                }
            });
        }
    });
    StateMock {
        port,
        accepts,
        failures,
        handle,
    }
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
    arguments: Value,
) -> CallToolResult {
    let request = CallToolRequestParams::new(name.to_owned())
        .with_arguments(arguments.as_object().cloned().unwrap_or_default());
    client
        .call_tool(request)
        .await
        .expect("tools/call must not fail at the protocol layer")
}

fn mock_failures(mocks: &[&StateMock]) -> Vec<String> {
    mocks.iter().filter_map(|mock| mock.failure()).collect()
}

/// Calls a tool that must succeed and names any recorded mock failure in the
/// panic message.
async fn call_ok(
    client: &RunningService<RoleClient, ClientConfig>,
    name: &str,
    arguments: Value,
    mocks: &[&StateMock],
) -> Value {
    let result = call_raw(client, name, arguments).await;
    if result.is_error == Some(true) {
        panic!(
            "tool call must succeed: {} (mock failures: {:?})",
            text_of(&result),
            mock_failures(mocks)
        );
    }
    serde_json::from_str(&text_of(&result)).expect("tool result must be valid JSON")
}

/// Kills a spawned server binary when dropped, including on a failed
/// assertion, so tests never leave the process running.
struct ChildGuard(std::process::Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn http_initialize_requires_the_configured_token() {
    let (_, uri) = spawn_server(Some("test-token-0123456789"), &[]).await;

    let missing = ClientConfig::default()
        .serve(http_client(uri.clone(), None))
        .await;
    assert!(missing.is_err(), "missing token must fail at initialize");

    let wrong = ClientConfig::default()
        .serve(http_client(uri.clone(), Some("wrong-token")))
        .await;
    assert!(wrong.is_err(), "wrong token must fail at initialize");

    let client = ClientConfig::default()
        .serve(http_client(uri, Some("test-token-0123456789")))
        .await
        .expect("correct token must initialize");
    let tools = client.list_tools(None).await.expect("list tools");
    assert_eq!(tools.tools.len(), 62);
    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn http_origin_allowlist_rejects_every_present_origin() {
    let (_, uri) = spawn_server(None, &[]).await;
    // No Origin header: CLI clients pass.
    let client = ClientConfig::default()
        .serve(http_client(uri.clone(), None))
        .await
        .expect("origin-less client must initialize");
    client.cancel().await.expect("cancel client");

    // A present but non-allowlisted Origin is rejected.
    let evil = StreamableHttpClientTransport::with_client(
        reqwest::Client::new(),
        StreamableHttpClientTransportConfig::with_uri(uri.clone())
            .custom_headers(origin_headers("https://evil.example")),
    );
    let failed = ClientConfig::default().serve(evil).await;
    assert!(failed.is_err(), "non-allowlisted origin must fail");

    // Allowlisted origin passes.
    let (_, uri) = spawn_server(None, &["https://app.example"]).await;
    let allowed = StreamableHttpClientTransport::with_client(
        reqwest::Client::new(),
        StreamableHttpClientTransportConfig::with_uri(uri)
            .custom_headers(origin_headers("https://app.example")),
    );
    let client = ClientConfig::default()
        .serve(allowed)
        .await
        .expect("allowlisted origin must initialize");
    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn http_missing_token_returns_401_with_www_authenticate() {
    let (address, _) = spawn_server(Some("secret-token"), &[]).await;
    let uri = format!("http://{address}/mcp");
    let client = reqwest::Client::new();

    // No Authorization header at all.
    let missing = client
        .post(&uri)
        .header(CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("request without credentials");
    assert_eq!(missing.status(), reqwest::StatusCode::UNAUTHORIZED);
    assert_eq!(
        missing
            .headers()
            .get(reqwest::header::WWW_AUTHENTICATE)
            .and_then(|value| value.to_str().ok()),
        Some("Bearer"),
        "401 must advertise the Bearer scheme"
    );
    let body = missing.text().await.expect("read 401 body");
    assert!(
        !body.contains("secret-token"),
        "the 401 body must not leak the configured token: {body}"
    );

    // A wrong token is answered the same way.
    let wrong = client
        .post(&uri)
        .header(CONTENT_TYPE, "application/json")
        .header(AUTHORIZATION, "Bearer wrong-token")
        .body("{}")
        .send()
        .await
        .expect("request with a wrong token");
    assert_eq!(wrong.status(), reqwest::StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn http_host_allowlist_rejects_unlisted_host() {
    let (address, _) = spawn_server(None, &[]).await;
    let uri = format!("http://{address}/mcp");
    let client = reqwest::Client::new();

    let rejected = client
        .post(&uri)
        .header(HOST, "evil.example")
        .header(CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("request with an unlisted host");
    assert_eq!(
        rejected.status(),
        reqwest::StatusCode::FORBIDDEN,
        "a Host outside the bind-address allowlist must be rejected"
    );

    // The address `spawn_server` bound to is always an allowed Host. The
    // request may still be refused by the MCP service (the body is not a
    // valid MCP message); only the Host gate must pass.
    let admitted = client
        .post(&uri)
        .header(HOST, address.to_string())
        .header(CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("request with the bound host");
    assert_ne!(
        admitted.status(),
        reqwest::StatusCode::FORBIDDEN,
        "the bind address must be an allowed Host"
    );
}

#[tokio::test]
async fn http_sessions_share_one_instance_registry_and_session_per_port() {
    // Every HTTP session clones the same `T32Server`, whose registry is an
    // `Arc`: a session opened through one MCP client serves `instance` calls
    // from another, and `manage_instances` sees the same view in both.
    let mock_a = spawn_state_mock().await;
    let mock_b = spawn_state_mock().await;
    let mock_a_port = mock_a.port;
    let mock_b_port = mock_b.port;

    let mut http_config = config();
    http_config.port = mock_a_port;
    http_config.instances = vec![mock_b_port];
    let (_, uri) = spawn_server_with(http_config, None, &[]).await;

    let first = ClientConfig::default()
        .serve(http_client(uri.clone(), None))
        .await
        .expect("first HTTP session initializes");
    let second = ClientConfig::default()
        .serve(http_client(uri, None))
        .await
        .expect("second HTTP session initializes");

    // Session 1 opens the default instance's session.
    let result = call_raw(&first, "connect", json!({})).await;
    assert!(
        result.is_error != Some(true),
        "connect must succeed: {} (mock failures: {:?})",
        text_of(&result),
        mock_failures(&[&mock_a, &mock_b])
    );
    assert_eq!(text_of(&result), "Connected to TRACE32 debugger.");
    assert_eq!(mock_a.accepts(), 1);

    // Session 2 lazily opens the second instance.
    let state = call_ok(
        &second,
        "get_state",
        json!({"instance": mock_b_port}),
        &[&mock_a, &mock_b],
    )
    .await;
    assert_eq!(state, json!({"state": 2, "state_name": "stopped"}));
    assert_eq!(mock_b.accepts(), 1);

    // Session 1 reuses the very session session 2 opened.
    let state = call_ok(
        &first,
        "get_state",
        json!({"instance": mock_b_port}),
        &[&mock_a, &mock_b],
    )
    .await;
    assert_eq!(state, json!({"state": 2, "state_name": "stopped"}));
    assert_eq!(
        mock_b.accepts(),
        1,
        "one RCL session per port across every MCP session"
    );

    let list = call_ok(
        &second,
        "manage_instances",
        json!({"action": "list"}),
        &[&mock_a, &mock_b],
    )
    .await;
    assert_eq!(list["default_port"], json!(mock_a_port));
    let mut instances = vec![
        json!({"port": mock_a_port, "configured": true, "connected": true}),
        json!({"port": mock_b_port, "configured": true, "connected": true}),
    ];
    instances.sort_by_key(|entry| entry["port"].as_u64().expect("port"));
    assert_eq!(list["instances"], json!(instances));

    // A disconnect through session 1 frees the slot; session 2 lazily dials a
    // fresh session instead of using a stale one.
    let value = call_ok(
        &first,
        "manage_instances",
        json!({"action": "disconnect", "port": mock_b_port}),
        &[&mock_a, &mock_b],
    )
    .await;
    assert_eq!(value, json!({"port": mock_b_port, "connected": false}));
    let state = call_ok(
        &second,
        "get_state",
        json!({"instance": mock_b_port}),
        &[&mock_a, &mock_b],
    )
    .await;
    assert_eq!(state, json!({"state": 2, "state_name": "stopped"}));
    assert_eq!(
        mock_b.accepts(),
        2,
        "a fresh lazy session after the cross-session disconnect"
    );

    mock_a.assert_clean();
    mock_b.assert_clean();
    first.cancel().await.expect("cancel first client");
    second.cancel().await.expect("cancel second client");
}

#[tokio::test]
async fn binary_serves_http_when_bind_is_set() {
    use std::process::{Command, Stdio};

    // Reserve a loopback port, then release it for the binary.
    let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("probe bind");
    let port = probe.local_addr().expect("probe addr").port();
    drop(probe);

    let child = Command::new(env!("CARGO_BIN_EXE_lauterbach-trace32-mcp"))
        .args(["--bind", &format!("127.0.0.1:{port}")])
        .env_remove("T32_BIND")
        .env_remove("T32_TOKEN")
        .env_remove("T32_ALLOW_ORIGINS")
        .env_remove("T32_EXECUTION_POLICY")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn server binary");
    let _child = ChildGuard(child);

    let uri = format!("http://127.0.0.1:{port}/mcp");
    let mut connected = None;
    for _ in 0..50 {
        if let Ok(client) = ClientConfig::default()
            .serve(http_client(uri.clone(), None))
            .await
        {
            connected = Some(client);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let client =
        connected.unwrap_or_else(|| panic!("binary did not serve Streamable HTTP on {uri}"));

    let tools = client.list_tools(None).await.expect("list tools");
    assert_eq!(tools.tools.len(), 62);
    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn binary_serves_http_with_a_cli_configured_instance() {
    use std::process::{Command, Stdio};

    // The real binary receives `--instance`, lazily connects to that port from
    // an HTTP session, and reports it as configured through `manage_instances`.
    let mock = spawn_state_mock().await;
    let mock_port = mock.port;

    let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("probe bind");
    let port = probe.local_addr().expect("probe addr").port();
    drop(probe);

    let dir = std::env::temp_dir().join(format!(
        "lauterbach-trace32-mcp-http-instance-{}",
        std::process::id()
    ));
    let child = Command::new(env!("CARGO_BIN_EXE_lauterbach-trace32-mcp"))
        .args([
            "--bind",
            &format!("127.0.0.1:{port}"),
            "--instance",
            &mock_port.to_string(),
        ])
        .env("T32_HOST", "127.0.0.1")
        .env("T32_PORT", "1")
        .env("T32_TIMEOUT", "0.1")
        .env("T32SYS", dir.join("t32"))
        .env("T32_CACHE_DIR", dir.join("cache"))
        .env_remove("T32_INSTANCES")
        .env_remove("T32_BIND")
        .env_remove("T32_TOKEN")
        .env_remove("T32_ALLOW_ORIGINS")
        .env_remove("T32_EXECUTION_POLICY")
        .env_remove("T32_SKILLS")
        .env_remove("T32_PROTOCOL")
        .env_remove("T32_HINTS")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn server binary");
    let _child = ChildGuard(child);

    let uri = format!("http://127.0.0.1:{port}/mcp");
    let mut connected = None;
    for _ in 0..50 {
        if let Ok(client) = ClientConfig::default()
            .serve(http_client(uri.clone(), None))
            .await
        {
            connected = Some(client);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let client =
        connected.unwrap_or_else(|| panic!("binary did not serve Streamable HTTP on {uri}"));

    // The extra instance is reachable without any explicit connect call.
    let state = call_ok(
        &client,
        "get_state",
        json!({"instance": mock_port}),
        &[&mock],
    )
    .await;
    assert_eq!(state, json!({"state": 2, "state_name": "stopped"}));
    assert_eq!(mock.accepts(), 1);

    let list = call_ok(
        &client,
        "manage_instances",
        json!({"action": "list"}),
        &[&mock],
    )
    .await;
    let entry = list["instances"]
        .as_array()
        .expect("instances")
        .iter()
        .find(|entry| entry["port"] == json!(mock_port))
        .expect("the CLI-configured instance must be listed");
    assert_eq!(entry["configured"], json!(true));
    assert_eq!(entry["connected"], json!(true));

    mock.assert_clean();
    client.cancel().await.expect("cancel client");
}
