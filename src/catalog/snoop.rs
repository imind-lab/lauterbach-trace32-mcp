// SPDX-License-Identifier: Apache-2.0

//! Declarations of the snoop tools.

use serde_json::json;

use super::ToolSpec;
use crate::tools::policy::PolicyClass;

/// The snoop tool declarations, in registry order.
pub fn specs() -> Vec<ToolSpec> {
    vec![ToolSpec::new(
        "snoop_pc",
        "Diagnose a hung target that ignores break_ (CPU hang): arm the TRACE32 SNOOPer in PC mode for a short sampling window, then read and parse the SNOOPer.List records (per-core program counters, each with its raw line) to see where the target is actually executing. Falls back to nothing: when no records are captured the result says so.",
        json!({
            "duration": {"type": "number", "default": 2.0, "description": "Sampling window in seconds between SNOOPer.Arm and SNOOPer.OFF (0.1-60)"},
            "requested": {"type": "integer", "default": 4096, "description": "Bytes to read from the SNOOPer.List window (1-16000; truncated=true means page with get_window_content)"}
        }),
        &[],
        // Practice: drives the SNOOPer through the PRACTICE command channel
        // (`SNOOPer.Mode`/`Arm`/`OFF`) and opens `SNOOPer.List` through the
        // window command, so the tool cannot be offered under a policy that
        // promises no PRACTICE execution.
        PolicyClass::Practice,
        crate::tools::snoop::snoop_pc,
    )]
}
