// SPDX-License-Identifier: Apache-2.0

//! PRACTICE command, function, script, and global-macro tools.
//!
//! `run_command` and `evaluate_function` keep the generic Command/Function
//! operation families; the script and macro tools use the dedicated Practice
//! family so `90..=93` become `PracticeError`. `evaluate_function` adds the
//! AArch64 fallbacks only for a failed `Register(NAME)` whose error mentions
//! `unknown register name` AND whose `CPU()` probe names an AArch64 core:
//! `FP` is retried as `Register(X29)`, and known
//! system registers are read through the SPR access class. A failed fallback
//! returns the original error.
//!
//! Global macros are written through single-line commands — `GLOBAL &<name>`
//! (declaring an already existing macro fails, which is ignored) followed by
//! `&<name>="<value>"` with every double quote doubled, mirroring the
//! official `STRing.ESCapeQuotes` semantics; live-verified on R.2023.02 that
//! single-line definitions really reach the macro table. Reading needs a
//! different path: the single-line command channel never substitutes macro
//! references (`PRINT &x` fails with "operand expected"), so
//! `get_practice_macro` generates a temporary CRLF script whose `DO` prints
//! `mcp-macro=&<name>` and polls the message line for that prefix.

mod commands;
mod macros;
mod messages;
mod runner;
mod script;

pub use commands::{
    alias_note, evaluate_function, register_name, run_command, spr_fallback_note,
    valid_device_prompt,
};
pub use macros::{
    MACRO_LINE_PREFIX, MACRO_POLL_WINDOW, escape_quotes, get_practice_macro,
    is_unsubstituted_macro_line, is_valid_macro_name, macro_line_value, macro_reader_script,
    set_practice_macro,
};
pub use messages::{
    MESSAGE_ERROR_TYPE_BITS, SCRIPT_MESSAGE_DRAIN_CAP, ScriptMessageScan, is_error_typed,
    scan_script_message,
};
pub use runner::run_practice_script;
pub(crate) use runner::run_script_file;
pub use script::{
    DEFAULT_SCRIPT_TIMEOUT, MAX_SCRIPT_BYTES, MAX_TOOL_TIMEOUT, has_bare_lf,
    practice_script_timeout, script_sentinel, to_crlf,
};
pub(crate) use script::{
    PreparedScript, ScriptSource, TempScript, duration_from_seconds, next_script_id,
    prepare_script, read_script_file, strict_policy_error,
};
