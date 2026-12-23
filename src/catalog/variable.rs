// SPDX-License-Identifier: Apache-2.0

//! Source-level variable tools.

use serde_json::json;

use super::ToolSpec;
use crate::tools::policy::PolicyClass;

/// Scalar variable reads and writes.
pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec::new(
            "read_variable",
            "Read a source-level scalar variable by name and return its decoded value; debug symbols must be loaded and the target halted. For array elements pass an indexed name like flags[0]; to read a whole array or a run of memory use read_memory.",
            json!({
                "name": {"type": "string"}
            }),
            &["name"],
            PolicyClass::Read,
            crate::tools::variable::read_variable,
        ),
        ToolSpec::new(
            "write_variable",
            "Write a scalar value to a source-level variable by name and return the stored value after normalizing numeric strings. Writes a single scalar only; array and struct wholes need indexed names or the memory tools.",
            json!({
                "name": {"type": "string"},
                "value": {}
            }),
            &["name", "value"],
            PolicyClass::Write,
            crate::tools::variable::write_variable,
        ),
    ]
}
