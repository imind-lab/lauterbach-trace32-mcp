// SPDX-License-Identifier: Apache-2.0

//! Server instructions sent to MCP clients during initialization.
//!
//! The text is written for a model that has not inspected any tool schema yet:
//! it explains the connection model, target states, address syntax, when to
//! prefer the composite tools, and how tool errors are reported. A
//! non-default execution policy appends a short policy section, configured
//! skill roots append the Skills section, and user-supplied hints are appended
//! last and verbatim so project-specific guidance is never rewritten.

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

/// Build the full server instructions: the baseline guidance, the policy
/// section for non-default policies, the Skills section when at least one
/// skill root is configured, then non-empty user hints after a blank line.
pub fn instructions(
    hints: Option<&str>,
    policy: ExecutionPolicy,
    skills_configured: bool,
) -> String {
    let mut text = BASE.to_owned();
    if policy != ExecutionPolicy::Unrestricted {
        text.push_str("\n\n");
        text.push_str(&policy_section(policy));
    }
    if skills_configured {
        text.push_str("\n\n");
        text.push_str(SKILLS_SECTION);
    }
    if let Some(hints) = hints.filter(|hints| !hints.is_empty()) {
        text.push_str("\n\n");
        text.push_str(hints);
    }
    text
}

/// How to discover and run skill scripts, appended when `--skills` configured
/// at least one root. Frozen text.
const SKILLS_SECTION: &str = "Skills
- This server exposes skill scripts through the resources under
  trace32://skills. Read trace32://skills for the catalog, then run a script
  with `run_skill_script` (skill_name, script_name); it accepts the same
  optional `script_args` and `timeout` arguments as `run_practice_script`.";

/// The short section describing a non-default execution policy.
///
/// The policy name and error category match `docs/tool-spec.md` §执行策略;
/// the prose is this server's own.
fn policy_section(policy: ExecutionPolicy) -> String {
    format!(
        "Execution policy\n\
         - This server runs with the '{name}' execution policy: tools/list only returns the \
         allowed tools, and calling any other tool fails with a PolicyError result. The policy \
         is fixed at server startup (--execution-policy / T32_EXECUTION_POLICY).",
        name = policy.name()
    )
}
