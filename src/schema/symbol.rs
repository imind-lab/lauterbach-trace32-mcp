// SPDX-License-Identifier: Apache-2.0

//! Debug symbol lookup tools.

use rmcp::model::Tool;
use serde_json::json;

use super::tool;

/// Symbol queries by name and by address.
pub fn tools() -> Vec<Tool> {
    vec![
        tool(
            "query_symbol_by_name",
            "Look up a debug symbol by name and return its address, path and size; load symbols for meaningful results.",
            json!({
                "name": {"type": "string"}
            }),
            &["name"],
        ),
        tool(
            "query_symbol_by_address",
            "Resolve the symbol that starts exactly at a target address, returning name, path and size plus a note when no symbol begins there.",
            json!({
                "address": {"type": "string"}
            }),
            &["address"],
        ),
    ]
}
