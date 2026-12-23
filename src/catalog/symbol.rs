// SPDX-License-Identifier: Apache-2.0

//! Debug symbol lookup tools.

use serde_json::json;

use super::ToolSpec;
use crate::tools::policy::PolicyClass;

/// Symbol queries by name and by address.
pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec::new(
            "query_symbol_by_name",
            "Look up a debug symbol by name and return its address, path and size; load symbols for meaningful results.",
            json!({
                "name": {"type": "string"}
            }),
            &["name"],
            PolicyClass::Read,
            crate::tools::symbol::query_symbol_by_name,
        ),
        ToolSpec::new(
            "query_symbol_by_address",
            "Resolve the symbol that starts exactly at a target address, returning name, path and size plus a note when no symbol begins there.",
            json!({
                "address": {"type": "string"}
            }),
            &["address"],
            PolicyClass::Read,
            crate::tools::symbol::query_symbol_by_address,
        ),
    ]
}
