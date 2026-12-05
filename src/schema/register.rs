// SPDX-License-Identifier: Apache-2.0

//! Register read and write tools.

use rmcp::model::Tool;
use serde_json::json;

use super::tool;

/// Single-register and whole-register-set tools.
pub fn tools() -> Vec<Tool> {
    vec![
        tool(
            "read_register",
            "Read a CPU, FPU or VPU register by name and return its value and unit; AArch64 aliases and known system registers are resolved automatically.",
            json!({
                "core": {"type": "integer"},
                "name": {"type": "string"}
            }),
            &["name"],
        ),
        tool(
            "read_all_registers",
            "List target registers, optionally filtered by core and unit (CPU, FPU or VPU), returning an array of register objects.",
            json!({
                "core": {"type": "integer"},
                "unit": {
                    "enum": ["CPU", "FPU", "VPU"],
                    "type": "string"
                }
            }),
            &[],
        ),
        tool(
            "write_register",
            "Write a value into a named CPU, FPU or VPU register, optionally on a specific core, and return the resulting register object.",
            json!({
                "core": {"type": "integer"},
                "name": {"type": "string"},
                "value": {}
            }),
            &["name", "value"],
        ),
    ]
}
