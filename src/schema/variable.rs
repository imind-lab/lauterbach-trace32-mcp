// SPDX-License-Identifier: Apache-2.0

//! Source-level variable tools.

use rmcp::model::Tool;
use serde_json::json;

use super::tool;

/// Scalar variable reads and writes.
pub fn tools() -> Vec<Tool> {
    vec![
        tool(
            "read_variable",
            "Read a source-level scalar variable by name and return its decoded value; debug symbols must be loaded and the target halted.",
            json!({
                "name": {"type": "string"}
            }),
            &["name"],
        ),
        tool(
            "write_variable",
            "Write a scalar value to a source-level variable by name and return the stored value after normalizing numeric strings.",
            json!({
                "name": {"type": "string"},
                "value": {}
            }),
            &["name", "value"],
        ),
    ]
}
