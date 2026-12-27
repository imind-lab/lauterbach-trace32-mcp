// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the `run_skill_script` tool.
//!
//! Each test builds a real skill tree under a self-cleaning temporary root and
//! drives the handler through the registry against a scripted loopback RCL
//! server (the `tools_practice.rs` harness). The wire assertions pin the exact
//! `DO` text: skill scripts always travel as one quoted path argument, with
//! validated `script_args` appended, and a `strict` denial never reaches the
//! debugger (no sentinel, no `DO`).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use lauterbach_trace32_mcp::config::{Config, Protocol};
use lauterbach_trace32_mcp::error::{Error, ToolErrorPayload};
use lauterbach_trace32_mcp::rcl::RclClient;
use lauterbach_trace32_mcp::skills::t32_path_text;
use lauterbach_trace32_mcp::tools::instance::ClientSlot;
use lauterbach_trace32_mcp::tools::policy::ExecutionPolicy;
use lauterbach_trace32_mcp::tools::{self, ToolContext, ToolOutput};
use lauterbach_trace32_mcp::wire::{Frame, FrameBody};

const CLIENT_TCP_VERSION: u32 = 0x0100_0000;
const CLIENT_RCL_VERSION: u32 = 0x0100_0000;
const INTF_RCL: u16 = 0x0001;

/// The frozen `strict` rejection message for `demo`/`nohdr` (kept as a
/// literal so the wire contract is also visible in the test source).
const STRICT_MESSAGE: &str = "script 'demo/nohdr' is disabled by the 'strict' execution policy: declare \"strict\": true in its header";

/// The frozen suggestion paired with [`STRICT_MESSAGE`].
const STRICT_SUGGESTION: &str = "The 'strict' execution policy only runs skill scripts whose header declares \"strict\": true. Start the server with --execution-policy unrestricted or add the declaration to the script header.";

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

/// Self-cleaning temporary directory; the project deliberately avoids adding a
/// temp-file dependency for tests.
struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let unique = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "lauterbach-trace32-mcp-skills-{label}-{}-{unique}",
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

/// Create `<root>/<name>/SKILL.md` and return the skill directory.
fn make_skill(root: &Path, name: &str) -> PathBuf {
    let dir = root.join(name);
    fs::create_dir_all(dir.join("scripts")).expect("create skill directory");
    fs::write(dir.join("SKILL.md"), format!("# {name}\n")).expect("write SKILL.md");
    dir
}

/// Write `scripts/<script>.cmm` with `body` and return its canonical path.
fn write_script(skill_dir: &Path, script: &str, body: &str) -> PathBuf {
    let path = skill_dir.join("scripts").join(format!("{script}.cmm"));
    fs::write(&path, body).expect("write skill script");
    path.canonicalize().expect("canonical script path")
}

/// The path text the tool places inside the quoted `DO` argument: the
/// canonical script path with Windows extended-length prefixes stripped
/// (`t32_path_text`), so the wire assertions hold on every platform.
fn do_path_text(path: &Path) -> String {
    t32_path_text(&path.display().to_string())
}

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

async fn tcp_handshake(stream: &mut TcpStream) {
    let (message_type, body) = read_tcp_frame(stream).await;
    assert_eq!(message_type, 0x0001, "client-info frame type");
    assert_eq!(body.len(), 32, "client-info payload is fixed at 32 bytes");
    assert_eq!(&body[0..4], &CLIENT_TCP_VERSION.to_le_bytes());
    assert_eq!(&body[4..6], &INTF_RCL.to_le_bytes());
    assert_eq!(&body[8..12], &CLIENT_RCL_VERSION.to_le_bytes());

    stream.write_all(&server_info_frame()).await.unwrap();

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

fn test_config(skills: Vec<PathBuf>, policy: ExecutionPolicy) -> Config {
    Config {
        host: "localhost".to_owned(),
        port: 20000,
        protocol: Protocol::Tcp,
        timeout: Duration::from_secs(60),
        execution_policy: policy,
        t32_dir: "~/t32".into(),
        hints: None,
        cache_dir: "~/.cache/lauterbach-trace32-mcp".into(),
        skills,
        bind: None,
        token: None,
        allow_origins: Vec::new(),
        instances: Vec::new(),
        verbose: 0,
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

async fn disconnect(context: &ToolContext) -> RclClient {
    context
        .client
        .lock()
        .await
        .take()
        .expect("client must still be connected")
}

fn text_output(output: ToolOutput) -> String {
    match output {
        ToolOutput::Text(text) => text,
        ToolOutput::Json(value) => panic!("expected a text result, got {value}"),
    }
}

/// Extract the command text from a `0x72/0x04` compact request body
/// (`[len][72][04][id][BufferSize:u32][text][NUL]`).
fn request_text(body: &[u8]) -> String {
    let text = &body[8..];
    let end = text
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(text.len());
    String::from_utf8_lossy(&text[..end]).into_owned()
}

/// Extract the sentinel text from a `PRINT "<sentinel>"` request body.
fn printed_sentinel(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(&body[8..]);
    let text = text.trim_end_matches('\0');
    let start = text.find('"').expect("opening quote") + 1;
    let end = text.rfind('"').expect("closing quote");
    text[start..end].to_owned()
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

/// Serve one successful script run and assert every wire text along the way.
///
/// The flow is the `run_practice_script` waiting mode: sentinel `PRINT`, the
/// `DO`, then the message-area drain (sentinel line, then the empty line).
async fn serve_script_run(listener: TcpListener, expected_do: String) {
    let (mut stream, _) = listener.accept().await.unwrap();
    tcp_handshake(&mut stream).await;

    let (_, body) = read_tcp_frame(&mut stream).await;
    let sentinel = printed_sentinel(&body);
    assert!(
        sentinel.starts_with("mcp-script-sentinel-"),
        "expected the sentinel PRINT, got {sentinel:?}"
    );
    stream
        .write_all(&response_frame(1, 0, &function_payload(0, "")))
        .await
        .unwrap();

    let (_, body) = read_tcp_frame(&mut stream).await;
    assert_eq!(request_text(&body), expected_do);
    stream.write_all(&response_frame(2, 0, &[])).await.unwrap();

    for (id, kind, text) in [(3u8, 64u32, sentinel.as_str()), (4, 0, "")] {
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, [2, 0x76, 0x00, id]);
        stream
            .write_all(&response_frame(id, 0, &message_payload(kind, text)))
            .await
            .unwrap();
    }
    stream.shutdown().await.ok();
}

/// Complete the handshake and then assert no request reaches the debugger.
async fn expect_no_request(listener: TcpListener) {
    let (mut stream, _) = listener.accept().await.unwrap();
    tcp_handshake(&mut stream).await;

    if let Ok((message_type, _)) =
        tokio::time::timeout(Duration::from_millis(250), read_tcp_frame(&mut stream)).await
    {
        panic!("a rejected call must not send any request (type {message_type:#06x})");
    }
    stream.shutdown().await.ok();
}

/// The frozen error body for a strict denial of `<skill>/<script>`.
fn assert_strict_denial(error: &Error, report_name: &str) {
    let message = format!(
        "script '{report_name}' is disabled by the 'strict' execution policy: declare \
         \"strict\": true in its header"
    );
    assert_eq!(error.category(), "PolicyError", "error: {error:?}");
    assert_eq!(error.to_string(), message);
    let payload = ToolErrorPayload::from_error(error);
    assert_eq!(payload.error, "PolicyError");
    assert_eq!(payload.message, message);
    assert_eq!(payload.suggestion.as_deref(), Some(STRICT_SUGGESTION));
}

// ---------------------------------------------------------------------------
// Successful runs
// ---------------------------------------------------------------------------

#[tokio::test]
async fn run_skill_script_sends_a_quoted_do_and_reports_the_skill_script_name() {
    let root = TempDir::new("run");
    let skill = make_skill(root.path(), "demo");
    let script = write_script(
        &skill,
        "echo",
        "; {\"interface\": 1, \"strict\": true}\r\nPRINT \"ok\"\r\nENDDO\r\n",
    );
    let expected_do = format!("DO \"{}\"", do_path_text(&script));

    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(serve_script_run(listener, expected_do));
    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config(
            vec![root.path().to_path_buf()],
            ExecutionPolicy::Unrestricted,
        )),
        pdf_program: None,
    };

    let output = call(
        "run_skill_script",
        &context,
        json!({"skill_name": "demo", "script_name": "echo"}),
    )
    .await
    .expect("run_skill_script must succeed");
    assert_eq!(text_output(output), "Script completed: demo/echo");

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn run_skill_script_removes_the_crlf_copy_after_a_successful_run() {
    // An LF-only skill script runs through the shared runner, which DOs a
    // CRLF copy under %TEMP%. The copy must survive until the DO response
    // and the message drain are consumed (T32's DO response can arrive
    // before the script finishes reading the copy), then be removed
    // best-effort: a completed call must not leak temp files.
    let root = TempDir::new("lf-cleanup");
    let skill = make_skill(root.path(), "demo");
    let script = write_script(&skill, "echo", "PRINT \"lf ok\"\nENDDO\n");

    let do_path = Arc::new(std::sync::Mutex::new(None));
    let server_do_path = Arc::clone(&do_path);
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        let sentinel = printed_sentinel(&body);
        assert!(
            sentinel.starts_with("mcp-script-sentinel-"),
            "expected the sentinel PRINT, got {sentinel:?}"
        );
        stream
            .write_all(&response_frame(1, 0, &function_payload(0, "")))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        let text = request_text(&body);
        assert!(
            text.starts_with("DO \"") && text.contains("t32-mcp-script-"),
            "expected the DO to target the quoted CRLF copy, got {text:?}"
        );
        *server_do_path.lock().unwrap() = Some(text);
        stream.write_all(&response_frame(2, 0, &[])).await.unwrap();

        for (id, kind, text) in [(3u8, 64u32, sentinel.as_str()), (4, 0, "")] {
            let (_, body) = read_tcp_frame(&mut stream).await;
            assert_eq!(body, [2, 0x76, 0x00, id]);
            stream
                .write_all(&response_frame(id, 0, &message_payload(kind, text)))
                .await
                .unwrap();
        }
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config(
            vec![root.path().to_path_buf()],
            ExecutionPolicy::Unrestricted,
        )),
        pdf_program: None,
    };

    let output = call(
        "run_skill_script",
        &context,
        json!({"skill_name": "demo", "script_name": "echo"}),
    )
    .await
    .expect("run_skill_script must succeed");
    assert_eq!(text_output(output), "Script completed: demo/echo");

    let text = do_path
        .lock()
        .unwrap()
        .clone()
        .expect("the DO must name the CRLF copy");
    let copied = text
        .strip_prefix("DO \"")
        .and_then(|rest| rest.strip_suffix('"'))
        .expect("the CRLF copy DO argument is quoted");
    let copied_path = PathBuf::from(copied);
    assert_ne!(
        copied_path,
        PathBuf::from(do_path_text(&script)),
        "the copy must not be the original"
    );
    assert!(
        !copied_path.exists(),
        "a successful call removes the CRLF copy it consumed: {copied}"
    );
    assert!(script.exists(), "the original skill script must be kept");

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn run_skill_script_keeps_a_root_with_spaces_as_one_quoted_argument() {
    let root = TempDir::new("spaces");
    let skills_root = root.path().join("skills root");
    fs::create_dir_all(&skills_root).expect("create skills root");
    let skill = make_skill(&skills_root, "demo");
    let script = write_script(
        &skill,
        "echo",
        "; {\"interface\": 1, \"strict\": true}\r\nPRINT \"ok\"\r\nENDDO\r\n",
    );
    assert!(
        script.display().to_string().contains(' '),
        "the test root must contain a space: {}",
        script.display()
    );
    let expected_do = format!("DO \"{}\"", do_path_text(&script));

    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(serve_script_run(listener, expected_do));
    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config(
            vec![skills_root.clone()],
            ExecutionPolicy::Unrestricted,
        )),
        pdf_program: None,
    };

    let output = call(
        "run_skill_script",
        &context,
        json!({"skill_name": "demo", "script_name": "echo"}),
    )
    .await
    .expect("run_skill_script must succeed");
    assert_eq!(text_output(output), "Script completed: demo/echo");

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn run_skill_script_appends_validated_script_args_after_the_quoted_path() {
    let root = TempDir::new("args");
    let skill = make_skill(root.path(), "demo");
    let script = write_script(
        &skill,
        "echo",
        concat!(
            "; {\"interface\": 1, \"strict\": true, \"arguments\": {",
            " \"addr\": {\"type\": \"address\"}, \"n\": {\"type\": \"number\", \"optional\": true}}}",
            "\r\nPRINT \"x\"\r\nENDDO\r\n"
        ),
    );
    // Declaration order: addr, n — not the argument object's key order.
    let expected_do = format!("DO \"{}\" addr=D:0x10 n=7.", do_path_text(&script));

    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(serve_script_run(listener, expected_do));
    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config(
            vec![root.path().to_path_buf()],
            ExecutionPolicy::Unrestricted,
        )),
        pdf_program: None,
    };

    let output = call(
        "run_skill_script",
        &context,
        json!({
            "skill_name": "demo",
            "script_name": "echo",
            "script_args": {"n": "7.", "addr": "D:0x10"},
        }),
    )
    .await
    .expect("validated script args must pass");
    assert_eq!(text_output(output), "Script completed: demo/echo");

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn run_skill_script_unrestricted_runs_a_script_without_a_header() {
    // The strict header gate is a property of the `strict` execution policy
    // only: under unrestricted, a header-less skill script runs unchanged.
    let root = TempDir::new("no-header");
    let skill = make_skill(root.path(), "demo");
    let script = write_script(&skill, "echo", "PRINT \"ok\"\r\nENDDO\r\n");
    let expected_do = format!("DO \"{}\"", do_path_text(&script));

    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(serve_script_run(listener, expected_do));
    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config(
            vec![root.path().to_path_buf()],
            ExecutionPolicy::Unrestricted,
        )),
        pdf_program: None,
    };

    let output = call(
        "run_skill_script",
        &context,
        json!({"skill_name": "demo", "script_name": "echo"}),
    )
    .await
    .expect("unrestricted must not require the strict header");
    assert_eq!(text_output(output), "Script completed: demo/echo");

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

// ---------------------------------------------------------------------------
// Argument and configuration errors
// ---------------------------------------------------------------------------

#[tokio::test]
async fn run_skill_script_reports_not_connected_before_parsing_arguments() {
    let context = ToolContext {
        client: ClientSlot::standalone(20000),
        config: Arc::new(test_config(Vec::new(), ExecutionPolicy::Unrestricted)),
        pdf_program: None,
    };
    match call("run_skill_script", &context, json!({})).await {
        Err(Error::NotConnected) => {
            assert_eq!(Error::NotConnected.category(), "RuntimeError");
        }
        Err(other) => panic!("expected NotConnected, got {other:?}"),
        Ok(_) => panic!("run_skill_script must fail without a connection"),
    }
}

#[tokio::test]
async fn run_skill_script_validates_names_configuration_and_resolution_before_any_request() {
    let root = TempDir::new("resolve");
    make_skill(root.path(), "alpha");
    let demo = make_skill(root.path(), "demo");
    write_script(&demo, "echo", "PRINT \"ok\"\r\nENDDO\r\n");
    let empty_root = TempDir::new("empty-root");

    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(expect_no_request(listener));
    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config(
            vec![root.path().to_path_buf()],
            ExecutionPolicy::Unrestricted,
        )),
        pdf_program: None,
    };

    // Invalid names are rejected before the filesystem is consulted.
    for (skill_name, script_name, expected) in [
        (
            "bad name",
            "echo",
            "skill name must contain only letters, digits, '_' and '-': \"bad name\"",
        ),
        (
            "demo",
            "../x",
            "script name must contain only letters, digits, '_' and '-': \"../x\"",
        ),
    ] {
        match call(
            "run_skill_script",
            &context,
            json!({"skill_name": skill_name, "script_name": script_name}),
        )
        .await
        {
            Err(Error::InvalidArgument(message)) => assert_eq!(message, expected),
            Err(other) => panic!("{skill_name}/{script_name}: unexpected {other:?}"),
            Ok(_) => panic!("{skill_name}/{script_name} must be rejected"),
        }
    }

    // An unknown skill names every discovered skill.
    match call(
        "run_skill_script",
        &context,
        json!({"skill_name": "nope", "script_name": "echo"}),
    )
    .await
    {
        Err(Error::InvalidArgument(message)) => assert_eq!(
            message,
            "unknown skill 'nope' (configured skills: alpha, demo)"
        ),
        Err(other) => panic!("unexpected {other:?}"),
        Ok(_) => panic!("an unknown skill must be rejected"),
    }

    // An unknown script keeps the catalog's message and availability list.
    match call(
        "run_skill_script",
        &context,
        json!({"skill_name": "demo", "script_name": "missing"}),
    )
    .await
    {
        Err(Error::InvalidArgument(message)) => assert_eq!(
            message,
            "skill 'demo' has no script 'missing' (available: echo)"
        ),
        Err(other) => panic!("unexpected {other:?}"),
        Ok(_) => panic!("an unknown script must be rejected"),
    }

    // A configured root with no discovered skill lists an empty catalog.
    let empty_context = ToolContext {
        client: context.client.clone(),
        config: Arc::new(test_config(
            vec![empty_root.path().to_path_buf()],
            ExecutionPolicy::Unrestricted,
        )),
        pdf_program: None,
    };
    match call(
        "run_skill_script",
        &empty_context,
        json!({"skill_name": "demo", "script_name": "echo"}),
    )
    .await
    {
        Err(Error::InvalidArgument(message)) => {
            assert_eq!(message, "unknown skill 'demo' (configured skills: none)");
        }
        Err(other) => panic!("unexpected {other:?}"),
        Ok(_) => panic!("an unknown skill must be rejected"),
    }

    // No configured root at all has its own frozen message.
    let rootless_context = ToolContext {
        client: context.client.clone(),
        config: Arc::new(test_config(Vec::new(), ExecutionPolicy::Unrestricted)),
        pdf_program: None,
    };
    match call(
        "run_skill_script",
        &rootless_context,
        json!({"skill_name": "demo", "script_name": "echo"}),
    )
    .await
    {
        Err(Error::InvalidArgument(message)) => assert_eq!(
            message,
            "no skills are configured (pass --skills <dir> or set T32_SKILLS)"
        ),
        Err(other) => panic!("unexpected {other:?}"),
        Ok(_) => panic!("a missing skills configuration must be rejected"),
    }

    // Let the mock's silent window elapse before closing the session, so the
    // "no request" probe reads its timeout instead of the client's EOF.
    server.await.unwrap();
    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
}

// ---------------------------------------------------------------------------
// strict execution policy gate
// ---------------------------------------------------------------------------

#[tokio::test]
async fn run_skill_script_strict_policy_denies_undeclared_scripts_without_any_request() {
    let root = TempDir::new("strict-deny");
    let skill = make_skill(root.path(), "demo");
    write_script(&skill, "nohdr", "PRINT \"ok\"\r\nENDDO\r\n");
    write_script(
        &skill,
        "loose",
        "; {\"interface\": 1, \"strict\": false}\r\nPRINT \"ok\"\r\nENDDO\r\n",
    );
    write_script(
        &skill,
        "badjson",
        "; {\"interface\": 1,\r\nPRINT \"ok\"\r\nENDDO\r\n",
    );

    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(expect_no_request(listener));
    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config(
            vec![root.path().to_path_buf()],
            ExecutionPolicy::Strict,
        )),
        pdf_program: None,
    };

    // A missing header and an explicit `"strict": false` are both denials.
    for script in ["nohdr", "loose"] {
        match call(
            "run_skill_script",
            &context,
            json!({"skill_name": "demo", "script_name": script}),
        )
        .await
        {
            Err(error) => {
                assert_strict_denial(&error, &format!("demo/{script}"));
                if script == "nohdr" {
                    // Pin the frozen literal visible at the top of the file.
                    assert_eq!(error.to_string(), STRICT_MESSAGE);
                }
            }
            Ok(_) => panic!("{script} must be denied under the strict policy"),
        }
    }

    // A malformed header keeps the parse error (`ValueError`) instead.
    match call(
        "run_skill_script",
        &context,
        json!({"skill_name": "demo", "script_name": "badjson"}),
    )
    .await
    {
        Err(Error::InvalidArgument(message)) => assert!(
            message.starts_with("script header is not valid JSON: "),
            "unexpected message: {message}"
        ),
        Err(other) => panic!("expected InvalidArgument, got {other:?}"),
        Ok(_) => panic!("a malformed header must be rejected"),
    }

    // Let the mock's silent window elapse before closing the session, so the
    // "no request" probe reads its timeout instead of the client's EOF.
    server.await.unwrap();
    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
}

#[tokio::test]
async fn run_skill_script_strict_policy_runs_a_declared_strict_script() {
    let root = TempDir::new("strict-run");
    let skill = make_skill(root.path(), "demo");
    let script = write_script(
        &skill,
        "strict",
        "; {\"interface\": 1, \"strict\": true}\r\nPRINT \"ok\"\r\nENDDO\r\n",
    );
    let expected_do = format!("DO \"{}\"", do_path_text(&script));

    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(serve_script_run(listener, expected_do));
    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config(
            vec![root.path().to_path_buf()],
            ExecutionPolicy::Strict,
        )),
        pdf_program: None,
    };

    let output = call(
        "run_skill_script",
        &context,
        json!({"skill_name": "demo", "script_name": "strict"}),
    )
    .await
    .expect("a declared strict script must run");
    assert_eq!(text_output(output), "Script completed: demo/strict");

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}
