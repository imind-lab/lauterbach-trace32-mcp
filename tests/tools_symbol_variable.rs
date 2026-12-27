// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the variable and symbol tools' pure builders, plus the
//! Task 17 registry/empty-client contract shared by all eleven new handlers.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use lauterbach_trace32_mcp::config::{Config, Protocol};
use lauterbach_trace32_mcp::error::Error;
use lauterbach_trace32_mcp::model::{Address, Symbol};
use lauterbach_trace32_mcp::rcl::RclClient;
use lauterbach_trace32_mcp::schema;
use lauterbach_trace32_mcp::tools::args::Args;
use lauterbach_trace32_mcp::tools::instance::ClientSlot;
use lauterbach_trace32_mcp::tools::symbol::{
    CLIENT_NOTE, symbol_by_address_result, symbol_by_name_result,
};
use lauterbach_trace32_mcp::tools::variable::{
    assignment_text, invalid_variable_name, normalize_write_value, valid_variable_name,
    variable_result,
};
use lauterbach_trace32_mcp::tools::{self, ToolContext, ToolOutput};
use lauterbach_trace32_mcp::wire::{Frame, FrameBody};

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

fn context_without_client() -> ToolContext {
    ToolContext {
        client: ClientSlot::standalone(20000),
        config: Arc::new(test_config()),
        pdf_program: None,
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

// ---------------------------------------------------------------------------
// Loopback harness (handshake only; used by the "no request" tests)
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
        let _ = stream.read_exact(&mut pad).await;
    }
    (message_type, data)
}

async fn tcp_handshake(stream: &mut TcpStream) {
    let (message_type, body) = read_tcp_frame(stream).await;
    assert_eq!(message_type, 0x0001, "client-info frame type");
    assert_eq!(body.len(), 32, "client-info payload is fixed at 32 bytes");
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

async fn disconnect(context: &ToolContext) -> RclClient {
    context
        .client
        .lock()
        .await
        .take()
        .expect("client must still be connected")
}

// ---------------------------------------------------------------------------
// Symbols
// ---------------------------------------------------------------------------

#[test]
fn symbol_by_name_result_includes_every_resolved_field() {
    let symbol = Symbol {
        name: "main".to_owned(),
        address: Some(Address::parse("0x0005f180").unwrap()),
        size: Some(64),
        path: Some("main.c".to_owned()),
    };
    assert_eq!(
        symbol_by_name_result(&symbol),
        json!({
            "address": "0x0005f180",
            "name": "main",
            "path": "main.c",
            "size": 64,
        })
    );
}

#[test]
fn symbol_by_name_result_nulls_an_absent_address_and_an_empty_name() {
    let no_address = Symbol {
        name: "main".to_owned(),
        address: None,
        size: None,
        path: None,
    };
    assert_eq!(
        symbol_by_name_result(&no_address),
        json!({"address": null, "name": "main", "path": null, "size": null})
    );

    let empty_name = Symbol {
        name: String::new(),
        address: Some(Address::parse("D:0x1000").unwrap()),
        size: Some(0),
        path: Some(String::new()),
    };
    assert_eq!(
        symbol_by_name_result(&empty_name),
        json!({"address": "D:0x00001000", "name": null, "path": "", "size": 0})
    );
}

#[test]
fn symbol_by_address_result_omits_the_note_for_a_named_symbol() {
    assert_eq!(
        symbol_by_address_result("0x0005f184", "main"),
        json!({"address": "0x0005f184", "name": "main", "path": null, "size": null})
    );
}

#[test]
fn empty_names_add_the_frozen_client_note() {
    assert_eq!(
        CLIENT_NOTE,
        "An empty name means the address is not at a symbol's start address (TRACE32 only \
         names exact symbol starts), not that the lookup failed. Use get_context or \
         query_symbol_by_name to identify the containing function."
    );

    for empty in ["", "   ", "\t\n"] {
        let value = symbol_by_address_result("0x0005f184", empty);
        assert_eq!(value["address"], json!("0x0005f184"));
        assert_eq!(value["name"], json!(empty));
        assert_eq!(value["path"], Value::Null);
        assert_eq!(value["size"], Value::Null);
        assert_eq!(value["client_note"], json!(CLIENT_NOTE), "name {empty:?}");
    }
}

// ---------------------------------------------------------------------------
// Variables
// ---------------------------------------------------------------------------

#[test]
fn write_variable_normalizes_integer_strings() {
    assert_eq!(normalize_write_value(&json!("42")), json!(42));
    assert_eq!(normalize_write_value(&json!("-7")), json!(-7));
    assert_eq!(normalize_write_value(&json!("+8")), json!(8));
    assert_eq!(normalize_write_value(&json!("0x10")), json!(16));
    assert_eq!(normalize_write_value(&json!("0b101")), json!(5));
    assert_eq!(normalize_write_value(&json!(" 12 ")), json!(12));
}

#[test]
fn write_variable_keeps_u64_strings_above_i64_max_as_integers() {
    assert_eq!(
        normalize_write_value(&json!("18446744073709551615")),
        json!(u64::MAX)
    );
    assert_eq!(
        normalize_write_value(&json!("-9223372036854775808")),
        json!(i64::MIN)
    );
}

#[test]
fn write_variable_keeps_integers_beyond_64_bits_verbatim() {
    // An integer literal wider than 64 bits cannot survive the i64/u64
    // normalization, and routing it through f64 silently rewrites the
    // digits (18446744073709551617 -> 1.8446744073709552e19). The literal
    // is kept as a string and sent verbatim so TRACE32's own arithmetic
    // sees the exact digits the caller typed.
    let big = "18446744073709551617";
    let normalized = normalize_write_value(&json!(big));
    assert_eq!(normalized, json!(big));
    assert_eq!(assignment_text(&normalized), big);

    let negative = "-99999999999999999999";
    let normalized = normalize_write_value(&json!(negative));
    assert_eq!(normalized, json!(negative));
    assert_eq!(assignment_text(&normalized), negative);
}

#[test]
fn write_variable_keeps_integers_beyond_i128_verbatim() {
    // A decimal integer literal wider than i128 (~39 digits) fails parse_int
    // and would otherwise be rewritten through the lossy f64 branch; it must
    // stay verbatim so TRACE32's own arithmetic sees the exact digits.
    let big_decimal = format!("{}{}", "9".repeat(60), "1".repeat(0));
    let normalized = normalize_write_value(&json!(big_decimal.clone()));
    assert_eq!(normalized, json!(big_decimal));
    assert_eq!(assignment_text(&normalized), big_decimal);

    // A negative beyond-i128 literal stays verbatim too.
    let negative = format!("-{}", "9".repeat(60));
    let normalized = normalize_write_value(&json!(negative.clone()));
    assert_eq!(normalized, json!(negative));
    assert_eq!(assignment_text(&normalized), negative);

    // A hex literal beyond i128 (40 hex digits = 160 bits) stays verbatim.
    let big_hex = format!("0x{}", "f".repeat(40));
    let normalized = normalize_write_value(&json!(big_hex.clone()));
    assert_eq!(normalized, json!(big_hex));
    assert_eq!(assignment_text(&normalized), big_hex);

    // Negative path: a float-looking string is NOT an integer literal, so it
    // must still normalize to a number (the helper must not over-capture).
    assert_eq!(normalize_write_value(&json!("2.5")), json!(2.5));
    assert_eq!(normalize_write_value(&json!("1e3")), json!(1000.0));
    // And a malformed integer stays verbatim (unchanged behavior).
    assert_eq!(normalize_write_value(&json!("1_000")), json!("1_000"));
}

#[test]
fn write_variable_normalizes_float_strings_after_integer_parsing() {
    assert_eq!(normalize_write_value(&json!("2.5")), json!(2.5));
    assert_eq!(normalize_write_value(&json!("-0.25")), json!(-0.25));
    assert_eq!(normalize_write_value(&json!("1e3")), json!(1000.0));
    assert_eq!(normalize_write_value(&json!("  3.5  ")), json!(3.5));
}

#[test]
fn write_variable_keeps_non_numeric_and_non_finite_strings_verbatim() {
    for text in ["hello", "main.c", "inf", "-inf", "NaN", "1_000", ""] {
        assert_eq!(
            normalize_write_value(&json!(text)),
            json!(text),
            "text {text:?}"
        );
    }
}

#[test]
fn write_variable_leaves_non_string_json_values_unchanged() {
    for value in [json!(42), json!(-3), json!(1.5), json!(true), json!(false)] {
        assert_eq!(normalize_write_value(&value), value);
    }
    let array = json!([1, 2]);
    assert_eq!(normalize_write_value(&array), array);
    let object = json!({"a": 1});
    assert_eq!(normalize_write_value(&object), object);
}

#[test]
fn assignment_text_sends_numbers_canonically_and_strings_raw() {
    assert_eq!(assignment_text(&json!(42)), "42");
    assert_eq!(assignment_text(&json!(1.5)), "1.5");
    assert_eq!(assignment_text(&json!("hello")), "hello");
    assert_eq!(assignment_text(&json!(true)), "true");
}

#[test]
fn variable_names_allow_identifiers_and_index_expressions_only() {
    // The name is spliced into `Var.VALUE(<name>)` / `Var.Assign <name>=...`;
    // TRACE32 evaluates function calls there, so parentheses, quotes,
    // operators and whitespace must be rejected to keep this Read-class tool
    // from executing target code under the readonly policy.
    for allowed in [
        "x",
        "g_counter",
        "main\\counter",
        "s.field",
        "arr[3]",
        "ns::var",
        "a_b2",
    ] {
        assert!(valid_variable_name(allowed), "{allowed:?} must be allowed");
    }
    for rejected in [
        "",
        "func5(7,8,9)",
        "x'",
        "\"x\"",
        "a b",
        "a+b",
        "x=1",
        "a;b",
        "a&b",
        "a|b",
    ] {
        assert!(
            !valid_variable_name(rejected),
            "{rejected:?} must be rejected"
        );
    }
    assert_eq!(
        invalid_variable_name("func5(7,8,9)").to_string(),
        "Invalid arguments: invalid variable name: \"func5(7,8,9)\" (allowed: ASCII letters, \
         digits, and '_ . : \\ [ ]' characters)"
    );
}

#[tokio::test]
async fn variable_names_are_validated_before_any_request() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        // Nothing is expected: the name is rejected before any query.
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    for (tool, arguments) in [
        ("read_variable", json!({"name": "func5(7,8,9)"})),
        (
            "write_variable",
            json!({"name": "func5(7,8,9)", "value": 1}),
        ),
    ] {
        match call(tool, &context, arguments).await {
            Err(Error::InvalidArgument(message)) => {
                assert_eq!(
                    message,
                    "invalid variable name: \"func5(7,8,9)\" (allowed: ASCII letters, digits, \
                     and '_ . : \\ [ ]' characters)",
                    "{tool}"
                );
            }
            Err(other) => panic!("{tool}: expected InvalidArgument, got {other:?}"),
            Ok(_) => panic!("{tool}: a function-call name must be rejected"),
        }
    }

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn write_variable_rejects_control_characters_before_any_request() {
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        // No request may arrive: control characters are rejected locally so
        // they cannot break out of the Var.Assign line.
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    for value in [
        json!("line1\nline2"),
        json!("tab\there"),
        json!("del\u{7f}"),
    ] {
        match call(
            "write_variable",
            &context,
            json!({"name": "myVar", "value": value}),
        )
        .await
        {
            Err(Error::InvalidArgument(message)) => assert_eq!(
                message,
                "write_variable string value must not contain control characters"
            ),
            Err(other) => panic!("expected InvalidArgument, got {other:?}"),
            Ok(_) => panic!("a control-character string value must be rejected"),
        }
    }

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[test]
fn variable_result_echoes_the_name_and_value() {
    assert_eq!(
        variable_result("myVar", json!(42)),
        json!({"name": "myVar", "value": 42})
    );
    assert_eq!(
        variable_result("ratio", json!(1.5)),
        json!({"name": "ratio", "value": 1.5})
    );
    assert_eq!(
        variable_result("text", json!("abc")),
        json!({"name": "text", "value": "abc"})
    );
}

// ---------------------------------------------------------------------------
// Empty-client path and registry
// ---------------------------------------------------------------------------

const NOT_CONNECTED: &str = "Not connected to a TRACE32 debugger. Call the 'connect' tool first.";

#[tokio::test]
async fn every_new_handler_reports_not_connected_before_parsing_arguments() {
    // Grouped by category: each group is short on purpose, so the test stays a
    // readable roster without becoming a copy of the canonical tool listing.
    let name_groups: &[&[&str]] = &[
        &["read_register", "read_all_registers", "write_register"],
        &["set_breakpoint", "list_breakpoints", "delete_breakpoint"],
        &["read_variable", "write_variable"],
        &["query_symbol_by_name", "query_symbol_by_address"],
        &["set_breakpoint_at_symbol"],
    ];

    for name in name_groups.iter().flat_map(|group| group.iter().copied()) {
        // Deliberately invalid arguments: the connection check must win.
        let result = call(
            name,
            &context_without_client(),
            json!({"type": "not-a-type", "address": "not an address", "value": null}),
        )
        .await;
        match result {
            Err(error) => {
                assert!(
                    matches!(error, Error::NotConnected),
                    "{name} returned {error:?}"
                );
                assert_eq!(error.category(), "RuntimeError", "{name}");
                assert_eq!(error.to_string(), NOT_CONNECTED, "{name}");
            }
            Ok(_) => panic!("{name} must fail without a connection"),
        }
    }
}

#[test]
fn registry_covers_every_schema_name_exactly_once() {
    let names: Vec<&str> = tools::registry()
        .iter()
        .map(|definition| definition.name)
        .collect();
    let schema_names: Vec<String> = schema::all()
        .iter()
        .map(|tool| tool.name.to_string())
        .collect();

    assert_eq!(names.len(), 62);
    assert_eq!(names.len(), schema_names.len());

    for name in &schema_names {
        let count = names
            .iter()
            .filter(|candidate| **candidate == name.as_str())
            .count();
        assert_eq!(count, 1, "{name} must appear exactly once in the registry");
    }

    let mut unique = names.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), names.len(), "registry names must be unique");
}

// `Args` is re-exported here to keep the contract test's imports honest about
// the helper the handlers use; this also documents the coerce rules exercised
// by the normalization matrix above.
#[test]
fn args_helpers_still_coerce_strings_before_normalization() {
    let args = Args::new(json!({"value": "0x10"}));
    assert_eq!(args.s("value"), Some("0x10".to_owned()));
    assert_eq!(args.i64("value"), Some(16));
}
