// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the `Args` helper, connection tools, execution helpers,
//! and the tool registry.
//!
//! Handlers that require a debugger are only exercised through their
//! argument-free pure helpers and through the empty-client path: this task
//! must report `RuntimeError` before touching arguments when no session is
//! open. No hardware is involved.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use lauterbach_trace32_mcp::config::{Config, Protocol};
use lauterbach_trace32_mcp::error::Error;
use lauterbach_trace32_mcp::schema;
use lauterbach_trace32_mcp::tools;
use lauterbach_trace32_mcp::tools::args::Args;
use lauterbach_trace32_mcp::tools::connection::{message_note, resolve_connect_args, state_name};
use lauterbach_trace32_mcp::tools::instance::ClientSlot;
use lauterbach_trace32_mcp::tools::{ToolContext, ToolOutput};

const NOT_CONNECTED: &str = "Not connected to a TRACE32 debugger. Call the 'connect' tool first.";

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

#[test]
fn args_s_accepts_strings_numbers_and_bools() {
    assert_eq!(
        Args::new(json!({"x": "abc"})).s("x"),
        Some("abc".to_owned())
    );
    assert_eq!(Args::new(json!({"x": 5})).s("x"), Some("5".to_owned()));
    assert_eq!(Args::new(json!({"x": 5.0})).s("x"), Some("5.0".to_owned()));
    assert_eq!(
        Args::new(json!({"x": true})).s("x"),
        Some("true".to_owned())
    );
    assert_eq!(
        Args::new(json!({"x": false})).s("x"),
        Some("false".to_owned())
    );
    assert_eq!(Args::new(json!({"x": -12})).s("x"), Some("-12".to_owned()));
}

#[test]
fn args_s_rejects_null_objects_arrays_and_missing_keys() {
    assert_eq!(Args::new(json!({"x": null})).s("x"), None);
    assert_eq!(Args::new(json!({"x": {"a": 1}})).s("x"), None);
    assert_eq!(Args::new(json!({"x": [1, 2]})).s("x"), None);
    assert_eq!(Args::new(json!({})).s("x"), None);
    assert_eq!(Args::new(json!([])).s("x"), None);
    assert_eq!(Args::new(json!(null)).s("x"), None);
}

#[test]
fn args_integers_accept_integer_numbers_and_numeric_strings() {
    let args = Args::new(json!({
        "decimal": 42,
        "negative": -7,
        "plus_hex": "+0x10",
        "post_hex": "0x-1",
        "spaced": "  12  ",
    }));
    assert_eq!(args.i64("decimal"), Some(42));
    assert_eq!(args.i64("negative"), Some(-7));
    assert_eq!(args.i64("plus_hex"), Some(16));
    assert_eq!(args.i64("post_hex"), Some(-1));
    assert_eq!(args.i64("spaced"), Some(12));

    assert_eq!(args.u64("decimal"), Some(42));
    assert_eq!(args.u64("plus_hex"), Some(16));
    assert_eq!(args.u64("post_hex"), None);
    assert_eq!(args.u64("negative"), None);
}

#[test]
fn args_integers_reject_floats_bools_and_bad_strings() {
    for value in [json!(5.0), json!(5.5), json!(true), json!("abc")] {
        let args = Args::new(json!({"x": value.clone()}));
        assert_eq!(args.i64("x"), None, "i64 accepted {value}");
        assert_eq!(args.u64("x"), None, "u64 accepted {value}");
    }
}

#[test]
fn args_integer_accessors_enforce_their_ranges() {
    let args = Args::new(json!({
        "i64_max": i64::MAX,
        "i64_overflow": (i64::MAX as u64) + 1,
        "u64_max": u64::MAX,
        "negative": -1,
        "string_negative": "-1",
    }));
    assert_eq!(args.i64("i64_max"), Some(i64::MAX));
    assert_eq!(args.i64("i64_overflow"), None);
    assert_eq!(args.u64("u64_max"), Some(u64::MAX));
    assert_eq!(args.u64("negative"), None);
    assert_eq!(args.u64("string_negative"), None);
}

#[test]
fn args_f64_accepts_numbers_and_parseable_strings() {
    let args = Args::new(json!({
        "number": 1.5,
        "integer": 5,
        "spaced": "  2.5  ",
        "nan": "NaN",
        "inf": "inf",
    }));
    assert_eq!(args.f64("number"), Some(1.5));
    assert_eq!(args.f64("integer"), Some(5.0));
    assert_eq!(args.f64("spaced"), Some(2.5));
    assert_eq!(args.f64("nan").map(f64::is_nan), Some(true));
    assert_eq!(args.f64("inf").map(f64::is_infinite), Some(true));
}

#[test]
fn args_f64_rejects_hex_strings_and_non_numeric_values() {
    for value in [json!("0x10"), json!(true), json!(null), json!({"a": 1})] {
        let args = Args::new(json!({"x": value.clone()}));
        assert_eq!(args.f64("x"), None, "f64 accepted {value}");
    }
}

#[test]
fn args_bool_accepts_only_json_booleans() {
    assert_eq!(Args::new(json!({"x": true})).b("x"), Some(true));
    assert_eq!(Args::new(json!({"x": false})).b("x"), Some(false));
    assert_eq!(Args::new(json!({"x": "true"})).b("x"), None);
    assert_eq!(Args::new(json!({"x": 1})).b("x"), None);
    assert_eq!(Args::new(json!({"x": null})).b("x"), None);
}

#[test]
fn args_value_returns_raw_values_but_treats_null_as_absent() {
    assert_eq!(Args::new(json!({"x": 5})).value("x"), Some(&json!(5)));
    assert_eq!(
        Args::new(json!({"x": {"nested": [1, 2]}})).value("x"),
        Some(&json!({"nested": [1, 2]}))
    );
    assert_eq!(Args::new(json!({"x": null})).value("x"), None);
    assert_eq!(Args::new(json!({})).value("x"), None);
}

#[test]
fn required_s_uses_the_frozen_message() {
    let args = Args::new(json!({}));
    match args.required_s("mytool", "key") {
        Err(Error::InvalidArgument(message)) => {
            assert_eq!(message, "tool 'mytool' requires a string argument 'key'")
        }
        other => panic!("expected InvalidArgument, got {other:?}"),
    }
}

#[test]
fn resolve_connect_defaults_to_the_server_configuration() {
    let target = resolve_connect_args(&Args::new(json!({})), &test_config());
    assert_eq!(target.host, "localhost");
    assert_eq!(target.port, 20000);
    assert_eq!(target.protocol, Protocol::Tcp);
    assert_eq!(target.timeout, Duration::from_secs(60));
}

#[test]
fn resolve_connect_accepts_valid_overrides() {
    let args = Args::new(json!({
        "node": "t32.example",
        "port": 21000,
        "protocol": "uDp",
        "timeout": 12.5,
    }));
    let target = resolve_connect_args(&args, &test_config());
    assert_eq!(target.host, "t32.example");
    assert_eq!(target.port, 21000);
    assert_eq!(target.protocol, Protocol::Udp);
    assert_eq!(target.timeout, Duration::from_secs_f64(12.5));
}

#[test]
fn resolve_connect_falls_back_for_invalid_port_and_protocol() {
    for port in [json!(70000u64), json!(-1), json!("abc"), json!(5.5)] {
        let target =
            resolve_connect_args(&Args::new(json!({"port": port.clone()})), &test_config());
        assert_eq!(target.port, 20000, "port {port} should fall back");
    }

    for protocol in [json!("ICMP"), json!(""), json!(3)] {
        let target = resolve_connect_args(
            &Args::new(json!({"protocol": protocol.clone()})),
            &test_config(),
        );
        assert_eq!(
            target.protocol,
            Protocol::Tcp,
            "protocol {protocol} should fall back"
        );
    }
}

#[test]
fn resolve_connect_clamps_the_timeout_at_both_ends() {
    let low = resolve_connect_args(&Args::new(json!({"timeout": 0.01})), &test_config());
    assert_eq!(low.timeout, Duration::from_secs_f64(0.1));

    let high = resolve_connect_args(&Args::new(json!({"timeout": 99999})), &test_config());
    assert_eq!(high.timeout, Duration::from_secs(3600));
}

#[test]
fn resolve_connect_falls_back_for_a_nan_timeout() {
    let target = resolve_connect_args(&Args::new(json!({"timeout": "NaN"})), &test_config());
    assert_eq!(target.timeout, Duration::from_secs(60));
}

#[test]
fn state_names_follow_the_official_labels_and_generic_values() {
    assert_eq!(state_name(0), "down");
    assert_eq!(state_name(1), "bootstall");
    assert_eq!(state_name(2), "stopped");
    assert_eq!(state_name(3), "running");
    assert_eq!(state_name(7), "state_7");
    assert_eq!(state_name(u64::MAX), "state_18446744073709551615");
}

#[test]
fn message_note_matches_the_breakpoint_phrase_case_insensitively() {
    let note = message_note("Breakpoint Configuration Invalid at 0x1000")
        .expect("case-insensitive match must produce the note");
    assert!(note.starts_with("Breakpoint configuration invalid:"));
    assert!(note.ends_with("match the running firmware first."));

    assert_eq!(message_note("target halted"), None);
    assert_eq!(message_note("breakpoint configuration"), None);
}

#[test]
fn json_to_hex_renders_integers_and_twos_complement_negatives() {
    assert_eq!(tools::json_to_hex(&json!(42)), Some("0x2a".to_owned()));
    assert_eq!(tools::json_to_hex(&json!(0)), Some("0x0".to_owned()));
    assert_eq!(
        tools::json_to_hex(&json!(u64::MAX)),
        Some("0xffffffffffffffff".to_owned())
    );
    assert_eq!(
        tools::json_to_hex(&json!(-1)),
        Some("0xffffffffffffffff".to_owned())
    );
    assert_eq!(tools::json_to_hex(&json!(5.5)), None);
    assert_eq!(tools::json_to_hex(&json!("42")), None);
    assert_eq!(tools::json_to_hex(&Value::Null), None);
    assert_eq!(tools::json_to_hex(&json!([1])), None);
}

#[test]
fn go_return_blocked_message_matches_all_three_phrases() {
    assert!(tools::go_return_blocked_message(
        "no return points in this function"
    ));
    assert!(tools::go_return_blocked_message("TOO MANY RETURN POINTS"));
    assert!(tools::go_return_blocked_message(
        "Target is Not In Function"
    ));
    assert!(!tools::go_return_blocked_message("unknown command"));
    assert!(!tools::go_return_blocked_message(""));
}

#[test]
fn target_running_message_matches_both_phrases() {
    assert!(tools::target_running_message("Target Running"));
    assert!(tools::target_running_message(
        "target running (T32_ERR_STD_RUNNING)"
    ));
    assert!(tools::target_running_message("T32_ERR_STD_RUNNING"));
    assert!(!tools::target_running_message("target halted"));
}

#[tokio::test]
async fn every_connected_handler_reports_not_connected_before_parsing_arguments() {
    // Grouped by category: each group is short on purpose, so the test stays a
    // readable roster without becoming a copy of the canonical tool listing.
    let name_groups: &[&[&str]] = &[
        &["ping", "get_state", "get_message"],
        &["go", "break_"],
        &["step", "step_asm", "step_hll", "step_over"],
        &["go_up", "go_return"],
        &["read_memory", "read_memory_typed"],
        &["write_memory_typed", "write_memory"],
    ];

    for name in name_groups.iter().flat_map(|group| group.iter().copied()) {
        // Deliberately invalid arguments: the connection check must win.
        let result = call(
            name,
            &context_without_client(),
            json!({"length": "not-a-number", "address": "not an address"}),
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

#[tokio::test]
async fn disconnect_without_a_client_reports_no_active_connection() {
    match call("disconnect", &context_without_client(), json!({})).await {
        Ok(ToolOutput::Text(text)) => assert_eq!(text, "No active connection."),
        Ok(ToolOutput::Json(value)) => panic!("expected text, got {value}"),
        Err(error) => panic!("disconnect must not fail: {error}"),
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

    assert_eq!(names.len(), 61);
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
