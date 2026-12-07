// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the MCP server surface: tool listing, tool dispatch
//! errors, server instructions, and the initialization handshake.
//!
//! `rmcp`'s `Peer`/`RequestContext` types are not publicly constructible, so
//! every test drives a real in-process server through an in-memory duplex
//! pipe, exactly like the SDK's own integration tests.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rmcp::RoleClient;
use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, ClientConfig};
use rmcp::service::RunningService;
use serde_json::Value;

use lauterbach_trace32_mcp::config::{Config, Protocol};
use lauterbach_trace32_mcp::mcp::T32Server;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

/// Self-cleaning temporary directory; the project deliberately avoids adding a
/// temp-file dependency for tests.
struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let unique = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "lauterbach-trace32-mcp-{label}-{}-{unique}",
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

fn test_config(t32_dir: PathBuf, hints: Option<PathBuf>) -> Config {
    Config {
        host: "127.0.0.1".to_owned(),
        port: 1,
        protocol: Protocol::Tcp,
        timeout: Duration::from_millis(50),
        t32_dir: t32_dir.clone(),
        hints,
        cache_dir: t32_dir.join("cache"),
        verbose: 0,
    }
}

/// Start a real `T32Server` on one end of a duplex pipe and return a client
/// connected to the other end.
async fn connect(config: Config) -> RunningService<RoleClient, ClientConfig> {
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

fn text_of(result: &rmcp::model::CallToolResult) -> &str {
    result
        .content
        .first()
        .and_then(|block| block.as_text())
        .map(|text| text.text.as_str())
        .expect("tool result must contain one text block")
}

#[tokio::test]
async fn list_tools_returns_the_full_schema() {
    let dir = TempDir::new("tools");
    let client = connect(test_config(dir.path().to_path_buf(), None)).await;

    let result = client.list_tools(None).await.expect("list tools");
    assert_eq!(
        result.tools.len(),
        59,
        "server must expose exactly 59 tools"
    );

    let names: Vec<&str> = result.tools.iter().map(|tool| tool.name.as_ref()).collect();
    for expected in ["connect", "get_context", "list_trace32_docs"] {
        assert!(names.contains(&expected), "missing tool {expected}");
    }

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn unknown_tool_returns_a_structured_error_result() {
    let dir = TempDir::new("unknown-tool");
    let client = connect(test_config(dir.path().to_path_buf(), None)).await;

    let request = CallToolRequestParams::new("no_such_tool");
    let result = client.call_tool(request).await.expect("call tool");
    assert_eq!(result.is_error, Some(true));

    let text = text_of(&result).to_owned();
    let payload: Value = serde_json::from_str(&text).expect("error payload must be JSON");
    assert_eq!(
        payload.get("error").and_then(Value::as_str),
        Some("ValueError"),
        "payload: {payload}"
    );
    assert_eq!(
        payload.get("message").and_then(Value::as_str),
        Some("Invalid arguments: unknown tool: 'no_such_tool'"),
        "payload: {payload}"
    );
    assert!(
        payload.get("suggestion").and_then(Value::as_str).is_some(),
        "payload: {payload}"
    );

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn initialize_advertises_guidance_for_using_the_server() {
    let dir = TempDir::new("instructions");
    let client = connect(test_config(dir.path().to_path_buf(), None)).await;

    let info = client.peer_info().expect("server peer info");
    assert_eq!(
        info.server_info.as_ref().map(|server| server.name.as_str()),
        Some("lauterbach-trace32-mcp")
    );
    assert!(info.capabilities.tools.is_some());
    assert!(info.capabilities.resources.is_some());

    let instructions = info.instructions.as_deref().expect("instructions");

    // Target-state table.
    for state in ["stopped", "running", "halted", "background_running"] {
        assert!(instructions.contains(state), "missing state {state}");
    }
    // Address access classes.
    assert!(instructions.contains("D:"));
    assert!(instructions.contains("P:"));
    // Composite-tool preference.
    assert!(instructions.contains("get_context"));
    assert!(instructions.contains("snapshot"));
    // Structured error format.
    assert!(instructions.contains("\"error\""));
    assert!(instructions.contains("\"message\""));
    assert!(instructions.contains("suggestion"));
    // Automatic connection behavior.
    assert!(instructions.contains("automatic"));
    // Debug symbols can be loaded without writing target memory.
    assert!(instructions.contains("/Nocode"));

    client.cancel().await.expect("cancel client");
}

#[test]
fn instructions_append_configured_hints_verbatim() {
    use lauterbach_trace32_mcp::mcp::instructions;

    let base = instructions(None);
    assert!(!base.is_empty());

    let with_hints = instructions(Some("Project hint: break at main."));
    assert_eq!(
        with_hints,
        format!("{base}\n\nProject hint: break at main.")
    );

    // Empty hints are ignored rather than producing a dangling separator.
    assert_eq!(instructions(Some("")), base);
}
