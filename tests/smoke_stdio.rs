// SPDX-License-Identifier: Apache-2.0

//! End-to-end smoke test over the real stdio transport.
//!
//! Spawns the compiled binary against a local TRACE32 installation tree (one
//! fake PDF), a hints file, and a closed Remote API port. The client performs
//! the MCP initialization handshake, then lists tools and resources before
//! closing stdin. The test pins three externally observable properties:
//! a zero exit status, exactly 59 tools plus both resource URIs, and a clean
//! stdout that carries only JSON-RPC messages (diagnostics go to stderr).

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

use serde_json::{Value, json};

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

/// Self-cleaning temporary directory; the project deliberately avoids adding a
/// temp-file dependency for tests.
struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let unique = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "lauterbach-trace32-mcp-smoke-stdio-{label}-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn collect(mut reader: impl Read + Send + 'static) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).expect("read child output");
        bytes
    })
}

/// One line-delimited JSON-RPC request.
fn request(id: i64, method: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": {},
    })
    .to_string()
}

#[test]
fn initialize_tools_list_and_resources_list_over_stdio() {
    let root = TempDir::new("tree");
    let t32_dir = root.path().join("t32");
    let pdf_dir = t32_dir.join("pdf");
    fs::create_dir_all(&pdf_dir).expect("create pdf dir");
    fs::write(pdf_dir.join("fake.pdf"), b"%PDF-1.4 fake").expect("write fake pdf");
    let hints = root.path().join("hints.md");
    fs::write(&hints, b"Break at main first.").expect("write hints");

    let mut child = Command::new(env!("CARGO_BIN_EXE_lauterbach-trace32-mcp"))
        .env("T32SYS", &t32_dir)
        .env("T32_HINTS", &hints)
        .env("T32_CACHE_DIR", root.path().join("cache"))
        .env("T32_HOST", "127.0.0.1")
        .env("T32_PORT", "1")
        .env("T32_TIMEOUT", "0.1")
        .arg("-v")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn the MCP server binary");

    let stdout_reader = collect(child.stdout.take().expect("stdout"));
    let stderr_reader = collect(child.stderr.take().expect("stderr"));

    let initialize = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "compat-smoke", "version": "0.0.1"},
        },
    })
    .to_string();
    let initialized = json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized",
    })
    .to_string();

    {
        let mut stdin = child.stdin.take().expect("stdin");
        for line in [
            initialize,
            initialized,
            request(2, "tools/list"),
            request(3, "resources/list"),
        ] {
            writeln!(stdin, "{line}").expect("write request");
        }
        stdin.flush().expect("flush requests");
        // Dropping stdin closes the pipe; the server must exit cleanly.
    }

    let status = child.wait().expect("wait for the server");
    let stdout_bytes = stdout_reader.join().expect("stdout reader");
    let stderr_bytes = stderr_reader.join().expect("stderr reader");
    let stdout = String::from_utf8_lossy(&stdout_bytes);
    let stderr = String::from_utf8_lossy(&stderr_bytes);

    assert!(
        status.success(),
        "server must exit 0; stderr was:\n{stderr}"
    );
    assert!(
        stderr.contains("serving MCP"),
        "startup diagnostics must be written to stderr, got:\n{stderr}"
    );

    // Every stdout line must be a JSON-RPC message: a log line here would
    // corrupt the transport framing for a real client.
    let mut responses: BTreeMap<i64, Value> = BTreeMap::new();
    for line in stdout.lines() {
        assert!(
            !line.trim().is_empty(),
            "stdout must not contain blank lines: {stdout:?}"
        );
        let message: Value = serde_json::from_str(line)
            .unwrap_or_else(|error| panic!("stdout line is not JSON ({error}): {line}"));
        assert_eq!(
            message.get("jsonrpc").and_then(Value::as_str),
            Some("2.0"),
            "stdout line is not a JSON-RPC 2.0 message: {line}"
        );
        assert!(
            message.get("error").is_none(),
            "server returned an error response: {line}"
        );
        if let Some(id) = message.get("id").and_then(Value::as_i64) {
            responses.insert(id, message);
        }
    }

    assert_eq!(
        responses.keys().copied().collect::<Vec<_>>(),
        vec![1, 2, 3],
        "expected one response per request; stdout was:\n{stdout}"
    );

    let initialize_result = &responses[&1]["result"];
    assert_eq!(
        initialize_result["serverInfo"]["name"].as_str(),
        Some("lauterbach-trace32-mcp")
    );
    assert!(initialize_result["capabilities"]["tools"].is_object());
    assert!(initialize_result["capabilities"]["resources"].is_object());

    let tools = responses[&2]["result"]["tools"]
        .as_array()
        .expect("tools/list must return a tools array");
    assert_eq!(tools.len(), 59, "tools/list must expose all 59 tools");

    let resources = responses[&3]["result"]["resources"]
        .as_array()
        .expect("resources/list must return a resources array");
    let uris: Vec<&str> = resources
        .iter()
        .map(|resource| {
            resource["uri"]
                .as_str()
                .expect("resource URI must be a string")
        })
        .collect();
    assert!(
        uris.contains(&"trace32://hints"),
        "missing hints resource: {uris:?}"
    );
    assert!(
        uris.contains(&"trace32://docs/fake.pdf"),
        "missing documentation resource: {uris:?}"
    );
}

#[test]
fn readonly_execution_policy_filters_tools_list_and_dispatch_over_stdio() {
    // The release-binary path end to end: the CLI policy flag must reach the
    // config, filter tools/list to the 34 Read-class tools, and reject a
    // denied dispatch with the structured PolicyError envelope — all without
    // a live TRACE32 connection.
    let root = TempDir::new("policy");
    let t32_dir = root.path().join("t32");
    fs::create_dir_all(&t32_dir).expect("create t32 dir");

    let mut child = Command::new(env!("CARGO_BIN_EXE_lauterbach-trace32-mcp"))
        .env("T32SYS", &t32_dir)
        .env("T32_CACHE_DIR", root.path().join("cache"))
        .env("T32_HOST", "127.0.0.1")
        .env("T32_PORT", "1")
        .env("T32_TIMEOUT", "0.1")
        .args(["--execution-policy", "readonly"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn the MCP server binary");

    let stdout_reader = collect(child.stdout.take().expect("stdout"));
    let stderr_reader = collect(child.stderr.take().expect("stderr"));

    let initialize = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "compat-smoke", "version": "0.0.1"},
        },
    })
    .to_string();
    let initialized = json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized",
    })
    .to_string();
    let denied_call = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {"name": "go", "arguments": {}},
    })
    .to_string();

    {
        let mut stdin = child.stdin.take().expect("stdin");
        for line in [
            initialize,
            initialized,
            request(2, "tools/list"),
            denied_call,
        ] {
            writeln!(stdin, "{line}").expect("write request");
        }
        stdin.flush().expect("flush requests");
        // Dropping stdin closes the pipe; the server must exit cleanly.
    }

    let status = child.wait().expect("wait for the server");
    let stdout_bytes = stdout_reader.join().expect("stdout reader");
    let stderr_bytes = stderr_reader.join().expect("stderr reader");
    let stdout = String::from_utf8_lossy(&stdout_bytes);
    let stderr = String::from_utf8_lossy(&stderr_bytes);

    assert!(
        status.success(),
        "server must exit 0; stderr was:\n{stderr}"
    );

    let mut responses: BTreeMap<i64, Value> = BTreeMap::new();
    for line in stdout.lines() {
        let message: Value = serde_json::from_str(line)
            .unwrap_or_else(|error| panic!("stdout line is not JSON ({error}): {line}"));
        assert!(
            message.get("error").is_none(),
            "server returned an error response: {line}"
        );
        if let Some(id) = message.get("id").and_then(Value::as_i64) {
            responses.insert(id, message);
        }
    }
    assert_eq!(
        responses.keys().copied().collect::<Vec<_>>(),
        vec![1, 2, 3],
        "expected one response per request; stdout was:\n{stdout}"
    );

    let tools = responses[&2]["result"]["tools"]
        .as_array()
        .expect("tools/list must return a tools array");
    assert_eq!(
        tools.len(),
        34,
        "readonly must advertise exactly the 34 Read-class tools"
    );
    let names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().expect("tool name must be a string"))
        .collect();
    assert!(names.contains(&"read_memory"));
    assert!(names.contains(&"get_state"));
    for denied in [
        "go",
        "write_memory",
        "set_breakpoint",
        "run_practice_script",
    ] {
        assert!(!names.contains(&denied), "denied tool listed: {denied}");
    }

    let result = &responses[&3]["result"];
    assert_eq!(
        result["isError"].as_bool(),
        Some(true),
        "a denied dispatch must set isError: {result}"
    );
    let text = result["content"][0]["text"]
        .as_str()
        .expect("error result must contain a text block");
    let payload: Value = serde_json::from_str(text).expect("error payload must be JSON");
    assert_eq!(
        payload.get("error").and_then(Value::as_str),
        Some("PolicyError"),
        "payload: {payload}"
    );
    assert_eq!(
        payload.get("message").and_then(Value::as_str),
        Some("tool 'go' is disabled by the 'readonly' execution policy"),
        "payload: {payload}"
    );
}
