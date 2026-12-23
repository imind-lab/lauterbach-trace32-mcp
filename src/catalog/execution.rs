// SPDX-License-Identifier: Apache-2.0

//! Target execution-control tools.

use serde_json::json;

use super::ToolSpec;
use crate::tools::policy::PolicyClass;

/// Run, halt and stepping tools.
pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec::new(
            "go",
            "Resume program execution on the target and return action and status. Requires an active connection and a halted target with a loaded program.",
            json!({}),
            &[],
            PolicyClass::Control,
            crate::tools::execution::go,
        ),
        ToolSpec::new(
            "break_",
            "Halt the running target and return action, status, pc and the resolved function and source_file/source_line when symbols are available.",
            json!({}),
            &[],
            PolicyClass::Control,
            crate::tools::execution::break_,
        ),
        ToolSpec::new(
            "step",
            "Advance the halted target one step in the current HLL or assembly mode, returning action, status, pc and resolved source location.",
            json!({}),
            &[],
            PolicyClass::Control,
            crate::tools::execution::step,
        ),
        ToolSpec::new(
            "step_asm",
            "Execute one assembly instruction on the halted target and return action, status, pc, function and source location; symbol fields may be null.",
            json!({}),
            &[],
            PolicyClass::Control,
            crate::tools::execution::step_asm,
        ),
        ToolSpec::new(
            "step_hll",
            "Advance one high-level source line on the halted target and return action, status, pc and source fields when debug symbols are loaded.",
            json!({}),
            &[],
            PolicyClass::Control,
            crate::tools::execution::step_hll,
        ),
        ToolSpec::new(
            "step_over",
            "Step over the current function call on a halted target and return action, status, pc and the resolved source position.",
            json!({}),
            &[],
            PolicyClass::Control,
            crate::tools::execution::step_over,
        ),
        ToolSpec::new(
            "go_up",
            "Run the halted target until the current function returns to its caller, then return action, status, pc and source details.",
            json!({}),
            &[],
            PolicyClass::Control,
            crate::tools::execution::go_up,
        ),
        ToolSpec::new(
            "go_return",
            "Return immediately from the current function and report action, status, pc and source position; if TRACE32 rejects the return, fall back to go_up and flag it with fallback.",
            json!({}),
            &[],
            PolicyClass::Control,
            crate::tools::execution::go_return,
        ),
    ]
}
