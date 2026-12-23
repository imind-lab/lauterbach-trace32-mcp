// SPDX-License-Identifier: Apache-2.0

//! Declarations of the trace analysis tools.

use serde_json::json;

use super::ToolSpec;
use crate::tools::policy::PolicyClass;

/// The trace analysis tool declarations, in registry order.
pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec::new(
            "get_trace_state",
            "Report the trace buffer state of a trace type: state code and name, buffer capacity in records, and the stored record number range.",
            json!({
                "tracetype": {"type": "integer", "default": 0}
            }),
            &[],
            PolicyClass::Read,
            crate::tools::trace::get_trace_state,
        ),
        ToolSpec::new(
            "read_trace",
            "Read up to count trace records of a trace type starting at start_record, decoding only the bit groups selected by mask; addresses render as hex strings and fields whose group is not selected are omitted.",
            json!({
                "tracetype": {"type": "integer", "default": 0},
                "start_record": {"type": "integer", "default": 0},
                "count": {"type": "integer", "default": 16},
                "mask": {"type": "integer", "default": 65535}
            }),
            &[],
            PolicyClass::Read,
            crate::tools::trace::read_trace,
        ),
    ]
}
