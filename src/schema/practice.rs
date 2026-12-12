// SPDX-License-Identifier: Apache-2.0

//! PRACTICE command, function, script and macro tools.

use rmcp::model::Tool;
use serde_json::json;

use super::tool;

/// Arbitrary PRACTICE execution plus global macro access.
pub fn tools() -> Vec<Tool> {
    vec![
        tool(
            "run_command",
            "Execute an arbitrary PRACTICE command on the connected debugger and echo it in the success message; the command may change target or debugger state.",
            json!({
                "command": {"type": "string"},
                "device_prompt": {
                    "type": "string",
                    "description": "Optional device prompt prefix prepended to the command, for example \"B::\" or \"::\"; a non-empty string of ASCII letters, digits, and '::' pairs, at most 10 characters."
                }
            }),
            &["command"],
        ),
        tool(
            "evaluate_function",
            "Evaluate a PRACTICE function expression and return its decoded result; Register(NAME) lookups automatically retry AArch64 aliases and known system registers.",
            json!({
                "function": {"type": "string"}
            }),
            &["function"],
        ),
        tool(
            "run_practice_script",
            "Run a PRACTICE CMM script on the TRACE32 host, waiting for completion unless an optional timeout in seconds is supplied.",
            json!({
                "script_path": {"type": "string"},
                "script_args": {
                    "type": "object",
                    "description": "Script arguments passed as key=value pairs on the DO command line after validation against the script's JSON header; only consulted when provided."
                },
                "timeout": {
                    "type": "number",
                    "default": 300,
                    "description": "Seconds to wait for the script to finish (default 300). Values <= 0 fire the script without waiting for completion, so stop_practice_script stays available to abort it."
                }
            }),
            &["script_path"],
        ),
        tool(
            "get_practice_macro",
            "Read the current value of a global PRACTICE macro by name and return the decoded value.",
            json!({
                "name": {"type": "string"}
            }),
            &["name"],
        ),
        tool(
            "set_practice_macro",
            "Assign a string value to a global PRACTICE macro, replacing the previous value seen by later commands and scripts.",
            json!({
                "name": {"type": "string"},
                "value": {"type": "string"}
            }),
            &["name", "value"],
        ),
    ]
}
