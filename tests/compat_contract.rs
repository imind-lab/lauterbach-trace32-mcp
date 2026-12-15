// SPDX-License-Identifier: Apache-2.0

//! Compatibility regression net over the frozen external contract.
//!
//! `docs/baseline/contract.json` freezes the 62-tool surface: names, argument
//! names, required flags, and each argument's JSON schema (type, default,
//! enum). These tests project that file onto `schema::all()` and
//! `tools::registry()`, pin the frozen no-skills resource surface
//! (`trace32://docs`, `trace32://hints`), the fixed connect/disconnect texts,
//! and the structured not-connected error every session-bound tool reports
//! from an empty client slot.
//!
//! Descriptions are original to this implementation and are deliberately not
//! compared. No test reaches into handler internals: tool results are observed
//! through [`ToolOutput`] or the same [`ToolErrorPayload`] envelope the server
//! serializes, and the resource test drives a real in-process MCP client.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rmcp::RoleClient;
use rmcp::ServiceExt;
use rmcp::model::{ClientConfig, Tool};
use rmcp::service::RunningService;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use lauterbach_trace32_mcp::config::{Config, Protocol};
use lauterbach_trace32_mcp::error::ToolErrorPayload;
use lauterbach_trace32_mcp::mcp::T32Server;
use lauterbach_trace32_mcp::schema;
use lauterbach_trace32_mcp::tools::instance::ClientSlot;
use lauterbach_trace32_mcp::tools::{self, ToolContext, ToolOutput};

/// Frozen message of the structured error returned without a session.
const NOT_CONNECTED_MESSAGE: &str =
    "Not connected to a TRACE32 debugger. Call the 'connect' tool first.";
/// Frozen suggestion paired with [`NOT_CONNECTED_MESSAGE`].
const NOT_CONNECTED_SUGGESTION: &str = "Call the 'connect' tool first.";
const CONNECTED: &str = "Connected to TRACE32 debugger.";
const DISCONNECTED: &str = "Disconnected from TRACE32 debugger.";
const NO_ACTIVE_CONNECTION: &str = "No active connection.";

// ---------------------------------------------------------------------------
// Temporary directory
// ---------------------------------------------------------------------------

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

/// Self-cleaning temporary directory; the project deliberately avoids adding a
/// temp-file dependency for tests.
struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let unique = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "lauterbach-trace32-mcp-compat-{label}-{}-{unique}",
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

fn test_config(t32_dir: &Path) -> Config {
    Config {
        host: "127.0.0.1".to_owned(),
        port: 1,
        protocol: Protocol::Tcp,
        timeout: Duration::from_millis(50),
        execution_policy: lauterbach_trace32_mcp::tools::policy::ExecutionPolicy::Unrestricted,
        t32_dir: t32_dir.to_path_buf(),
        hints: None,
        cache_dir: t32_dir.join("cache"),
        skills: Vec::new(),
        bind: None,
        token: None,
        allow_origins: Vec::new(),
        instances: Vec::new(),
        verbose: 0,
    }
}

fn context_without_client(t32_dir: &Path) -> ToolContext {
    ToolContext {
        client: ClientSlot::standalone(1),
        config: Arc::new(test_config(t32_dir)),
        pdf_program: None,
    }
}

async fn call(
    name: &str,
    context: &ToolContext,
    arguments: Value,
) -> Result<ToolOutput, lauterbach_trace32_mcp::error::Error> {
    let definition = tools::registry()
        .iter()
        .find(|definition| definition.name == name)
        .unwrap_or_else(|| panic!("tool '{name}' must be registered"));
    let fresh = ToolContext {
        client: context.client.clone(),
        config: Arc::clone(&context.config),
        pdf_program: context.pdf_program.clone(),
    };
    (definition.handler)(fresh, arguments).await
}

fn text_of(output: ToolOutput) -> String {
    match output {
        ToolOutput::Text(text) => text,
        ToolOutput::Json(value) => panic!("expected text output, got {value}"),
    }
}

// ---------------------------------------------------------------------------
// Tool schema and registry contract
// ---------------------------------------------------------------------------

fn contract() -> Value {
    serde_json::from_str(include_str!("../docs/baseline/contract.json"))
        .expect("contract.json must be valid JSON")
}

fn schema_tools_by_name() -> BTreeMap<String, Tool> {
    let tools = schema::all();
    assert_eq!(tools.len(), 62, "server must expose exactly 62 tools");
    let mut by_name = BTreeMap::new();
    for tool in tools {
        let name = tool.name.to_string();
        assert!(
            by_name.insert(name.clone(), tool).is_none(),
            "duplicate tool name {name}"
        );
    }
    by_name
}

#[test]
fn schema_matches_the_frozen_contract() {
    let contract = contract();
    assert_eq!(contract["tool_count"], Value::from(62));

    let entries = contract["tools"]
        .as_array()
        .expect("tools must be an array");
    assert_eq!(entries.len(), 62, "contract must freeze 62 tools");

    let tools = schema_tools_by_name();
    let expected_names: BTreeSet<String> = entries
        .iter()
        .map(|entry| {
            entry["name"]
                .as_str()
                .expect("tool name must be a string")
                .to_owned()
        })
        .collect();
    assert_eq!(
        expected_names.len(),
        62,
        "contract tool names must be unique"
    );
    assert_eq!(
        tools.keys().cloned().collect::<BTreeSet<_>>(),
        expected_names,
        "tool name set must match the contract"
    );

    for entry in entries {
        let name = entry["name"].as_str().expect("tool name must be a string");
        let tool = tools
            .get(name)
            .unwrap_or_else(|| panic!("missing tool {name}"));
        let input_schema = &*tool.input_schema;

        assert_eq!(
            input_schema.get("type"),
            Some(&Value::from(
                entry["input_schema_type"].as_str().expect("schema type")
            )),
            "{name}: input schema type must match the contract"
        );
        assert_eq!(
            input_schema.get("type").and_then(Value::as_str),
            Some("object"),
            "{name}: input schema must be an object"
        );
        if entry["additional_properties"].is_null() {
            assert!(
                !input_schema.contains_key("additionalProperties"),
                "{name}: additionalProperties must not be emitted"
            );
        }

        let actual_properties = input_schema
            .get("properties")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("{name}: properties must be an object"));

        let mut expected_properties = Map::new();
        let mut expected_required = BTreeSet::new();
        for argument in entry["arguments"]
            .as_array()
            .expect("arguments must be an array")
        {
            let argument_name = argument["name"]
                .as_str()
                .expect("argument name must be a string");
            let argument_schema = &argument["schema"];
            expected_properties.insert(argument_name.to_owned(), argument_schema.clone());
            if argument["required"]
                .as_bool()
                .expect("required must be a boolean")
            {
                expected_required.insert(argument_name.to_owned());
            }

            let actual_schema = actual_properties
                .get(argument_name)
                .unwrap_or_else(|| panic!("{name}: missing argument '{argument_name}'"));
            assert_eq!(
                actual_schema.get("type"),
                argument_schema.get("type"),
                "{name}.{argument_name}: argument type mismatch"
            );
            assert_eq!(
                actual_schema.get("default"),
                argument_schema.get("default"),
                "{name}.{argument_name}: default mismatch"
            );
            assert_eq!(
                actual_schema, argument_schema,
                "{name}.{argument_name}: argument schema mismatch"
            );
        }

        assert_eq!(
            actual_properties.keys().cloned().collect::<BTreeSet<_>>(),
            expected_properties.keys().cloned().collect::<BTreeSet<_>>(),
            "{name}: argument name set mismatch"
        );
        assert_eq!(
            actual_properties, &expected_properties,
            "{name}: argument schemas mismatch"
        );

        let actual_required: Vec<String> = input_schema
            .get("required")
            .map(|required| {
                required
                    .as_array()
                    .expect("required must be an array")
                    .iter()
                    .map(|value| {
                        value
                            .as_str()
                            .expect("required entries must be strings")
                            .to_owned()
                    })
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(
            actual_required.len(),
            actual_required.iter().collect::<BTreeSet<_>>().len(),
            "{name}: required list must not repeat names"
        );
        assert_eq!(
            actual_required.into_iter().collect::<BTreeSet<_>>(),
            expected_required,
            "{name}: required flag mismatch"
        );
    }
}

#[test]
fn registry_names_equal_the_schema_names() {
    let schema_names: BTreeSet<String> = schema::all()
        .iter()
        .map(|tool| tool.name.to_string())
        .collect();

    let registry = tools::registry();
    assert_eq!(
        registry.len(),
        62,
        "registry must provide exactly 62 handlers"
    );
    let registry_names: BTreeSet<String> = registry
        .iter()
        .map(|definition| definition.name.to_owned())
        .collect();
    assert_eq!(
        registry_names.len(),
        62,
        "registry handler names must be unique"
    );
    assert_eq!(
        registry_names, schema_names,
        "registry handlers must equal the schema names"
    );
}

#[test]
fn every_instance_tool_declares_the_instance_selector() {
    let expected = json!({
        "type": "integer",
        "description": "TRACE32 Remote API port of the target instance (defaults to the configured port)."
    });
    for tool in schema::all() {
        let name = tool.name.to_string();
        let properties = tool
            .input_schema
            .get("properties")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("{name}: properties must be an object"));
        if name == "manage_instances" {
            assert!(
                !properties.contains_key("instance"),
                "manage_instances must use 'port' instead of 'instance'"
            );
        } else {
            assert_eq!(
                properties.get("instance"),
                Some(&expected),
                "{name}: instance selector mismatch"
            );
        }
    }
}

#[test]
fn manage_instances_declares_its_frozen_parameters() {
    let tools = schema_tools_by_name();
    let tool = tools
        .get("manage_instances")
        .expect("manage_instances must be declared");
    let input_schema = &*tool.input_schema;
    assert_eq!(
        input_schema.get("properties"),
        Some(&json!({
            "action": {"type": "string", "enum": ["list", "connect", "disconnect"]},
            "port": {
                "type": "integer",
                "description": "Instance port for connect/disconnect (defaults to the configured port)."
            }
        }))
    );
    assert_eq!(
        input_schema.get("required"),
        Some(&json!(["action"])),
        "action is the only required argument"
    );
}

// ---------------------------------------------------------------------------
// MCP resources
// ---------------------------------------------------------------------------

async fn connect_server(server: T32Server) -> RunningService<RoleClient, ClientConfig> {
    let (server_transport, client_transport) = tokio::io::duplex(4096);
    tokio::spawn(async move {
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
async fn list_resources_advertises_docs_and_hints() {
    let dir = TempDir::new("resources");
    let pdf_dir = dir.path().join("pdf");
    fs::create_dir_all(&pdf_dir).expect("create pdf dir");
    fs::write(pdf_dir.join("fake.pdf"), b"%PDF-1.4 fake").expect("write fake pdf");
    let hints = dir.path().join("hints.md");
    fs::write(&hints, b"Break at main first.").expect("write hints");

    let mut config = test_config(dir.path());
    config.hints = Some(hints);
    let client = connect_server(T32Server::new(config)).await;

    let result = client.list_resources(None).await.expect("list resources");
    let uris: Vec<&str> = result
        .resources
        .iter()
        .map(|resource| resource.uri.as_str())
        .collect();
    assert_eq!(
        uris,
        vec!["trace32://docs/fake.pdf", "trace32://hints"],
        "both frozen resource URIs must be advertised"
    );

    client.cancel().await.expect("cancel client");
}

// ---------------------------------------------------------------------------
// Fixed connect/disconnect texts
// ---------------------------------------------------------------------------

/// Complete the TCP handshake and hold the session until the client closes
/// it. The frame layout is the Remote API's documented client/server info
/// exchange; the test only needs a peer that negotiates successfully.
async fn handshake_server() -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("local addr").port();
    let handle = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");

        let mut header = [0u8; 8];
        stream.read_exact(&mut header).await.expect("read header");
        let length = u32::from_le_bytes(header[0..4].try_into().expect("length")) as usize;
        let message_type = u32::from_le_bytes(header[4..8].try_into().expect("type"));
        assert_eq!(message_type, 0x0001, "client-info frame type");

        let mut body = vec![0u8; length];
        stream.read_exact(&mut body).await.expect("read body");
        let padding = ((8 + length + 7) & !7) - 8 - length;
        if padding > 0 {
            let mut pad = vec![0u8; padding];
            stream.read_exact(&mut pad).await.expect("read padding");
        }
        assert_eq!(body.len(), 32, "client-info payload is 32 bytes");

        let mut info = Vec::new();
        info.extend_from_slice(&0x0100_0000u32.to_le_bytes());
        info.extend_from_slice(&0x0001u16.to_le_bytes());
        info.extend_from_slice(&0u16.to_le_bytes());
        info.extend_from_slice(&0x0100_0000u32.to_le_bytes());
        let wire_len = (8 + info.len() + 7) & !7;
        let mut frame = Vec::with_capacity(wire_len);
        frame.extend_from_slice(&(info.len() as u32).to_le_bytes());
        frame.extend_from_slice(&0x0002u32.to_le_bytes());
        frame.extend_from_slice(&info);
        frame.resize(wire_len, 0);
        stream.write_all(&frame).await.expect("write server info");

        // RclClient::connect sends T32_Attach(T32_DEV_ICE) right after the
        // handshake (protocol-spec §1.1 step 4); answer it so the session
        // comes up, then hold the session until the client closes.
        let mut header = [0u8; 8];
        stream
            .read_exact(&mut header)
            .await
            .expect("read attach header");
        let length = u32::from_le_bytes(header[0..4].try_into().expect("length")) as usize;
        assert_eq!(
            u32::from_le_bytes(header[4..8].try_into().expect("type")),
            0x0010,
            "attach request frame type"
        );
        let mut body = vec![0u8; length];
        stream
            .read_exact(&mut body)
            .await
            .expect("read attach body");
        let padding = ((8 + length + 7) & !7) - 8 - length;
        if padding > 0 {
            let mut pad = vec![0u8; padding];
            stream
                .read_exact(&mut pad)
                .await
                .expect("read attach padding");
        }
        assert_eq!(
            body,
            vec![0x02, 0x71, 0x01, 0x01],
            "T32_Attach(T32_DEV_ICE) request"
        );
        let mut response = Vec::new();
        response.extend_from_slice(&2u32.to_le_bytes());
        response.extend_from_slice(&0x0011u32.to_le_bytes());
        response.extend_from_slice(&[0x00, 0x01]); // status 0, id 1
        response.resize(16, 0); // align8(8 + 2) = 16
        stream.write_all(&response).await.expect("write attach ok");

        // Hold the session until the client closes the socket.
        let mut buffer = [0u8; 64];
        loop {
            match stream.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
    });
    (port, handle)
}

#[tokio::test]
async fn connect_and_disconnect_return_the_frozen_texts() {
    let dir = TempDir::new("connect-text");
    let (port, server) = handshake_server().await;
    let context = context_without_client(dir.path());

    let output = call(
        "connect",
        &context,
        json!({"node": "127.0.0.1", "port": port, "timeout": 2.0}),
    )
    .await
    .expect("connect must succeed against the handshake peer");
    assert_eq!(text_of(output), CONNECTED);

    let output = call("disconnect", &context, json!({}))
        .await
        .expect("disconnect must succeed");
    assert_eq!(text_of(output), DISCONNECTED);

    server.await.expect("mock server must finish");
}

#[tokio::test]
async fn disconnect_without_a_session_returns_the_frozen_text() {
    let dir = TempDir::new("disconnect-text");
    let output = call("disconnect", &context_without_client(dir.path()), json!({}))
        .await
        .expect("disconnect must succeed without a session");
    assert_eq!(text_of(output), NO_ACTIVE_CONNECTION);
}

// ---------------------------------------------------------------------------
// Not-connected matrix
// ---------------------------------------------------------------------------

#[tokio::test]
async fn every_session_bound_tool_reports_the_frozen_not_connected_error() {
    let dir = TempDir::new("not-connected");

    let mut checked = BTreeSet::new();
    for definition in tools::registry() {
        // `manage_instances` manages sessions through the registry and works
        // without a session; `connect`/`disconnect` are covered separately.
        if matches!(
            definition.name,
            "connect" | "disconnect" | "manage_instances"
        ) {
            continue;
        }

        // An empty client slot must win over argument validation: every
        // session-bound handler reports the same frozen envelope.
        let result = call(
            definition.name,
            &context_without_client(dir.path()),
            json!({}),
        )
        .await;
        let error = match result {
            Ok(_) => panic!("{} must fail when no session is open", definition.name),
            Err(error) => error,
        };
        let payload = ToolErrorPayload::from_error(&error);
        let value = serde_json::to_value(&payload).expect("error payload must serialize");

        assert_eq!(
            value.get("error").and_then(Value::as_str),
            Some("RuntimeError"),
            "{}: {value}",
            definition.name
        );
        assert_eq!(
            value.get("message").and_then(Value::as_str),
            Some(NOT_CONNECTED_MESSAGE),
            "{}: {value}",
            definition.name
        );
        assert_eq!(
            value.get("suggestion").and_then(Value::as_str),
            Some(NOT_CONNECTED_SUGGESTION),
            "{}: {value}",
            definition.name
        );
        let keys: BTreeSet<&str> = value
            .as_object()
            .expect("error payload must be an object")
            .keys()
            .map(String::as_str)
            .collect();
        assert!(
            keys.is_subset(&BTreeSet::from(["error", "message", "suggestion"])),
            "{}: unexpected payload keys in {value}",
            definition.name
        );

        checked.insert(definition.name.to_owned());
    }

    let expected: BTreeSet<String> = schema::all()
        .iter()
        .map(|tool| tool.name.to_string())
        .filter(|name| !matches!(name.as_str(), "connect" | "disconnect" | "manage_instances"))
        .collect();
    assert_eq!(
        checked, expected,
        "every tool except connect/disconnect/manage_instances must be covered"
    );
    assert_eq!(checked.len(), 59, "59 session-bound tools must be checked");
}
