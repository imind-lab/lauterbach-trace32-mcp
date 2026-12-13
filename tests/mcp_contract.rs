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
        execution_policy: lauterbach_trace32_mcp::tools::policy::ExecutionPolicy::Unrestricted,
        t32_dir: t32_dir.clone(),
        hints,
        cache_dir: t32_dir.join("cache"),
        skills: Vec::new(),
        bind: None,
        token: None,
        allow_origins: Vec::new(),
        instances: Vec::new(),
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
        61,
        "server must expose exactly 61 tools"
    );

    let names: Vec<&str> = result.tools.iter().map(|tool| tool.name.as_ref()).collect();
    for expected in ["connect", "get_context", "list_trace32_docs"] {
        assert!(names.contains(&expected), "missing tool {expected}");
    }

    for tool in &result.tools {
        let annotations = tool
            .annotations
            .as_ref()
            .unwrap_or_else(|| panic!("{}: annotations missing from tools/list", tool.name));
        let read_only = lauterbach_trace32_mcp::tools::policy::class_of(tool.name.as_ref())
            == lauterbach_trace32_mcp::tools::policy::PolicyClass::Read;
        assert_eq!(annotations.read_only_hint, Some(read_only), "{}", tool.name);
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
    assert_eq!(result.structured_content, None);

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
    for state in ["down", "bootstall", "stopped", "running"] {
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
    use lauterbach_trace32_mcp::tools::policy::ExecutionPolicy;

    let base = instructions(None, ExecutionPolicy::Unrestricted, false);
    assert!(!base.is_empty());

    let with_hints = instructions(
        Some("Project hint: break at main."),
        ExecutionPolicy::Unrestricted,
        false,
    );
    assert_eq!(
        with_hints,
        format!("{base}\n\nProject hint: break at main.")
    );

    // Empty hints are ignored rather than producing a dangling separator.
    assert_eq!(
        instructions(Some(""), ExecutionPolicy::Unrestricted, false),
        base
    );
}

/// The Skills section frozen by the task brief.
const SKILLS_SECTION: &str = "Skills
- This server exposes skill scripts through the resources under
  trace32://skills. Read trace32://skills for the catalog, then run a script
  with `run_skill_script` (skill_name, script_name); it accepts the same
  optional `script_args` and `timeout` arguments as `run_practice_script`.";

/// The `readonly` policy section frozen by the task brief. Tests copy the
/// text independently instead of reusing the private implementation constant.
const READONLY_POLICY: &str = "\
Execution policy
- This server runs with the 'readonly' execution policy: tools/list returns
  only read-only tools. Control, write, and PRACTICE tools are unavailable,
  and calling one fails with a PolicyError result. Do not attempt `go`,
  stepping, resets, memory or register writes, breakpoint changes, or
  PRACTICE/script execution.
- Inspect the target with the read-only tools that remain available, such as
  `get_state`, `get_system_info`, `get_context`, `read_memory`, `backtrace`,
  and `disassemble`. If a task needs to change the target, explain that the
  server must be restarted with a less restrictive --execution-policy.
- The policy is fixed at server startup (--execution-policy /
  T32_EXECUTION_POLICY).";

/// The `strict` policy section frozen by the task brief.
const STRICT_POLICY: &str = "\
Execution policy
- This server runs with the 'strict' execution policy: tools/list returns
  only the passive whitelist, and calling any other tool fails with a
  PolicyError result. The available tools are connect, disconnect, ping,
  get_state, get_message, get_system_info, get_trace_state, read_trace,
  get_window_content, get_practice_state, list_trace32_docs,
  search_trace32_docs, address_translate, list_per_files, per_read_register,
  and run_skill_script.
- `get_system_info` rejects `include_registers` under this policy: there is no
  register snapshot tool.
- `run_skill_script` only runs skill scripts whose header declares
  `\"strict\": true`; any other skill script call fails with a PolicyError.
- The policy is fixed at server startup (--execution-policy /
  T32_EXECUTION_POLICY).";

#[test]
fn instructions_append_the_skills_section_only_when_configured() {
    use lauterbach_trace32_mcp::mcp::instructions;
    use lauterbach_trace32_mcp::tools::policy::ExecutionPolicy;

    let base = instructions(None, ExecutionPolicy::Unrestricted, false);
    assert!(!base.contains("Skills"));

    let with_skills = instructions(None, ExecutionPolicy::Unrestricted, true);
    assert_eq!(with_skills, format!("{base}\n\n{SKILLS_SECTION}"));
    assert!(with_skills.ends_with(SKILLS_SECTION));
}

#[test]
fn instructions_order_is_base_policy_skills_then_hints() {
    use lauterbach_trace32_mcp::mcp::instructions;
    use lauterbach_trace32_mcp::tools::policy::ExecutionPolicy;

    let base = instructions(None, ExecutionPolicy::Unrestricted, false);
    let text = instructions(Some("hint text"), ExecutionPolicy::Strict, true);
    assert!(text.starts_with(&base));

    let policy_at = text.find("Execution policy").expect("policy section");
    let skills_at = text.find(SKILLS_SECTION).expect("skills section");
    let hint_at = text.find("hint text").expect("hint text");
    assert!(policy_at < skills_at, "policy must precede Skills");
    assert!(skills_at < hint_at, "Skills must precede hints");
    assert!(text.ends_with("\n\nhint text"));
}

#[test]
fn instructions_name_a_non_default_execution_policy() {
    use lauterbach_trace32_mcp::mcp::instructions;
    use lauterbach_trace32_mcp::tools::policy::ExecutionPolicy;

    // The default policy keeps the baseline text byte-for-byte stable.
    let base = instructions(None, ExecutionPolicy::Unrestricted, false);
    assert!(!base.contains("Execution policy"));

    for policy in [ExecutionPolicy::Readonly, ExecutionPolicy::Strict] {
        let text = instructions(None, policy, false);
        assert!(
            text.contains(&format!(
                "runs with the '{}' execution policy",
                policy.name()
            )),
            "policy section missing for {}: {text}",
            policy.name()
        );
        assert!(text.contains("PolicyError"));
        assert!(text.contains("--execution-policy"));
        // The baseline guidance is still present after the policy section.
        assert!(text.contains("TRACE32"));
    }

    // Hints still come last, verbatim.
    let with_hints = instructions(Some("hint text"), ExecutionPolicy::Strict, false);
    assert!(with_hints.ends_with("\n\nhint text"));
}

#[test]
fn readonly_instructions_append_the_frozen_policy_section() {
    use lauterbach_trace32_mcp::mcp::instructions;
    use lauterbach_trace32_mcp::tools::policy::ExecutionPolicy;

    let base = instructions(None, ExecutionPolicy::Unrestricted, false);
    assert_eq!(
        instructions(None, ExecutionPolicy::Readonly, false),
        format!("{base}\n\n{READONLY_POLICY}")
    );
}

#[test]
fn strict_instructions_append_the_frozen_policy_section() {
    use lauterbach_trace32_mcp::mcp::instructions;
    use lauterbach_trace32_mcp::tools::policy::ExecutionPolicy;

    let base = instructions(None, ExecutionPolicy::Unrestricted, false);
    assert_eq!(
        instructions(None, ExecutionPolicy::Strict, false),
        format!("{base}\n\n{STRICT_POLICY}")
    );
}

#[test]
fn policy_sections_precede_skills_and_hints() {
    use lauterbach_trace32_mcp::mcp::instructions;
    use lauterbach_trace32_mcp::tools::policy::ExecutionPolicy;

    let base = instructions(None, ExecutionPolicy::Unrestricted, false);
    assert_eq!(
        instructions(None, ExecutionPolicy::Strict, true),
        format!("{base}\n\n{STRICT_POLICY}\n\n{SKILLS_SECTION}")
    );
    assert!(
        instructions(Some("hint"), ExecutionPolicy::Readonly, false)
            .ends_with(&format!("\n\n{READONLY_POLICY}\n\nhint"))
    );
    assert!(
        instructions(None, ExecutionPolicy::Unrestricted, false)
            .find("Execution policy")
            .is_none()
    );
}

#[test]
fn strict_section_names_every_whitelisted_tool() {
    use lauterbach_trace32_mcp::tools::policy::{ExecutionPolicy, STRICT_WHITELIST, tool_allowed};

    let tokens: Vec<&str> = STRICT_POLICY
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .collect();
    for name in STRICT_WHITELIST {
        assert!(
            tokens.contains(name),
            "strict instructions must list '{name}'"
        );
        assert!(tool_allowed(ExecutionPolicy::Strict, name));
    }
    assert!(!tokens.contains(&"read_memory"));
}

#[tokio::test]
async fn readonly_policy_filters_tools_list_and_dispatch() {
    use lauterbach_trace32_mcp::tools::policy::ExecutionPolicy;

    let dir = TempDir::new("policy-readonly");
    let mut config = test_config(dir.path().to_path_buf(), None);
    config.execution_policy = ExecutionPolicy::Readonly;
    let client = connect(config).await;

    let result = client.list_tools(None).await.expect("list tools");
    let names: Vec<&str> = result.tools.iter().map(|tool| tool.name.as_ref()).collect();
    // 34 Read-class tools out of the full 61.
    assert_eq!(names.len(), 34, "names: {names:?}");
    for allowed in ["read_memory", "get_state", "connect"] {
        assert!(names.contains(&allowed), "missing read tool {allowed}");
    }
    for denied in [
        "go",
        "write_memory",
        "set_breakpoint",
        "run_practice_script",
    ] {
        assert!(!names.contains(&denied), "denied tool listed: {denied}");
    }
    assert!(
        result.tools.iter().all(|tool| tool.annotations.is_some()),
        "policy filtering must not drop annotations"
    );

    // Dispatch is gated before the handler runs: the target is not
    // connected, yet the rejection is a PolicyError, not a RuntimeError.
    let request = CallToolRequestParams::new("go");
    let result = client.call_tool(request).await.expect("call tool");
    assert_eq!(result.is_error, Some(true));
    let payload: Value = serde_json::from_str(text_of(&result)).expect("error payload");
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
    let suggestion = payload
        .get("suggestion")
        .and_then(Value::as_str)
        .expect("policy suggestion");
    assert!(
        suggestion.contains("--execution-policy unrestricted"),
        "{suggestion}"
    );

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn strict_policy_advertises_only_the_whitelist() {
    use lauterbach_trace32_mcp::tools::policy::ExecutionPolicy;

    let dir = TempDir::new("policy-strict");
    let mut config = test_config(dir.path().to_path_buf(), None);
    config.execution_policy = ExecutionPolicy::Strict;
    let client = connect(config).await;

    let result = client.list_tools(None).await.expect("list tools");
    let names: Vec<&str> = result.tools.iter().map(|tool| tool.name.as_ref()).collect();
    assert_eq!(names.len(), 16, "names: {names:?}");
    assert!(names.contains(&"get_state"));
    assert!(names.contains(&"get_trace_state"));
    // Read-class tools outside the whitelist are denied too.
    assert!(!names.contains(&"read_memory"));
    assert!(!names.contains(&"get_context"));

    // A whitelisted tool reaches its handler (NotConnected without a
    // session); a non-whitelisted one is stopped at the gate.
    let allowed = client
        .call_tool(CallToolRequestParams::new("get_state"))
        .await
        .expect("call tool");
    let payload: Value = serde_json::from_str(text_of(&allowed)).expect("error payload");
    assert_eq!(
        payload.get("error").and_then(Value::as_str),
        Some("RuntimeError"),
        "payload: {payload}"
    );

    let denied = client
        .call_tool(CallToolRequestParams::new("read_memory"))
        .await
        .expect("call tool");
    let payload: Value = serde_json::from_str(text_of(&denied)).expect("error payload");
    assert_eq!(
        payload.get("error").and_then(Value::as_str),
        Some("PolicyError"),
        "payload: {payload}"
    );

    client.cancel().await.expect("cancel client");
}

#[test]
fn json_tool_results_add_structured_content_only_for_objects() {
    use lauterbach_trace32_mcp::mcp::server::json_tool_result;
    use serde_json::json;

    let object = json!({"state": 2, "state_name": "stopped"});
    let result = json_tool_result(object.clone()).expect("object results cannot fail to serialize");
    assert_eq!(result.structured_content, Some(object.clone()));
    assert_eq!(text_of(&result), object.to_string());
    assert_eq!(
        text_of(&result),
        serde_json::to_string(&object).expect("previous path serialization")
    );
    assert_eq!(result.is_error, Some(false));

    let array = json!([1, 2, 3]);
    let result = json_tool_result(array).expect("array results cannot fail to serialize");
    assert_eq!(result.structured_content, None);
    assert_eq!(text_of(&result), "[1,2,3]");
}
