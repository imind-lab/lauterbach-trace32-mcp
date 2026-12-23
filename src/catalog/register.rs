// SPDX-License-Identifier: Apache-2.0

//! Register read and write tools.

use serde_json::json;

use super::ToolSpec;
use crate::tools::policy::PolicyClass;

/// Single-register and whole-register-set tools.
pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec::new(
            "read_register",
            "Read a CPU, FPU or VPU register by name and return its value and unit; AArch64 aliases and known system registers are resolved automatically.",
            json!({
                "core": {"type": "integer"},
                "name": {"type": "string"}
            }),
            &["name"],
            PolicyClass::Read,
            crate::tools::register::read_register,
        ),
        ToolSpec::new(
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
            PolicyClass::Read,
            crate::tools::register::read_all_registers,
        ),
        ToolSpec::new(
            "write_register",
            "Write a value into a named CPU, FPU or VPU register, optionally on a specific core, and return the resulting register object.",
            json!({
                "core": {"type": "integer"},
                "name": {"type": "string"},
                "value": {}
            }),
            &["name", "value"],
            PolicyClass::Write,
            crate::tools::register::write_register,
        ),
    ]
}
