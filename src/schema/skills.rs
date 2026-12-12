// SPDX-License-Identifier: Apache-2.0

//! Skill script execution tool.

use rmcp::model::Tool;
use serde_json::json;

use super::tool;

/// Run a PRACTICE script from a configured skill directory.
pub fn tools() -> Vec<Tool> {
    vec![tool(
        "run_skill_script",
        "Run a PRACTICE CMM script from a configured skill directory; skill_name selects the skill and script_name names the .cmm file without its extension.",
        json!({
            "script_args": {
                "type": "object",
                "description": "Script arguments passed as key=value pairs on the DO command line after validation against the script's JSON header; only consulted when provided."
            },
            "script_name": {"type": "string"},
            "skill_name": {"type": "string"},
            "timeout": {
                "type": "number",
                "default": 300,
                "description": "Seconds to wait for the script to finish (default 300). Values <= 0 fire the script without waiting for completion, so stop_practice_script stays available to abort it."
            }
        }),
        // The frozen baseline lists the arguments alphabetically, so the
        // required array follows the same order.
        &["script_name", "skill_name"],
    )]
}
