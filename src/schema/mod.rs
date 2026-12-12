// SPDX-License-Identifier: Apache-2.0

//! Definitions of the 60 MCP tools.
//!
//! Tool declarations are grouped by category. Each category module exposes a
//! `tools()` function returning its slice of the registry; [`all`] concatenates
//! them in dispatch order. The authoritative shape of every name, argument and
//! JSON schema is frozen in `docs/baseline/contract.json` and checked by
//! `tests/schema_contract.rs`.

pub mod breakpoint;
pub mod composite;
pub mod connection;
pub mod control;
pub mod execution;
pub mod lua;
pub mod memory;
pub mod practice;
pub mod register;
pub mod skills;
pub mod symbol;
pub mod trace;
pub mod translate;
pub mod variable;
pub mod window;

use std::sync::Arc;

use rmcp::model::{JsonObject, Tool};
use serde_json::{Map, Value};

/// Build a tool input schema from an argument property map.
///
/// Optional arguments are declared in `properties` together with their default
/// and enum, while `required` is emitted only when at least one argument is
/// mandatory. The baseline carries no `additionalProperties` key, so none is
/// emitted here.
pub(crate) fn input_schema(properties: Value, required: &[&str]) -> Arc<JsonObject> {
    let properties = properties
        .as_object()
        .expect("argument properties must be a JSON object")
        .clone();

    let mut schema = Map::new();
    schema.insert("type".to_owned(), Value::from("object"));
    schema.insert("properties".to_owned(), Value::Object(properties));
    if !required.is_empty() {
        schema.insert(
            "required".to_owned(),
            Value::Array(required.iter().map(|name| Value::from(*name)).collect()),
        );
    }
    Arc::new(schema)
}

/// Declare one MCP tool with its JSON input schema.
pub(crate) fn tool(
    name: &'static str,
    description: &'static str,
    properties: Value,
    required: &[&str],
) -> Tool {
    Tool::new(name, description, input_schema(properties, required))
}

/// Every tool exposed by the server, in dispatch order.
pub fn all() -> Vec<Tool> {
    let mut tools = Vec::with_capacity(60);
    tools.extend(connection::tools());
    tools.extend(execution::tools());
    tools.extend(memory::tools());
    tools.extend(register::tools());
    tools.extend(breakpoint::tools());
    tools.extend(variable::tools());
    tools.extend(symbol::tools());
    tools.extend(practice::tools());
    tools.extend(skills::tools());
    tools.extend(control::tools());
    tools.extend(composite::tools());
    tools.extend(trace::tools());
    tools.extend(window::tools());
    tools.extend(lua::tools());
    tools.extend(translate::tools());
    tools
}
