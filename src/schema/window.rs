// SPDX-License-Identifier: Apache-2.0

//! Declarations of the window tools.

use rmcp::model::Tool;
use serde_json::json;

use super::tool;

/// The window tool declarations, in registry order.
pub fn tools() -> Vec<Tool> {
    vec![tool(
        "get_window_content",
        "Read the text content of a TRACE32 window opened by a PRACTICE command such as List, Data.List or Register, up to requested bytes at a byte offset, reporting truncation for paging.",
        json!({
            "command": {"type": "string"},
            "requested": {"type": "integer", "default": 4096},
            "offset": {"type": "integer", "default": 0},
            "print_code": {"type": "string", "enum": ["ascii", "asciie", "asciip", "csv", "xml"], "default": "ascii"}
        }),
        &["command"],
    )]
}
