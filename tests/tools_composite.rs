// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the composite inspection tools.
//!
//! Pure helpers pin the frozen timeout conversion, pattern search, string
//! truncation, hexdump/instruction block layout, and the `sYmbol.COUNT` note.
//! Loopback tests drive the handlers through a mock RCL server and assert the
//! graceful-degradation rules: `get_context` keeps PC when SP fails,
//! `snapshot` nulls only the failed section, `backtrace` isolates one bad
//! frame symbol, and `run_until` follows `Go.direct` semantics.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use lauterbach_trace32_mcp::config::{Config, Protocol};
use lauterbach_trace32_mcp::error::Error;
use lauterbach_trace32_mcp::rcl::RclClient;
use lauterbach_trace32_mcp::tools::composite::{
    DISASSEMBLE_NOTE, PC_FALLBACK_WARNING, RUN_UNTIL_BREAK_FAILED_NOTE, RUN_UNTIL_TIMEOUT_NOTE,
    check_search_bounds, check_search_span, dump_result, find_subslice, instruction_blocks,
    invalid_source_address, invalid_symbol_filter, resolve_backtrace_depth, run_until_timeout,
    search_address, string_result, symbol_count_expression, symbol_count_note, symbol_count_result,
    valid_source_address, valid_symbol_filter,
};
use lauterbach_trace32_mcp::tools::instance::ClientSlot;
use lauterbach_trace32_mcp::tools::policy::ExecutionPolicy;
use lauterbach_trace32_mcp::tools::practice::MAX_TOOL_TIMEOUT;
use lauterbach_trace32_mcp::tools::{self, ToolContext, ToolOutput};
use lauterbach_trace32_mcp::wire::{Frame, FrameBody};

// ---------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------

#[test]
fn run_until_timeout_defaults_to_ten_seconds_and_clamps() {
    assert_eq!(run_until_timeout(None), Duration::from_secs(10));
    assert_eq!(run_until_timeout(Some(&json!("3"))), Duration::from_secs(3));
    assert_eq!(
        run_until_timeout(Some(&json!(2.5))),
        Duration::from_secs_f64(2.5)
    );
    assert_eq!(run_until_timeout(Some(&json!(0))), Duration::ZERO);
    assert_eq!(run_until_timeout(Some(&json!(-4))), Duration::ZERO);
    assert_eq!(run_until_timeout(Some(&json!("NaN"))), Duration::ZERO);
    assert_eq!(run_until_timeout(Some(&json!("-inf"))), Duration::ZERO);
    // Absurd values clamp to the hard tool-call bound instead of holding the
    // shared client mutex for ~100 years.
    assert_eq!(run_until_timeout(Some(&json!("inf"))), MAX_TOOL_TIMEOUT);
    assert_eq!(run_until_timeout(Some(&json!(1e300))), MAX_TOOL_TIMEOUT);
    assert_eq!(run_until_timeout(Some(&json!(1e6))), MAX_TOOL_TIMEOUT);
    // Non-numeric values are absent and use the default.
    assert_eq!(
        run_until_timeout(Some(&json!(true))),
        Duration::from_secs(10)
    );
    assert_eq!(
        run_until_timeout(Some(&json!(null))),
        Duration::from_secs(10)
    );
    assert_eq!(
        run_until_timeout(Some(&json!("not a number"))),
        Duration::from_secs(10)
    );
}

#[test]
fn find_subslice_reports_the_first_match_without_panicking_on_edges() {
    assert_eq!(find_subslice(b"abcabc", b"abc"), Some(0));
    assert_eq!(find_subslice(b"abcabc", b"bc"), Some(1));
    assert_eq!(find_subslice(b"abcabc", b"cab"), Some(2));
    // Overlapping matches report the earliest start.
    assert_eq!(find_subslice(b"aaaa", b"aaa"), Some(0));
    assert_eq!(find_subslice(b"baaaa", b"aaa"), Some(1));
    // Empty needle, empty haystack, and an oversized needle never match.
    assert_eq!(find_subslice(b"abc", b""), None);
    assert_eq!(find_subslice(b"", b"a"), None);
    assert_eq!(find_subslice(b"", b""), None);
    assert_eq!(find_subslice(b"a", b"ab"), None);
    assert_eq!(find_subslice(b"abc", b"abcd"), None);
}

#[test]
fn search_addresses_parse_with_zero_fallback_and_u64_wrapping() {
    assert_eq!(search_address("0x1000"), 0x1000);
    assert_eq!(search_address("4096"), 4096);
    assert_eq!(search_address("  +0x10 "), 0x10);
    assert_eq!(search_address("not an address"), 0);
    // Negative values wrap through the `as u64` conversion.
    assert_eq!(search_address("-1"), u64::MAX);
    assert_eq!(search_address("-2"), u64::MAX - 1);
}

#[test]
fn search_addresses_resolve_access_class_forms() {
    // Access-class addresses must resolve to their numeric value instead of
    // silently becoming 0 (previously `parse_int` failed on the ':').
    assert_eq!(search_address("D:0x1000"), 0x1000);
    assert_eq!(search_address("P:0x2000"), 0x2000);
    assert_eq!(search_address("cpu0:::0x8000"), 0x8000);
}

#[test]
fn backtrace_depth_resolves_defaults_and_rejects_oversized_requests() {
    use lauterbach_trace32_mcp::error::Error;

    assert!(matches!(resolve_backtrace_depth(None), Ok(20)));
    assert!(matches!(resolve_backtrace_depth(Some(-1)), Ok(20)));
    assert!(matches!(resolve_backtrace_depth(Some(5)), Ok(5)));
    assert!(matches!(resolve_backtrace_depth(Some(1024)), Ok(1024)));
    match resolve_backtrace_depth(Some(2000)) {
        Err(Error::InvalidArgument(message)) => {
            assert!(message.contains("depth"), "message={message}");
        }
        other => panic!("expected InvalidArgument, got {other:?}"),
    }
}

#[test]
fn search_span_checks_bound_the_scan_range() {
    use lauterbach_trace32_mcp::error::Error;

    assert!(check_search_span(0x1000, 0x2000).is_ok());
    assert!(check_search_span(0, 16 * 1024 * 1024).is_ok());
    // Inverted ranges are handled by the caller (found=false), not here.
    assert!(check_search_span(0x2000, 0x1000).is_ok());
    match check_search_span(0, u64::MAX) {
        Err(Error::InvalidArgument(message)) => {
            assert!(message.contains("range"), "message={message}");
        }
        other => panic!("expected InvalidArgument, got {other:?}"),
    }
}

#[test]
fn search_bounds_reject_addresses_above_the_remote_api_word() {
    use lauterbach_trace32_mcp::error::Error;

    assert!(check_search_bounds(0, u32::MAX as u64).is_ok());
    match check_search_bounds(u32::MAX as u64 + 1, u32::MAX as u64 + 1) {
        Err(Error::InvalidArgument(message)) => {
            assert!(message.contains("32-bit"), "message={message}");
        }
        other => panic!("expected InvalidArgument, got {other:?}"),
    }
}

#[test]
fn dump_result_renders_sixteen_byte_rows_with_padded_hex_and_ascii() {
    let data = b"0123456789abcdefwxyz";
    let value = dump_result("D:0x1000", 0x1000, data);
    assert_eq!(value["address"], json!("D:0x1000"));
    assert_eq!(value["length"], json!(20));

    let dump = value["dump"].as_str().expect("dump must be a string");
    let lines: Vec<&str> = dump.split('\n').collect();
    assert_eq!(lines.len(), 2, "20 bytes need two rows: {dump:?}");

    assert!(lines[0].starts_with("00001000  "));
    assert!(lines[0].ends_with("|0123456789abcdef|"));
    assert_eq!(
        lines[0].find("  |").unwrap(),
        8 + 2 + 48,
        "hex column is left-aligned to 48 characters: {:?}",
        lines[0]
    );
    assert!(lines[1].starts_with("00001010  "));
    assert!(lines[1].ends_with("|wxyz|"));
    assert_eq!(lines[1].find("  |").unwrap(), 8 + 2 + 48);

    // Non-printable bytes become dots (0x20 stays a space); the empty dump is
    // empty.
    let value = dump_result("0x0", 0, &[0x41, 0x00, 0x7f, 0x20]);
    assert_eq!(
        value["dump"],
        json!("00000000  41 00 7f 20                                       |A.. |")
    );
    assert_eq!(dump_result("0x0", 0, &[])["dump"], json!(""));
}

#[test]
fn string_result_truncates_by_unicode_scalars_and_counts_bytes() {
    let value = string_result("D:0x20000000", "héllo", 4);
    assert_eq!(value["address"], json!("D:0x20000000"));
    assert_eq!(value["string"], json!("héll"));
    // h(1) + é(2) + l(1) + l(1) = 5 bytes.
    assert_eq!(value["length"], json!(5));

    let value = string_result("0x0", "a😀b", 2);
    assert_eq!(value["string"], json!("a😀"));
    assert_eq!(value["length"], json!(5));

    let value = string_result("0x0", "abc", 0);
    assert_eq!(value["string"], json!(""));
    assert_eq!(value["length"], json!(0));
}

#[test]
fn instruction_blocks_split_four_bytes_with_minimal_addresses() {
    // A torn trailing block is not an instruction (AArch64 instructions are
    // exactly four bytes), so it is dropped rather than rendered as a
    // short hex block that disagrees with `count`.
    assert_eq!(
        instruction_blocks(0x1000, &[1, 2, 3, 4, 5, 6]),
        vec![json!({"address": "0x1000", "hex": "01020304"})]
    );
    assert_eq!(instruction_blocks(0x0, &[]), Vec::<Value>::new());
}

#[test]
fn symbol_count_expression_note_and_result_are_frozen() {
    assert_eq!(symbol_count_expression("main*"), "sYmbol.COUNT(\"main*\")");
    assert_eq!(
        symbol_count_note("main*", "functions"),
        "TRACE32 PRACTICE provides no indexed symbol iteration, so `items` is always empty. \
         `count` = sYmbol.COUNT(\"main*\") counts ALL symbol types matching the filter \
         (functions, variables and labels alike), not the number of functions. Use \
         query_symbol_by_name to look up individual symbols."
    );
    assert_eq!(
        symbol_count_result("g_*", 7, "global variables"),
        json!({
            "count": 7,
            "filter": "g_*",
            "items": [],
            "note": symbol_count_note("g_*", "global variables"),
        })
    );
}

#[test]
fn symbol_filters_allow_scope_paths_and_wildcards_only() {
    for allowed in [
        "main*",
        "g_*",
        "module\\*",
        "a?b",
        "ns::name",
        "c::f",
        "x-y",
        "a<b>",
        "$sym",
        "a/b",
    ] {
        assert!(valid_symbol_filter(allowed), "{allowed:?} must be allowed");
    }
    for rejected in [
        "x')||1||('x",
        "main'",
        "\"x\"",
        "a b",
        "f(1)",
        "a+b",
        "a;b",
        "a&b",
    ] {
        assert!(
            !valid_symbol_filter(rejected),
            "{rejected:?} must be rejected"
        );
    }
    // An empty filter carries no characters to reject; the handler's default
    // is `"*"` and an explicit empty string simply matches everything.
    assert!(valid_symbol_filter(""));
    let error = invalid_symbol_filter("x')||1||('x");
    let message = error.to_string();
    assert!(
        message.contains("invalid symbol filter: \"x')||1||('x\""),
        "{message}"
    );
    assert!(
        message.contains("'_ . : * ? - < > $ \\ /' characters"),
        "{message}"
    );
}

#[test]
fn source_addresses_allow_symbols_offsets_and_indexes_only() {
    for allowed in [
        "main",
        "main+0x10",
        "main-4",
        "module\\func",
        "ns::name",
        "arr[3]",
        "0x1000",
        "D:0x1000",
        "a.b.c",
        "a*b",
        "a?b",
        "a<b>",
        "$sym",
        "a/b",
    ] {
        assert!(valid_source_address(allowed), "{allowed:?} must be allowed");
    }
    for rejected in [
        "0)+SomeSideEffectFn()+(0",
        "main)",
        "f(1)",
        "a,b",
        "a b",
        "\"x\"",
        "a;b",
        "a=b",
        "a&b",
        "a|b",
        "a!b",
        "a%b",
        "a^b",
        "a~b",
        "a@b",
        "a#b",
        "",
    ] {
        assert!(
            !valid_source_address(rejected),
            "{rejected:?} must be rejected"
        );
    }
    let error = invalid_source_address("0)+SomeSideEffectFn()+(0");
    let message = error.to_string();
    assert!(
        message.contains("invalid source address: \"0)+SomeSideEffectFn()+(0\""),
        "{message}"
    );
    assert!(
        message.contains("'_ . : * ? - + < > $ \\ / [ ]' characters"),
        "{message}"
    );
}

#[test]
fn disassemble_texts_are_frozen() {
    assert_eq!(
        DISASSEMBLE_NOTE,
        "Raw instruction bytes. TRACE32 PRACTICE does not expose a disassembly text function. \
         AArch64 targets are decoded by the server: each instruction gains a text field with \
         the mnemonic; other architectures must be decoded by the caller from the cpu field."
    );
    assert_eq!(
        PC_FALLBACK_WARNING,
        "Could not read PC register; address defaulted to 0x0. Halt the target before \
         disassembling."
    );
    assert_eq!(
        RUN_UNTIL_TIMEOUT_NOTE,
        "run_until timed out; the target was halted and the current pc/function is shown \
         above. If pc is not near the target address, execution did not reach it (often \
         stuck in a wait/poll loop): analyze the current location instead of blindly retrying \
         or resetting the target."
    );
    assert_eq!(
        RUN_UNTIL_BREAK_FAILED_NOTE,
        "run_until timed out and the follow-up break_ failed, so the target may still be \
         running. Check get_state and call break_ before reading registers/memory."
    );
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

fn read_tcp_frame_sync_header(header: &[u8]) -> (usize, u32) {
    let length = u32::from_le_bytes(header[0..4].try_into().unwrap()) as usize;
    let message_type = u32::from_le_bytes(header[4..8].try_into().unwrap());
    (length, message_type)
}

/// Read one TCP frame, returning `None` on a clean EOF.
async fn try_read_tcp_frame(stream: &mut TcpStream) -> Option<(u32, Vec<u8>)> {
    let mut header = [0u8; 8];
    if stream.read_exact(&mut header).await.is_err() {
        return None;
    }
    let (length, message_type) = read_tcp_frame_sync_header(&header);

    let mut data = vec![0u8; length];
    if stream.read_exact(&mut data).await.is_err() {
        return None;
    }
    let padded = (8 + length + 7) & !7;
    let padding = padded - 8 - length;
    if padding > 0 {
        let mut pad = vec![0u8; padding];
        let _ = stream.read_exact(&mut pad).await;
    }
    Some((message_type, data))
}

async fn read_tcp_frame(stream: &mut TcpStream) -> (u32, Vec<u8>) {
    try_read_tcp_frame(stream)
        .await
        .expect("the mock server expected another request frame")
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

fn json_output(output: ToolOutput) -> Value {
    match output {
        ToolOutput::Json(value) => value,
        ToolOutput::Text(text) => panic!("expected a JSON result, got text {text:?}"),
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

/// One decoded client request, enough for the composite tests.
#[derive(Debug, Clone)]
struct Request {
    id: u8,
    command: u8,
    option: u8,
    text: String,
    address: u32,
    size: u16,
}

fn parse_request(body: &[u8]) -> Request {
    assert!(body.len() >= 4, "RCL request is too short: {body:?}");
    let command = body[1];
    let option = body[2];
    let id = body[3];
    let (text, address, size) = match command {
        0x72 => {
            // Compact text request: BufferSize:u32 starts at offset 4 and the
            // NUL-terminated text at offset 8. Long16 is not used by these
            // short tool commands but is handled for completeness.
            let text_start = if body[0] == 0 && body.len() >= 10 {
                10
            } else {
                8
            };
            let bytes = &body[text_start..];
            let end = bytes
                .iter()
                .position(|byte| *byte == 0)
                .unwrap_or(bytes.len());
            (String::from_utf8_lossy(&bytes[..end]).into_owned(), 0, 0)
        }
        0x74 if option == 0x30 => {
            let address = u32::from_le_bytes(body[4..8].try_into().unwrap());
            let size = u16::from_le_bytes(body[10..12].try_into().unwrap());
            (String::new(), address, size)
        }
        _ => (String::new(), 0, 0),
    };
    Request {
        id,
        command,
        option,
        text,
        address,
        size,
    }
}

/// Serve requests until the client disconnects, delegating each response.
async fn run_server(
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

/// Hand-written `0x04`/`0x05` response payload.
fn function_payload(result_type: u32, text: &str) -> Vec<u8> {
    let mut payload = Vec::with_capacity(8 + text.len());
    payload.extend_from_slice(&result_type.to_le_bytes());
    payload.extend_from_slice(&(text.len() as u32).to_le_bytes());
    payload.extend_from_slice(text.as_bytes());
    payload
}

fn note_requests(log: &StdMutex<Vec<String>>, text: String) {
    log.lock().unwrap().push(text);
}

// ---------------------------------------------------------------------------
// get_context
// ---------------------------------------------------------------------------

#[tokio::test]
async fn get_context_keeps_pc_when_the_sp_read_fails() {
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        match (request.command, request.option) {
            (0x74, 0x10) => (0, vec![2]),
            (0x72, _) => match request.text.as_str() {
                "Register(PC)" => (0, function_payload(0x0008, "389504")),
                "Register(SP)" => (90, function_payload(0, "unknown register name")),
                "Register(LR)" => (0, function_payload(0x0008, "389376")),
                "CPU()" => (0, function_payload(0, "Cortex-A53")),
                text if text.starts_with("sYmbol.FUNCTION(") => (0, function_payload(0, "main")),
                text if text.starts_with("sYmbol.SOURCEFILE(") => {
                    (0, function_payload(0, "main.c"))
                }
                text if text.starts_with("sYmbol.SOURCELINE(") => {
                    (0, function_payload(0x0008, "42"))
                }
                _ => (90, function_payload(0, "unexpected request")),
            },
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call("get_context", &context, json!({"core": 3}))
        .await
        .expect("get_context must not fail on a sub-query error");
    assert_eq!(
        json_output(output),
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

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

// ---------------------------------------------------------------------------
// snapshot
// ---------------------------------------------------------------------------

#[tokio::test]
async fn snapshot_nulls_only_the_failed_section_and_ignores_non_bool_registers() {
    let log = Arc::new(StdMutex::new(Vec::new()));
    let server_log = Arc::clone(&log);
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, move |request| {
        note_requests(
            &server_log,
            format!("{} {} {}", request.command, request.option, request.text),
        );
        match (request.command, request.option) {
            (0x74, 0x10) => (0, vec![2]),
            // Breakpoint listing uses raw payload text (not the PRACTICE
            // layout), so the failure is a BreakpointError.
            (0x74, 0x64) => (90, b"list failed".to_vec()),
            (0x72, _) => match request.text.as_str() {
                "Register(PC)" => (0, function_payload(0x0008, "389504")),
                "Register(SP)" => (0, function_payload(0x0008, "32768")),
                "Register(LR)" => (0, function_payload(0x0008, "389376")),
                "CPU()" => (0, function_payload(0, "Cortex-A53")),
                "CPUFAMILY()" => (0, function_payload(0, "ARM")),
                "SYSTEM.BIGENDIAN()" => (0, function_payload(0x0001, "FALSE()")),
                "Frame.Up" => (90, function_payload(0, "no more frames")),
                text if text.starts_with("sYmbol.FUNCTION(") => (0, function_payload(0, "main")),
                text if text.starts_with("sYmbol.SOURCEFILE(") => {
                    (0, function_payload(0, "main.c"))
                }
                text if text.starts_with("sYmbol.SOURCELINE(") => {
                    (0, function_payload(0x0008, "42"))
                }
                _ => (90, function_payload(0, "unexpected request")),
            },
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    // Only a JSON boolean `true` enables registers; the string "true" does not.
    let output = call("snapshot", &context, json!({"include_registers": "true"}))
        .await
        .expect("snapshot must not fail on sub-query errors");
    let value = json_output(output);

    assert_eq!(value["breakpoints"], Value::Null);
    assert_eq!(value["context"]["pc"], json!("0x5f180"));
    assert_eq!(value["context"]["state"], json!(2));
    // Frame.Up fails after the first frame, so the backtrace stops there.
    assert_eq!(value["backtrace"]["depth"], json!(1));
    assert_eq!(value["backtrace"]["truncated"], json!(false));
    assert_eq!(value["system_info"]["cpu"], json!("Cortex-A53"));
    assert_eq!(value["system_info"]["big_endian"], json!(false));
    assert!(
        value.get("registers").is_none(),
        "a non-boolean include_registers must not add the key: {value}"
    );
    assert!(
        !log.lock()
            .unwrap()
            .iter()
            .any(|request| request.contains("Register.LIST")),
        "registers must not be enumerated when include_registers is not true"
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

// ---------------------------------------------------------------------------
// backtrace
// ---------------------------------------------------------------------------

#[tokio::test]
async fn backtrace_isolates_one_bad_frame_symbol_and_restores_the_stack() {
    let log = Arc::new(StdMutex::new(Vec::new()));
    let server_log = Arc::clone(&log);
    let pc_calls = Arc::new(AtomicUsize::new(0));
    let server_pc_calls = Arc::clone(&pc_calls);
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, move |request| {
        note_requests(&server_log, request.text.clone());
        match request.text.as_str() {
            "Register(PC)" => {
                let call = server_pc_calls.fetch_add(1, Ordering::SeqCst);
                if call == 0 {
                    (0, function_payload(0x0008, "4096"))
                } else {
                    (0, function_payload(0x0008, "8192"))
                }
            }
            "Frame.Up" => (0, Vec::new()),
            "Frame.Down" => (0, Vec::new()),
            "sYmbol.FUNCTION(D:0x1000)" => (90, function_payload(0, "no symbol")),
            "sYmbol.SOURCEFILE(D:0x1000)" => (0, function_payload(0, "boot.c")),
            "sYmbol.SOURCELINE(D:0x1000)" => (0, function_payload(0x0008, "10")),
            "sYmbol.FUNCTION(D:0x2000)" => (0, function_payload(0, "caller")),
            "sYmbol.SOURCEFILE(D:0x2000)" => (0, function_payload(0, "main.c")),
            "sYmbol.SOURCELINE(D:0x2000)" => (0, function_payload(0x0008, "50")),
            _ => (90, function_payload(0, "unexpected request")),
        }
    })
    .await;

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call("backtrace", &context, json!({"depth": 2}))
        .await
        .expect("backtrace must not fail on frame errors");
    assert_eq!(
        json_output(output),
        json!({
            "depth": 2,
            "frames": [
                {
                    "address": "0x1000",
                    "frame": 0,
                    "function": null,
                    "source_file": "boot.c",
                    "source_line": 10,
                },
                {
                    "address": "0x2000",
                    "frame": 1,
                    "function": "caller",
                    "source_file": "main.c",
                    "source_line": 50,
                },
            ],
            "truncated": true,
        })
    );

    let texts = log.lock().unwrap().clone();
    assert_eq!(
        texts
            .iter()
            .filter(|text| text.as_str() == "Frame.Up")
            .count(),
        1,
        "one successful Frame.Up moves to the second frame: {texts:?}"
    );
    assert_eq!(
        texts
            .iter()
            .filter(|text| text.as_str() == "Frame.Down")
            .count(),
        1,
        "exactly one Frame.Down restores the original frame: {texts:?}"
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn backtrace_keeps_restoring_frames_when_one_restore_fails() {
    // A failed Frame.Down must not stop the restore loop: every raised frame
    // has to come back down, otherwise the target-side frame context leaks
    // into later tools.
    let server_pc_calls = Arc::new(AtomicUsize::new(0));
    let server_down_calls = Arc::new(AtomicUsize::new(0));
    let server_log = Arc::new(StdMutex::new(Vec::<String>::new()));
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, {
        let server_log = Arc::clone(&server_log);
        let server_pc_calls = Arc::clone(&server_pc_calls);
        let server_down_calls = Arc::clone(&server_down_calls);
        move |request| {
            note_requests(&server_log, request.text.clone());
            match request.text.as_str() {
                "Register(PC)" => {
                    let call = server_pc_calls.fetch_add(1, Ordering::SeqCst);
                    if call == 0 {
                        (0, function_payload(0x0008, "4096"))
                    } else {
                        (0, function_payload(0x0008, "8192"))
                    }
                }
                "Frame.Up" => (0, Vec::new()),
                "Frame.Down" => {
                    // The first restore fails; the second must still run.
                    if server_down_calls.fetch_add(1, Ordering::SeqCst) == 0 {
                        (90, function_payload(0, "restore error"))
                    } else {
                        (0, Vec::new())
                    }
                }
                "sYmbol.FUNCTION(D:0x1000)" => (90, function_payload(0, "no symbol")),
                "sYmbol.SOURCEFILE(D:0x1000)" => (0, function_payload(0, "boot.c")),
                "sYmbol.SOURCELINE(D:0x1000)" => (0, function_payload(0x0008, "10")),
                "sYmbol.FUNCTION(D:0x2000)" => (0, function_payload(0, "caller")),
                "sYmbol.SOURCEFILE(D:0x2000)" => (0, function_payload(0, "main.c")),
                "sYmbol.SOURCELINE(D:0x2000)" => (0, function_payload(0x0008, "50")),
                _ => (90, function_payload(0, "unexpected request")),
            }
        }
    })
    .await;

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call("backtrace", &context, json!({"depth": 3}))
        .await
        .expect("backtrace must not fail on frame errors");
    assert_eq!(json_output(output)["depth"], json!(3));

    let texts = server_log.lock().unwrap().clone();
    let down_calls = texts
        .iter()
        .filter(|text| text.as_str() == "Frame.Down")
        .count();
    assert_eq!(
        down_calls, 2,
        "the restore loop must attempt every frame even after one failure: {texts:?}"
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

fn location_responses(request: &Request) -> Option<(u8, Vec<u8>)> {
    match request.text.as_str() {
        "Register(PC)" => Some((0, function_payload(0x0008, "389504"))),
        "sYmbol.FUNCTION(D:0x5f180)" => Some((0, function_payload(0, "main"))),
        "sYmbol.SOURCEFILE(D:0x5f180)" => Some((0, function_payload(0, "main.c"))),
        "sYmbol.SOURCELINE(D:0x5f180)" => Some((0, function_payload(0x0008, "42"))),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// run_until
// ---------------------------------------------------------------------------

#[tokio::test]
async fn run_until_zero_timeout_skips_polling_and_halts_through_break() {
    let log = Arc::new(StdMutex::new(Vec::new()));
    let server_log = Arc::clone(&log);
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, move |request| {
        note_requests(&server_log, request.text.clone());
        if let Some(response) = location_responses(request) {
            return response;
        }
        match (request.command, request.option) {
            (0x72, _) => match request.text.as_str() {
                "Go.direct main" => (0, Vec::new()),
                "Break" => (0, Vec::new()),
                _ => (90, function_payload(0, "unexpected request")),
            },
            (0x74, 0x10) => (0, vec![2]),
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call(
        "run_until",
        &context,
        json!({"target": "main", "timeout": 0}),
    )
    .await
    .expect("run_until must succeed on timeout");
    assert_eq!(
        json_output(output),
        json!({
            "function": "main",
            "note": RUN_UNTIL_TIMEOUT_NOTE,
            "pc": "0x5f180",
            "reached": false,
            "source_file": "main.c",
            "source_line": 42,
            "status": "timeout",
            "target": "main",
        })
    );
    assert!(
        !log.lock().unwrap().iter().any(|text| text.is_empty()),
        "a zero timeout must not poll the target state"
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn run_until_reports_reached_when_polling_observes_halted() {
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        if let Some(response) = location_responses(request) {
            return response;
        }
        match (request.command, request.option) {
            (0x72, _) => match request.text.as_str() {
                "Go.direct main" => (0, Vec::new()),
                _ => (90, function_payload(0, "unexpected request")),
            },
            (0x74, 0x10) => (0, vec![2]),
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call(
        "run_until",
        &context,
        json!({"target": "main", "timeout": 1.0}),
    )
    .await
    .expect("run_until must succeed");
    assert_eq!(
        json_output(output),
        json!({
            "function": "main",
            "pc": "0x5f180",
            "reached": true,
            "source_file": "main.c",
            "source_line": 42,
            "target": "main",
        })
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn run_until_reports_not_reached_when_another_breakpoint_stops_it_early() {
    // Live-observed 2026-12-17: a leftover breakpoint at main (0x78dd0) stopped
    // execution while run_until targeted 0xb1c6c. The old code treated any
    // halted state as reached=true, so the agent received a self-contradictory
    // result (reached true while pc was another function) and spent extra
    // rounds checking state, context, and breakpoints before it could continue.
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        if let Some(response) = location_responses(request) {
            return response;
        }
        match (request.command, request.option) {
            (0x72, _) => match request.text.as_str() {
                "Go.direct 0xb1c6c" => (0, Vec::new()),
                _ => (90, function_payload(0, "unexpected request")),
            },
            (0x74, 0x10) => (0, vec![2]),
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call(
        "run_until",
        &context,
        json!({"target": "0xb1c6c", "timeout": 1.0}),
    )
    .await
    .expect("stopping at another breakpoint is a successful result, not an error");
    let value = json_output(output);
    assert_eq!(value["reached"], json!(false), "{value}");
    assert_eq!(value["status"], json!("stopped_elsewhere"), "{value}");
    assert_eq!(value["pc"], json!("0x5f180"), "{value}");
    assert_eq!(value["target"], json!("0xb1c6c"), "{value}");
    let note = value["note"]
        .as_str()
        .expect("note must explain the wrong stop")
        .to_ascii_lowercase();
    assert!(
        note.contains("before reaching") || note.contains("not reached"),
        "note must say the target was not reached: {note}"
    );
    assert!(
        note.contains("breakpoint") && note.contains("list_breakpoints"),
        "note must point at the conflicting breakpoint and list_breakpoints: {note}"
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn run_until_breaks_and_retries_when_the_target_is_already_running() {
    let log = Arc::new(StdMutex::new(Vec::new()));
    let server_log = Arc::clone(&log);
    let go_direct = Arc::new(AtomicUsize::new(0));
    let server_go_direct = Arc::clone(&go_direct);
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, move |request| {
        note_requests(&server_log, request.text.clone());
        if let Some(response) = location_responses(request) {
            return response;
        }
        match (request.command, request.option) {
            (0x72, _) => match request.text.as_str() {
                "Go.direct main" => {
                    let call = server_go_direct.fetch_add(1, Ordering::SeqCst);
                    if call == 0 {
                        (90, function_payload(0, "target running"))
                    } else {
                        (0, Vec::new())
                    }
                }
                "Break" => (0, Vec::new()),
                _ => (90, function_payload(0, "unexpected request")),
            },
            (0x74, 0x10) => (0, vec![2]),
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call(
        "run_until",
        &context,
        json!({"target": "main", "timeout": 1.0}),
    )
    .await
    .expect("run_until must retry after breaking a running target");
    assert_eq!(json_output(output)["reached"], json!(true));

    let texts = log.lock().unwrap().clone();
    assert_eq!(
        texts
            .iter()
            .filter(|text| text.as_str() == "Go.direct main")
            .count(),
        2,
        "Go.direct is retried after Break: {texts:?}"
    );
    assert!(texts.iter().any(|text| text == "Break"));

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn run_until_retries_a_transiently_rejected_initial_break() {
    // The first `Break` after a rejected `Go.direct` can itself be rejected
    // transiently on a degraded link; a single attempt would leave the target
    // running. The initial-halt path shares the bounded retry.
    let log = Arc::new(StdMutex::new(Vec::new()));
    let server_log = Arc::clone(&log);
    let go_direct = Arc::new(AtomicUsize::new(0));
    let server_go_direct = Arc::clone(&go_direct);
    let breaks = Arc::new(AtomicUsize::new(0));
    let server_breaks = Arc::clone(&breaks);
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, move |request| {
        note_requests(&server_log, request.text.clone());
        if let Some(response) = location_responses(request) {
            return response;
        }
        match (request.command, request.option) {
            (0x72, _) => match request.text.as_str() {
                "Go.direct main" => {
                    let call = server_go_direct.fetch_add(1, Ordering::SeqCst);
                    if call == 0 {
                        (90, function_payload(0, "target running"))
                    } else {
                        (0, Vec::new())
                    }
                }
                "Break" => {
                    let attempt = server_breaks.fetch_add(1, Ordering::SeqCst);
                    if attempt == 0 {
                        // Transient rejection on the degraded link.
                        (90, function_payload(0, "target running"))
                    } else {
                        (0, Vec::new())
                    }
                }
                _ => (90, function_payload(0, "unexpected request")),
            },
            (0x74, 0x10) => (0, vec![2]),
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call(
        "run_until",
        &context,
        json!({"target": "main", "timeout": 1.0}),
    )
    .await
    .expect("run_until must retry the transiently rejected Break");
    assert_eq!(json_output(output)["reached"], json!(true));

    let texts = log.lock().unwrap().clone();
    assert_eq!(
        texts.iter().filter(|text| text.as_str() == "Break").count(),
        2,
        "the first Break rejection is retried: {texts:?}"
    );
    assert_eq!(
        texts
            .iter()
            .filter(|text| text.as_str() == "Go.direct main")
            .count(),
        2,
        "Go.direct is retried only after the Break succeeded: {texts:?}"
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn run_until_does_not_retry_a_non_transient_initial_break() {
    // A `Break` that fails for a reason other than the transient
    // "target running" rejection (here a generic command failure) is
    // reported after one attempt: retrying it would hold the instance lock
    // for several client timeouts with no chance of succeeding.
    let log = Arc::new(StdMutex::new(Vec::new()));
    let server_log = Arc::clone(&log);
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, move |request| {
        note_requests(&server_log, request.text.clone());
        if let Some(response) = location_responses(request) {
            return response;
        }
        match (request.command, request.option) {
            (0x72, _) => match request.text.as_str() {
                "Go.direct main" => (90, function_payload(0, "target running")),
                "Break" => (90, function_payload(0, "cannot halt")),
                _ => (90, function_payload(0, "unexpected request")),
            },
            (0x74, 0x10) => (0, vec![2]),
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    match call(
        "run_until",
        &context,
        json!({"target": "main", "timeout": 1.0}),
    )
    .await
    {
        Err(Error::Command(message)) => {
            assert!(message.contains("cannot halt"), "{message}");
        }
        Err(other) => panic!("expected CommandError, got {other:?}"),
        Ok(_) => panic!("a refused halt must fail the call"),
    }

    let texts = log.lock().unwrap().clone();
    assert_eq!(
        texts.iter().filter(|text| text.as_str() == "Break").count(),
        1,
        "a non-transient Break failure is not retried: {texts:?}"
    );
    assert_eq!(
        texts
            .iter()
            .filter(|text| text.as_str() == "Go.direct main")
            .count(),
        1,
        "Go.direct is not retried after a non-transient Break failure: {texts:?}"
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn run_until_falls_back_to_go_for_other_start_failures() {
    let log = Arc::new(StdMutex::new(Vec::new()));
    let server_log = Arc::clone(&log);
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, move |request| {
        note_requests(&server_log, request.text.clone());
        if let Some(response) = location_responses(request) {
            return response;
        }
        match (request.command, request.option) {
            (0x72, _) => match request.text.as_str() {
                "Go.direct main" => (90, function_payload(0, "unknown command")),
                "Go" => (0, Vec::new()),
                _ => (90, function_payload(0, "unexpected request")),
            },
            (0x74, 0x10) => (0, vec![2]),
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call(
        "run_until",
        &context,
        json!({"target": "main", "timeout": 1.0}),
    )
    .await
    .expect("run_until must fall back to Go");
    assert_eq!(json_output(output)["reached"], json!(true));
    assert!(
        log.lock().unwrap().iter().any(|text| text == "Go"),
        "Go.direct failures other than target-running fall back to Go"
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn run_until_notes_a_failed_follow_up_break() {
    let log = Arc::new(StdMutex::new(Vec::new()));
    let server_log = Arc::clone(&log);
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, move |request| {
        note_requests(&server_log, request.text.clone());
        if let Some(response) = location_responses(request) {
            return response;
        }
        match (request.command, request.option) {
            (0x72, _) => match request.text.as_str() {
                "Go.direct main" => (0, Vec::new()),
                "Break" => (90, function_payload(0, "cannot halt")),
                _ => (90, function_payload(0, "unexpected request")),
            },
            (0x74, 0x10) => (0, vec![2]),
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call(
        "run_until",
        &context,
        json!({"target": "main", "timeout": 0}),
    )
    .await
    .expect("a failed follow-up break is still a successful tool result");
    assert_eq!(
        json_output(output),
        json!({
            "note": RUN_UNTIL_BREAK_FAILED_NOTE,
            "reached": false,
            "status": "timeout",
            "target": "main",
        })
    );
    // "cannot halt" has no transient-rejection marker: a non-transient
    // failure is reported immediately instead of holding the instance lock
    // for several more client timeouts.
    assert_eq!(
        log.lock()
            .unwrap()
            .iter()
            .filter(|text| text.as_str() == "Break")
            .count(),
        1,
        "a non-transient Break failure is not retried"
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn run_until_retries_the_follow_up_break_until_it_halts() {
    let log = Arc::new(StdMutex::new(Vec::new()));
    let server_log = Arc::clone(&log);
    let break_calls = Arc::new(AtomicUsize::new(0));
    let server_break = Arc::clone(&break_calls);
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, move |request| {
        note_requests(&server_log, request.text.clone());
        if let Some(response) = location_responses(request) {
            return response;
        }
        match (request.command, request.option) {
            (0x72, _) => match request.text.as_str() {
                "Go.direct main" => (0, Vec::new()),
                // Fail the first two attempts with the transient
                // "target running" rejection (as observed with a
                // busy/degraded debugger), succeed on the third.
                "Break" => {
                    if server_break.fetch_add(1, Ordering::SeqCst) < 2 {
                        (90, function_payload(0, "target running"))
                    } else {
                        (0, Vec::new())
                    }
                }
                _ => (90, function_payload(0, "unexpected request")),
            },
            (0x74, 0x10) => (0, vec![2]),
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call(
        "run_until",
        &context,
        json!({"target": "main", "timeout": 0}),
    )
    .await
    .expect("a transient Break rejection must not leave the target running");
    assert_eq!(
        json_output(output),
        json!({
            "function": "main",
            "note": RUN_UNTIL_TIMEOUT_NOTE,
            "pc": "0x5f180",
            "reached": false,
            "source_file": "main.c",
            "source_line": 42,
            "status": "timeout",
            "target": "main",
        })
    );
    assert_eq!(
        break_calls.load(Ordering::SeqCst),
        3,
        "Break is attempted until it succeeds (bounded at 3)"
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

// ---------------------------------------------------------------------------
// disassemble
// ---------------------------------------------------------------------------

#[tokio::test]
async fn disassemble_falls_back_to_address_zero_when_pc_is_unreadable() {
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        match (request.command, request.option) {
            (0x72, _) => match request.text.as_str() {
                "Register(PC)" => (90, function_payload(0, "target running")),
                "CPU()" => (90, function_payload(0, "cpu failed")),
                _ => (90, function_payload(0, "unexpected request")),
            },
            (0x74, 0x30) => {
                assert_eq!(request.address, 0, "PC fallback reads address 0x0");
                assert_eq!(request.size, 40, "the default count is 10 instructions");
                (0, vec![0x1f, 0x20, 0x03, 0xd5, 0xc0, 0x03, 0x5f, 0xd6])
            }
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call("disassemble", &context, json!({}))
        .await
        .expect("disassemble must fall back to 0x0");
    assert_eq!(
        json_output(output),
        json!({
            "count": 2,
            "cpu": null,
            "instructions": [
                {"address": "0x0", "hex": "1f2003d5"},
                {"address": "0x4", "hex": "c0035fd6"},
            ],
            "note": DISASSEMBLE_NOTE,
            "pc_fallback": true,
            "start_address": "0x0",
            "warning": PC_FALLBACK_WARNING,
        })
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn disassemble_decodes_instructions_on_aarch64_targets() {
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        match (request.command, request.option) {
            (0x72, _) => match request.text.as_str() {
                "Register(PC)" => (0, function_payload(0x0008, "389140")),
                "CPU()" => (0, function_payload(0, "Cortex-A53")),
                _ => (90, function_payload(0, "unexpected request")),
            },
            (0x74, 0x30) => {
                assert_eq!(request.address, 389140);
                assert_eq!(request.size, 40);
                (0, vec![0x1f, 0x20, 0x03, 0xd5, 0xc0, 0x03, 0x5f, 0xd6])
            }
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call("disassemble", &context, json!({}))
        .await
        .expect("disassemble must succeed");
    assert_eq!(
        json_output(output),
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

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn disassemble_does_not_decode_when_cpu_is_not_aarch64() {
    // Same harness as the AArch64 decode test, but CPU() returns "Cortex-M4":
    // instructions must stay byte-only (no "text" keys), and the note is
    // unchanged.
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        match (request.command, request.option) {
            (0x72, _) => match request.text.as_str() {
                "Register(PC)" => (0, function_payload(0x0008, "389140")),
                "CPU()" => (0, function_payload(0, "Cortex-M4")),
                _ => (90, function_payload(0, "unexpected request")),
            },
            (0x74, 0x30) => {
                assert_eq!(request.address, 389140);
                assert_eq!(request.size, 40);
                (0, vec![0x1f, 0x20, 0x03, 0xd5, 0xc0, 0x03, 0x5f, 0xd6])
            }
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call("disassemble", &context, json!({}))
        .await
        .expect("disassemble must succeed");
    assert_eq!(
        json_output(output),
        json!({
            "count": 2,
            "cpu": "\"Cortex-M4\"",
            "instructions": [
                {"address": "0x5f014", "hex": "1f2003d5"},
                {"address": "0x5f018", "hex": "c0035fd6"},
            ],
            "note": DISASSEMBLE_NOTE,
            "start_address": "0x5f014",
        })
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn read_string_evaluates_the_data_string_and_truncates_scalars() {
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        match (request.command, request.option) {
            (0x72, _) => match request.text.as_str() {
                "Data.STRing(D:0x20000000)" => (0, function_payload(0, "héllo")),
                _ => (90, function_payload(0, "unexpected request")),
            },
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call(
        "read_string",
        &context,
        json!({"address": "D:0x20000000", "max_length": 4}),
    )
    .await
    .expect("read_string must succeed");
    assert_eq!(
        json_output(output),
        json!({"address": "D:0x20000000", "length": 5, "string": "héll"})
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

// ---------------------------------------------------------------------------
// evaluate_expression / get_system_info / get_source_location
// ---------------------------------------------------------------------------

#[tokio::test]
async fn evaluate_expression_turns_a_value_failure_into_a_successful_null() {
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        match (request.command, request.option) {
            (0x72, _) => match request.text.as_str() {
                "Var.VALUE(bad)" => (90, function_payload(0, "unknown symbol bad")),
                "Var.TYPEOF(bad)" => (0, function_payload(0, "int")),
                _ => (90, function_payload(0, "unexpected request")),
            },
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call(
        "evaluate_expression",
        &context,
        json!({"expression": "bad", "format": "hex"}),
    )
    .await
    .expect("a value failure is not a tool error");
    assert_eq!(
        json_output(output),
        json!({
            "error": "TRACE32 function evaluation failed: unknown symbol bad",
            "expression": "bad",
            "hex": null,
            "type": "int",
            "value": null,
        })
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn evaluate_expression_uses_var_string_for_the_string_format() {
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        match (request.command, request.option) {
            (0x72, _) => match request.text.as_str() {
                "Var.STRing(name)" => (0, function_payload(0, "hello")),
                "Var.TYPEOF(name)" => (0, function_payload(0, "char *")),
                _ => (90, function_payload(0, "unexpected request")),
            },
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call(
        "evaluate_expression",
        &context,
        json!({"expression": "name", "format": "string"}),
    )
    .await
    .expect("evaluate_expression must succeed");
    let value = json_output(output);
    assert_eq!(value["value"], json!("hello"));
    assert_eq!(value["type"], json!("char *"));
    assert!(value.get("hex").is_none(), "hex is only for format=hex");

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn get_system_info_nulls_each_failed_field_independently() {
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        match (request.command, request.option) {
            (0x74, 0x10) => (90, Vec::new()),
            (0x72, _) => match request.text.as_str() {
                "CPU()" => (0, function_payload(0, "Cortex-A53")),
                "CPUFAMILY()" => (90, function_payload(0, "unknown")),
                "SYSTEM.BIGENDIAN()" => (0, function_payload(0x0001, "FALSE()")),
                "CORE()" => (0, function_payload(0, "not a core")),
                "STATE.TARGET()" => (90, function_payload(0, "state line failed")),
                _ => (90, function_payload(0, "unexpected request")),
            },
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call("get_system_info", &context, json!({}))
        .await
        .expect("get_system_info must not fail on sub-query errors");
    assert_eq!(
        json_output(output),
        json!({
            "big_endian": false,
            "core": null,
            "cpu": "Cortex-A53",
            "cpu_family": null,
            "instance": {
                "host": "localhost",
                "name": format!("instance-{port}"),
                "port": port,
                "protocol": "TCP",
            },
            "state": null,
            "state_name": null,
            "state_line": null,
        })
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn get_system_info_reports_the_structured_status_in_query_order() {
    let log = Arc::new(StdMutex::new(Vec::new()));
    let server_log = Arc::clone(&log);
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, move |request| {
        match (request.command, request.option) {
            (0x74, 0x10) => {
                note_requests(&server_log, "GetState".to_owned());
                (0, vec![2])
            }
            (0x72, _) => {
                note_requests(&server_log, request.text.clone());
                match request.text.as_str() {
                    "CPU()" => (0, function_payload(0, "Cortex-A53")),
                    "CPUFAMILY()" => (0, function_payload(0, "ARM")),
                    "SYSTEM.BIGENDIAN()" => (0, function_payload(0x0001, "TRUE()")),
                    "CORE()" => (0, function_payload(0x0008, "1.")),
                    "STATE.TARGET()" => (0, function_payload(0, "stopped at main")),
                    _ => (90, function_payload(0, "unexpected request")),
                }
            }
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    // Only a JSON boolean true enables registers; the string "true" does not,
    // so the key is absent and no enumeration is sent.
    let output = call(
        "get_system_info",
        &context,
        json!({"include_registers": "true"}),
    )
    .await
    .expect("get_system_info must not fail on sub-query errors");
    let value = json_output(output);
    assert_eq!(
        value,
        json!({
            "big_endian": true,
            "core": 1,
            "cpu": "Cortex-A53",
            "cpu_family": "ARM",
            "instance": {
                "host": "localhost",
                "name": format!("instance-{port}"),
                "port": port,
                "protocol": "TCP",
            },
            "state": 2,
            "state_name": "stopped",
            "state_line": "stopped at main",
        })
    );
    assert!(
        value.get("registers").is_none(),
        "a non-boolean include_registers must not add the key: {value}"
    );
    let order = log.lock().unwrap().clone();
    assert_eq!(
        order,
        vec![
            "CPU()",
            "CPUFAMILY()",
            "SYSTEM.BIGENDIAN()",
            "CORE()",
            "GetState",
            "STATE.TARGET()",
        ]
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn get_source_location_defaults_to_pc_and_reports_zero_when_pc_fails() {
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        match (request.command, request.option) {
            (0x72, _) => match request.text.as_str() {
                "Register(PC)" => (90, function_payload(0, "no pc")),
                text if text.starts_with("sYmbol.") => (90, function_payload(0, "no symbol")),
                _ => (90, function_payload(0, "unexpected request")),
            },
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call("get_source_location", &context, json!({}))
        .await
        .expect("get_source_location must not fail");
    assert_eq!(
        json_output(output),
        json!({
            "address": "0x0",
            "function": null,
            "source_file": null,
            "source_line": null,
        })
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn get_source_location_rejects_an_expression_address_before_any_request() {
    // The address is spliced into `sYmbol.FUNCTION(...)` on the expression
    // channel; this Read-class tool must not let a `)` append a PRACTICE
    // call under the readonly policy. The rejection happens before any RCL
    // request (the mock expects none after the handshake).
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
        "get_source_location",
        &context,
        json!({"address": "0)+SomeSideEffectFn()+(0"}),
    )
    .await
    {
        Err(Error::InvalidArgument(message)) => {
            assert_eq!(
                message,
                "invalid source address: \"0)+SomeSideEffectFn()+(0\" (allowed: ASCII letters, \
                 digits, and '_ . : * ? - + < > $ \\ / [ ]' characters)"
            );
        }
        Err(other) => panic!("expected InvalidArgument, got {other:?}"),
        Ok(_) => panic!("an expression-breaking address must be rejected"),
    }

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

// ---------------------------------------------------------------------------
// list_functions / list_global_variables
// ---------------------------------------------------------------------------

#[tokio::test]
async fn list_functions_counts_symbols_and_degrades_to_zero() {
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        match (request.command, request.option) {
            (0x72, _) => match request.text.as_str() {
                "sYmbol.COUNT(\"*\")" => (0, function_payload(0x0008, "12")),
                "sYmbol.COUNT(\"main*\")" => (90, function_payload(0, "count failed")),
                _ => (90, function_payload(0, "unexpected request")),
            },
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call("list_functions", &context, json!({"limit": 5}))
        .await
        .expect("list_functions must succeed");
    assert_eq!(
        json_output(output),
        json!({
            "count": 12,
            "filter": "*",
            "items": [],
            "note": symbol_count_note("*", "functions"),
        })
    );

    let output = call(
        "list_functions",
        &context,
        json!({"filter": "main*", "limit": 100}),
    )
    .await
    .expect("a COUNT failure is not a tool error");
    assert_eq!(json_output(output)["count"], json!(0));

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn list_global_variables_uses_the_global_variable_note() {
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        match (request.command, request.option) {
            (0x72, _) => match request.text.as_str() {
                "sYmbol.COUNT(\"g_*\")" => (0, function_payload(0x0008, "7")),
                _ => (90, function_payload(0, "unexpected request")),
            },
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call("list_global_variables", &context, json!({"filter": "g_*"}))
        .await
        .expect("list_global_variables must succeed");
    assert_eq!(
        json_output(output),
        symbol_count_result("g_*", 7, "global variables")
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn symbol_filters_are_validated_before_any_request() {
    // `filter` is spliced into `sYmbol.COUNT("<filter>"); a quote or
    // expression operator would turn this Read-class tool into PRACTICE
    // execution under the readonly policy. The rejection must happen before
    // any RCL request is sent.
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
    for tool in ["list_functions", "list_global_variables"] {
        match call(tool, &context, json!({"filter": "x')||1||('x"})).await {
            Err(Error::InvalidArgument(message)) => {
                assert_eq!(
                    message,
                    "invalid symbol filter: \"x')||1||('x\" (allowed: ASCII letters, digits, \
                     and '_ . : * ? - < > $ \\ /' characters)"
                );
            }
            Err(other) => panic!("expected InvalidArgument, got {other:?}"),
            Ok(_) => panic!("an expression-breaking filter must be rejected"),
        }
    }

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

// ---------------------------------------------------------------------------
// search_memory
// ---------------------------------------------------------------------------

#[tokio::test]
async fn search_memory_carries_bytes_across_read_chunks() {
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        match (request.command, request.option) {
            (0x74, 0x30) => match (request.address, request.size) {
                (0x1000, 2048) => {
                    let mut chunk = vec![0u8; 2046];
                    chunk.push(0xde);
                    chunk.push(0xad);
                    (0, chunk)
                }
                (0x1800, 4) => (0, vec![0xbe, 0xef, 0x00, 0x00]),
                other => panic!("unexpected memory read {other:?}"),
            },
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call(
        "search_memory",
        &context,
        json!({
            "start_address": "0x1000",
            "end_address": "0x1804",
            "pattern": "DEADBEEF",
        }),
    )
    .await
    .expect("search_memory must succeed");
    assert_eq!(
        json_output(output),
        json!({
            "address": "0x17fe",
            "found": true,
            "pattern": "DEADBEEF",
            "search_range": "0x1000--0x1804",
        })
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn search_memory_returns_not_found_without_reading_for_empty_or_inverted_ranges() {
    for (start, end, pattern) in [
        ("0x1000", "0x2000", ""),
        ("0x1000", "0x1000", "aa"),
        ("0x2000", "0x1000", "aa"),
        // A needle longer than the whole range cannot fit; skipping the
        // scan saves every chunk read of the range.
        ("0x1000", "0x1002", "aabbcc"),
    ] {
        let (listener, port) = bind_tcp().await;
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            tcp_handshake(&mut stream).await;
            // No memory read may be sent; disconnect closes the socket instead.
            let mut buffer = [0u8; 8];
            assert_eq!(
                stream.read(&mut buffer).await.unwrap(),
                0,
                "no request expected for {start}--{end} pattern {pattern:?}"
            );
        });

        let context = ToolContext {
            client: ClientSlot::with_client(port, Some(connect_client(port).await)),
            config: Arc::new(test_config()),
            pdf_program: None,
        };
        let output = call(
            "search_memory",
            &context,
            json!({
                "start_address": start,
                "end_address": end,
                "pattern": pattern,
            }),
        )
        .await
        .expect("search_memory must succeed");
        assert_eq!(
            json_output(output),
            json!({
                "address": null,
                "found": false,
                "pattern": pattern,
                "search_range": format!("{start}--{end}"),
            }),
            "range {start}--{end}"
        );

        let mut client = disconnect(&context).await;
        client.disconnect().await.unwrap();
        server.await.unwrap();
    }
}

#[tokio::test]
async fn search_memory_reports_fault_address_and_resume_offset() {
    // Live-observed 2026-12-17: three long search_memory calls (23-53 s)
    // scanned from 0 over a 16 MiB range and two died on API error 16 with no
    // detail. The whole scan was lost and the agent repeated it without
    // knowing how far it got. The error must say where it failed, how much was
    // already searched, and that the outcome is incomplete rather than a
    // confirmed not-found.
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        match (request.command, request.option) {
            (0x74, 0x30) => match (request.address, request.size) {
                (0x1000, 2048) => (0, vec![0u8; 2048]),
                (0x1800, 1024) => (16, Vec::new()),
                other => panic!("unexpected memory read {other:?}"),
            },
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let error = match call(
        "search_memory",
        &context,
        json!({
            "start_address": "0x1000",
            "end_address": "0x1c00",
            "pattern": "aabb",
        }),
    )
    .await
    {
        Err(error) => error,
        Ok(_) => panic!("the failed chunk must still fail the search"),
    };
    match error {
        Error::Api {
            code: 16,
            detail: Some(detail),
        } => {
            let lower = detail.to_ascii_lowercase();
            assert!(
                detail.contains("0x1800"),
                "must name the fault address: {detail}"
            );
            assert!(
                detail.contains("2048 of 3072"),
                "must report scanned/total bytes: {detail}"
            );
            assert!(
                detail.contains("incomplete"),
                "must say the scan is incomplete, not not-found: {detail}"
            );
            assert!(
                lower.contains("start_address") && detail.contains("0x17ff"),
                "must offer a resume address that keeps the boundary overlap: {detail}"
            );
        }
        other => panic!("expected the original Api code 16 with progress detail, got {other:?}"),
    }

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn search_memory_rejects_a_pattern_decoding_above_one_megabyte() {
    // A giant pattern would drive a full-range scan whose every window
    // comparison costs megabytes; nothing legitimate needs one.
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        // No request may arrive: the argument error returns first.
        let mut buffer = [0u8; 8];
        assert_eq!(stream.read(&mut buffer).await.unwrap(), 0);
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let pattern = "ab".repeat(1024 * 1024 + 1);
    match call(
        "search_memory",
        &context,
        json!({
            "start_address": "0x1000",
            "end_address": "0x2000",
            "pattern": pattern,
        }),
    )
    .await
    {
        Err(Error::InvalidArgument(message)) => assert_eq!(
            message,
            "search_memory 'pattern' must decode to at most 1048576 bytes"
        ),
        Err(other) => panic!("expected InvalidArgument, got {other:?}"),
        Ok(_) => panic!("expected the oversized pattern to be rejected"),
    }

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn search_memory_rejects_bounds_above_the_remote_api_word_before_reading() {
    // The Remote API memory-read request carries a 32-bit address field, so a
    // boundary above `u32::MAX` can never be served; without an explicit check
    // the first chunk read fails with an opaque error after the scan started.
    // The rejection must happen before any memory read reaches the target.
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        // No request may arrive: the bound check returns first.
        let mut buffer = [0u8; 8];
        assert_eq!(stream.read(&mut buffer).await.unwrap(), 0);
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    match call(
        "search_memory",
        &context,
        json!({
            "start_address": format!("0x{:x}", u32::MAX as u64 + 1),
            "end_address": format!("0x{:x}", u32::MAX as u64 + 0x100),
            "pattern": "aabb",
        }),
    )
    .await
    {
        Err(Error::InvalidArgument(message)) => {
            assert!(message.contains("32-bit"), "message={message}");
        }
        Err(other) => panic!("expected InvalidArgument, got {other:?}"),
        Ok(_) => panic!("a bound above the 32-bit address field must be rejected"),
    }

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn get_system_info_include_registers_true_returns_the_register_array() {
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        match (request.command, request.option) {
            (0x74, 0x10) => (0, vec![2]),
            (0x72, _) => match request.text.as_str() {
                "CPU()" => (0, function_payload(0, "Cortex-A53")),
                "CPUFAMILY()" => (0, function_payload(0, "ARM")),
                "SYSTEM.BIGENDIAN()" => (0, function_payload(0x0001, "FALSE()")),
                "CORE()" => (0, function_payload(0x0008, "0.")),
                "STATE.TARGET()" => (0, function_payload(0, "stopped")),
                r#"Register.LIST("")"# => (0, function_payload(0x8000, "")),
                _ => (90, function_payload(0, "unexpected request")),
            },
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call(
        "get_system_info",
        &context,
        json!({"include_registers": true}),
    )
    .await
    .expect("get_system_info must not fail on sub-query errors");
    assert_eq!(json_output(output)["registers"], json!([]));

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn get_system_info_include_registers_degrades_to_null_when_enumeration_fails() {
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        match (request.command, request.option) {
            (0x74, 0x10) => (0, vec![2]),
            (0x72, _) => match request.text.as_str() {
                "CPU()" => (0, function_payload(0, "Cortex-A53")),
                "CPUFAMILY()" => (0, function_payload(0, "ARM")),
                "SYSTEM.BIGENDIAN()" => (0, function_payload(0x0001, "FALSE()")),
                "CORE()" => (0, function_payload(0x0008, "0.")),
                "STATE.TARGET()" => (0, function_payload(0, "stopped")),
                r#"Register.LIST("")"# => (90, function_payload(0, "enumeration failed")),
                _ => (90, function_payload(0, "unexpected request")),
            },
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let output = call(
        "get_system_info",
        &context,
        json!({"include_registers": true}),
    )
    .await
    .expect("get_system_info must not fail on sub-query errors");
    let value = json_output(output);
    assert_eq!(value["registers"], Value::Null);
    assert_eq!(value["cpu"], json!("Cortex-A53"));
    assert_eq!(value["state"], json!(2));

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn strict_get_system_info_rejects_include_registers_without_rcl_requests() {
    let (listener, port) = bind_tcp().await;
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&requests);
    let server = run_server(listener, move |_request| {
        seen.fetch_add(1, Ordering::SeqCst);
        (90, b"unexpected request".to_vec())
    })
    .await;

    let mut config = test_config();
    config.execution_policy = ExecutionPolicy::Strict;
    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(config),
        pdf_program: None,
    };

    let before = requests.load(Ordering::SeqCst);
    let error = match call(
        "get_system_info",
        &context,
        json!({"include_registers": true}),
    )
    .await
    {
        Err(error) => error,
        Ok(_) => panic!("strict policy must reject include_registers"),
    };
    assert_eq!(error.category(), "PolicyError");
    assert_eq!(
        error.to_string(),
        "tool 'get_system_info.include_registers' is disabled by the 'strict' execution policy"
    );
    assert_eq!(
        requests.load(Ordering::SeqCst),
        before,
        "the policy gate must reject before any RCL request"
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn strict_get_system_info_allows_missing_or_false_include_registers() {
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        match (request.command, request.option) {
            (0x74, 0x10) => (0, vec![2]),
            (0x72, _) => match request.text.as_str() {
                "CPU()" => (0, function_payload(0, "Cortex-A53")),
                "CPUFAMILY()" => (0, function_payload(0, "ARM")),
                "SYSTEM.BIGENDIAN()" => (0, function_payload(0x0001, "FALSE()")),
                "CORE()" => (0, function_payload(0x0008, "0.")),
                "STATE.TARGET()" => (0, function_payload(0, "stopped")),
                _ => (90, function_payload(0, "unexpected request")),
            },
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let mut config = test_config();
    config.execution_policy = ExecutionPolicy::Strict;
    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(config),
        pdf_program: None,
    };

    for arguments in [
        json!({}),
        json!({"include_registers": false}),
        json!({"include_registers": "true"}),
    ] {
        let output = call("get_system_info", &context, arguments)
            .await
            .expect("strict without JSON true must succeed");
        assert!(
            json_output(output).get("registers").is_none(),
            "registers must not be enumerated when include_registers is not JSON true"
        );
    }

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn readonly_get_system_info_still_returns_registers() {
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        match (request.command, request.option) {
            (0x74, 0x10) => (0, vec![2]),
            (0x72, _) => match request.text.as_str() {
                "CPU()" => (0, function_payload(0, "Cortex-A53")),
                "CPUFAMILY()" => (0, function_payload(0, "ARM")),
                "SYSTEM.BIGENDIAN()" => (0, function_payload(0x0001, "FALSE()")),
                "CORE()" => (0, function_payload(0x0008, "0.")),
                "STATE.TARGET()" => (0, function_payload(0, "stopped")),
                r#"Register.LIST("")"# => (0, function_payload(0x8000, "")),
                _ => (90, function_payload(0, "unexpected request")),
            },
            _ => (90, b"unexpected request".to_vec()),
        }
    })
    .await;

    let mut config = test_config();
    config.execution_policy = ExecutionPolicy::Readonly;
    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(config),
        pdf_program: None,
    };

    let output = call(
        "get_system_info",
        &context,
        json!({"include_registers": true}),
    )
    .await
    .expect("readonly keeps register reads available");
    assert_eq!(json_output(output)["registers"], json!([]));

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn get_system_info_reports_not_connected_with_arguments() {
    use lauterbach_trace32_mcp::error::Error;

    let context = ToolContext {
        client: ClientSlot::standalone(20000),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    // Only NotConnected is observable here: `Args::b` is infallible, so this
    // pins the error, not the ordering (the connection check precedes Args by
    // inspection).
    let result = call(
        "get_system_info",
        &context,
        json!({"include_registers": "not a bool"}),
    )
    .await;
    assert!(
        matches!(result, Err(Error::NotConnected)),
        "expected NotConnected"
    );
}

// force rebuild probe
