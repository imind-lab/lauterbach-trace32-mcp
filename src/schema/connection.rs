// SPDX-License-Identifier: Apache-2.0

//! Connection and diagnostic tools.

use rmcp::model::Tool;
use serde_json::json;

use super::tool;

/// Connection lifecycle, liveness and target-state tools.
pub fn tools() -> Vec<Tool> {
    vec![
        tool(
            "connect",
            "Open a Remote API session to a TRACE32 instance, replacing any existing session. Optional arguments override the configured host, port, protocol and connect timeout.",
            json!({
                "node": {"type": "string", "default": "localhost"},
                "port": {"type": "integer", "default": 20000},
                "protocol": {
                    "type": "string",
                    "default": "TCP",
                    "enum": ["TCP", "UDP"]
                },
                "timeout": {"type": "number", "default": 60.0}
            }),
            &[],
        ),
        tool(
            "disconnect",
            "Close the active TRACE32 connection and release its resources; the call also succeeds when no session is open, so it is safe during cleanup.",
            json!({}),
            &[],
        ),
        tool(
            "ping",
            "Probe the connected TRACE32 debugger and confirm that its Remote API session still answers requests.",
            json!({}),
            &[],
        ),
        tool(
            "get_state",
            "Read the target execution state and return the numeric state code plus its state_name (stopped, running, halted or background_running).",
            json!({}),
            &[],
        ),
        tool(
            "get_message",
            "Fetch the latest TRACE32 message line and return its text and numeric type; a diagnostic note is included when the message mentions an invalid breakpoint configuration.",
            json!({}),
            &[],
        ),
    ]
}
