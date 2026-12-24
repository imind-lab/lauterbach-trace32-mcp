// SPDX-License-Identifier: Apache-2.0

//! Projection of the 62 MCP tools from the catalog into `rmcp` declarations.
//!
//! Tool declarations live in the single ordered catalog ([`crate::catalog`]);
//! [`all`] projects each entry into an `rmcp` [`Tool`] by adding the shared
//! `instance` selector, the JSON input schema and the annotations derived
//! from its execution-policy class. The authoritative shape of every name,
//! argument and JSON schema is frozen in `docs/baseline/contract.json` and
//! checked by `tests/schema_contract.rs`.

use std::sync::Arc;

use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use serde_json::{Map, Value};

use crate::tools::policy::PolicyClass;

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
fn annotations(policy: PolicyClass) -> ToolAnnotations {
    let read_only = policy == PolicyClass::Read;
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
/// Catalog declarations never spell it out, so the selector cannot drift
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

/// Every tool exposed by the server, in dispatch order.
pub fn all() -> Vec<Tool> {
    crate::catalog::all()
        .iter()
        .map(|spec| {
            let properties = with_instance_selector(spec.name, spec.properties.clone());
            let mut tool = Tool::new(
                spec.name,
                spec.description,
                input_schema(properties, spec.required),
            );
            tool.annotations = Some(annotations(spec.policy));
            tool
        })
        .collect()
}
