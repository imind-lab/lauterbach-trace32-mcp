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
use tokio::sync::Mutex;

use lauterbach_trace32_mcp::config::{Config, Protocol};
use lauterbach_trace32_mcp::error::{ApiFamily, Error};
use lauterbach_trace32_mcp::rcl::RclClient;
use lauterbach_trace32_mcp::tools::practice::{
    MAX_TOOL_TIMEOUT, alias_note, escape_quotes, practice_script_timeout, register_name,
    spr_fallback_note,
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

fn test_config() -> Config {
    Config {
        host: "localhost".to_owned(),
        port: 20000,
        protocol: Protocol::Tcp,
        timeout: Duration::from_secs(60),
        t32_dir: "~/t32".into(),
        hints: None,
        cache_dir: "~/.cache/lauterbach-trace32-mcp".into(),
        verbose: 0,
    }
}

async fn call(name: &str, context: &ToolContext, arguments: Value) -> Result<ToolOutput, Error> {
    let definition = tools::registry()
        .iter()
        .find(|definition| definition.name == name)
        .expect("tool must be registered");
    let fresh = ToolContext {
        client: Arc::clone(&context.client),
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
        client: Arc::new(Mutex::new(Some(connect_client(port).await))),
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
async fn run_practice_script_sends_a_raw_do_command_and_reports_practice_errors() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(1, 0x04, "DO demo.cmm arg1"));
        stream.write_all(&response_frame(1, 0, &[])).await.unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(2, 0x04, "DO bad.cmm"));
        stream
            .write_all(&response_frame(2, 90, &function_payload(0, "script boom")))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: Arc::new(Mutex::new(Some(connect_client(port).await))),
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

// ---------------------------------------------------------------------------
// PRACTICE macros
// ---------------------------------------------------------------------------

#[tokio::test]
async fn get_practice_macro_prints_the_macro_and_reads_the_message() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        // A bare `PRINT` (0x72/0x04) pushes an empty sentinel line into the
        // message area; `T32_GetMessage` (0x76) pops the oldest line, so the
        // tool drains lines until the sentinel arrives before printing the
        // macro (`PRINT &myMacro`) and reading back its `name=value` line.
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(1, 0x04, "PRINT"));
        stream
            .write_all(&response_frame(1, 0, &function_payload(0, "")))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, [2, 0x76, 0x00, 2]);
        stream
            .write_all(&response_frame(2, 0, &message_payload(0, "")))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(3, 0x04, "PRINT &myMacro"));
        stream
            .write_all(&response_frame(3, 0, &function_payload(0, "")))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, [2, 0x76, 0x00, 4]);
        stream
            .write_all(&response_frame(4, 0, &message_payload(0, "myMacro=hello")))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: Arc::new(Mutex::new(Some(connect_client(port).await))),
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
async fn get_practice_macro_drains_stale_fifo_lines_before_reading() {
    // The message area is a FIFO: `T32_GetMessage` pops the *oldest* line,
    // so lines left over from earlier PRINTs/log output would be returned
    // instead of the macro line. The drain loop pops them one by one until
    // the empty sentinel pushed by the bare `PRINT` arrives.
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

        // Two stale lines precede the sentinel.
        for (id, stale) in [(2u8, "old log line 1"), (3, "old log line 2")] {
            let (_, body) = read_tcp_frame(&mut stream).await;
            assert_eq!(body, [2, 0x76, 0x00, id]);
            stream
                .write_all(&response_frame(id, 0, &message_payload(0, stale)))
                .await
                .unwrap();
        }
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, [2, 0x76, 0x00, 4]);
        stream
            .write_all(&response_frame(4, 0, &message_payload(0, "")))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(5, 0x04, "PRINT &myMacro"));
        stream
            .write_all(&response_frame(5, 0, &function_payload(0, "")))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, [2, 0x76, 0x00, 6]);
        stream
            .write_all(&response_frame(6, 0, &message_payload(0, "myMacro=hello")))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: Arc::new(Mutex::new(Some(connect_client(port).await))),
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
async fn get_practice_macro_rejects_an_unrecognized_message_line() {
    // A message that does not start with `<name>=` cannot be parsed into a
    // macro value; the tool must fail rather than guess.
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
        assert_eq!(body, [2, 0x76, 0x00, 2]);
        stream
            .write_all(&response_frame(2, 0, &message_payload(0, "")))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(3, 0x04, "PRINT &myMacro"));
        stream
            .write_all(&response_frame(3, 0, &function_payload(0, "")))
            .await
            .unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, [2, 0x76, 0x00, 4]);
        stream
            .write_all(&response_frame(4, 0, &message_payload(0, "unrelated text")))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: Arc::new(Mutex::new(Some(connect_client(port).await))),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let result = call("get_practice_macro", &context, json!({"name": "myMacro"})).await;
    match result {
        Err(Error::InvalidArgument(message)) => {
            assert!(
                message.contains("unrecognized macro line"),
                "unexpected message: {message}"
            );
        }
        Ok(_) => panic!("expected InvalidArgument, got a result"),
        Err(other) => panic!("expected InvalidArgument, got {other:?}"),
    }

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
        client: Arc::new(Mutex::new(Some(connect_client(port).await))),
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

        // The fallbacks are gated on an AArch64 Register(CurrentEL) probe
        // (exists only on AArch64; a CPU() name list missed A73/A77/Neoverse).
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(2, 0x05, "Register(CurrentEL)"));
        stream
            .write_all(&response_frame(2, 0, &function_payload(0x0002, "2")))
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
        client: Arc::new(Mutex::new(Some(connect_client(port).await))),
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

        // The fallbacks are gated on an AArch64 Register(CurrentEL) probe
        // (exists only on AArch64; a CPU() name list missed A73/A77/Neoverse).
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(2, 0x05, "Register(CurrentEL)"));
        stream
            .write_all(&response_frame(2, 0, &function_payload(0x0002, "2")))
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
        client: Arc::new(Mutex::new(Some(connect_client(port).await))),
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

        // The fallbacks are gated on an AArch64 Register(CurrentEL) probe
        // (exists only on AArch64; a CPU() name list missed A73/A77/Neoverse).
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(2, 0x05, "Register(CurrentEL)"));
        stream
            .write_all(&response_frame(2, 0, &function_payload(0x0002, "2")))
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
        client: Arc::new(Mutex::new(Some(connect_client(port).await))),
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
            client: Arc::new(Mutex::new(None)),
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
        client: Arc::new(Mutex::new(Some(connect_client(port).await))),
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
