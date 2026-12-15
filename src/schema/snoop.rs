// SPDX-License-Identifier: Apache-2.0

//! Declarations of the snoop tools.

use rmcp::model::Tool;
use serde_json::json;

use super::tool;

/// The snoop tool declarations, in registry order.
pub fn tools() -> Vec<Tool> {
    vec![tool(
        "snoop_pc",
        "Diagnose a hung target that ignores break_ (CPU hang): arm the TRACE32 SNOOPer in PC mode for a short sampling window, then read and parse the SNOOPer.List records (per-core program counters, each with its raw line) to see where the target is actually executing. Falls back to nothing: when no records are captured the result says so.",
        json!({
            "duration": {"type": "number", "default": 2.0, "description": "Sampling window in seconds between SNOOPer.Arm and SNOOPer.OFF (0.1-60)"},
            "requested": {"type": "integer", "default": 4096, "description": "Bytes to read from the SNOOPer.List window (1-16000; truncated=true means page with get_window_content)"}
        }),
        &[],
    )]
}
