// SPDX-License-Identifier: Apache-2.0

//! Definitions of the 62 MCP tools.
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
pub mod manage;
pub mod memory;
pub mod practice;
pub mod register;
pub mod skills;
pub mod snoop;
pub mod symbol;
pub mod trace;
pub mod translate;
pub mod variable;
pub mod window;

use std::sync::Arc;

use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use serde_json::{Map, Value};

use crate::tools::policy::{PolicyClass, class_of};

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

/// Tool annotations derived from the execution-policy class: read-only
/// tools are non-destructive and idempotent; control/write/PRACTICE tools
/// are conservatively destructive and non-idempotent. The debugging domain
/// is closed (`openWorldHint=false`), and no display title is set.
fn annotations(name: &str) -> ToolAnnotations {
    let read_only = class_of(name) == PolicyClass::Read;
    let mut annotations = ToolAnnotations::new();
    annotations.read_only_hint = Some(read_only);
    annotations.destructive_hint = Some(!read_only);
    annotations.idempotent_hint = Some(read_only);
    annotations.open_world_hint = Some(false);
    annotations
}

/// The per-call instance selector injected into every tool except
/// `manage_instances`. The optional integer is a Remote API port; omitting it
/// selects the configured default port (resolved by dispatch).
const INSTANCE_PROPERTY: &str =
    "TRACE32 Remote API port of the target instance (defaults to the configured port).";

/// Add the shared `instance` selector to a tool's argument property map.
///
/// Category declaration files never spell it out, so the selector cannot drift
/// between tools. `manage_instances` is exempt: it selects instances through
/// its own `port` argument because it manages the registry itself.
fn with_instance_selector(name: &str, properties: Value) -> Value {
    if name == "manage_instances" {
        return properties;
    }
    let mut properties = properties
        .as_object()
        .expect("argument properties must be a JSON object")
        .clone();
    properties.insert(
        "instance".to_owned(),
        serde_json::json!({
            "type": "integer",
            "description": INSTANCE_PROPERTY,
        }),
    );
    Value::Object(properties)
}

/// Declare one MCP tool with its JSON input schema and behavior hints.
pub(crate) fn tool(
    name: &'static str,
    description: &'static str,
    properties: Value,
    required: &[&str],
) -> Tool {
    let properties = with_instance_selector(name, properties);
    let mut tool = Tool::new(name, description, input_schema(properties, required));
    tool.annotations = Some(annotations(name));
    tool
}

/// Every tool exposed by the server, in dispatch order.
pub fn all() -> Vec<Tool> {
    let mut tools = Vec::with_capacity(62);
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
    tools.extend(manage::tools());
    tools.extend(composite::tools());
    tools.extend(trace::tools());
    tools.extend(window::tools());
    tools.extend(snoop::tools());
    tools.extend(lua::tools());
    tools.extend(translate::tools());
    tools
}
