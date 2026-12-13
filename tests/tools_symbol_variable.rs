// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the variable and symbol tools' pure builders, plus the
//! Task 17 registry/empty-client contract shared by all eleven new handlers.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use lauterbach_trace32_mcp::config::{Config, Protocol};
use lauterbach_trace32_mcp::error::Error;
use lauterbach_trace32_mcp::model::{Address, Symbol};
use lauterbach_trace32_mcp::schema;
use lauterbach_trace32_mcp::tools::args::Args;
use lauterbach_trace32_mcp::tools::instance::ClientSlot;
use lauterbach_trace32_mcp::tools::symbol::{
    CLIENT_NOTE, symbol_by_address_result, symbol_by_name_result,
};
use lauterbach_trace32_mcp::tools::variable::{
    assignment_text, normalize_write_value, variable_result,
};
use lauterbach_trace32_mcp::tools::{self, ToolContext, ToolOutput};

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

// `Args` is re-exported here to keep the contract test's imports honest about
// the helper the handlers use; this also documents the coerce rules exercised
// by the normalization matrix above.
#[test]
fn args_helpers_still_coerce_strings_before_normalization() {
    let args = Args::new(json!({"value": "0x10"}));
    assert_eq!(args.s("value"), Some("0x10".to_owned()));
    assert_eq!(args.i64("value"), Some(16));
}
