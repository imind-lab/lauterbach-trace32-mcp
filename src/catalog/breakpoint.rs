// SPDX-License-Identifier: Apache-2.0

//! Breakpoint management tools.

use serde_json::json;

use super::ToolSpec;
use crate::tools::policy::PolicyClass;

/// Breakpoint creation, listing and deletion.
pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec::new(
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
            PolicyClass::Write,
            crate::tools::breakpoint::set_breakpoint,
        ),
        ToolSpec::new(
            "list_breakpoints",
            "List every current breakpoint with its encoded description and, when an address is known, the matching function and source location.",
            json!({}),
            &[],
            PolicyClass::Read,
            crate::tools::breakpoint::list_breakpoints,
        ),
        ToolSpec::new(
            "delete_breakpoint",
            "Delete the breakpoint at an address after confirming one exists, verify that it disappeared, and return the deleted address.",
            json!({
                "address": {"type": "string"}
            }),
            &["address"],
            PolicyClass::Write,
            crate::tools::breakpoint::delete_breakpoint,
        ),
    ]
}
