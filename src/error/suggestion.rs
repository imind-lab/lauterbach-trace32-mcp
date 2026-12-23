// SPDX-License-Identifier: Apache-2.0

//! Actionable suggestions for tool error payloads.
//!
//! Matching is ASCII-case-insensitive and substring based. The input is only
//! ever inspected through `contains`, so arbitrary UTF-8 (including very long
//! or NUL-containing strings) is handled without slicing or panicking.
//!
//! Rule order is significant. `symbol not found` has the highest priority,
//! and the SPR bus-error rule must run before the generic bus-error rule
//! because `bus error at address SPR:` also matches the generic phrase.
//! The suggestion texts are part of the frozen external contract.

use crate::error::Error;

/// Return the suggestion for a fully typed error.
pub fn for_error(err: &Error) -> String {
    let message = err.to_string();
    let lower = message.to_lowercase();

    // A skill script refused by the 'strict' policy is a script-declaration
    // or server-configuration issue: name the header gate and the two ways
    // out instead of the generic "tool not in the allowed set" advice.
    if let Error::ScriptPolicy(_) = err {
        return "The 'strict' execution policy only runs skill scripts whose header declares \
                \"strict\": true. Start the server with --execution-policy unrestricted or add \
                the declaration to the script header."
            .to_owned();
    }

    // The policy gate is a server configuration issue, not an argument or
    // target state issue: name the running policy and how to widen it.
    if let Error::Policy(_, policy) = err {
        return format!(
            "The server runs with the '{policy}' execution policy. This tool is not in the \
             policy's allowed set; start the server with --execution-policy unrestricted (or \
             another policy that includes it) to enable it."
        );
    }

    if lower.contains("symbol not found") {
        return "Symbol not found. Load debug symbols first with run_command(\"Data.LOAD.ELF \
                <path/to/file.elf> /nocode\")."
            .to_owned();
    }
    if let Some(text) = from_message(&message) {
        return text.to_owned();
    }
    default_for(err).to_owned()
}

/// Match a rendered TRACE32 message to targeted advice.
///
/// Returns `None` when no specific rule applies; callers then fall back to the
/// category default.
pub fn from_message(message: &str) -> Option<&'static str> {
    let lower = message.to_lowercase();

    if lower.contains("bus error at address spr:") {
        return Some(
            "The SPR address is not defined in the loaded per file or is inaccessible in the \
             current debug state. This is not a halt problem: retrying after 'break_' gives the \
             same bus error. Do not guess other SPR addresses; read ESR_EL1 / FAR_EL1 / ELR_EL1 \
             or consult the per file.",
        );
    }
    if lower.contains("wrong parameter type") && lower.contains("address") {
        return Some(
            "PRACTICE arguments are type-classed: a bare 0x... literal is INTEGER and \
             ADDRESS-class parameters reject it. Use P:0x... (program space) or D:0x... (data \
             space), or a symbol name; ADDRESS() is not a PRACTICE function. To look up the \
             symbol at an address use the query_symbol_by_address tool.",
        );
    }
    if lower.contains("unknown register name") {
        return Some(
            "TRACE32's register window only exposes CPU/FPU/VPU registers. On AArch64 targets, \
             system registers (ESR_EL1, SCTLR_EL1, ...) use the SPR access class: \
             evaluate_function(\"d.l(spr:0x...)\") for 32-bit or \"d.q(spr:0x...)\" for 64-bit; \
             SPR address = MRS encoding op0<<16|op1<<12|CRn<<8|CRm<<4|op2. FP is the alias of \
             X29.",
        );
    }
    if lower.contains("register not found") {
        return Some(
            "TRACE32's register window only exposes CPU/FPU/VPU registers. On AArch64 targets, \
             system registers are read through the SPR access class (read_register falls back \
             automatically for known names; otherwise use evaluate_function(\
             \"d.l/d.q(spr:0x...)\")). FP is the alias of X29. Use read_all_registers to see the \
             names this core exposes.",
        );
    }
    if lower.contains("exceeds the number of cores") {
        return Some(
            "The 'core' argument is out of range: core ids run from 0 to the number of cores \
             minus 1 (a dual-core target exposes cores 0 and 1). Check the target's core count \
             in your board configuration; evaluate_function(\"CORE()\") returns the core \
             currently in focus.",
        );
    }
    if lower.contains("unknown command") {
        return Some(
            "TRACE32 does not recognize this command name — this is not a syntax/parameter \
             error. Check the exact command spelling with the search_trace32_docs tool (or the \
             TRACE32 documentation); the command may not exist in this T32 version. Window \
             commands such as List.Asm / Data.View only refresh PowerView and do not return \
             data.",
        );
    }
    if lower.contains("bus error at address") {
        return Some(
            "The target rejected this memory access (unmapped/read-only/protected region or \
             wrong access class), not a command syntax error. Verify the address and access \
             class (D:/P:) and whether the target is halted. If the command was Data.load.elf, \
             it writes PT_LOAD segments to target memory — add /Nocode to load symbols only.",
        );
    }
    if lower.contains("target system down") {
        return Some(
            "The target system is down (SYStem.Mode Down, get_state state 0). Bring it up with \
             run_command(\"SYStem.Up\") or your board bring-up script, then verify with get_state; \
             memory/register tools need the system up.",
        );
    }
    // Live-observed 2026-12-15/16 (report §22.7/§23): Go.Up / Go.Return
    // answer "no such stack frame" when the halt point sits outside any
    // unwindable frame (reset entry, coredump loop); the generic
    // "check command syntax" default was actively misleading.
    if lower.contains("no such stack frame") {
        return Some(
            "The halt point is not inside a call stack frame TRACE32 can unwind \
             (e.g., the reset entry or an idle/dump routine after a crash), so \
             Go.Up / Go.Return cannot find the caller — this is not a command \
             syntax problem. Halt at a location with a valid frame first \
             (set_breakpoint_at_symbol or set_breakpoint on a regular function, \
             then go) and call go_up/go_return from there.",
        );
    }
    // Live-observed on the R.2023.02 install without Lua (report §11/§23):
    // run_lua_script answers T32_ERR_STD_FATAL (255); status 255 is generic,
    // so the advice names the Lua case and points other tools at get_message.
    if lower.contains("t32_err_std_fatal") {
        return Some(
            "T32 answered with a fatal error (T32_ERR_STD_FATAL). On a TRACE32 \
             build without Lua integrated this is how run_lua_script always fails \
             (live-observed on R.2023.02); script through run_practice_script or \
             run_skill_script instead. If the error came from another tool, check \
             the TRACE32 message log with get_message before retrying.",
        );
    }
    // Live-observed 2026-12-16 (agent-feedback round): connecting to a
    // port that hosts another protocol (an HTTP server answered the
    // Remote API handshake with a 501 status line) fails the handshake,
    // and a refused or unreachable endpoint fails TCP setup; the generic
    // "connection lost" advice is circular for a connect attempt.
    if lower.contains("tcp handshake with") {
        return Some(
            "The port accepted the TCP connection but did not answer the TRACE32 \
             Remote API handshake — host/port probably do not point at a TRACE32 \
             Remote API endpoint. Check the endpoint and the TRACE32 config \
             (RCL=NETASSIST/NETTCP and PORT in config.t32), then call 'connect' \
             again with the corrected host/port.",
        );
    }
    if lower.contains("tcp connection to") {
        return Some(
            "The TCP connection to the endpoint could not be established. Check that \
             the host and port are correct and reachable — the port must be a TRACE32 \
             Remote API endpoint (RCL=NETASSIST/NETTCP and PORT in config.t32) — then \
             call 'connect' again.",
        );
    }
    // Bug #11: the break_ tool rewrites a persistent halt rejection into
    // "halt was rejected while the target is running: …". This pattern must
    // be checked BEFORE "target running" (which would advise "Call 'break_'
    // first" — the very action that just failed) and before the generic
    // Api/Desync default (the connection is healthy in this failure mode).
    if lower.contains("halt was rejected") {
        return Some(
            "The Break command was rejected even though the target reports running — the core \
             is likely not responding to the debug halt request (observed live after a session \
             left the target running on a degraded debug link). Retry break_ after a few \
             seconds and check get_state; run the snoop_pc tool to sample where the cores are \
             actually executing (SNOOPer in PC mode) and confirm the hang; if halts keep \
             failing, power-cycle the board or re-run your bring-up script (SYStem.Up) — the \
             debug connection itself is fine and does not need reconnecting.",
        );
    }
    if lower.contains("target not running") || lower.contains("err_std_notrunning") {
        return Some(
            "The target is not running (T32_ERR_STD_NOTRUNNING) — it is already stopped or the \
             system is down. Check get_state; if the system is down, bring it up with \
             run_command(\"SYStem.Up\") or your board bring-up script instead of calling 'break_'.",
        );
    }
    if lower.contains("target running") || lower.contains("err_std_running") {
        return Some(
            "The target is already running. Call 'break_' first (run_until now stops a running \
             target automatically).",
        );
    }
    if lower.contains("no breakpoint exists") {
        return Some(
            "The breakpoint was not present before the delete; nothing was deleted. Use \
             list_breakpoints to see the real breakpoints and delete by a listed address.",
        );
    }
    if lower.contains("still listed") && lower.contains("breakpoint") {
        return Some(
            "The breakpoint is still present after the delete command. Retry \
             delete_breakpoint, or use run_command(\"Break.Delete <address>\").",
        );
    }
    None
}

/// Category-level advice used when no message pattern matches.
fn default_for(err: &Error) -> &'static str {
    match err {
        Error::NotConnected => "Call the 'connect' tool first.",
        Error::Connection(_) => "Connection lost. Try calling 'connect' again.",
        Error::Command(_) => "Check command syntax. Use 'run_command' help for examples.",
        Error::Function(_) => {
            "Function may not exist or target not halted. Halt with 'break_' first."
        }
        Error::MemoryRead(_) => {
            "Cannot read memory. Halt target with 'break_' and check address/access class."
        }
        Error::MemoryWrite(_) => "Cannot write memory. Region may be read-only or protected.",
        Error::Register(_) | Error::RegisterNotFound(_) | Error::RegisterParameter(_) => {
            "Register access failed. Halt target with 'break_' and check register name."
        }
        Error::Breakpoint(_) | Error::BreakpointAddress(_) => {
            "Breakpoint operation failed. Check address and breakpoint type."
        }
        Error::Symbol(_) => "Symbol not found. Ensure debug symbols are loaded.",
        Error::Variable(_) => {
            "Variable access failed. Ensure debug symbols are loaded and target is halted."
        }
        Error::Practice(_) => "Check script path and PRACTICE syntax.",
        Error::Api { code: 4, .. } => {
            // Official t32.h: 4 = T32_ERR_STD_RESET ("target is in reset").
            // Live-verified on R.2023.02: register-object reads answer with
            // status 4 and an empty detail while the system is down.
            "The target is in reset (T32_ERR_STD_RESET, code 4) — the debug connection \
             to the core is not usable. Check get_state; bring the system up with \
             run_command(\"SYStem.Up\") or your board bring-up script and retry."
        }
        Error::Api { code: 16, .. } => {
            // Official t32.h: 16 = T32_ERR_STD_BUSERROR. Live-verified on
            // R.2023.02: reading an address the target does not map (beyond
            // the mapped window) answers with status 16 and an empty detail
            // while the connection itself is healthy, so the
            // stale-connection default advice was actively misleading.
            "The target answered with a bus error (T32_ERR_STD_BUSERROR, code 16): the \
             address is likely unmapped, protected, or outside the memory this target \
             maps. The connection is fine — do not reconnect. Read a small range inside \
             a mapped region first (check the ELF or board map for valid ranges) and \
             keep reads and searches within it."
        }
        Error::Api { code: 140, .. } => {
            // Official t32.h: 140 = T32_ERR_STD_DEBUGPORTFAIL. Live-observed
            // on 2026-12-17: a memory read answered only "API error 140"; the
            // generic stale-connection fallback pointed at the healthy host
            // connection instead of the inaccessible target debug port, and
            // trace32-agent's prompt already says not to loop bring-up on it.
            "T32_ERR_STD_DEBUGPORTFAIL (code 140): TRACE32 could not access the target's \
             debug port. This is a target-side hardware/debug-link failure (target power, \
             JTAG/SWD cable, VTref, reset/security lock) or a wrong SYStem.CONFIG \
             (COREDEBUG/CTI base), not a stale host connection. Do not loop target_setup \
             or SYStem.Up, and do not ping/reconnect to fix it: verify the link and \
             configuration, then report the failure. If you just attached without reset, \
             do not fall back to a cold reset/UP without user approval."
        }
        Error::Api { .. } | Error::Desync => {
            "Connection state may be stale. Try calling 'ping' or reconnecting."
        }
        Error::Timeout(_) => {
            "The operation did not finish in time; check whether the target is halted."
        }
        Error::InvalidArgument(_) => "Check the tool's input schema and retry.",
        // for_error() handles the Policy gate before the pattern matcher;
        // this arm is only a safety net and keeps the match exhaustive.
        Error::Policy(..) => "This tool is not included in the configured execution policy.",
        // for_error() handles the ScriptPolicy gate before the pattern
        // matcher; this arm is only a safety net.
        Error::ScriptPolicy(_) => {
            "This skill script is not permitted by the configured execution policy."
        }
        Error::Unsupported(_) => {
            "This operation is not implemented by the server or unsupported by the target."
        }
    }
}
