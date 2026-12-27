// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the PRACTICE and macro tools.
//!
//! Pure helpers pin the frozen timeout conversion, the `Register(NAME)`
//! recognition rule, the quote escaping, and the two AArch64 fallback notes.
//! Loopback tests drive the real handlers through a mock RCL server and assert
//! the exact PRACTICE text each one sends, the frozen success text, the
//! `PracticeError` family, and the AArch64 `FP`/SPR fallbacks.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use lauterbach_trace32_mcp::config::{Config, Protocol};
use lauterbach_trace32_mcp::error::{ApiFamily, Error};
use lauterbach_trace32_mcp::rcl::RclClient;
use lauterbach_trace32_mcp::tools::instance::ClientSlot;
use lauterbach_trace32_mcp::tools::practice::{
    MAX_SCRIPT_BYTES, MAX_TOOL_TIMEOUT, ScriptMessageScan, alias_note, escape_quotes, has_bare_lf,
    is_error_typed, is_unsubstituted_macro_line, is_valid_macro_name, macro_line_value,
    macro_reader_script, practice_script_timeout, register_name, scan_script_message,
    spr_fallback_note, to_crlf,
};
use lauterbach_trace32_mcp::tools::{self, ToolContext, ToolOutput};
use lauterbach_trace32_mcp::wire::{Frame, FrameBody};

// ---------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------

#[test]
fn practice_script_timeout_accepts_json_numbers_and_numeric_strings() {
    // Absent and non-numeric values fall back to the bounded default: a
    // never-ending script must not hold the shared client mutex forever.
    use lauterbach_trace32_mcp::tools::practice::DEFAULT_SCRIPT_TIMEOUT;
    assert_eq!(practice_script_timeout(None), Some(DEFAULT_SCRIPT_TIMEOUT));
    assert_eq!(
        practice_script_timeout(Some(&json!(null))),
        Some(DEFAULT_SCRIPT_TIMEOUT)
    );
    assert_eq!(
        practice_script_timeout(Some(&json!("abc"))),
        Some(DEFAULT_SCRIPT_TIMEOUT)
    );
    assert_eq!(
        practice_script_timeout(Some(&json!(" "))),
        Some(DEFAULT_SCRIPT_TIMEOUT)
    );
    assert_eq!(
        practice_script_timeout(Some(&json!(true))),
        Some(DEFAULT_SCRIPT_TIMEOUT)
    );
    assert_eq!(
        practice_script_timeout(Some(&json!([1]))),
        Some(DEFAULT_SCRIPT_TIMEOUT)
    );
    assert_eq!(
        practice_script_timeout(Some(&json!({"seconds": 1}))),
        Some(DEFAULT_SCRIPT_TIMEOUT)
    );

    // Numeric strings are trimmed and parsed like JSON numbers.
    assert_eq!(
        practice_script_timeout(Some(&json!("5"))),
        Some(Duration::from_secs(5))
    );
    assert_eq!(
        practice_script_timeout(Some(&json!(" 2.5 "))),
        Some(Duration::from_secs_f64(2.5))
    );
    assert_eq!(
        practice_script_timeout(Some(&json!("0"))),
        Some(Duration::ZERO)
    );

    assert_eq!(
        practice_script_timeout(Some(&json!(1.5))),
        Some(Duration::from_secs_f64(1.5))
    );
    assert_eq!(
        practice_script_timeout(Some(&json!(0))),
        Some(Duration::ZERO)
    );
    assert_eq!(
        practice_script_timeout(Some(&json!(-0.5))),
        Some(Duration::ZERO)
    );
    // Values beyond `Duration`'s range clamp to the hard tool-call bound
    // instead of panicking (or holding the client mutex for ~100 years).
    assert_eq!(
        practice_script_timeout(Some(&json!(1e300))),
        Some(MAX_TOOL_TIMEOUT)
    );
    assert_eq!(
        practice_script_timeout(Some(&json!("inf"))),
        Some(MAX_TOOL_TIMEOUT)
    );
}

#[test]
fn escape_quotes_doubles_every_double_quote() {
    assert_eq!(escape_quotes("hello"), "hello");
    assert_eq!(escape_quotes("a\"b"), "a\"\"b");
    assert_eq!(escape_quotes("\"\""), "\"\"\"\"");
    assert_eq!(escape_quotes(""), "");
}

#[test]
fn is_valid_macro_name_accepts_letters_digits_underscore_only() {
    // The macro name is embedded verbatim into a generated PRACTICE script;
    // anything beyond letters, digits, and underscore could inject script
    // source and must be rejected before any I/O happens.
    assert!(is_valid_macro_name("g_cnt"));
    assert!(is_valid_macro_name("myMacro"));
    assert!(is_valid_macro_name("A1"));
    assert!(is_valid_macro_name("_"));
    assert!(!is_valid_macro_name(""));
    assert!(!is_valid_macro_name("a b"));
    assert!(!is_valid_macro_name("a\"b"));
    assert!(!is_valid_macro_name("a\nb"));
    assert!(!is_valid_macro_name("a&b"));
    assert!(!is_valid_macro_name("a.b"));
    assert!(!is_valid_macro_name("a/b"));
    assert!(!is_valid_macro_name("名字"));
}

#[test]
fn macro_reader_script_prints_the_prefix_with_crlf_line_endings() {
    // Live-verified against R.2023.02: macro references are substituted only
    // inside DO scripts (never on the single-line command channel), and T32
    // aborts LF-only script files, so the reader must be CRLF and must
    // reference the macro inside the quoted PRINT argument.
    assert_eq!(
        macro_reader_script("g_cnt"),
        "PRINT \"mcp-macro=&g_cnt\"\r\nENDDO\r\n"
    );
}

#[test]
fn macro_line_value_extracts_the_text_after_the_prefix() {
    assert_eq!(
        macro_line_value("mcp-macro=hello"),
        Some("hello".to_owned())
    );
    assert_eq!(macro_line_value("  mcp-macro=v  "), Some("v".to_owned()));
    assert_eq!(macro_line_value("mcp-macro="), Some(String::new()));
    assert_eq!(macro_line_value("hello"), None);
    assert_eq!(macro_line_value(""), None);
}

#[test]
fn is_unsubstituted_macro_line_detects_a_missing_macro() {
    // Live-verified on R.2023.02: referencing an undefined macro inside a
    // quoted PRINT argument does not error — the `&name` text is printed
    // literally. The reader line `mcp-macro=&<name>` therefore means "no
    // such macro" and must be an error, not the macro's value.
    assert!(is_unsubstituted_macro_line("mcp-macro=&nope", "nope"));
    assert!(!is_unsubstituted_macro_line("mcp-macro=hello", "nope"));
    assert!(!is_unsubstituted_macro_line("mcp-macro=&other", "nope"));
    assert!(!is_unsubstituted_macro_line("hello", "nope"));
}

#[test]
fn has_bare_lf_detects_line_ending_style() {
    // T32 aborts LF-only scripts with misleading errors (live-verified:
    // `GLOBAL &g1=4711` in an LF file -> "illegal macro name"), so the
    // script tool must detect bare LF bytes and normalize to CRLF.
    assert!(!has_bare_lf(b""));
    assert!(!has_bare_lf(b"PRINT \"a\"")); // no newline at all
    assert!(!has_bare_lf(b"PRINT \"a\"\r\nENDDO\r\n")); // pure CRLF
    assert!(has_bare_lf(b"PRINT \"a\"\nENDDO\n")); // pure LF
    assert!(has_bare_lf(b"PRINT \"a\"\r\nENDDO\n")); // mixed
    assert!(has_bare_lf(b"\n")); // leading LF has no preceding CR
}

#[test]
fn to_crlf_normalizes_every_line_ending() {
    assert_eq!(to_crlf(b""), b"");
    assert_eq!(
        to_crlf(b"PRINT \"a\"\nENDDO\n"),
        b"PRINT \"a\"\r\nENDDO\r\n"
    );
    // Existing CRLF must not grow a second CR.
    assert_eq!(to_crlf(b"A\r\nB\r\n"), b"A\r\nB\r\n");
    // Mixed endings are normalized.
    assert_eq!(to_crlf(b"A\r\nB\nC"), b"A\r\nB\r\nC");
}

#[test]
fn register_name_recognizes_register_parentheses_case_and_space_insensitively() {
    assert_eq!(register_name("Register(FP)"), Some("FP".to_owned()));
    assert_eq!(
        register_name(" register ( esr_el1 ) "),
        Some("esr_el1".to_owned())
    );
    assert_eq!(register_name("REGISTER(X29)"), Some("X29".to_owned()));
    assert_eq!(register_name("Register(FP)"), Some("FP".to_owned()));

    assert_eq!(register_name("Register()"), None);
    assert_eq!(register_name("Register(  )"), None);
    assert_eq!(register_name("Register(FP) + 1"), None);
    assert_eq!(register_name("X(FP)"), None);
    assert_eq!(register_name("Register(FP))"), None);
    assert_eq!(register_name("Register((FP)"), None);
    assert_eq!(register_name("FP"), None);
}

#[test]
fn evaluate_function_notes_are_frozen() {
    assert_eq!(
        alias_note("FP", "X29", "Register(X29)"),
        "FP is the AArch64 alias of X29 (frame pointer); read as 'Register(X29)'."
    );
    assert_eq!(
        spr_fallback_note("ESR_EL1", "d.l(spr:0x30520)"),
        "Register(ESR_EL1) is not in the T32 register window (CPU/FPU/VPU only); read via \
         the SPR access class 'd.l(spr:0x30520)' (MRS encoding)."
    );
}

#[test]
fn practice_status_codes_resolve_to_practice_errors_but_global_codes_win() {
    let error = Error::from_status(ApiFamily::Practice, 90, Some("script boom".to_owned()));
    assert_eq!(error.category(), "PracticeError");
    assert!(
        matches!(&error, Error::Practice(text) if text == "script boom"),
        "unexpected error: {error:?}"
    );

    let running = Error::from_status(ApiFamily::Practice, 2, None);
    assert_eq!(running.category(), "FunctionError");

    let failed = Error::from_status(ApiFamily::Practice, 113, None);
    assert_eq!(failed.category(), "FunctionError");
}

// ---------------------------------------------------------------------------
// Loopback harness
// ---------------------------------------------------------------------------

const CLIENT_TCP_VERSION: u32 = 0x0100_0000;
const CLIENT_RCL_VERSION: u32 = 0x0100_0000;
const INTF_RCL: u16 = 0x0001;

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

    // `RclClient::connect` sends T32_Attach(T32_DEV_ICE) right after
    // the handshake (protocol-spec §1.1 step 4); accept it here so the
    // test's scripted traffic and 1-based request ids stay unchanged.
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

/// A client whose per-request timeout outlasts the macro poll window: a
/// stalled `0x76` must surface as the tool's `macro read timed out` before
/// the transport's own deadline could fire.
async fn connect_client_with_timeout(port: u16, timeout: Duration) -> RclClient {
    RclClient::connect("127.0.0.1", port, Protocol::Tcp, timeout)
        .await
        .unwrap()
}

fn test_config() -> Config {
    Config {
        host: "localhost".to_owned(),
        port: 20000,
        protocol: Protocol::Tcp,
        timeout: Duration::from_secs(60),
        execution_policy: lauterbach_trace32_mcp::tools::policy::ExecutionPolicy::Unrestricted,
        t32_dir: "~/t32".into(),
        hints: None,
        cache_dir: "~/.cache/lauterbach-trace32-mcp".into(),
        skills: Vec::new(),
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

/// Hand-written compact request for `0x72/0x04` and `0x72/0x05`:
/// `[len][72][option][id][BufferSize:u32 = 2048][text][NUL][pad]`.
fn text_request_body(id: u8, option: u8, text: &str) -> Vec<u8> {
    let payload_len = 4 + text.len() + 1;
    let length = u8::try_from(payload_len + 2).unwrap();
    let mut body = vec![length, 0x72, option, id];
    body.extend_from_slice(&2048u32.to_le_bytes());
    body.extend_from_slice(text.as_bytes());
    body.push(0);
    if body.len() % 2 == 1 {
        body.push(0);
    }
    body
}

/// Hand-written `0x04`/`0x05` response payload:
/// `[result type or unused:u32][text length:u32][text]`.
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

/// Hand-written `0x74/0x25` register-read-by-name request for "X29" with
/// width R64 (the first width `read_register_on` tries) and no core selector:
/// `[0x10][74][25][id][width 3:u16]["NM"][len 4:u16]["X29\0"]["XX"]`.
fn x29_probe_request_body(id: u8) -> Vec<u8> {
    vec![
        0x10, 0x74, 0x25, id, 0x03, 0x00, b'N', b'M', 0x04, 0x00, b'X', b'2', b'9', 0x00, b'X',
        b'X',
    ]
}

/// Hand-written R64 register-object payload for the X29 probe reply:
/// `[width 3:u16]["NM"][len 4:u16]["X29\0"]["LA"][8 value bytes]["XX"]`.
fn x29_probe_payload(value: u64) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&3u16.to_le_bytes());
    payload.extend_from_slice(b"NM");
    payload.extend_from_slice(&4u16.to_le_bytes());
    payload.extend_from_slice(b"X29\0");
    payload.extend_from_slice(b"LA");
    payload.extend_from_slice(&value.to_le_bytes());
    payload.extend_from_slice(b"XX");
    payload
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

fn json_output(output: ToolOutput) -> Value {
    match output {
        ToolOutput::Json(value) => value,
        ToolOutput::Text(text) => panic!("expected a JSON result, got text {text:?}"),
    }
}

fn text_output(output: ToolOutput) -> String {
    match output {
        ToolOutput::Text(text) => text,
        ToolOutput::Json(value) => panic!("expected a text result, got {value}"),
    }
}

async fn disconnect(context: &ToolContext) -> RclClient {
    context
        .client
        .lock()
        .await
        .take()
        .expect("client must still be connected")
}

// ---------------------------------------------------------------------------
// run_command / run_practice_script
// ---------------------------------------------------------------------------

#[tokio::test]
async fn run_command_executes_the_raw_text_and_echoes_it() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(1, 0x04, "Data.LOAD.ELF app.elf"));
        stream.write_all(&response_frame(1, 0, &[])).await.unwrap();
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call(
        "run_command",
        &context,
        json!({"command": "Data.LOAD.ELF app.elf"}),
    )
    .await
    .expect("run_command must succeed");
    assert_eq!(
        text_output(output),
        "Command executed: Data.LOAD.ELF app.elf"
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn set_practice_macro_rejects_control_characters_before_the_wire() {
    // The definition travels as a single-line PRACTICE command; a newline in
    // the value would split the line and inject a second command.
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        // The argument error must return before anything reaches the wire.
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    for bad in ["a\nb", "a\tb", "a\u{1}b"] {
        match call(
            "set_practice_macro",
            &context,
            json!({"name": "flag", "value": bad}),
        )
        .await
        {
            Err(Error::InvalidArgument(message)) => assert_eq!(
                message,
                "macro value must not contain control characters (the definition is a single-line PRACTICE command)",
                "value {bad:?}"
            ),
            Err(other) => panic!("expected InvalidArgument for {bad:?}, got {other:?}"),
            Ok(_) => panic!("expected InvalidArgument for {bad:?}, got success"),
        }
    }

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[test]
fn valid_device_prompt_accepts_only_the_frozen_whitelist() {
    use lauterbach_trace32_mcp::tools::practice::valid_device_prompt;
    for ok in ["B::", "::", "A1::", "B", "B::A::", "::::", "0123456789"] {
        assert!(valid_device_prompt(ok), "{ok:?} must be valid");
    }
    for bad in [
        "",
        ":",
        "B:::",
        "A:B",
        "B::: ",
        "B::.",
        "B::;",
        "B::Data.LOAD",
        "B::\n",
        "01234567890",
        "é::",
        "B::\u{0}",
    ] {
        assert!(!valid_device_prompt(bad), "{bad:?} must be rejected");
    }
}

#[tokio::test]
async fn run_command_prepends_a_valid_device_prompt() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        // The prefix is concatenated without a separator: the bytes on the
        // wire are exactly prompt + command.
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(1, 0x04, "B::Data.LOAD.ELF app.elf"));
        stream.write_all(&response_frame(1, 0, &[])).await.unwrap();
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call(
        "run_command",
        &context,
        json!({"command": "Data.LOAD.ELF app.elf", "device_prompt": "B::"}),
    )
    .await
    .expect("run_command must succeed");
    assert_eq!(
        text_output(output),
        "Command executed: B::Data.LOAD.ELF app.elf"
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn run_command_rejects_an_invalid_device_prompt_before_any_request() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        // The rejection happens before any RCL request: no frame may reach
        // the debugger within the wait window.
        if let Ok((message_type, _)) =
            tokio::time::timeout(Duration::from_millis(250), read_tcp_frame(&mut stream)).await
        {
            panic!("an invalid device_prompt must not send any request (type {message_type:#06x})");
        }
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    match call(
        "run_command",
        &context,
        json!({"command": "Data.LOAD.ELF app.elf", "device_prompt": "B::;"}),
    )
    .await
    {
        Err(Error::InvalidArgument(message)) => {
            assert_eq!(
                message,
                "device_prompt may contain only ASCII letters, digits, and '::' pairs (max 10 characters)"
            );
        }
        Err(other) => panic!("expected InvalidArgument, got {other:?}"),
        Ok(_) => panic!("an invalid device_prompt must be rejected"),
    }

    // Keep the connection open until the mock's wait window has elapsed.
    server.await.unwrap();
    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
}

/// Extract the sentinel text from a `PRINT "<sentinel>"` request body.
///
/// The body layout is `[len][72][04][id][BufferSize:u32]PRINT "<text>"\0[pad]`,
/// so the command text starts at offset 8; the sentinel is between the two
/// double quotes. The per-process counter makes the exact value unpredictable
/// across parallel tests, so the scripted server captures it instead.
fn printed_sentinel(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(&body[8..]);
    let text = text.trim_end_matches('\0');
    let start = text.find('"').expect("opening quote") + 1;
    let end = text.rfind('"').expect("closing quote");
    text[start..end].to_owned()
}

#[tokio::test]
async fn run_practice_script_sends_a_raw_do_command_and_reports_practice_errors() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        // Waiting mode pushes a unique sentinel line before the DO...
        let (_, body) = read_tcp_frame(&mut stream).await;
        let sentinel = printed_sentinel(&body);
        assert!(sentinel.starts_with("mcp-script-sentinel-"));
        stream
            .write_all(&response_frame(1, 0, &function_payload(0, "")))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(2, 0x04, "DO demo.cmm arg1"));
        stream.write_all(&response_frame(2, 0, &[])).await.unwrap();

        // ...and drains the message area afterwards: the sentinel line first,
        // then the FIFO-empty line, with no error-typed lines in between.
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, [2, 0x76, 0x00, 3]);
        stream
            .write_all(&response_frame(3, 0, &message_payload(64, &sentinel)))
            .await
            .unwrap();
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, [2, 0x76, 0x00, 4]);
        stream
            .write_all(&response_frame(4, 0, &message_payload(0, "")))
            .await
            .unwrap();

        // A DO whose RCL response itself fails propagates the practice error
        // without any message-area reads.
        let (_, body) = read_tcp_frame(&mut stream).await;
        let _ = printed_sentinel(&body);
        stream
            .write_all(&response_frame(5, 0, &function_payload(0, "")))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(6, 0x04, "DO bad.cmm"));
        stream
            .write_all(&response_frame(6, 90, &function_payload(0, "script boom")))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call(
        "run_practice_script",
        &context,
        json!({"script_path": "demo.cmm arg1", "timeout": 5}),
    )
    .await
    .expect("run_practice_script must succeed");
    assert_eq!(text_output(output), "Script completed: demo.cmm arg1");

    match call(
        "run_practice_script",
        &context,
        json!({"script_path": "bad.cmm"}),
    )
    .await
    {
        Err(Error::Practice(message)) => assert_eq!(message, "script boom"),
        Err(other) => panic!("expected PracticeError, got {other:?}"),
        Ok(_) => panic!("expected the script failure to propagate"),
    }

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn run_practice_script_drains_past_repeating_lines_to_a_later_error() {
    // `T32_GetMessage` has current-line semantics with one copy per open AREA
    // window: the same line legitimately repeats. The drain must not stop on
    // repetition, because a later read can still surface a different error
    // line that would otherwise be missed.
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        let sentinel = printed_sentinel(&body);
        stream
            .write_all(&response_frame(1, 0, &function_payload(0, "")))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(2, 0x04, "DO demo.cmm"));
        stream.write_all(&response_frame(2, 0, &[])).await.unwrap();

        let lines: Vec<(u32, String)> = vec![
            (64, sentinel.clone()),
            (64, sentinel.clone()),
            (64, sentinel.clone()),
            (64, sentinel.clone()),
            (2, "late script failure".to_owned()),
            (0, String::new()),
        ];
        for (index, (kind, text)) in lines.iter().enumerate() {
            let id = u8::try_from(3 + index).unwrap();
            let (_, body) = read_tcp_frame(&mut stream).await;
            assert_eq!(body, [2, 0x76, 0x00, id]);
            stream
                .write_all(&response_frame(id, 0, &message_payload(*kind, text)))
                .await
                .unwrap();
        }

        // The error must trigger the top-level ENDDO cleanup before returning.
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(9, 0x04, "ENDDO"));
        stream.write_all(&response_frame(9, 0, &[])).await.unwrap();
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    match call(
        "run_practice_script",
        &context,
        json!({"script_path": "demo.cmm", "timeout": 5}),
    )
    .await
    {
        Err(Error::Practice(message)) => {
            assert_eq!(message, "script aborted: late script failure")
        }
        Err(other) => panic!("expected PracticeError, got {other:?}"),
        Ok(_) => panic!("an error after repeated lines must not be missed"),
    }

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn run_practice_script_detects_a_script_abort_from_error_messages() {
    // T32 answers a `DO` whose script aborts with an RCL success; the error
    // only shows up in the message area as error-typed lines (type 2 = Error,
    // type 16 = Error Information). The tool must turn them into a
    // PracticeError instead of a false "Script completed".
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        let sentinel = printed_sentinel(&body);
        stream
            .write_all(&response_frame(1, 0, &function_payload(0, "")))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(2, 0x04, "DO board.cmm"));
        // The DO succeeds on the wire even though the script aborts.
        stream.write_all(&response_frame(2, 0, &[])).await.unwrap();

        let lines: Vec<(u32, String)> = vec![
            (64, sentinel.clone()),
            (2, "      ^ debug port fail".to_owned()),
            // T32 returns the same line once per open AREA window.
            (2, "      ^ debug port fail".to_owned()),
            (16, "debug port fail".to_owned()),
            (0, String::new()),
        ];
        for (index, (kind, text)) in lines.iter().enumerate() {
            let id = u8::try_from(3 + index).unwrap();
            let (_, body) = read_tcp_frame(&mut stream).await;
            assert_eq!(body, [2, 0x76, 0x00, id]);
            stream
                .write_all(&response_frame(id, 0, &message_payload(*kind, text)))
                .await
                .unwrap();
        }

        // Live-verified on R.2023.02: an aborted script leaves its PRACTICE
        // stack frame open (PRACTICE.SD() stays 1, PMACRO.RESet does not
        // close it), poisoning every later command; a top-level ENDDO closes
        // the leftover frame (SD 1 -> 0). The tool must send it before
        // reporting the abort.
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(8, 0x04, "ENDDO"));
        stream.write_all(&response_frame(8, 0, &[])).await.unwrap();
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    match call(
        "run_practice_script",
        &context,
        json!({"script_path": "board.cmm", "timeout": 5}),
    )
    .await
    {
        Err(Error::Practice(message)) => {
            assert_eq!(
                message,
                "script aborted: ^ debug port fail; debug port fail"
            );
        }
        Err(other) => panic!("expected PracticeError, got {other:?}"),
        Ok(_) => panic!("expected the script abort to surface as an error"),
    }

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn run_practice_script_ignores_error_lines_older_than_the_sentinel() {
    // Error lines that predate the sentinel belong to earlier activity and
    // must not fail an otherwise successful script run.
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        let sentinel = printed_sentinel(&body);
        stream
            .write_all(&response_frame(1, 0, &function_payload(0, "")))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(2, 0x04, "DO ok.cmm"));
        stream.write_all(&response_frame(2, 0, &[])).await.unwrap();

        let lines: Vec<(u32, String)> = vec![
            (16, "stale error from an earlier command".to_owned()),
            (64, sentinel),
            (64, "script output line".to_owned()),
            (32, "remote PING received".to_owned()),
            (0, String::new()),
        ];
        for (index, (kind, text)) in lines.iter().enumerate() {
            let id = u8::try_from(3 + index).unwrap();
            let (_, body) = read_tcp_frame(&mut stream).await;
            assert_eq!(body, [2, 0x76, 0x00, id]);
            stream
                .write_all(&response_frame(id, 0, &message_payload(*kind, text)))
                .await
                .unwrap();
        }
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call(
        "run_practice_script",
        &context,
        json!({"script_path": "ok.cmm", "timeout": 5}),
    )
    .await
    .expect("a clean script run must succeed");
    assert_eq!(text_output(output), "Script completed: ok.cmm");

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn run_practice_script_survives_a_message_read_failure_after_a_successful_do() {
    // The DO already succeeded: a later failure of the post-script message
    // drain (a transient transport error) must not turn the completed script
    // into a failed call. With nothing collected yet, breaking the drain
    // returns the frozen success text.
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        let sentinel = printed_sentinel(&body);
        assert!(sentinel.starts_with("mcp-script-sentinel-"));
        stream
            .write_all(&response_frame(1, 0, &function_payload(0, "")))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(2, 0x04, "DO demo.cmm"));
        stream.write_all(&response_frame(2, 0, &[])).await.unwrap();

        // The first drain read (id 3) is never answered: the mock shuts down
        // its write half, so the client's read fails (connection error) and
        // the drain breaks.
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, [2, 0x76, 0x00, 3]);
        stream.shutdown().await.ok();

        // The client may still send after the mock's half-close (a
        // half-closed connection accepts writes), so keep reading until the
        // client disconnects; a read that returns 0 bytes is that disconnect.
        let mut probe = [0u8; 256];
        while tokio::time::timeout(Duration::from_secs(10), stream.read(&mut probe))
            .await
            .map(|read| read.map_or(true, |n| n != 0))
            .unwrap_or(false)
        {}
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call(
        "run_practice_script",
        &context,
        json!({"script_path": "demo.cmm", "timeout": 5}),
    )
    .await
    .expect("a message-drain read failure must not fail a completed script");
    assert_eq!(text_output(output), "Script completed: demo.cmm");

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn run_practice_script_keeps_the_abort_when_a_later_message_read_fails() {
    // The scan already collected an error line before the transport broke:
    // the abort error still wins over the drained-away read failure, and the
    // top-level ENDDO cleanup must still be sent.
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        let sentinel = printed_sentinel(&body);
        stream
            .write_all(&response_frame(1, 0, &function_payload(0, "")))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(2, 0x04, "DO demo.cmm"));
        stream.write_all(&response_frame(2, 0, &[])).await.unwrap();

        // Sentinel, then one error line...
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, [2, 0x76, 0x00, 3]);
        stream
            .write_all(&response_frame(3, 0, &message_payload(64, &sentinel)))
            .await
            .unwrap();
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, [2, 0x76, 0x00, 4]);
        stream
            .write_all(&response_frame(4, 0, &message_payload(2, "^ script died")))
            .await
            .unwrap();

        // ...then the next drain read fails: an RCL status error on the
        // `0x76` response fails the message read without closing the
        // transport, so the abort path can still send its ENDDO cleanup.
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, [2, 0x76, 0x00, 5]);
        stream.write_all(&response_frame(5, 90, &[])).await.unwrap();

        // The abort still wins: the ENDDO cleanup is sent before the error
        // is returned. Read it and answer it so the cleanup send completes,
        // then keep reading until the client disconnects.
        let (message_type, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(message_type, 0x0010, "ENDDO request frame");
        assert_eq!(body, text_request_body(6, 0x04, "ENDDO"));
        stream.write_all(&response_frame(6, 0, &[])).await.ok();
        let mut probe = [0u8; 256];
        while tokio::time::timeout(Duration::from_secs(10), stream.read(&mut probe))
            .await
            .map(|read| read.map_or(true, |n| n != 0))
            .unwrap_or(false)
        {}
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    match call(
        "run_practice_script",
        &context,
        json!({"script_path": "demo.cmm", "timeout": 5}),
    )
    .await
    {
        Err(Error::Practice(message)) => {
            assert_eq!(message, "script aborted: ^ script died")
        }
        Err(other) => panic!("expected PracticeError, got {other:?}"),
        Ok(_) => panic!("an already collected abort must not be lost"),
    }

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

// ---------------------------------------------------------------------------
// run_practice_script: post-script message scan (pure)
// ---------------------------------------------------------------------------

#[test]
fn scan_script_message_ignores_everything_before_the_sentinel() {
    let mut scan = ScriptMessageScan::default();
    scan_script_message(&mut scan, "mcp-script-sentinel-1", 16, "old error");
    scan_script_message(&mut scan, "mcp-script-sentinel-1", 2, "^ old script error");
    assert!(!scan.seen_sentinel);
    assert!(scan.errors.is_empty());

    scan_script_message(&mut scan, "mcp-script-sentinel-1", 64, "unrelated line");
    assert!(!scan.seen_sentinel);

    scan_script_message(
        &mut scan,
        "mcp-script-sentinel-1",
        64,
        "mcp-script-sentinel-1",
    );
    assert!(scan.seen_sentinel);
    assert!(scan.errors.is_empty());
}

#[test]
fn scan_script_message_collects_error_typed_lines_after_the_sentinel() {
    let mut scan = ScriptMessageScan::default();
    scan_script_message(&mut scan, "s", 64, "s");
    scan_script_message(&mut scan, "s", 2, "  ^ unknown command  ");
    scan_script_message(&mut scan, "s", 2, "  ^ unknown command  ");
    scan_script_message(&mut scan, "s", 16, "debug port fail");
    scan_script_message(&mut scan, "s", 64, "normal output");
    scan_script_message(&mut scan, "s", 32, "remote PING received");
    scan_script_message(&mut scan, "s", 8, "status info");
    scan_script_message(&mut scan, "s", 2, "^ unknown command");
    assert_eq!(scan.errors, ["^ unknown command", "debug port fail"]);
}

#[test]
fn scan_script_message_skips_empty_error_lines() {
    let mut scan = ScriptMessageScan::default();
    scan_script_message(&mut scan, "s", 64, "s");
    scan_script_message(&mut scan, "s", 2, "   ");
    assert!(scan.errors.is_empty());
}

#[test]
fn is_error_typed_matches_the_official_bitmask() {
    for kind in [0u16, 1, 8, 32, 64, 1 | 8 | 32 | 64, 0x80, 0x8000] {
        assert!(!is_error_typed(kind), "kind {kind} is not an abort");
    }
    for kind in [2u16, 16, 18, 26, 2 | 64, 2 | 32 | 64, 0x82] {
        assert!(is_error_typed(kind), "kind {kind} must abort");
    }
}

#[test]
fn scan_script_message_uses_the_full_official_error_bitmask() {
    let mut scan = ScriptMessageScan::default();
    scan_script_message(&mut scan, "s", 64, "s");
    scan_script_message(&mut scan, "s", 8, "status info");
    scan_script_message(&mut scan, "s", 32, "temporary display");
    scan_script_message(&mut scan, "s", 64, "temporary information");
    assert!(scan.errors.is_empty(), "non-error bits must not abort");
    scan_script_message(&mut scan, "s", 18, "combined error");
    scan_script_message(&mut scan, "s", 26, "combined error 2");
    assert_eq!(
        scan.errors,
        vec!["combined error".to_owned(), "combined error 2".to_owned()]
    );
}

// ---------------------------------------------------------------------------
// PRACTICE macros
// ---------------------------------------------------------------------------

#[tokio::test]
async fn get_practice_macro_reads_the_value_via_a_generated_script() {
    // R.2023.02 live verification: the single-line command channel never
    // substitutes PRACTICE macro references (`PRINT &x` fails with "operand
    // expected", `PRINT "&x"` prints literally); macros are only readable
    // from inside a DO script. The tool therefore clears the message line
    // with the official bare `PRINT` (api_remote_c.pdf T32_GetMessageString
    // example: "delete previous outputs"), runs a generated CRLF reader
    // script, and reads the message line.
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(1, 0x04, "PRINT"));
        stream
            .write_all(&response_frame(1, 0, &function_payload(0, "")))
            .await
            .unwrap();

        // The generated reader script is DO'd; only the name-stem is
        // predictable (a process-wide counter varies).
        let (_, body) = read_tcp_frame(&mut stream).await;
        let text = request_text(&body);
        assert!(
            text.starts_with("DO ") && text.contains("t32-mcp-macro-"),
            "expected a generated reader-script DO, got {text:?}"
        );
        stream.write_all(&response_frame(2, 0, &[])).await.unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, [2, 0x76, 0x00, 3]);
        stream
            .write_all(&response_frame(
                3,
                0,
                &message_payload(0, "mcp-macro=hello"),
            ))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call("get_practice_macro", &context, json!({"name": "myMacro"}))
        .await
        .expect("get_practice_macro must succeed");
    assert_eq!(
        json_output(output),
        json!({"name": "myMacro", "value": "hello"})
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn get_practice_macro_polls_the_message_line_until_the_value_arrives() {
    // Live-verified: `T32_GetMessage` returns the *current* message line (30
    // identical reads after one PRINT), not a FIFO pop, and the `DO` response
    // arrives before the script finishes, so the tool must keep polling past
    // unrelated non-error lines until the reader script's output shows up.
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(1, 0x04, "PRINT"));
        stream
            .write_all(&response_frame(1, 0, &function_payload(0, "")))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        let text = request_text(&body);
        assert!(
            text.starts_with("DO ") && text.contains("t32-mcp-macro-"),
            "expected a generated reader-script DO, got {text:?}"
        );
        stream.write_all(&response_frame(2, 0, &[])).await.unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, [2, 0x76, 0x00, 3]);
        stream
            .write_all(&response_frame(3, 0, &message_payload(64, "synchronizing")))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, [2, 0x76, 0x00, 4]);
        stream
            .write_all(&response_frame(4, 0, &message_payload(0, "mcp-macro=7")))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call("get_practice_macro", &context, json!({"name": "myMacro"}))
        .await
        .expect("get_practice_macro must succeed");
    assert_eq!(
        json_output(output),
        json!({"name": "myMacro", "value": "7"})
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn get_practice_macro_maps_reader_script_errors_to_practice_errors() {
    // The bare `PRINT` cleared the message line, so any error-typed line read
    // after the `DO` belongs to the reader script itself (e.g. the macro does
    // not exist) and must surface as a PracticeError instead of running into
    // the poll timeout.
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(1, 0x04, "PRINT"));
        stream
            .write_all(&response_frame(1, 0, &function_payload(0, "")))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        let text = request_text(&body);
        assert!(
            text.starts_with("DO ") && text.contains("t32-mcp-macro-"),
            "expected a generated reader-script DO, got {text:?}"
        );
        stream.write_all(&response_frame(2, 0, &[])).await.unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, [2, 0x76, 0x00, 3]);
        stream
            .write_all(&response_frame(
                3,
                0,
                &message_payload(2, "      ^ symbol not found"),
            ))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let result = call("get_practice_macro", &context, json!({"name": "myMacro"})).await;
    match result {
        Err(Error::Practice(message)) => {
            assert!(
                message.contains("symbol not found"),
                "unexpected message: {message}"
            );
        }
        Ok(_) => panic!("expected PracticeError, got a result"),
        Err(other) => panic!("expected PracticeError, got {other:?}"),
    }

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn get_practice_macro_reports_undefined_macros_from_the_literal_line() {
    // Live-verified on R.2023.02: an undefined macro referenced inside the
    // reader script's quoted PRINT argument does not raise a script error —
    // the `&name` text is printed literally. The tool must recognize that
    // line as "no such macro" and fail instead of returning `&name` as the
    // value.
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(1, 0x04, "PRINT"));
        stream
            .write_all(&response_frame(1, 0, &function_payload(0, "")))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        let text = request_text(&body);
        assert!(
            text.starts_with("DO ") && text.contains("t32-mcp-macro-"),
            "expected a generated reader-script DO, got {text:?}"
        );
        stream.write_all(&response_frame(2, 0, &[])).await.unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, [2, 0x76, 0x00, 3]);
        stream
            .write_all(&response_frame(
                3,
                0,
                &message_payload(0, "mcp-macro=&myMacro"),
            ))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let result = call("get_practice_macro", &context, json!({"name": "myMacro"})).await;
    match result {
        Err(Error::Practice(message)) => {
            assert!(
                message.contains("myMacro is not defined"),
                "unexpected message: {message}"
            );
        }
        Ok(_) => panic!("expected PracticeError, got a result"),
        Err(other) => panic!("expected PracticeError, got {other:?}"),
    }

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn get_practice_macro_enforces_the_poll_window_when_a_message_stalls() {
    // The documented 3-second polling window must hold even when a single
    // `T32_GetMessage` response is delayed: the mock answers everything
    // except the `0x76` request, and the client's per-request timeout is far
    // longer than the window (10 s), so only the poll window can produce the
    // frozen `macro read timed out` error here.
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(1, 0x04, "PRINT"));
        stream
            .write_all(&response_frame(1, 0, &function_payload(0, "")))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        let text = request_text(&body);
        assert!(
            text.starts_with("DO ") && text.contains("t32-mcp-macro-"),
            "expected a generated reader-script DO, got {text:?}"
        );
        stream.write_all(&response_frame(2, 0, &[])).await.unwrap();

        // Read the stalled `0x76` request but never answer it; the stream
        // then stays open until the hold expires.
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, [2, 0x76, 0x00, 3]);
        stream.flush().await.ok();

        // Hold the stream open only as long as the client must not wait: the
        // call has to fail within the poll window, well before this hold
        // expires, otherwise the client's own timeout error would surface.
        tokio::time::sleep(Duration::from_secs(8)).await;
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(
            port,
            Some(connect_client_with_timeout(port, Duration::from_secs(10)).await),
        ),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let started = std::time::Instant::now();
    // An outer 9 s bound keeps a regression (the window never firing) a test
    // failure instead of a hang; the inner assertion below pins the failure
    // to the ~3 s poll window rather than the 10 s client timeout.
    let result = tokio::time::timeout(
        Duration::from_secs(9),
        call("get_practice_macro", &context, json!({"name": "myMacro"})),
    )
    .await
    .expect("get_practice_macro must fail within the poll window, not the client timeout");
    match result {
        Err(Error::Practice(message)) => {
            assert!(
                message.contains("macro read timed out"),
                "unexpected message: {message}"
            );
        }
        Ok(_) => panic!("a stalled message must time out"),
        Err(other) => panic!("expected PracticeError, got {other:?}"),
    }
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(6),
        "the poll window must fire before the client timeout: elapsed {elapsed:?}"
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(10), server).await;
}

#[tokio::test]
async fn get_practice_macro_rejects_names_that_could_inject_script_source() {
    // The macro name is embedded verbatim into the generated reader script,
    // so quotes, whitespace, newlines, and other special characters are
    // rejected with a ValueError before any RCL traffic happens.
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        // Nothing may be sent: the name check must reject before any I/O.
        // Both a silent 200 ms window and the client closing the socket
        // (its disconnect) count as "no request"; any received byte is a
        // failure.
        let mut probe = [0u8; 8];
        match tokio::time::timeout(Duration::from_millis(200), stream.read(&mut probe)).await {
            Err(_) => {}
            Ok(Ok(0)) => {}
            Ok(Ok(n)) => panic!("unexpected request: {:02x?}", &probe[..n]),
            Ok(Err(e)) => panic!("read error: {e}"),
        }
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    for name in ["a\"b", "a b", "a\nb", "a&b", "a.b"] {
        let result = call("get_practice_macro", &context, json!({"name": name})).await;
        match result {
            Err(Error::InvalidArgument(message)) => {
                assert!(
                    message.contains("macro name"),
                    "unexpected message for {name:?}: {message}"
                );
            }
            Ok(_) => panic!("expected InvalidArgument for {name:?}, got a result"),
            Err(other) => panic!("expected InvalidArgument for {name:?}, got {other:?}"),
        }
    }

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn run_practice_script_converts_lf_scripts_to_a_crlf_copy() {
    // Live-verified on R.2023.02: T32 aborts LF-only script files with
    // misleading errors (a real LF board script from a Linux toolchain never
    // even loaded its ELF because the macro assignments parsed wrong). The
    // tool must DO a CRLF-normalized copy under %TEMP% while the frozen
    // success text still names the caller's original path.
    let original = std::env::temp_dir().join("t32-mcp-lf-test.cmm");
    std::fs::write(&original, "PRINT \"lf ok\"\nENDDO\n").expect("write LF script");

    let do_path = Arc::new(std::sync::Mutex::new(None));
    let server_do_path = Arc::clone(&do_path);
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        let text = request_text(&body);
        assert!(
            text.starts_with("PRINT \"mcp-script-sentinel-"),
            "expected the sentinel PRINT, got {text:?}"
        );
        let sentinel = text
            .strip_prefix("PRINT \"")
            .and_then(|rest| rest.strip_suffix('"'))
            .unwrap_or_default()
            .to_owned();
        stream
            .write_all(&response_frame(1, 0, &function_payload(0, "")))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        let text = request_text(&body);
        assert!(
            text.starts_with("DO ") && text.contains("t32-mcp-script-"),
            "expected the DO to target the CRLF copy, got {text:?}"
        );
        *server_do_path.lock().unwrap() = Some(
            text.strip_prefix("DO ")
                .expect("the frame text starts with DO")
                .to_owned(),
        );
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
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call(
        "run_practice_script",
        &context,
        json!({"script_path": original.display().to_string(), "timeout": 5}),
    )
    .await
    .expect("run_practice_script must succeed");
    let ToolOutput::Text(text) = output else {
        panic!("expected text output");
    };
    assert_eq!(text, format!("Script completed: {}", original.display()));

    // The CRLF copy survives until the DO response and the message drain are
    // consumed (T32's DO response can arrive before the script finishes
    // reading the copy), and is then removed best-effort: a waiting call that
    // consumed everything must not leak temp files. The caller's original file
    // is never modified.
    let copied = do_path
        .lock()
        .unwrap()
        .clone()
        .expect("the DO must name the CRLF copy");
    // The server-generated copy is quoted: a Windows %TEMP% path can contain
    // spaces, and T32 would otherwise split the DO argument.
    assert!(
        copied.starts_with('"') && copied.ends_with('"'),
        "the CRLF copy path must be quoted: {copied}"
    );
    let copied_path = std::path::PathBuf::from(copied.trim_matches('"'));
    assert_ne!(copied_path, original, "the copy must not be the original");
    assert!(
        !copied_path.exists(),
        "a successful waiting call removes the CRLF copy it consumed: {copied}"
    );
    assert!(original.exists(), "the original script must be kept");

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
    let _ = std::fs::remove_file(&original);
}

#[tokio::test]
async fn run_practice_script_fire_and_forget_keeps_the_crlf_copy() {
    // A zero timeout does not wait for the DO, so T32 may still be reading
    // the copy when the tool returns; the uniquely named copy is retained
    // instead of racing the debugger.
    let original =
        std::env::temp_dir().join(format!("t32-mcp-lf-ff-test-{}.cmm", std::process::id()));
    std::fs::write(&original, "PRINT \"lf ff\"\nENDDO\n").expect("write LF script");

    let do_path = Arc::new(std::sync::Mutex::new(None));
    let server_do_path = Arc::clone(&do_path);
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        let text = request_text(&body);
        assert!(
            text.starts_with("DO ") && text.contains("t32-mcp-script-"),
            "expected the DO to target the CRLF copy, got {text:?}"
        );
        *server_do_path.lock().unwrap() = Some(
            text.strip_prefix("DO ")
                .expect("the frame text starts with DO")
                .to_owned(),
        );
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call(
        "run_practice_script",
        &context,
        json!({"script_path": original.display().to_string(), "timeout": 0}),
    )
    .await
    .expect("run_practice_script must succeed");
    assert_eq!(
        text_output(output),
        format!("Script completed: {}", original.display())
    );

    // Fire-and-forget returns without waiting for the DO response; wait for
    // the mock to observe the frame before reading the recorded path.
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("the mock must observe the DO")
        .expect("server task must finish");

    let copied = do_path
        .lock()
        .unwrap()
        .clone()
        .expect("the DO must name the CRLF copy");
    assert!(
        copied.starts_with('"') && copied.ends_with('"'),
        "the CRLF copy path must be quoted: {copied}"
    );
    let copied_path = std::path::PathBuf::from(copied.trim_matches('"'));
    assert!(
        copied_path.exists(),
        "fire-and-forget keeps the uniquely named CRLF copy: {copied}"
    );
    let _ = std::fs::remove_file(&copied_path);

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    let _ = std::fs::remove_file(&original);
}

#[tokio::test]
async fn run_practice_script_rejects_a_directory_path_before_any_request() {
    let dir = std::env::temp_dir().join(format!("t32-mcp-directory-script-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create directory");

    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        // Nothing is expected: the path is rejected before the DO.
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    match call(
        "run_practice_script",
        &context,
        json!({"script_path": dir.display().to_string()}),
    )
    .await
    {
        Err(Error::InvalidArgument(message)) => {
            assert_eq!(
                message,
                format!("script path is not a regular file: {}", dir.display())
            );
        }
        Err(other) => panic!("expected InvalidArgument, got {other:?}"),
        Ok(_) => panic!("a directory must not be accepted as a script"),
    }

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
    let _ = std::fs::remove_dir(&dir);
}

#[cfg(unix)]
#[tokio::test]
async fn run_practice_script_rejects_a_fifo_without_opening_it() {
    // Opening a FIFO with no writer blocks until one appears; the tool must
    // stat the path first and reject it instead of stalling a blocking
    // worker. The wrapper timeout turns a regression into a failure instead
    // of a hung test run.
    let fifo = std::env::temp_dir().join(format!("t32-mcp-fifo-script-{}", std::process::id()));
    let _ = std::fs::remove_file(&fifo);
    let created = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    if !created {
        return;
    }

    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        call(
            "run_practice_script",
            &context,
            json!({"script_path": fifo.display().to_string()}),
        ),
    )
    .await
    .expect("a FIFO must be rejected without blocking on the open");
    match result {
        Err(Error::InvalidArgument(message)) => {
            assert_eq!(
                message,
                format!("script path is not a regular file: {}", fifo.display())
            );
        }
        Err(other) => panic!("expected InvalidArgument, got {other:?}"),
        Ok(_) => panic!("a FIFO must not be accepted as a script"),
    }

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
    let _ = std::fs::remove_file(&fifo);
}

#[tokio::test]
async fn run_practice_script_rejects_an_oversized_script_before_reading_it() {
    let script = std::env::temp_dir().join(format!(
        "t32-mcp-oversize-script-{}.cmm",
        std::process::id()
    ));
    let file = std::fs::File::create(&script).expect("create script");
    file.set_len(MAX_SCRIPT_BYTES + 1).expect("grow script");
    drop(file);

    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    match call(
        "run_practice_script",
        &context,
        json!({"script_path": script.display().to_string()}),
    )
    .await
    {
        Err(Error::InvalidArgument(message)) => {
            assert_eq!(
                message,
                format!(
                    "script file is too large: {} (limit {MAX_SCRIPT_BYTES} bytes)",
                    script.display()
                )
            );
        }
        Err(other) => panic!("expected InvalidArgument, got {other:?}"),
        Ok(_) => panic!("an oversized script must be rejected"),
    }

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
    let _ = std::fs::remove_file(&script);
}

#[tokio::test]
async fn run_practice_script_validates_header_arguments_and_passes_them() {
    // P0-2/P0-3: a readable script header declares the argument contract;
    // validated values are appended to the DO line in declaration order.
    let script =
        std::env::temp_dir().join(format!("t32-mcp-header-script-{}.cmm", std::process::id()));
    let header_script = concat!(
        "; {\"interface\": 1, \"strict\": true, \"arguments\": {",
        " \"addr\": {\"type\": \"address\"}, \"n\": {\"type\": \"number\", \"optional\": true}}}",
        "\r\nPRINT \"x\"\r\nENDDO\r\n"
    );
    // CRLF so no LF-normalized copy is created and the DO names this path.
    std::fs::write(&script, header_script).expect("write script");

    let script_for_server = script.clone();
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        let sentinel = printed_sentinel(&body);
        stream
            .write_all(&response_frame(1, 0, &function_payload(0, "")))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        // Declaration order (addr, n), not the argument object's key order.
        assert_eq!(
            request_text(&body),
            format!("DO {} addr=D:0x10 n=7.", script_for_server.display())
        );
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
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call(
        "run_practice_script",
        &context,
        json!({
            "script_path": script.display().to_string(),
            "timeout": 5,
            "script_args": {"n": "7.", "addr": "D:0x10"},
        }),
    )
    .await
    .expect("validated script args must pass");
    assert_eq!(
        text_output(output),
        format!("Script completed: {}", script.display())
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
    let _ = std::fs::remove_file(&script);
}

#[tokio::test]
async fn run_practice_script_rejects_invalid_header_arguments_before_do() {
    let script =
        std::env::temp_dir().join(format!("t32-mcp-header-reject-{}.cmm", std::process::id()));
    let header_script = concat!(
        "; {\"interface\": 1, \"arguments\": {",
        " \"addr\": {\"type\": \"address\"}}}",
        "\r\nPRINT \"x\"\r\nENDDO\r\n"
    );
    std::fs::write(&script, header_script).expect("write script");

    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        // No RCL request is expected: validation fails before the DO.
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    match call(
        "run_practice_script",
        &context,
        json!({
            "script_path": script.display().to_string(),
            "script_args": {"bogus": "x"},
        }),
    )
    .await
    {
        Err(Error::InvalidArgument(message)) => {
            assert_eq!(message, "unknown script argument: bogus");
        }
        Err(other) => panic!("expected InvalidArgument, got {other:?}"),
        Ok(_) => panic!("invalid script arguments must be rejected"),
    }

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
    let _ = std::fs::remove_file(&script);
}

#[tokio::test]
async fn run_practice_script_skips_validation_when_the_script_is_unreadable() {
    // script_args on a path the server cannot read: the server and the
    // script may not share a filesystem, so no header parsing and no
    // argument passing happen (behavior equals "script_args absent").
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        let sentinel = printed_sentinel(&body);
        stream
            .write_all(&response_frame(1, 0, &function_payload(0, "")))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(request_text(&body), "DO no-such-script.cmm");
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
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call(
        "run_practice_script",
        &context,
        json!({
            "script_path": "no-such-script.cmm",
            "timeout": 5,
            "script_args": {"addr": "D:0x10"},
        }),
    )
    .await
    .expect("unreadable scripts must proceed without validation");
    assert_eq!(text_output(output), "Script completed: no-such-script.cmm");

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn set_practice_macro_ignores_the_declaration_error_and_escapes_quotes() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        // `GLOBAL &<name>` may fail when the macro already exists; that error
        // must not fail the tool.
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(1, 0x04, "GLOBAL &flag"));
        stream
            .write_all(&response_frame(
                1,
                90,
                &function_payload(0, "macro already exists"),
            ))
            .await
            .unwrap();

        // A double quote in the value is doubled (STRing.ESCapeQuotes).
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(2, 0x04, "&flag=\"a\"\"b\""));
        stream.write_all(&response_frame(2, 0, &[])).await.unwrap();
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call(
        "set_practice_macro",
        &context,
        json!({"name": "flag", "value": "a\"b"}),
    )
    .await
    .expect("set_practice_macro must succeed");
    assert_eq!(
        json_output(output),
        json!({"name": "flag", "value": "a\"b"})
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

// ---------------------------------------------------------------------------
// evaluate_function AArch64 fallbacks
// ---------------------------------------------------------------------------

#[tokio::test]
async fn evaluate_function_retries_fp_as_x29_and_adds_the_frozen_note() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(1, 0x05, "Register(FP)"));
        stream
            .write_all(&response_frame(
                1,
                90,
                &function_payload(0, "Unknown register name 'FP'"),
            ))
            .await
            .unwrap();

        // The fallbacks are gated on an AArch64 probe: the register-object
        // API must read X29 (X-named registers only exist on AArch64). The
        // previous Register(CurrentEL) evaluate probe is rejected by real
        // R.2023.02 targets ("unknown register name: CURRENTEL"), which made
        // the fallback unreachable on live hardware.
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, x29_probe_request_body(2));
        stream
            .write_all(&response_frame(2, 0, &x29_probe_payload(0)))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(3, 0x05, "Register(X29)"));
        stream
            .write_all(&response_frame(3, 0, &function_payload(0x0008, "389504")))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call(
        "evaluate_function",
        &context,
        json!({"function": "Register(FP)"}),
    )
    .await
    .expect("evaluate_function must succeed");
    assert_eq!(
        json_output(output),
        json!({
            "alias_of": "X29",
            "function": "Register(FP)",
            "note": "FP is the AArch64 alias of X29 (frame pointer); read as 'Register(X29)'.",
            "result": 389504,
        })
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn evaluate_function_retries_known_spr_names_and_reports_the_encoding() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(1, 0x05, "Register(ESR_EL1)"));
        stream
            .write_all(&response_frame(
                1,
                90,
                &function_payload(0, "unknown register name"),
            ))
            .await
            .unwrap();

        // The fallbacks are gated on the X29 register-object probe (see the
        // FP alias test above for why Register(CurrentEL) was replaced).
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, x29_probe_request_body(2));
        stream
            .write_all(&response_frame(2, 0, &x29_probe_payload(0)))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(3, 0x05, "d.l(spr:0x30520)"));
        stream
            .write_all(&response_frame(3, 0, &function_payload(0x0008, "0")))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call(
        "evaluate_function",
        &context,
        json!({"function": "Register(ESR_EL1)"}),
    )
    .await
    .expect("evaluate_function must succeed");
    assert_eq!(
        json_output(output),
        json!({
            "function": "Register(ESR_EL1)",
            "note": "Register(ESR_EL1) is not in the T32 register window (CPU/FPU/VPU only); read via the SPR access class 'd.l(spr:0x30520)' (MRS encoding).",
            "result": 0,
            "spr": "0x30520",
        })
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn evaluate_function_returns_the_original_error_when_the_fallback_fails() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(1, 0x05, "Register(FP)"));
        stream
            .write_all(&response_frame(
                1,
                90,
                &function_payload(0, "unknown register name"),
            ))
            .await
            .unwrap();

        // The fallbacks are gated on the X29 register-object probe (see the
        // FP alias test above for why Register(CurrentEL) was replaced);
        // here the probe succeeds and the alias read is what fails.
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, x29_probe_request_body(2));
        stream
            .write_all(&response_frame(2, 0, &x29_probe_payload(0)))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(3, 0x05, "Register(X29)"));
        stream
            .write_all(&response_frame(3, 90, &function_payload(0, "still broken")))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    match call(
        "evaluate_function",
        &context,
        json!({"function": "Register(FP)"}),
    )
    .await
    {
        Err(Error::Function(message)) => assert_eq!(message, "unknown register name"),
        Err(other) => panic!("expected the original FunctionError, got {other:?}"),
        Ok(_) => panic!("expected the original failure"),
    }

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn every_new_handler_reports_not_connected_before_parsing_arguments() {
    // Grouped by category: each group is short on purpose, so the test stays a
    // readable roster without becoming a copy of the canonical tool listing.
    let name_groups: &[&[&str]] = &[
        &["run_command", "evaluate_function", "run_practice_script"],
        &["get_practice_macro", "set_practice_macro"],
        &["get_context", "get_source_location", "evaluate_expression"],
        &["get_system_info", "read_string", "dump_memory_formatted"],
        &["backtrace", "disassemble", "run_until"],
        &[
            "snapshot",
            "list_functions",
            "list_global_variables",
            "search_memory",
        ],
    ];

    for name in name_groups.iter().flat_map(|group| group.iter().copied()) {
        let context = ToolContext {
            client: ClientSlot::standalone(20000),
            config: Arc::new(test_config()),
            pdf_program: None,
        };
        // Deliberately invalid arguments: the connection check must win.
        match call(name, &context, json!({"timeout": "not-a-number"})).await {
            Err(Error::NotConnected) => {
                assert_eq!(Error::NotConnected.category(), "RuntimeError", "{name}");
            }
            Err(other) => panic!("{name} returned {other:?}"),
            Ok(_) => panic!("{name} must fail without a connection"),
        }
    }
}

#[tokio::test]
async fn evaluate_function_does_not_retry_unrelated_failures() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(1, 0x05, "Var.VALUE(x)"));
        stream
            .write_all(&response_frame(1, 90, &function_payload(0, "no such var")))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    match call(
        "evaluate_function",
        &context,
        json!({"function": "Var.VALUE(x)"}),
    )
    .await
    {
        Err(Error::Function(message)) => assert_eq!(message, "no such var"),
        Err(other) => panic!("expected FunctionError, got {other:?}"),
        Ok(_) => panic!("expected the failure to propagate"),
    }

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}
