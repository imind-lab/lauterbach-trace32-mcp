// SPDX-License-Identifier: Apache-2.0

//! Declarations of the Lua tools.

use rmcp::model::Tool;
use serde_json::json;

use super::tool;

/// The Lua tool declarations, in registry order.
pub fn tools() -> Vec<Tool> {
    vec![tool(
        "run_lua_script",
        "Execute a Lua script inside TRACE32, passing base64-encoded input and returning up to output_size bytes of base64-encoded output (script path at most 512 bytes, decoded input at most 4095 bytes).",
        json!({
            "script_path": {"type": "string"},
            "mode": {"type": "integer", "default": 1},
            "input": {"type": "string"},
            "output_size": {"type": "integer", "default": 2048}
        }),
        &["script_path"],
    )]
}
