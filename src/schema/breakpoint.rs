// SPDX-License-Identifier: Apache-2.0

//! Breakpoint management tools.

use rmcp::model::Tool;
use serde_json::json;

use super::tool;

/// Breakpoint creation, listing and deletion.
pub fn tools() -> Vec<Tool> {
    vec![
        tool(
            "set_breakpoint",
            "Create a typed breakpoint at an address with the chosen implementation, size, core and access type, returning its encoded text and any resolved symbol.",
            json!({
                "address": {"type": "string"},
                "core": {"type": "integer"},
                "enabled": {"type": "boolean", "default": true},
                "impl": {
                    "type": "string",
                    "default": "AUTO",
                    "enum": ["AUTO", "SOFT", "ONCHIP", "HARD", "MARK"]
                },
                "size": {"type": "integer"},
                "type": {
                    "type": "string",
                    "default": "PROGRAM",
                    "enum": ["PROGRAM", "READ", "WRITE", "RW"]
                }
            }),
            &["address"],
        ),
        tool(
            "list_breakpoints",
            "List every current breakpoint with its encoded description and, when an address is known, the matching function and source location.",
            json!({}),
            &[],
        ),
        tool(
            "delete_breakpoint",
            "Delete the breakpoint at an address after confirming one exists, verify that it disappeared, and return the deleted address.",
            json!({
                "address": {"type": "string"}
            }),
            &["address"],
        ),
    ]
}
