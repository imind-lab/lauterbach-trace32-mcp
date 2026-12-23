// SPDX-License-Identifier: Apache-2.0

//! Target memory and peripheral-register tools.

use serde_json::json;

use super::ToolSpec;
use crate::tools::policy::PolicyClass;

/// Memory reads/writes, string reads, hexdumps, searches and PER reads.
pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec::new(
            "read_memory",
            "Read raw target memory at an address and return a lowercase hex string, an ASCII rendering and the actual byte length.",
            json!({
                "address": {"type": "string"},
                "length": {"type": "integer"}
            }),
            &["address", "length"],
            PolicyClass::Read,
            crate::tools::memory::read_memory,
        ),
        ToolSpec::new(
            "read_memory_typed",
            "Decode one scalar of the requested type and byte order from target memory and return its numeric value; halt the target for reliable reads. type must be an exact supported name (int8/uint8/.../double, see the schema enum).",
            json!({
                "address": {"type": "string"},
                "byteorder": {
                    "type": "string",
                    "default": "little",
                    "enum": ["little", "big"]
                },
                "type": {
                    "enum": [
                        "int8",
                        "uint8",
                        "int16",
                        "uint16",
                        "int32",
                        "uint32",
                        "int64",
                        "uint64",
                        "float",
                        "double"
                    ],
                    "type": "string"
                }
            }),
            &["address", "type"],
            PolicyClass::Read,
            crate::tools::memory::read_memory_typed,
        ),
        ToolSpec::new(
            "write_memory_typed",
            "Encode a scalar with the requested type and byte order, store it at the given address, and return status written with the echoed value. type must be an exact supported name (int8/uint8/.../double, see the schema enum).",
            json!({
                "address": {"type": "string"},
                "byteorder": {
                    "type": "string",
                    "default": "little",
                    "enum": ["little", "big"]
                },
                "type": {
                    "enum": [
                        "int8",
                        "uint8",
                        "int16",
                        "uint16",
                        "int32",
                        "uint32",
                        "int64",
                        "uint64",
                        "float",
                        "double"
                    ],
                    "type": "string"
                },
                "value": {}
            }),
            &["address", "type", "value"],
            PolicyClass::Write,
            crate::tools::memory::write_memory_typed,
        ),
        ToolSpec::new(
            "read_string",
            "Read a NUL-terminated C string from target memory up to max_length characters and return the decoded text with its byte length.",
            json!({
                "address": {"type": "string"},
                "max_length": {"type": "integer", "default": 256}
            }),
            &["address"],
            PolicyClass::Read,
            crate::tools::composite::read_string,
        ),
        ToolSpec::new(
            "dump_memory_formatted",
            "Render target memory as a hexdump with 16 bytes per line, showing address, spaced hex bytes and ASCII, and return it with the byte count.",
            json!({
                "address": {"type": "string"},
                "length": {"type": "integer", "default": 256}
            }),
            &["address"],
            PolicyClass::Read,
            crate::tools::composite::dump_memory_formatted,
        ),
        ToolSpec::new(
            "write_memory",
            "Write hexadecimal bytes to target memory at an address and return the echoed input plus the number of bytes written.",
            json!({
                "address": {"type": "string"},
                "data": {"type": "string"}
            }),
            &["address", "data"],
            PolicyClass::Write,
            crate::tools::memory::write_memory,
        ),
        ToolSpec::new(
            "search_memory",
            "Scan a start/end address range for the first match of a hex byte pattern and return found, the hit address and the echoed search_range.",
            json!({
                "end_address": {"type": "string"},
                "pattern": {"type": "string"},
                "start_address": {"type": "string"}
            }),
            &["end_address", "pattern", "start_address"],
            PolicyClass::Read,
            crate::tools::composite::search_memory,
        ),
        ToolSpec::new(
            "per_read_register",
            "Read a peripheral register as 1, 2 or 4 little-endian bytes and return the combined integer with its hexadecimal form.",
            json!({
                "access_width": {
                    "type": "string",
                    "default": "long",
                    "enum": ["byte", "word", "long"]
                },
                "address": {"type": "string"}
            }),
            &["address"],
            PolicyClass::Read,
            crate::tools::peripheral::per_read_register,
        ),
    ]
}
