// SPDX-License-Identifier: Apache-2.0

//! Declarations of the address translation tools.

use rmcp::model::Tool;
use serde_json::json;

use super::tool;

/// The address translation tool declarations, in registry order.
pub fn tools() -> Vec<Tool> {
    vec![tool(
        "address_translate",
        "Translate an address between the physical, logical and linear address spaces, for targets with an MMU; the result reports the translated address and the access class of the address space it landed in (D: data, P: program).",
        json!({
            "address": {"type": "string"},
            "translation": {
                "type": "string",
                "enum": ["physical", "logical", "linear"]
            }
        }),
        &["address", "translation"],
    )]
}
