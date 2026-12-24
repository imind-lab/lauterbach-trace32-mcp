// SPDX-License-Identifier: Apache-2.0

//! Declarations of the window tools.

use serde_json::json;

use super::ToolSpec;
use crate::tools::policy::PolicyClass;

/// The window tool declarations, in registry order.
pub fn specs() -> Vec<ToolSpec> {
    vec![ToolSpec::new(
        "get_window_content",
        "Read the text content of a TRACE32 window opened by a PRACTICE command such as List, Data.List or Register, up to requested bytes at a byte offset, reporting truncation for paging.",
        json!({
            "command": {"type": "string"},
            "requested": {"type": "integer", "default": 4096},
            "offset": {"type": "integer", "default": 0},
            "print_code": {"type": "string", "enum": ["ascii", "asciie", "asciip", "csv", "xml"], "default": "ascii"}
        }),
        &["command"],
        // Practice: `command` is an arbitrary PRACTICE command executed by
        // T32_GetWindowContent to open the window, so the tool cannot be
        // offered under a policy that promises no PRACTICE execution.
        PolicyClass::Practice,
        crate::tools::window::get_window_content,
    )]
}
