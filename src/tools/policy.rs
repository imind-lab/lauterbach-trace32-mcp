// SPDX-License-Identifier: Apache-2.0

//! Execution policy: tool classification and gating.
//!
//! The policy model — three levels (`unrestricted` default, `readonly`,
//! `strict`), classification into Control/Write/Practice/Read, and the
//! frozen `strict` whitelist — is borrowed as a behavior basis from the
//! official t32mcp execution policy (see `docs/official-t32mcp-review.md`
//! P0-1); the tables here are frozen by `docs/tool-spec.md` §执行策略.
//!
//! The policy only affects tool availability: resources are unaffected, and
//! the schema contract (`docs/baseline/contract.json`) stays frozen at the
//! full 62-tool surface (filtering happens at `tools/list` and dispatch).

/// The three execution policy levels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionPolicy {
    /// The default: the full 62-tool surface, exactly the pre-policy
    /// behavior.
    Unrestricted,
    /// Read-class tools only: no writes, no execution control, no PRACTICE
    /// code execution.
    Readonly,
    /// Only the passive whitelist: state and static information, no target
    /// content reads.
    Strict,
}

impl ExecutionPolicy {
    /// The stable policy name used in CLI/`T32_EXECUTION_POLICY` values and
    /// in the `PolicyError` message.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Unrestricted => "unrestricted",
            Self::Readonly => "readonly",
            Self::Strict => "strict",
        }
    }

    /// Parse a policy name; matching is ASCII-case-insensitive, and the
    /// error names every supported policy.
    pub fn parse(name: &str) -> Result<Self, String> {
        match name.to_ascii_lowercase().as_str() {
            "unrestricted" => Ok(Self::Unrestricted),
            "readonly" => Ok(Self::Readonly),
            "strict" => Ok(Self::Strict),
            other => Err(format!(
                "unsupported execution policy '{other}' (expected one of: unrestricted, \
                 readonly, strict)"
            )),
        }
    }
}

/// A tool's policy class. Everything not listed in the three explicit
/// tables is a [`PolicyClass::Read`] tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyClass {
    /// Changes target execution (`go`, stepping, resets, ...) or manages the
    /// instance registry (`manage_instances`).
    Control,
    /// Writes target or debugger state (memory, registers, breakpoints,
    /// macros, per files).
    Write,
    /// Executes arbitrary PRACTICE or code (commands, scripts, functions,
    /// expressions, Lua).
    Practice,
    /// Every other tool (connection/state/message, read-only queries, docs,
    /// per-file listing, trace reads, window content, translation).
    Read,
}

impl PolicyClass {
    /// The stable class name used in debug output and tests.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Control => "Control",
            Self::Write => "Write",
            Self::Practice => "Practice",
            Self::Read => "Read",
        }
    }
}

/// Control-class tools (frozen by `docs/tool-spec.md` §执行策略).
const CONTROL_TOOLS: &[&str] = &[
    "go",
    "break_",
    "step",
    "step_asm",
    "step_hll",
    "step_over",
    "go_up",
    "go_return",
    "reset_cpu",
    "run_until",
    "manage_instances",
];

/// Write-class tools (frozen by `docs/tool-spec.md` §执行策略).
const WRITE_TOOLS: &[&str] = &[
    "write_memory",
    "write_memory_typed",
    "write_register",
    "write_variable",
    "set_breakpoint",
    "delete_breakpoint",
    "set_breakpoint_at_symbol",
    "set_practice_macro",
    "load_per_file",
];

/// Practice-class tools (frozen by `docs/tool-spec.md` §执行策略).
///
/// `get_window_content` lives here because its `command` argument is an
/// arbitrary PRACTICE command (the official `T32_GetWindowContent` executes
/// it to open the window), so it cannot be offered under a policy that
/// promises no PRACTICE execution.
const PRACTICE_TOOLS: &[&str] = &[
    "run_command",
    "run_practice_script",
    "stop_practice_script",
    "evaluate_function",
    "evaluate_expression",
    "run_lua_script",
    "run_skill_script",
    "get_window_content",
    "snoop_pc",
];

/// The frozen strict whitelist. Order is significant: it is part of the
/// contract and asserted verbatim by `tests/tools_policy.rs`.
pub const STRICT_WHITELIST: &[&str] = &[
    "connect",
    "disconnect",
    "ping",
    "get_state",
    "get_message",
    "get_system_info",
    "get_trace_state",
    "read_trace",
    "get_practice_state",
    "list_trace32_docs",
    "search_trace32_docs",
    "address_translate",
    "list_per_files",
    "per_read_register",
    "run_skill_script",
];

/// The policy class of a tool. Unknown names default to
/// [`PolicyClass::Read`] (defensive; dispatch never sees one, since the
/// registry is closed).
pub fn class_of(name: &str) -> PolicyClass {
    if CONTROL_TOOLS.contains(&name) {
        PolicyClass::Control
    } else if WRITE_TOOLS.contains(&name) {
        PolicyClass::Write
    } else if PRACTICE_TOOLS.contains(&name) {
        PolicyClass::Practice
    } else {
        PolicyClass::Read
    }
}

/// Whether a tool is callable under a policy.
pub fn tool_allowed(policy: ExecutionPolicy, name: &str) -> bool {
    match policy {
        ExecutionPolicy::Unrestricted => true,
        ExecutionPolicy::Readonly => class_of(name) == PolicyClass::Read,
        ExecutionPolicy::Strict => STRICT_WHITELIST.contains(&name),
    }
}
