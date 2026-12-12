// SPDX-License-Identifier: Apache-2.0

//! Composite inspection tools and local documentation/PER helpers.
//!
//! The composite tools combine several Remote API queries into one response
//! and degrade individual fields to `null` instead of failing. The
//! documentation and PER helpers live here as well because they round out the
//! inspection surface but do not form a category of their own in the registry.

use rmcp::model::Tool;
use serde_json::json;

use super::tool;

/// Context snapshots, stack/code inspection, symbol statistics and local docs.
pub fn tools() -> Vec<Tool> {
    vec![
        tool(
            "get_context",
            "Collect a compact target context in one call: state, pc/sp/lr, current function, source location and CPU name, with each field degrading to null.",
            json!({
                "core": {"type": "integer"}
            }),
            &[],
        ),
        tool(
            "get_source_location",
            "Resolve the source file and line for an address, defaulting to the current PC, and return the location with function name; unresolved fields are null.",
            json!({
                "address": {"type": "string"}
            }),
            &[],
        ),
        tool(
            "evaluate_expression",
            "Evaluate a C/C++ expression and return its value and type, optionally adding a hex form; failures appear in an error field instead of failing the call. Prefer this tool for structured data: array elements (flags[0]), struct fields (v.f), pointer dereferences (*(int*)0x1000), and floats; read_variable reads a single scalar symbol only.",
            json!({
                "expression": {"type": "string"},
                "format": {
                    "type": "string",
                    "default": "decimal",
                    "enum": ["decimal", "hex", "string"]
                }
            }),
            &["expression"],
        ),
        tool(
            "get_system_info",
            "Report a structured system status: CPU name, CPU family and big-endian flag plus the configured instance, PowerView core focus, target state and state line; every unavailable field is null, and the full register snapshot is added only with include_registers.",
            json!({
                "include_registers": {"type": "boolean", "default": false}
            }),
            &[],
        ),
        tool(
            "backtrace",
            "Walk up to depth stack frames, returning each frame's address, function and source location, then restore the original frame position.",
            json!({
                "depth": {"type": "integer", "default": 20}
            }),
            &[],
        ),
        tool(
            "disassemble",
            "Read raw instruction bytes starting at an address or the current PC and return fixed-size blocks with addresses, the CPU name and a decoding note.",
            json!({
                "address": {"type": "string"},
                "count": {"type": "integer", "default": 10}
            }),
            &[],
        ),
        tool(
            "set_breakpoint_at_symbol",
            "Resolve a function or label name, or accept an address literal, and set a typed breakpoint there, returning the breakpoint text and enabled flag.",
            json!({
                "impl": {
                    "type": "string",
                    "default": "AUTO",
                    "enum": ["AUTO", "SOFT", "ONCHIP", "HARD", "MARK"]
                },
                "symbol": {"type": "string"},
                "type": {
                    "type": "string",
                    "default": "PROGRAM",
                    "enum": ["PROGRAM", "READ", "WRITE", "RW"]
                }
            }),
            &["symbol"],
        ),
        tool(
            "run_until",
            "Run until the target reaches an address or symbol or the timeout expires, returning reached and the final pc/function; a timeout is a normal result.",
            json!({
                "target": {"type": "string"},
                "timeout": {"type": "number", "default": 10.0}
            }),
            &["target"],
        ),
        tool(
            "snapshot",
            "Capture context, backtrace, breakpoints and system information in one call, optionally adding all registers; each section becomes null if it fails.",
            json!({
                "include_registers": {"type": "boolean", "default": false}
            }),
            &[],
        ),
        tool(
            "list_functions",
            "Count symbols matching a wildcard filter through sYmbol.COUNT and return count and filter; per-symbol iteration is unavailable, so items stays empty.",
            json!({
                "filter": {"type": "string"},
                "limit": {"type": "integer", "default": 100}
            }),
            &[],
        ),
        tool(
            "list_global_variables",
            "Count symbols matching a wildcard filter for global-variable inspection and return count and filter, with items always empty.",
            json!({
                "filter": {"type": "string"},
                "limit": {"type": "integer", "default": 100}
            }),
            &[],
        ),
        tool(
            "list_trace32_docs",
            "List official PDF manuals under the TRACE32 pdf directory with category, path and size, optionally narrowed by a category prefix.",
            json!({
                "category": {"type": "string"}
            }),
            &[],
        ),
        tool(
            "search_trace32_docs",
            "Search text extracted from the installed TRACE32 PDF manuals for a case-insensitive substring and return matching documents with snippets.",
            json!({
                "query": {"type": "string"}
            }),
            &["query"],
        ),
        tool(
            "list_per_files",
            "Recursively list PER peripheral description files under the TRACE32 installation, optionally narrowed by a case-insensitive filename filter.",
            json!({
                "filter": {"type": "string"}
            }),
            &[],
        ),
        tool(
            "load_per_file",
            "Load a PER peripheral description file into TRACE32, resolving relative paths against the installation directory and returning loaded false when the file is missing.",
            json!({
                "file_path": {"type": "string"}
            }),
            &["file_path"],
        ),
    ]
}
