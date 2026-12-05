// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the 51 MCP tool definitions.
//!
//! `docs/baseline/contract.json` freezes each tool name, its argument
//! properties (type, default, enum) and the required list. These tests project
//! that baseline onto `schema::all()` and additionally enforce description
//! hygiene so `tools/list` stays useful to MCP clients.

use std::collections::{BTreeMap, BTreeSet};

use lauterbach_trace32_mcp::schema;
use rmcp::model::Tool;
use serde_json::{Map, Value};

fn baseline() -> Value {
    serde_json::from_str(include_str!("../docs/baseline/contract.json"))
        .expect("contract.json must be valid JSON")
}

fn tools_by_name() -> BTreeMap<String, Tool> {
    let tools = schema::all();
    assert_eq!(tools.len(), 51, "server must expose exactly 51 tools");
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
fn tool_count_and_names_match_the_baseline() {
    let contract = baseline();
    assert_eq!(contract["tool_count"], Value::from(51));

    let expected: BTreeSet<String> = contract["tools"]
        .as_array()
        .expect("tools must be an array")
        .iter()
        .map(|tool| {
            tool["name"]
                .as_str()
                .expect("tool name must be a string")
                .to_owned()
        })
        .collect();

    let actual: BTreeSet<String> = tools_by_name().into_keys().collect();
    assert_eq!(actual, expected, "tool name set must match the baseline");
}

#[test]
fn input_schemas_match_the_baseline_projection() {
    let contract = baseline();
    let tools = tools_by_name();

    for entry in contract["tools"]
        .as_array()
        .expect("tools must be an array")
    {
        let name = entry["name"].as_str().expect("tool name must be a string");
        let tool = tools
            .get(name)
            .unwrap_or_else(|| panic!("missing tool {name}"));
        let input_schema = &*tool.input_schema;

        assert_eq!(
            input_schema.get("type"),
            Some(&Value::from("object")),
            "{name}: input schema type must be object"
        );
        for key in input_schema.keys() {
            assert!(
                matches!(key.as_str(), "type" | "properties" | "required"),
                "{name}: unexpected input schema key {key}"
            );
        }
        assert!(
            !input_schema.contains_key("additionalProperties"),
            "{name}: additionalProperties must not be emitted"
        );

        let actual_properties = input_schema
            .get("properties")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("{name}: properties must be an object"));

        let mut expected_properties = Map::new();
        let mut expected_required = Vec::new();
        for argument in entry["arguments"]
            .as_array()
            .expect("arguments must be an array")
        {
            let argument_name = argument["name"]
                .as_str()
                .expect("argument name must be a string");
            expected_properties.insert(argument_name.to_owned(), argument["schema"].clone());
            if argument["required"]
                .as_bool()
                .expect("required must be a boolean")
            {
                expected_required.push(Value::from(argument_name));
            }
        }

        assert_eq!(
            actual_properties.len(),
            expected_properties.len(),
            "{name}: argument property count mismatch"
        );
        for (argument_name, expected_schema) in &expected_properties {
            let actual_schema = actual_properties
                .get(argument_name)
                .unwrap_or_else(|| panic!("{name}: missing argument {argument_name}"));
            assert_eq!(
                actual_schema, expected_schema,
                "{name}.{argument_name}: argument schema mismatch"
            );
        }

        if expected_required.is_empty() {
            assert!(
                !input_schema.contains_key("required"),
                "{name}: required must be omitted when empty"
            );
        } else {
            assert_eq!(
                input_schema.get("required"),
                Some(&Value::Array(expected_required)),
                "{name}: required list mismatch"
            );
        }
    }
}

#[test]
fn descriptions_are_present_printable_and_original() {
    for (name, tool) in tools_by_name() {
        let description = tool
            .description
            .as_deref()
            .unwrap_or_else(|| panic!("{name}: missing description"));
        let length = description.chars().count();
        assert!(
            (20..=400).contains(&length),
            "{name}: description length {length} outside 20..=400"
        );
        assert!(
            description
                .chars()
                .all(|character| character.is_ascii() && (' '..='~').contains(&character)),
            "{name}: description must contain ASCII printable characters only"
        );
        let upper = description.to_ascii_uppercase();
        assert!(
            !upper.contains("TODO") && !upper.contains("TBD"),
            "{name}: description contains placeholder text"
        );
    }
}

#[test]
fn capability_guidance_is_present_in_descriptions() {
    let tools = tools_by_name();
    let description_of = |name: &str| {
        tools[name]
            .description
            .as_deref()
            .unwrap_or_else(|| panic!("{name}: missing description"))
    };
    assert!(
        description_of("read_variable").contains("flags[0]"),
        "read_variable must teach indexed array names"
    );
    assert!(
        description_of("read_variable").contains("read_memory"),
        "read_variable must point whole-array reads at read_memory"
    );
    assert!(
        description_of("evaluate_expression").contains("pointer"),
        "evaluate_expression must advertise structured-expression reads"
    );
    assert!(
        description_of("write_variable").contains("scalar only"),
        "write_variable must state the scalar-only boundary"
    );
    for name in ["read_memory_typed", "write_memory_typed"] {
        assert!(
            description_of(name).contains("exact supported name"),
            "{name} must require an exact type name"
        );
    }
}
