// SPDX-License-Identifier: Apache-2.0

//! Declarations of the target control tools.

use rmcp::model::Tool;
use serde_json::json;

use super::tool;

/// The target control tool declarations, in registry order.
pub fn tools() -> Vec<Tool> {
    vec![
        tool(
            "reset_cpu",
            "Reset the target CPU and bring the emulation up (SYStem.UP plus Register.RESet), which also re-establishes control of a crashed target; to stop a running program use break_ instead.",
            json!({}),
            &[],
        ),
        tool(
            "stop_practice_script",
            "Stop the running PRACTICE state machine, for example a long-running run_practice_script; the target keeps whatever state it reached and the script cannot be resumed.",
            json!({}),
            &[],
        ),
        tool(
            "get_practice_state",
            "Report whether the PRACTICE state machine is currently running a script or command.",
            json!({}),
            &[],
        ),
    ]
}
