// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the breakpoint tools' pure helpers, plus a loopback
//! test proving that `set_breakpoint_at_symbol` sends the requested
//! type/impl to TRACE32.
//!
//! Parsing, frozen display text, address matching (which ignores the access
//! class), the two frozen delete messages, and the set-at-symbol resolution
//! helpers are all independent of a debugger connection.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use lauterbach_trace32_mcp::config::{Config, Protocol};
use lauterbach_trace32_mcp::error::Error;
use lauterbach_trace32_mcp::model::{Address, Breakpoint, BreakpointImpl, BreakpointKind};
use lauterbach_trace32_mcp::rcl::RclClient;
use lauterbach_trace32_mcp::tools::breakpoint::{
    ADDRESS_LITERAL_NOTE, address_matches, literal_address, no_breakpoint_message,
    still_listed_message,
};
use lauterbach_trace32_mcp::tools::instance::ClientSlot;
use lauterbach_trace32_mcp::tools::symbol::{symbol_not_found, symbol_without_address};
use lauterbach_trace32_mcp::tools::{self, ToolContext, ToolOutput};
use lauterbach_trace32_mcp::wire::{Frame, FrameBody};

fn parse_kind(value: &str) -> Result<BreakpointKind, Error> {
    BreakpointKind::parse(value)
}

fn parse_impl(value: &str) -> Result<BreakpointImpl, Error> {
    BreakpointImpl::parse(value)
}

#[test]
fn breakpoint_kinds_parse_case_insensitively_with_whitespace() {
    let cases = [
        ("PROGRAM", BreakpointKind::Program),
        ("program", BreakpointKind::Program),
        (" Program ", BreakpointKind::Program),
        ("READ", BreakpointKind::Read),
        ("read", BreakpointKind::Read),
        ("WRITE", BreakpointKind::Write),
        ("write", BreakpointKind::Write),
        ("RW", BreakpointKind::ReadWrite),
        (" rw ", BreakpointKind::ReadWrite),
    ];
    for (input, expected) in cases {
        assert_eq!(parse_kind(input).ok(), Some(expected), "input {input:?}");
    }
}

#[test]
fn breakpoint_kind_parse_failure_uses_the_frozen_message() {
    match parse_kind("EXEC") {
        Err(Error::InvalidArgument(message)) => assert_eq!(
            message,
            "invalid breakpoint type 'EXEC' (expected PROGRAM, READ, WRITE or RW)"
        ),
        other => panic!("expected InvalidArgument, got {other:?}"),
    }
    assert!(parse_kind("").is_err());
}

#[test]
fn breakpoint_implementations_parse_case_insensitively_with_whitespace() {
    let cases = [
        ("AUTO", BreakpointImpl::Auto),
        ("auto", BreakpointImpl::Auto),
        (" Auto ", BreakpointImpl::Auto),
        ("SOFT", BreakpointImpl::Soft),
        ("onchip", BreakpointImpl::OnChip),
        ("ONCHIP", BreakpointImpl::OnChip),
        ("HARD", BreakpointImpl::Hard),
        ("MARK", BreakpointImpl::Mark),
    ];
    for (input, expected) in cases {
        assert_eq!(parse_impl(input).ok(), Some(expected), "input {input:?}");
    }
}

#[test]
fn breakpoint_impl_parse_failure_uses_the_frozen_message() {
    match parse_impl("NONE") {
        Err(Error::InvalidArgument(message)) => assert_eq!(
            message,
            "invalid breakpoint implementation 'NONE' (expected AUTO, SOFT, ONCHIP, HARD or MARK)"
        ),
        other => panic!("expected InvalidArgument, got {other:?}"),
    }
    assert!(parse_impl("").is_err());
}

fn sample_breakpoint() -> Breakpoint {
    Breakpoint {
        address: Address::parse("0x08000100").unwrap(),
        kind: BreakpointKind::Program,
        imp: BreakpointImpl::Auto,
        size: None,
        action: 0,
        enabled: true,
        core: None,
    }
}

#[test]
fn breakpoint_display_matches_the_frozen_text_with_size_core_and_enabled() {
    assert_eq!(
        sample_breakpoint().display(),
        "address: 0x08000100, size: None, type_: PROGRAM, impl: AUTO, action: NONE, core: None, enabled: True"
    );

    let mut bp = sample_breakpoint();
    bp.kind = BreakpointKind::ReadWrite;
    bp.imp = BreakpointImpl::Hard;
    bp.size = Some(16);
    bp.core = Some(3);
    bp.enabled = false;
    assert_eq!(
        bp.display(),
        "address: 0x08000100, size: 16, type_: RW, impl: HARD, action: NONE, core: 3, enabled: False"
    );
}

#[test]
fn address_matching_compares_only_the_numeric_value() {
    let bare = Address::parse("0x1000").unwrap();
    assert!(address_matches(&Address::parse("D:0x1000").unwrap(), &bare));
    assert!(address_matches(&Address::parse("P:0x1000").unwrap(), &bare));
    assert!(address_matches(
        &Address::parse("ND:0x1000").unwrap(),
        &bare
    ));
    assert!(!address_matches(&Address::parse("0x1001").unwrap(), &bare));
    assert!(!address_matches(&Address::parse("D:0").unwrap(), &bare));
}

#[test]
fn delete_messages_are_frozen_and_echo_the_raw_address_text() {
    assert_eq!(
        no_breakpoint_message("D:0x1000"),
        "No breakpoint exists at D:0x1000; nothing to delete (T32 would report a fake \
         success here). Use list_breakpoints to see the real breakpoints."
    );
    assert_eq!(
        still_listed_message("0x1000"),
        "TRACE32 reported success but the breakpoint at 0x1000 is still listed; deletion \
         did not take effect."
    );
}

#[test]
fn address_literals_are_recognized_before_symbol_lookup() {
    // Bare hex, decimal, and access-class forms are address literals.
    assert_eq!(
        literal_address("0x1000").map(|address| address.value),
        Some(0x1000)
    );
    assert_eq!(
        literal_address("4096").map(|address| address.value),
        Some(4096)
    );
    assert_eq!(
        literal_address("D:0x1000").map(|address| address.display()),
        Some("D:0x00001000".to_owned())
    );
    // A function name is not a literal.
    assert_eq!(literal_address("main"), None);
    assert_eq!(literal_address("main+0x10"), None);
    assert_eq!(literal_address("D:0x1000:0x0"), None);
}

#[test]
fn address_literal_note_is_frozen() {
    assert_eq!(
        ADDRESS_LITERAL_NOTE,
        "The 'symbol' argument is an address literal; it was used directly as the breakpoint address."
    );
}

#[test]
fn set_at_symbol_resolution_errors_are_frozen() {
    let not_found = symbol_not_found("main");
    assert_eq!(not_found.category(), "SymbolError");
    assert_eq!(
        not_found.to_string(),
        "TRACE32 symbol query failed: cannot resolve symbol 'main': symbol not found"
    );

    let without_address = symbol_without_address("main");
    assert_eq!(without_address.category(), "SymbolError");
    assert_eq!(
        without_address.to_string(),
        "TRACE32 symbol query failed: symbol 'main' resolved without an address"
    );
}

// ---------------------------------------------------------------------------
// set_breakpoint_at_symbol: requested type/impl reach TRACE32 and the result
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

/// The exact `Breakpoint::encode` block for address 0x1000, READ, HARD, no
/// size, action 0, enabled, and no core: `TY` is `0x02` and `IM` is `0x04`.
fn read_hard_breakpoint_block() -> Vec<u8> {
    vec![
        0x68, 0x68, 0x34, 0x00, // "hh" + block length including "XX" (52)
        0x41, 0x44, // "AD"
        0x03, 0x00, // A64
        0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // 0x1000
        0x58, 0x58, // address block "XX"
        0x53, 0x5a, // "SZ"
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // size absent -> 0
        0x54, 0x59, // "TY"
        0x02, 0x00, 0x00, 0x00, // READ
        0x49, 0x4d, // "IM"
        0x04, 0x00, 0x00, 0x00, // HARD
        0x43, 0x41, // "CA"
        0x00, 0x00, 0x00, 0x00, // action 0
        0x45, 0x4e, // "EN"
        0x01, 0x00, // enabled
        0x58, 0x58, // "XX"
    ]
}

/// Hand-written request for `0x74/0x45`: `[msgsize][74][45][id][set][00][block]`.
fn set_breakpoint_request_body(id: u8) -> Vec<u8> {
    let block = read_hard_breakpoint_block();
    let total = 4 + 2 + block.len();
    let mut body = vec![u8::try_from(total).unwrap(), 0x74, 0x45, id, 1, 0x00];
    body.extend_from_slice(&block);
    if body.len() % 2 == 1 {
        body.push(0);
    }
    body
}

/// The exact `Breakpoint::encode` block for address 0x1000, PROGRAM, AUTO,
/// no size, action 0, enabled, and the optional `CO` core tag: `TY` is `0x01`
/// and `IM` is `0x00`.
fn program_auto_breakpoint_block(core: Option<u32>) -> Vec<u8> {
    let mut block = vec![
        0x68, 0x68, 0x00, 0x00, // "hh" + offset patched below
        0x41, 0x44, // "AD"
        0x03, 0x00, // A64
        0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // 0x1000
        0x58, 0x58, // address block "XX"
        0x53, 0x5a, // "SZ"
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // size absent -> 0
        0x54, 0x59, // "TY"
        0x01, 0x00, 0x00, 0x00, // PROGRAM
        0x49, 0x4d, // "IM"
        0x00, 0x00, 0x00, 0x00, // AUTO
        0x43, 0x41, // "CA"
        0x00, 0x00, 0x00, 0x00, // action 0
        0x45, 0x4e, // "EN"
        0x01, 0x00, // enabled
    ];
    if let Some(core) = core {
        block.extend_from_slice(b"CO");
        block.extend_from_slice(&core.to_le_bytes());
    }
    block.extend_from_slice(b"XX");
    let offset = block.len() as u16; // block length including "XX"
    block[2..4].copy_from_slice(&offset.to_le_bytes());
    block
}

/// Hand-written `0x74/0x45` set request carrying the PROGRAM/AUTO block.
fn set_breakpoint_request_body_with_core(id: u8, core: Option<u32>) -> Vec<u8> {
    let block = program_auto_breakpoint_block(core);
    let total = 4 + 2 + block.len();
    let mut body = vec![u8::try_from(total).unwrap(), 0x74, 0x45, id, 1, 0x00];
    body.extend_from_slice(&block);
    if body.len() % 2 == 1 {
        body.push(0);
    }
    body
}

#[tokio::test]
async fn set_breakpoint_at_symbol_sends_the_requested_type_and_impl() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        // Exactly one request: the invalid arguments never reach the wire.
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, set_breakpoint_request_body(1));
        stream.write_all(&response_frame(1, 0, &[])).await.unwrap();
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };

    for (arguments, expected) in [
        (
            json!({"symbol": "0x1000", "type": "EXEC"}),
            "invalid breakpoint type 'EXEC' (expected PROGRAM, READ, WRITE or RW)",
        ),
        (
            json!({"symbol": "0x1000", "impl": "NONE"}),
            "invalid breakpoint implementation 'NONE' (expected AUTO, SOFT, ONCHIP, HARD or MARK)",
        ),
    ] {
        match call("set_breakpoint_at_symbol", &context, arguments).await {
            Err(Error::InvalidArgument(message)) => assert_eq!(message, expected),
            Err(other) => panic!("expected InvalidArgument, got {other:?}"),
            Ok(_) => panic!("expected InvalidArgument, got success"),
        }
    }

    let output = call(
        "set_breakpoint_at_symbol",
        &context,
        json!({"symbol": "0x1000", "type": "READ", "impl": "HARD"}),
    )
    .await
    .expect("set_breakpoint_at_symbol must succeed");

    let ToolOutput::Json(value) = output else {
        panic!("expected a JSON result");
    };
    assert_eq!(value.get("type"), Some(&json!("READ")));
    assert_eq!(value.get("impl"), Some(&json!("HARD")));
    assert_eq!(value.get("address"), Some(&json!("0x00001000")));
    assert_eq!(value.get("enabled"), Some(&json!(true)));
    assert_eq!(value.get("note"), Some(&json!(ADDRESS_LITERAL_NOTE)));
    assert_eq!(
        value.get("breakpoint"),
        Some(&json!(
            "address: 0x00001000, size: None, type_: READ, impl: HARD, action: NONE, core: None, enabled: True"
        ))
    );

    let mut client = context
        .client
        .lock()
        .await
        .take()
        .expect("client must still be connected");
    client.disconnect().await.expect("disconnect must succeed");
    server.await.expect("server task must finish");
}

// ---------------------------------------------------------------------------
// set_breakpoint: core resolution on the wire
// ---------------------------------------------------------------------------

#[tokio::test]
async fn set_breakpoint_with_negative_core_sends_no_core_tag() {
    // A negative core follows the register convention: no explicit core, so
    // the `CO` tag must be absent from the block on the wire.
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, set_breakpoint_request_body_with_core(1, None));
        stream.write_all(&response_frame(1, 0, &[])).await.unwrap();
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };

    let output = call(
        "set_breakpoint",
        &context,
        json!({"address": "0x1000", "core": -1}),
    )
    .await
    .expect("set_breakpoint must succeed");
    let ToolOutput::Json(value) = output else {
        panic!("expected a JSON result");
    };
    assert_eq!(value.get("address"), Some(&json!("0x1000")));

    let mut client = context
        .client
        .lock()
        .await
        .take()
        .expect("client must still be connected");
    client.disconnect().await.expect("disconnect must succeed");
    server.await.expect("server task must finish");
}

#[tokio::test]
async fn set_breakpoint_with_core_sends_the_core_tag() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, set_breakpoint_request_body_with_core(1, Some(3)));
        stream.write_all(&response_frame(1, 0, &[])).await.unwrap();
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };

    let output = call(
        "set_breakpoint",
        &context,
        json!({"address": "0x1000", "core": 3}),
    )
    .await
    .expect("set_breakpoint must succeed");
    let ToolOutput::Json(value) = output else {
        panic!("expected a JSON result");
    };
    assert_eq!(value.get("address"), Some(&json!("0x1000")));
    assert_eq!(
        value.get("breakpoint"),
        Some(&json!(
            "address: 0x00001000, size: None, type_: PROGRAM, impl: AUTO, action: NONE, core: 3, enabled: True"
        ))
    );

    let mut client = context
        .client
        .lock()
        .await
        .take()
        .expect("client must still be connected");
    client.disconnect().await.expect("disconnect must succeed");
    server.await.expect("server task must finish");
}

#[tokio::test]
async fn set_breakpoint_rejects_cores_above_u32_max() {
    // Values above u32::MAX must be a ValueError instead of the old silent
    // `as` truncation, and nothing may reach the wire.
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let mut received = 0usize;
        let mut buffer = [0u8; 64];
        loop {
            match stream.read(&mut buffer).await {
                Ok(0) => break,
                Ok(read) => received += read,
                Err(_) => break,
            }
        }
        assert_eq!(received, 0, "no RCL request may be sent");
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };

    match call(
        "set_breakpoint",
        &context,
        json!({"address": "0x1000", "core": 4_294_967_296i64}),
    )
    .await
    {
        Err(Error::InvalidArgument(message)) => assert_eq!(
            message,
            "set_breakpoint requires 'core' between 0 and 4294967295"
        ),
        Ok(_) => panic!("out-of-range core must be rejected"),
        Err(other) => panic!("expected InvalidArgument, got {other:?}"),
    }

    let mut client = context
        .client
        .lock()
        .await
        .take()
        .expect("client must still be connected");
    client.disconnect().await.expect("disconnect must succeed");
    server.await.expect("server task must finish");
}
