// SPDX-License-Identifier: Apache-2.0

//! Server instructions sent to MCP clients during initialization.
//!
//! The text is written for a model that has not inspected any tool schema yet:
//! it explains the connection model, target states, address syntax, when to
//! prefer the composite tools, and how tool errors are reported. A
//! non-default execution policy appends a short policy section, configured
//! skill roots append the Skills section, configured extra instance ports
//! append the Instances section, and user-supplied hints are appended last
//! and verbatim so project-specific guidance is never rewritten.

use crate::tools::policy::ExecutionPolicy;

/// Baseline guidance independent of the configured hints.
const BASE: &str = "\
This server controls a Lauterbach TRACE32 debugger through its Remote API (RCL).

Connection
- Every debugger tool needs an active connection. After startup the server
  attempts the initial connection automatically in the background, retrying
  every 5 seconds until the first session is established, so the first
  attempts may still be pending when a client starts. If a tool reports
  RuntimeError (not connected) before that attempt completes, wait a few
  seconds or call `connect` with explicit `node`/port/protocol/timeout
  arguments.
- `connect` may be called at any time and replaces an existing session.
  `disconnect` also succeeds when no session is open, so it is safe in cleanup.
- `list_trace32_docs` and `search_trace32_docs` only read local files but still
  require a connection, matching the rest of the tool surface.

Target state
- `get_state` returns a numeric code and its name: 0 = down, 1 = bootstall
  (x86 only), 2 = stopped, 3 = running, following the official
  `T32_GetState` semantics. Any other value is returned as `state_<n>`.
- Read or write memory and registers only while the target is stopped (state
  2). If the state is running, call `break_` before inspecting the target;
  stepping may change the state, so re-check with `get_state`.
- `run_until` treats a timeout as a successful `reached=false` result, not an
  error.

Addresses and values
- Address arguments accept an access class: `D:` selects data space (for
  example `D:0x20000000`) and `P:` selects program space (for example
  `P:0x8000`). A bare numeric literal (for example `0x20000000` or `4096`)
  is also accepted and treated as a data-space address; symbol names are
  accepted where a tool documents them.
- `evaluate_expression` and `evaluate_function` evaluate PRACTICE syntax;
  `run_command` executes an arbitrary PRACTICE command.
- The target state is not implied by a previous call: check it with
  `get_state` when the outcome depends on whether the core is running.

Prefer composite tools
- Use the composite tools before chaining primitive calls: `get_context`,
  `snapshot`, `backtrace`, `get_source_location`, `evaluate_expression`,
  `get_system_info`, `disassemble`, `dump_memory_formatted`, `read_string`,
  `list_functions`, and `list_global_variables` collect related data in one
  round trip.
- Composite tools degrade gracefully: when a sub-query fails, the affected
  field becomes null or an empty collection instead of failing the whole call.
  Use `snapshot` for a broad first look and `get_context` around the current PC.

Errors
- A failed tool call sets `isError` and returns one text block containing
  compact JSON: {\"error\": \"<category>\", \"message\": \"<details>\",
  \"suggestion\": \"<next step>\"}. The `suggestion` field is omitted when no
  advice applies.
- Read the suggestion before retrying: it names the usual fix (halt the target,
  load symbols, check the address access class, reconnect, ...). Category names
  such as RuntimeError, ValueError, and MemoryReadAccessError are stable.

Symbols
- Debug symbols may be loaded with `Data.LOAD.ELF <file> /Nocode` when only
  symbols are wanted; `/Nocode` avoids writing the ELF code to target memory.
  Leave it out when the code itself should be loaded as well.";

/// Build the full server instructions in a fixed order, with one blank line
/// between sections: the baseline guidance (BASE), the policy section for
/// non-default policies, the Skills section when at least one skill root is
/// configured, the Instances section when at least one extra instance port is
/// configured, then non-empty user hints. `unrestricted` with no skills and no
/// extra instances appends no section, so the default text stays byte-for-byte
/// stable.
pub fn instructions(
    hints: Option<&str>,
    policy: ExecutionPolicy,
    skills_configured: bool,
    instances: &[u16],
) -> String {
    let mut text = BASE.to_owned();
    if policy != ExecutionPolicy::Unrestricted {
        text.push_str("\n\n");
        text.push_str(policy_section(policy));
    }
    if skills_configured {
        text.push_str("\n\n");
        text.push_str(SKILLS_SECTION);
    }
    if !instances.is_empty() {
        text.push_str("\n\n");
        text.push_str(&instances_section(instances));
    }
    if let Some(hints) = hints.filter(|hints| !hints.is_empty()) {
        text.push_str("\n\n");
        text.push_str(hints);
    }
    text
}

/// Render the Instances section for the configured extra ports.
///
/// The surrounding text is frozen: `tests/mcp_contract.rs` renders the same
/// template independently, and `docs/tool-spec.md` records the frozen text.
/// `instances` is non-empty whenever this is called; the ports keep their
/// configured order (first seen), joined with `", "`.
fn instances_section(instances: &[u16]) -> String {
    let ports = instances
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "Instances
- This server knows several TRACE32 instances on the same host, addressed by
  their Remote API port. Pass the optional integer `instance` argument to any
  tool except `manage_instances` to target one; omitting it uses the configured
  default port. `manage_instances` addresses an instance with its `port`
  argument instead.
- Configured extra ports: {ports}.
- Non-default instances connect on first use. Use `manage_instances` with
  action \"list\" for connection state, \"connect\" or \"disconnect\" with a port
  to manage a session explicitly."
    )
}

/// How to discover and run skill scripts, appended when `--skills` configured
/// at least one root. Frozen text.
const SKILLS_SECTION: &str = "Skills
- This server exposes skill scripts through the resources under
  trace32://skills. Read trace32://skills for the catalog, then run a script
  with `run_skill_script` (skill_name, script_name); it accepts the same
  optional `script_args` and `timeout` arguments as `run_practice_script`.";

/// The section appended under the `readonly` execution policy. Frozen text:
/// `tests/mcp_contract.rs` asserts it byte-for-byte, and `docs/tool-spec.md`
/// §执行策略 records the same frozen text.
const READONLY_POLICY: &str = "\
Execution policy
- This server runs with the 'readonly' execution policy: tools/list returns
  only read-only tools. Control, write, and PRACTICE tools are unavailable,
  and calling one fails with a PolicyError result. Do not attempt `go`,
  stepping, resets, memory or register writes, breakpoint changes, or
  PRACTICE/script execution.
- Inspect the target with the read-only tools that remain available, such as
  `get_state`, `get_system_info`, `get_context`, `read_memory`, `backtrace`,
  and `disassemble`. If a task needs to change the target, explain that the
  server must be restarted with a less restrictive --execution-policy.
- The policy is fixed at server startup (--execution-policy /
  T32_EXECUTION_POLICY).";

/// The section appended under the `strict` execution policy. Frozen text:
/// `tests/mcp_contract.rs` asserts it byte-for-byte, `docs/tool-spec.md`
/// §执行策略 records the same frozen text, and the tool list must stay in
/// sync with `STRICT_WHITELIST` in `src/tools/policy.rs`.
const STRICT_POLICY: &str = "\
Execution policy
- This server runs with the 'strict' execution policy: tools/list returns
  only the passive whitelist, and calling any other tool fails with a
  PolicyError result. The available tools are connect, disconnect, ping,
  get_state, get_message, get_system_info, get_trace_state, read_trace,
  get_window_content, get_practice_state, list_trace32_docs,
  search_trace32_docs, address_translate, list_per_files, per_read_register,
  and run_skill_script.
- `get_system_info` rejects `include_registers` under this policy: there is no
  register snapshot tool.
- `run_skill_script` only runs skill scripts whose header declares
  `\"strict\": true`; any other skill script call fails with a PolicyError.
- The policy is fixed at server startup (--execution-policy /
  T32_EXECUTION_POLICY).";

/// The policy section for a non-default execution policy.
///
/// The caller only invokes this for `readonly` or `strict`; `unrestricted`
/// yields an empty string so the default text stays byte-stable.
fn policy_section(policy: ExecutionPolicy) -> &'static str {
    match policy {
        ExecutionPolicy::Readonly => READONLY_POLICY,
        ExecutionPolicy::Strict => STRICT_POLICY,
        ExecutionPolicy::Unrestricted => "",
    }
}
