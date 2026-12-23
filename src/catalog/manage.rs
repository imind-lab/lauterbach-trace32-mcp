// SPDX-License-Identifier: Apache-2.0

//! Declaration of the instance-management tool.
//!
//! `manage_instances` is the only tool that manages the per-port registry
//! itself, so it selects an instance through its own `port` argument instead
//! of the `instance` selector injected into every other tool's schema.

use serde_json::json;

use super::ToolSpec;
use crate::tools::policy::PolicyClass;

/// The instance-management tool declaration.
pub fn specs() -> Vec<ToolSpec> {
    vec![ToolSpec::new(
        "manage_instances",
        "List, connect, or disconnect TRACE32 instances by Remote API port (multi-instance/AMP setups).",
        json!({
            "action": {"type": "string", "enum": ["list", "connect", "disconnect"]},
            "port": {
                "type": "integer",
                "description": "Instance port for connect/disconnect (defaults to the configured port)."
            }
        }),
        &["action"],
        PolicyClass::Control,
        crate::tools::manage::manage_instances,
    )]
}
