// SPDX-License-Identifier: Apache-2.0

//! Composite inspection tools.
//!
//! These tools combine several Remote API queries into one response and
//! degrade every failed field to `null`/`[]` instead of failing the call:
//! `get_context`, `get_system_info`, `backtrace`, and `snapshot` never return
//! an error once a session exists. `run_until` follows `Go.direct` semantics
//! (TRACE32 manages the temporary breakpoint); a timeout is a successful
//! result and always attempts a follow-up `Break`.
//!
//! `disassemble` returns raw instruction bytes because PRACTICE exposes no
//! disassembly text function; AArch64 targets additionally gain a server-side
//! decoded mnemonic text per instruction, and `search_memory` scans in
//! [`MAX_PACKET_SIZE`](crate::rcl::MAX_PACKET_SIZE) chunks while carrying the
//! last `needle.len() - 1` bytes across chunk boundaries so a pattern split by
//! a read is still found.

mod context;
mod memory;
mod snapshot;
mod stack;
mod symbols;

use std::time::Duration;

use serde_json::Value;

use crate::model::Address;

pub use context::{
    evaluate_expression, get_context, get_source_location, get_system_info, invalid_source_address,
    valid_source_address,
};
pub use memory::{
    check_search_bounds, check_search_span, dump_memory_formatted, dump_result, find_subslice,
    read_string, search_address, search_memory, string_result,
};
pub use snapshot::snapshot;
pub use stack::{
    backtrace, disassemble, instruction_blocks, resolve_backtrace_depth, run_until,
    run_until_timeout,
};
pub use symbols::{
    invalid_symbol_filter, list_functions, list_global_variables, symbol_count_expression,
    symbol_count_note, symbol_count_result, valid_symbol_filter,
};

/// Frozen `disassemble` note.
pub const DISASSEMBLE_NOTE: &str = "Raw instruction bytes. TRACE32 PRACTICE does not expose a \
     disassembly text function. AArch64 targets are decoded by the server: each instruction \
     gains a text field with the mnemonic; other architectures must be decoded by the caller \
     from the cpu field.";

/// Frozen `disassemble` warning when the implicit PC read fails.
pub const PC_FALLBACK_WARNING: &str = "Could not read PC register; address defaulted to 0x0. \
     Halt the target before disassembling.";

/// Frozen `run_until` note when the timeout branch halts the target.
pub const RUN_UNTIL_TIMEOUT_NOTE: &str = "run_until timed out; the target was halted and the \
     current pc/function is shown above. If pc is not near the target address, execution did \
     not reach it (often stuck in a wait/poll loop): analyze the current location instead of \
     blindly retrying or resetting the target.";

/// Frozen `run_until` note when the follow-up `Break` also fails.
pub const RUN_UNTIL_BREAK_FAILED_NOTE: &str = "run_until timed out and the follow-up break_ \
     failed, so the target may still be running. Check get_state and call break_ before \
     reading registers/memory.";

/// Frozen `run_until` note when the target halted at a different address than requested.
///
/// A halted target is not evidence that the requested address was reached:
/// another (often long-lived) breakpoint can stop the run first. Report the
/// mismatch explicitly so callers do not treat a stale breakpoint as success.
pub const RUN_UNTIL_STOPPED_ELSEWHERE_NOTE: &str = "run_until stopped before reaching the \
     target: the halted pc is a different address. Another breakpoint (often a stale one \
     from an earlier run) likely stopped execution first. The target is halted: call \
     list_breakpoints to find the unrelated breakpoint, delete it, then retry run_until. \
     Do not treat this stop as having reached the target.";

/// Maximum `Break` attempts for the halt paths.
///
/// A single rejected `Break` (transient debugger busy-ness, degraded board)
/// must not leave the target running; the halt is retried with a bound.
/// Shared by the `run_until` timeout branch and the `break_` tool (bug #11).
pub(crate) const BREAK_ATTEMPTS: usize = 3;

/// Pause between `Break` attempts.
pub(crate) const BREAK_RETRY_DELAY: Duration = Duration::from_millis(100);

/// A bare A64 address with no access class, machine, or space.
pub(super) fn plain_address(value: u64) -> Address {
    Address {
        access: None,
        machine: None,
        space: None,
        value,
    }
}

/// Optionally wrap an owned string as JSON, or `null`.
pub(super) fn option_string(value: Option<String>) -> Value {
    value.map_or(Value::Null, Value::String)
}
