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
//! [`MAX_PACKET_SIZE`] chunks while carrying the last `needle.len() - 1` bytes
//! across chunk boundaries so a pattern split by a read is still found.

use std::fmt::Write as _;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::time::{Instant, sleep};

use crate::config::Config;
use crate::error::{Error, Result};
use crate::model::Address;
use crate::rcl::{MAX_PACKET_SIZE, RclClient};
use crate::tools::args::Args;
use crate::tools::breakpoint::list_breakpoints_value;
use crate::tools::connection::state_name;
use crate::tools::disasm;
use crate::tools::execution::{Location, read_location, symbol_location, value_u64};
use crate::tools::policy::ExecutionPolicy;
use crate::tools::practice::duration_from_seconds;
use crate::tools::register::{all_registers_value, focus_from_value};
use crate::tools::{
    ToolContext, ToolDef, ToolFuture, ToolOutput, json_to_hex, target_running_message,
};
use crate::util::{hex_decode, hex_dump, hex_value, parse_int};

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

/// Delay between `run_until` target-state polls.
const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Maximum `Break` attempts for the halt paths.
///
/// A single rejected `Break` (transient debugger busy-ness, degraded board)
/// must not leave the target running; the halt is retried with a bound.
/// Shared by the `run_until` timeout branch and the `break_` tool (bug #11).
pub(crate) const BREAK_ATTEMPTS: usize = 3;

/// Pause between `Break` attempts.
pub(crate) const BREAK_RETRY_DELAY: Duration = Duration::from_millis(100);

/// Default number of frames returned by `backtrace`.
const BACKTRACE_DEPTH: usize = 20;

/// Hard upper bound for a single `backtrace` walk.
///
/// The walk issues several RCL round trips per frame while holding the shared
/// client mutex; an unbounded depth would stall every other tool.
const MAX_BACKTRACE_DEPTH: usize = 1024;

/// Hard upper bound for one `search_memory` range, in bytes.
///
/// The scan reads the range in 2048-byte chunks (~8Ki round trips worst case);
/// larger ranges are rejected instead of stalling the shared client mutex.
const MAX_SEARCH_SPAN: u64 = 16 * 1024 * 1024;

/// Default `sYmbol.COUNT` filter.
const DEFAULT_SYMBOL_FILTER: &str = "*";

/// Convert a `run_until` timeout argument into a duration.
///
/// Follows `Args::f64` semantics: JSON numbers or trimmed numeric strings,
/// defaulting to ten seconds. Non-positive and NaN values become
/// [`Duration::ZERO`] (no polling); values beyond `Duration`'s range saturate
/// to [`Duration::MAX`] and anything above [`MAX_TOOL_TIMEOUT`] clamps to it,
/// so an absurd argument cannot stall every other tool behind the shared
/// client mutex for ~100 years.
pub fn run_until_timeout(timeout: Option<&Value>) -> Duration {
    let seconds = match timeout {
        Some(Value::Number(number)) => number.as_f64(),
        Some(Value::String(text)) => text.trim().parse::<f64>().ok(),
        _ => None,
    }
    .unwrap_or(10.0);
    duration_from_seconds(seconds)
}

/// Find the first occurrence of `needle` in `haystack`.
///
/// An empty needle never matches (the memory search treats an empty pattern
/// as "not found"), an oversized needle returns `None`, and overlapping
/// matches report their earliest start.
pub fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Parse a `search_memory` boundary.
///
/// The typed address grammar is tried first so access-class forms
/// (`D:0x1000`, `P:0x2000`) resolve to their numeric value instead of
/// silently becoming `0`; any other parse failure maps to `0`, and the `i128`
/// result is truncated to `u64` with Rust's wrapping `as` conversion (so `-1`
/// becomes `u64::MAX`, as documented).
pub fn search_address(text: &str) -> u64 {
    if let Ok(address) = Address::parse(text) {
        return address.value;
    }
    parse_int(text).map_or(0, |value| value as u64)
}

/// Resolve the `backtrace` depth argument.
///
/// Negative or non-integer values use the default (frozen), and values above
/// [`MAX_BACKTRACE_DEPTH`] are rejected so one call cannot monopolize the
/// shared client mutex.
pub fn resolve_backtrace_depth(value: Option<i64>) -> Result<usize> {
    match value {
        Some(value) if value >= 0 => {
            let depth = usize::try_from(value).unwrap_or(BACKTRACE_DEPTH);
            if depth > MAX_BACKTRACE_DEPTH {
                return Err(Error::InvalidArgument(format!(
                    "backtrace 'depth' above {MAX_BACKTRACE_DEPTH} is not supported"
                )));
            }
            Ok(depth)
        }
        _ => Ok(BACKTRACE_DEPTH),
    }
}

/// Reject `search_memory` ranges too large to scan in one call.
///
/// `end <= start` is not an error here; the caller reports `found=false` for
/// it, matching the frozen contract.
pub fn check_search_span(start: u64, end: u64) -> Result<()> {
    if end.saturating_sub(start) > MAX_SEARCH_SPAN {
        return Err(Error::InvalidArgument(format!(
            "search_memory range is larger than {MAX_SEARCH_SPAN} bytes; \
             narrow start/end or use read_memory for targeted reads"
        )));
    }
    Ok(())
}

/// Build the `dump_memory_formatted` result.
pub fn dump_result(address: &str, base: u64, data: &[u8]) -> Value {
    json!({
        "address": address,
        "dump": hex_dump(data, base),
        "length": data.len(),
    })
}

/// Build the `read_string` result, truncating by Unicode scalar values.
///
/// `length` is the byte length of the truncated string (`String::len`), not
/// its character count.
pub fn string_result(address: &str, text: &str, max_length: usize) -> Value {
    let truncated: String = text.chars().take(max_length).collect();
    json!({
        "address": address,
        "length": truncated.len(),
        "string": truncated,
    })
}

/// Split raw instruction bytes into four-byte blocks with their addresses.
pub fn instruction_blocks(base: u64, data: &[u8]) -> Vec<Value> {
    // AArch64 instructions are exactly four bytes; a torn trailing block
    // (short read) is not an instruction, and `count` above already reports
    // `len() / 4` without it, so only the complete blocks are split.
    let (blocks, _torn) = data.as_chunks::<4>();
    blocks
        .iter()
        .enumerate()
        .map(|(index, chunk)| {
            let mut hex = String::with_capacity(chunk.len() * 2);
            for byte in chunk {
                let _ = write!(hex, "{byte:02x}");
            }
            json!({
                "address": hex_value(base.wrapping_add((index as u64) * 4)),
                "hex": hex,
            })
        })
        .collect()
}

/// Whether `filter` is safe to splice into `sYmbol.COUNT("<filter>")`.
///
/// TRACE32 evaluates the quoted argument as an expression, so quotes and
/// expression operators would let a Read-class tool run arbitrary PRACTICE
/// under the readonly policy. The allowed set covers symbol wildcards and
/// scope paths (`main*`, `g_*`, `module\*`, `a?b`).
pub fn valid_symbol_filter(filter: &str) -> bool {
    filter.chars().all(|character| {
        character.is_ascii_alphanumeric()
            || matches!(
                character,
                '_' | '.' | ':' | '*' | '?' | '-' | '<' | '>' | '$' | '\\' | '/'
            )
    })
}

/// The frozen `ValueError` message for a rejected symbol filter.
pub fn invalid_symbol_filter(filter: &str) -> Error {
    Error::InvalidArgument(format!(
        "invalid symbol filter: {filter:?} (allowed: ASCII letters, digits, and \
         '_ . : * ? - < > $ \\ /' characters)"
    ))
}

/// Whether `text` is safe to splice into a `sYmbol.*(...)` expression.
///
/// A `)` would close the helper call and let a Read-class tool append
/// arbitrary PRACTICE expression terms; quotes, commas, whitespace and
/// assignment/operator characters are likewise excluded. The allowed set
/// covers symbol names, scope paths, offsets and index forms (`main`,
/// `main+0x10`, `module\func`, `ns::var`, `arr[3]`).
pub fn valid_source_address(text: &str) -> bool {
    !text.is_empty()
        && text.chars().all(|character| {
            character.is_ascii_alphanumeric()
                || matches!(
                    character,
                    '_' | '.'
                        | ':'
                        | '*'
                        | '?'
                        | '-'
                        | '+'
                        | '<'
                        | '>'
                        | '$'
                        | '\\'
                        | '/'
                        | '['
                        | ']'
                )
        })
}

/// The frozen `ValueError` message for a rejected source address.
pub fn invalid_source_address(text: &str) -> Error {
    Error::InvalidArgument(format!(
        "invalid source address: {text:?} (allowed: ASCII letters, digits, and \
         '_ . : * ? - + < > $ \\ / [ ]' characters)"
    ))
}

/// Build the `sYmbol.COUNT` PRACTICE expression.
///
/// Live-observed 2026-12-16 (agent-feedback round, R.2023.02): the
/// wildcard argument must be double-quoted — the single-quoted form
/// counts nothing (`sYmbol.COUNT('*')` evaluates to 0 while
/// `sYmbol.COUNT("*")` returns the real symbol count).
/// `valid_symbol_filter` rejects quotes, so splicing into double quotes
/// stays injection-safe.
pub fn symbol_count_expression(filter: &str) -> String {
    format!("sYmbol.COUNT(\"{filter}\")")
}

/// The frozen `list_functions`/`list_global_variables` note.
pub fn symbol_count_note(filter: &str, kind: &str) -> String {
    format!(
        "TRACE32 PRACTICE provides no indexed symbol iteration, so `items` is always empty. \
         `count` = sYmbol.COUNT(\"{filter}\") counts ALL symbol types matching the filter \
         (functions, variables and labels alike), not the number of {kind}. Use \
         query_symbol_by_name to look up individual symbols."
    )
}

/// Build the `list_functions`/`list_global_variables` result.
pub fn symbol_count_result(filter: &str, count: u64, kind: &str) -> Value {
    json!({
        "count": count,
        "filter": filter,
        "items": [],
        "note": symbol_count_note(filter, kind),
    })
}

/// Decode a `sYmbol.COUNT` result; failed or non-integer values count as 0.
fn count_from_value(value: &Value) -> u64 {
    value
        .as_u64()
        .or_else(|| value.as_i64().and_then(|signed| u64::try_from(signed).ok()))
        .unwrap_or(0)
}

/// A bare A64 address with no access class, machine, or space.
fn plain_address(value: u64) -> Address {
    Address {
        access: None,
        machine: None,
        space: None,
        value,
    }
}

/// Read `Register(PC)` and report its numeric value.
async fn register_pc(client: &mut RclClient) -> Option<u64> {
    client
        .evaluate("Register(PC)")
        .await
        .ok()
        .and_then(|value| value_u64(&value))
}

/// Read one register and render it as `0x` plus minimal lowercase hex.
async fn register_hex(client: &mut RclClient, name: &str) -> Option<String> {
    client
        .evaluate(&format!("Register({name})"))
        .await
        .ok()
        .and_then(|value| value_u64(&value))
        .map(hex_value)
}

/// Optionally wrap an owned string as JSON, or `null`.
fn option_string(value: Option<String>) -> Value {
    value.map_or(Value::Null, Value::String)
}

/// Collect the full target context; every field degrades independently.
pub(crate) async fn context_value(client: &mut RclClient) -> Result<Value> {
    let state = client.target_state().await.ok();
    let location = read_location(client).await;
    let sp = register_hex(client, "SP").await;
    let lr = register_hex(client, "LR").await;
    let cpu = client.evaluate("CPU()").await.ok();

    let mut output = Map::new();
    output.insert("cpu".to_owned(), cpu.unwrap_or(Value::Null));
    output.insert("lr".to_owned(), option_string(lr));
    output.insert("sp".to_owned(), option_string(sp));
    match state {
        Some(state) => {
            output.insert("state".to_owned(), Value::from(state.0));
            output.insert("state_name".to_owned(), Value::String(state_name(state.0)));
        }
        None => {
            output.insert("state".to_owned(), Value::Null);
            output.insert("state_name".to_owned(), Value::Null);
        }
    }
    location.insert_into(&mut output);
    Ok(Value::Object(output))
}

/// Collect the three `get_system_info` fields; each degrades independently.
pub(crate) async fn system_info_value(client: &mut RclClient) -> Result<Value> {
    let cpu = client.evaluate("CPU()").await.ok().unwrap_or(Value::Null);
    let cpu_family = client
        .evaluate("CPUFAMILY()")
        .await
        .ok()
        .unwrap_or(Value::Null);
    let big_endian = client
        .evaluate("SYSTEM.BIGENDIAN()")
        .await
        .ok()
        .unwrap_or(Value::Null);
    Ok(json!({
        "big_endian": big_endian,
        "cpu": cpu,
        "cpu_family": cpu_family,
    }))
}

/// Build the full `get_system_info` result. Every sub-query degrades to
/// `null` independently; the caller only errors when no session exists.
///
/// `instance_port` is the Remote API port of the instance selected for this
/// call: the descriptor reports that port, named `"default"` for the
/// configured port and `"instance-<port>"` for every other instance.
///
/// Query order is frozen (docs/tool-spec.md): `CPU()`, `CPUFAMILY()`,
/// `SYSTEM.BIGENDIAN()`, `CORE()`, `T32_GetState`, `STATE.TARGET()`, then the
/// optional register enumeration.
pub(crate) async fn system_status_value(
    client: &mut RclClient,
    config: &Config,
    instance_port: u16,
    include_registers: bool,
) -> Value {
    let instance_name = if instance_port == config.port {
        "default".to_owned()
    } else {
        format!("instance-{instance_port}")
    };
    let cpu = client.evaluate("CPU()").await.ok().unwrap_or(Value::Null);
    let cpu_family = client
        .evaluate("CPUFAMILY()")
        .await
        .ok()
        .unwrap_or(Value::Null);
    let big_endian = client
        .evaluate("SYSTEM.BIGENDIAN()")
        .await
        .ok()
        .unwrap_or(Value::Null);
    let core = client
        .evaluate("CORE()")
        .await
        .ok()
        .and_then(|value| focus_from_value(&value))
        .map_or(Value::Null, Value::from);
    let state = client.target_state().await.ok();
    let state_line = client
        .evaluate("STATE.TARGET()")
        .await
        .ok()
        .unwrap_or(Value::Null);

    let mut output = Map::new();
    output.insert("big_endian".to_owned(), big_endian);
    output.insert("cpu".to_owned(), cpu);
    output.insert("cpu_family".to_owned(), cpu_family);
    output.insert(
        "instance".to_owned(),
        json!({
            "name": instance_name,
            "host": config.host,
            "port": instance_port,
            "protocol": config.protocol.to_string(),
        }),
    );
    output.insert("core".to_owned(), core);
    match state {
        Some(state) => {
            output.insert("state".to_owned(), Value::from(state.0));
            output.insert("state_name".to_owned(), Value::String(state_name(state.0)));
        }
        None => {
            output.insert("state".to_owned(), Value::Null);
            output.insert("state_name".to_owned(), Value::Null);
        }
    }
    output.insert("state_line".to_owned(), state_line);
    if include_registers {
        let registers = all_registers_value(client, None, None)
            .await
            .ok()
            .unwrap_or(Value::Null);
        output.insert("registers".to_owned(), registers);
    }
    Value::Object(output)
}

/// Walk up to `depth` frames, restoring the original frame position.
///
/// A frame is `Register(PC)` plus its symbol/source position. The walk stops
/// when the PC read fails, when `Frame.Up` fails, or when `depth` frames have
/// been collected. Every successful `Frame.Up` is followed by one
/// `Frame.Down` attempt; a single failed `Frame.Down` does not stop the
/// remaining restores, so one failure cannot leave later frames raised for
/// subsequent tools on this connection.
pub(crate) async fn backtrace_value(client: &mut RclClient, depth: usize) -> Result<Value> {
    let mut frames = Vec::new();
    let mut raised = 0usize;

    while frames.len() < depth {
        let Some(pc) = register_pc(client).await else {
            break;
        };
        let location = symbol_location(client, &format!("D:0x{pc:x}")).await;

        let mut frame = Map::new();
        frame.insert("address".to_owned(), Value::String(hex_value(pc)));
        frame.insert("frame".to_owned(), Value::from(frames.len() as u64));
        location.insert_into(&mut frame);
        frames.push(Value::Object(frame));

        if frames.len() >= depth {
            break;
        }
        if client.execute("Frame.Up").await.is_err() {
            break;
        }
        raised += 1;
    }

    for _ in 0..raised {
        // Restore every raised frame even when a single `Frame.Down` fails:
        // stopping at the first failure would leave the remaining frames
        // raised on the target, corrupting the shared frame context for
        // every later tool call on this connection. A restore that fails
        // stays failed; later tools observe the stale frame instead of a
        // silently inconsistent session state.
        let _ = client.execute("Frame.Down").await;
    }

    // depth == 0 walks no frames, so nothing can have been cut off; without
    // the guard an empty frame list would report truncated (0 >= 0).
    let truncated = depth > 0 && frames.len() >= depth;
    Ok(json!({
        "depth": frames.len(),
        "frames": frames,
        "truncated": truncated,
    }))
}

/// Whether a `run_until` deadline can be represented; fall back to a
/// century-scale deadline when it cannot.
fn poll_deadline(timeout: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(timeout)
        .or_else(|| now.checked_add(Duration::from_secs(100 * 365 * 24 * 60 * 60)))
        .or_else(|| now.checked_add(Duration::from_secs(24 * 60 * 60)))
        .unwrap_or(now)
}

/// Poll the target state every [`POLL_INTERVAL`] until stopped or timed out.
///
/// A zero timeout skips polling entirely; `true` is returned only when the raw
/// state code `2` (official `stopped`) was observed.
async fn wait_until_halted(client: &mut RclClient, timeout: Duration) -> bool {
    if timeout.is_zero() {
        return false;
    }
    let deadline = poll_deadline(timeout);
    loop {
        if let Ok(state) = client.target_state().await
            && state.0 == 2
        {
            return true;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        sleep((deadline - now).min(POLL_INTERVAL)).await;
    }
}

/// Collect a compact context: state, pc/sp/lr, symbol position, and CPU.
pub fn get_context(context: ToolContext, _arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;
        Ok(ToolOutput::Json(context_value(client).await?))
    })
}

/// Resolve the source position for an address, defaulting to the current PC.
pub fn get_source_location(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let (address_text, expression) = match args.s("address") {
            Some(raw) => {
                // Normalize parsed addresses so an access-class form
                // (`D:0x1000` / `P:0x1000`) does not produce the double
                // prefix `D:D:0x1000`; symbol names pass through unchanged.
                // The raw text is spliced into `sYmbol.FUNCTION(...)` on the
                // expression channel, so a `)` or operator must not reach it:
                // this tool is Read-class and allowed under `readonly`.
                let expression = match Address::parse(&raw) {
                    Ok(address) => format!("D:0x{:x}", address.value),
                    Err(_) if valid_source_address(&raw) => format!("D:{raw}"),
                    Err(_) => return Err(invalid_source_address(&raw)),
                };
                (raw.clone(), expression)
            }
            None => match register_pc(client).await {
                Some(pc) => (hex_value(pc), format!("D:0x{pc:x}")),
                None => ("0x0".to_owned(), "D:0x0".to_owned()),
            },
        };

        let location = symbol_location(client, &expression).await;
        let mut output = Map::new();
        output.insert("address".to_owned(), Value::String(address_text));
        location.insert_into(&mut output);
        Ok(ToolOutput::Json(Value::Object(output)))
    })
}

/// Evaluate a C/C++ expression; a value failure is reported inside the result.
pub fn evaluate_expression(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let expression = args.required_s("evaluate_expression", "expression")?;
        let format = args.s("format").unwrap_or_else(|| "decimal".to_owned());

        let call = if format == "string" {
            format!("Var.STRing({expression})")
        } else {
            format!("Var.VALUE({expression})")
        };
        let (value, error) = match client.evaluate(&call).await {
            Ok(value) => (value, None),
            Err(error) => (Value::Null, Some(error.to_string())),
        };
        let type_value = client
            .evaluate(&format!("Var.TYPEOF({expression})"))
            .await
            .ok()
            .unwrap_or(Value::Null);

        let mut output = Map::new();
        output.insert("expression".to_owned(), Value::String(expression));
        if let Some(error) = error {
            output.insert("error".to_owned(), Value::String(error));
        }
        if format == "hex" {
            output.insert("hex".to_owned(), option_string(json_to_hex(&value)));
        }
        output.insert("type".to_owned(), type_value);
        output.insert("value".to_owned(), value);
        Ok(ToolOutput::Json(Value::Object(output)))
    })
}

/// Report a structured system status: CPU, instance, core focus, state and
/// optional registers.
pub fn get_system_info(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let include_registers = args.b("include_registers").unwrap_or(false);
        // Parameter-level policy gate: the strict whitelist admits
        // `get_system_info` for passive status only, so a register snapshot
        // request is refused before any RCL request is sent.
        if include_registers && context.config.execution_policy == ExecutionPolicy::Strict {
            return Err(Error::Policy(
                "get_system_info.include_registers".to_owned(),
                "strict".to_owned(),
            ));
        }
        Ok(ToolOutput::Json(
            system_status_value(
                client,
                &context.config,
                context.client.port(),
                include_registers,
            )
            .await,
        ))
    })
}

/// Read a NUL-terminated C string from target memory.
pub fn read_string(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let address_text = args.required_s("read_string", "address")?;
        let address = Address::parse(&address_text)?;
        let max_length = args
            .u64("max_length")
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or(256);

        let value = client
            .evaluate(&format!("Data.STRing(D:0x{:x})", address.value))
            .await?;
        let text = match value {
            Value::String(text) => text,
            other => serde_json::to_string(&other).unwrap_or_default(),
        };
        Ok(ToolOutput::Json(string_result(
            &address.display(),
            &text,
            max_length,
        )))
    })
}

/// Read target memory and render it as a canonical hexdump.
pub fn dump_memory_formatted(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let address_text = args.required_s("dump_memory_formatted", "address")?;
        let address = Address::parse(&address_text)?;
        let length = args.u64("length").unwrap_or(256);
        let length = u32::try_from(length)
            .map_err(|_| Error::InvalidArgument("count too large".to_owned()))?;

        let data = client.read_memory(&address, length).await?;
        // The dump's display base is the parsed address value, so an
        // access-class form labels its rows with the real addresses instead
        // of falling back to zero.
        let base = address.value;
        Ok(ToolOutput::Json(dump_result(&address_text, base, &data)))
    })
}

/// Walk the call stack and return each frame's address and symbol position.
pub fn backtrace(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let depth = resolve_backtrace_depth(args.i64("depth"))?;
        Ok(ToolOutput::Json(backtrace_value(client, depth).await?))
    })
}

/// Read raw instruction bytes at an address (or the current PC).
pub fn disassemble(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        // All RCL exchanges happen inside this scope; the slot guard is
        // released before capstone decodes the bytes, so an idle connection
        // never stays locked for a purely local CPU-bound step.
        let (start_address, address_value, pc_fallback, cpu, data) = {
            let mut slot = context.client.lock().await;
            let client = slot.as_mut().ok_or(Error::NotConnected)?;

            let args = Args::new(arguments);
            let count = args.u64("count").unwrap_or(10);
            let byte_len = count
                .checked_mul(4)
                .and_then(|bytes| u32::try_from(bytes).ok())
                .ok_or_else(|| Error::InvalidArgument("count too large".to_owned()))?;

            let (start_address, address, pc_fallback) = match args.s("address") {
                Some(raw) => {
                    let address = Address::parse(&raw)?;
                    (raw, address, false)
                }
                None => match register_pc(client).await {
                    Some(pc) => (hex_value(pc), plain_address(pc), false),
                    None => ("0x0".to_owned(), plain_address(0), true),
                },
            };

            let cpu = client
                .evaluate("CPU()")
                .await
                .ok()
                .and_then(|value| serde_json::to_string(&value).ok());
            let data = client.read_memory(&address, byte_len).await?;
            (start_address, address.value, pc_fallback, cpu, data)
        };

        let decode_text = cpu
            .as_deref()
            .filter(|text| disasm::is_aarch64_cpu(text))
            .is_some();

        let mut output = Map::new();
        output.insert("count".to_owned(), Value::from((data.len() / 4) as u64));
        output.insert("cpu".to_owned(), option_string(cpu));
        let mut instructions = instruction_blocks(address_value, &data);
        if decode_text {
            // Capstone decoding is CPU-bound and can cover up to four
            // million instructions; run it off the async worker with one
            // shared decoder instance (disasm::decode_blocks) instead of
            // building a decoder per instruction inline.
            let data = data.clone();
            let base = address_value;
            let texts = tokio::task::spawn_blocking(move || disasm::decode_blocks(&data, base))
                .await
                .unwrap_or_default();
            for (entry, text) in instructions.iter_mut().zip(texts) {
                if let Some(text) = text {
                    entry["text"] = Value::String(text);
                }
            }
        }
        output.insert("instructions".to_owned(), Value::Array(instructions));
        output.insert(
            "note".to_owned(),
            Value::String(DISASSEMBLE_NOTE.to_owned()),
        );
        output.insert("start_address".to_owned(), Value::String(start_address));
        if pc_fallback {
            output.insert("pc_fallback".to_owned(), Value::Bool(true));
            output.insert(
                "warning".to_owned(),
                Value::String(PC_FALLBACK_WARNING.to_owned()),
            );
        }
        Ok(ToolOutput::Json(Value::Object(output)))
    })
}

/// Send `Break`, retrying only transient "target running" rejections.
///
/// A single halt request can be transiently rejected on a degraded debug
/// link (live-observed after a session left the target running); every
/// `run_until` halt path uses the same bounded retry. Any other error (a
/// timeout, a transport failure, or a refusal with a different cause) is
/// returned immediately: retrying it would hold the instance lock for
/// several client timeouts without a chance of succeeding.
async fn break_with_retries(client: &mut RclClient) -> Result<()> {
    let mut last_error = None;
    for attempt in 0..BREAK_ATTEMPTS {
        if attempt > 0 {
            tokio::time::sleep(BREAK_RETRY_DELAY).await;
        }
        match client.execute("Break").await {
            Ok(_) => return Ok(()),
            Err(error) => {
                let transient = target_running_message(&error.to_string());
                last_error = Some(error);
                if !transient {
                    break;
                }
            }
        }
    }
    Err(last_error.expect("BREAK_ATTEMPTS is non-zero"))
}

/// Whether the halted PC is the address the caller asked for.
///
/// `Go.direct` uses a temporary breakpoint, but `Go` (the fallback) and the
/// rest of TRACE32's breakpoint list are still able to stop execution first.
/// Treating every halted state as success gave callers the contradictory
/// result `reached: true` with the PC of another function, so verify the
/// address before claiming the target was reached.
///
/// Numeric targets compare by address value (access class is irrelevant).
/// Symbol targets are resolved through the symbol table; evaluating the target
/// as a PRACTICE expression covers offsets and other expression forms. If the
/// lookup is unavailable the function leaf name is accepted as a last resort.
async fn stopped_at_target(client: &mut RclClient, target: &str, location: &Location) -> bool {
    let Some(pc) = location
        .pc
        .as_deref()
        .and_then(|text| parse_int(text).ok())
        .and_then(|value| u64::try_from(value).ok())
    else {
        return false;
    };
    if let Ok(address) = Address::parse(target) {
        return address.value == pc;
    }
    if let Ok(Some(symbol)) = client.symbol_by_name(target).await
        && let Some(address) = symbol.address
    {
        return address.value == pc;
    }
    if let Ok(value) = client.evaluate(target).await
        && let Some(address) = value_u64(&value)
    {
        return address == pc;
    }
    location.function.as_deref().is_some_and(|function| {
        function
            .rsplit(['\\', '/'])
            .next()
            .is_some_and(|leaf| leaf == target.trim())
    })
}

/// Run until the target reaches a symbol/address or the timeout expires.
///
/// The temporary breakpoint is managed by TRACE32 through `Go.direct`. A
/// target-running rejection is handled by a bounded retry of transient
/// `Break` rejections (up to [`BREAK_ATTEMPTS`] times with
/// [`BREAK_RETRY_DELAY`] between attempts) and then retrying `Go.direct`;
/// any other rejection falls back to `Go`, and a second failure propagates.
/// Polling observes the raw halted state `2`; a timeout is not an error and
/// always attempts a follow-up `Break` with the same bounded retry, so a
/// transiently rejected halt does not leave the target running.
pub fn run_until(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let target = args.required_s("run_until", "target")?;
        let timeout = run_until_timeout(args.value("timeout"));
        let go_direct = format!("Go.direct {target}");

        match client.execute(&go_direct).await {
            Ok(_) => {}
            Err(error) => {
                if target_running_message(&error.to_string()) {
                    // The same bounded retry as the timeout path: the first
                    // `Break` after a rejected `Go.direct` can be rejected
                    // transiently too.
                    break_with_retries(client).await?;
                    client.execute(&go_direct).await?;
                } else {
                    client.execute("Go").await?;
                }
            }
        }

        if wait_until_halted(client, timeout).await {
            let location = read_location(client).await;
            if stopped_at_target(client, &target, &location).await {
                let mut output = Map::new();
                location.insert_into(&mut output);
                output.insert("reached".to_owned(), Value::Bool(true));
                output.insert("target".to_owned(), Value::String(target));
                return Ok(ToolOutput::Json(Value::Object(output)));
            }
            // A halted state alone does not mean the requested address was
            // reached: any other enabled breakpoint can stop Go before the
            // temporary breakpoint. Live-observed 2026-12-17 (target 0xb1c6c,
            // halt at main 0x78dd0 through a stale breakpoint) used to return
            // reached=true, contradicting its own pc. Report the wrong stop and
            // point at the breakpoint cleanup instead.
            let mut output = Map::new();
            location.insert_into(&mut output);
            output.insert("reached".to_owned(), Value::Bool(false));
            output.insert(
                "status".to_owned(),
                Value::String("stopped_elsewhere".to_owned()),
            );
            output.insert("target".to_owned(), Value::String(target));
            output.insert(
                "note".to_owned(),
                Value::String(RUN_UNTIL_STOPPED_ELSEWHERE_NOTE.to_owned()),
            );
            return Ok(ToolOutput::Json(Value::Object(output)));
        }

        let mut output = Map::new();
        output.insert("reached".to_owned(), Value::Bool(false));
        output.insert("status".to_owned(), Value::String("timeout".to_owned()));
        output.insert("target".to_owned(), Value::String(target));
        // Bounded retry: a transiently rejected Break must not leave the
        // target running (live-observed failure mode: one rejection and the
        // tool gave up).
        let halted = break_with_retries(client).await.is_ok();
        if halted {
            let location = read_location(client).await;
            location.insert_into(&mut output);
            output.insert(
                "note".to_owned(),
                Value::String(RUN_UNTIL_TIMEOUT_NOTE.to_owned()),
            );
        } else {
            output.insert(
                "note".to_owned(),
                Value::String(RUN_UNTIL_BREAK_FAILED_NOTE.to_owned()),
            );
        }
        Ok(ToolOutput::Json(Value::Object(output)))
    })
}

/// Capture context, backtrace, breakpoints, and system info in one call.
pub fn snapshot(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let include_registers = args.b("include_registers").unwrap_or(false);

        let context = context_value(client).await.unwrap_or(Value::Null);
        let backtrace = backtrace_value(client, BACKTRACE_DEPTH)
            .await
            .unwrap_or(Value::Null);
        let breakpoints = list_breakpoints_value(client).await.unwrap_or(Value::Null);
        let system_info = system_info_value(client).await.unwrap_or(Value::Null);

        let mut output = Map::new();
        output.insert("backtrace".to_owned(), backtrace);
        output.insert("breakpoints".to_owned(), breakpoints);
        output.insert("context".to_owned(), context);
        output.insert("system_info".to_owned(), system_info);
        if include_registers {
            let registers = all_registers_value(client, None, None)
                .await
                .unwrap_or(Value::Null);
            output.insert("registers".to_owned(), registers);
        }
        Ok(ToolOutput::Json(Value::Object(output)))
    })
}

/// Count symbols matching a filter (shared by the two list tools).
async fn count_symbols(client: &mut RclClient, filter: &str) -> u64 {
    client
        .evaluate(&symbol_count_expression(filter))
        .await
        .ok()
        .map_or(0, |value| count_from_value(&value))
}

/// Count the symbols matching a wildcard filter.
pub fn list_functions(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let filter = args
            .s("filter")
            .unwrap_or_else(|| DEFAULT_SYMBOL_FILTER.to_owned());
        if !valid_symbol_filter(&filter) {
            return Err(invalid_symbol_filter(&filter));
        }
        let count = count_symbols(client, &filter).await;
        Ok(ToolOutput::Json(symbol_count_result(
            &filter,
            count,
            "functions",
        )))
    })
}

/// Count the global-variable symbols matching a wildcard filter.
pub fn list_global_variables(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let filter = args
            .s("filter")
            .unwrap_or_else(|| DEFAULT_SYMBOL_FILTER.to_owned());
        if !valid_symbol_filter(&filter) {
            return Err(invalid_symbol_filter(&filter));
        }
        let count = count_symbols(client, &filter).await;
        Ok(ToolOutput::Json(symbol_count_result(
            &filter,
            count,
            "global variables",
        )))
    })
}

/// Upper bound on the decoded `search_memory` pattern.
const MAX_SEARCH_PATTERN_BYTES: usize = 1024 * 1024;

/// Scan `start..end` in [`MAX_PACKET_SIZE`] chunks for the first pattern hit.
///
/// The last `needle.len() - 1` bytes of each window are carried into the next
/// read so a pattern spanning a chunk boundary is still found. Memory read
/// errors propagate.
async fn scan_for_pattern(
    client: &mut RclClient,
    start: u64,
    end: u64,
    needle: &[u8],
) -> Result<Option<u64>> {
    if needle.is_empty() || end <= start {
        return Ok(None);
    }

    let mut address = start;
    let mut carry: Vec<u8> = Vec::new();
    while address < end {
        let remaining = end - address;
        let chunk_len = remaining.min(u64::from(MAX_PACKET_SIZE));
        // `chunk_len` is at most `MAX_PACKET_SIZE`, so this conversion cannot
        // fail; the clamping keeps the function panic-free regardless.
        let chunk_len = u32::try_from(chunk_len).unwrap_or(MAX_PACKET_SIZE);
        let chunk = match client.read_memory(&plain_address(address), chunk_len).await {
            Ok(chunk) => chunk,
            Err(error) => {
                return Err(search_read_error(error, start, end, address, needle.len()));
            }
        };

        let prefix = carry.len() as u64;
        let mut window = std::mem::take(&mut carry);
        window.extend_from_slice(&chunk);
        if let Some(index) = find_subslice(&window, needle) {
            let hit = address.wrapping_sub(prefix).wrapping_add(index as u64);
            return Ok(Some(hit));
        }

        let keep = needle.len() - 1;
        let split = window.len().saturating_sub(keep);
        carry = window.split_off(split);
        if chunk.is_empty() {
            break;
        }
        address = address.wrapping_add(chunk.len() as u64);
    }
    Ok(None)
}

/// Turn a failed scan chunk into an actionable error without changing its
/// error category (so the API-16 bus-error suggestion still applies).
///
/// A scan can run for tens of seconds over the 16 MiB limit before hitting an
/// unmapped address. The old error was only "TRACE32 API error 16: " with no
/// indication that the partial scan had no match and where to continue.
fn search_read_error(
    error: Error,
    start: u64,
    end: u64,
    failed_at: u64,
    needle_len: usize,
) -> Error {
    let scanned = failed_at.saturating_sub(start);
    let total = end.saturating_sub(start);
    let overlap = (needle_len.saturating_sub(1)) as u64;
    let resume = failed_at.saturating_sub(overlap).max(start);
    let suffix = format!(
        "search_memory could not read the chunk starting at {failed_at:#x}: scanned \
         {scanned} of {total} bytes from {start:#x} to {end:#x} before the error. \
         The search is incomplete; do not treat it as a confirmed not-found. If the \
         read failure is transient or the range has a gap, retry with start_address \
         {resume:#x} (it re-reads up to {overlap} bytes before the fault to keep \
         patterns that cross the chunk boundary) and the same end_address, or narrow \
         the range around the inaccessible area."
    );
    match error {
        Error::Api { code, detail } => Error::Api {
            code,
            detail: Some(match detail {
                Some(detail) if !detail.is_empty() => format!("{detail}. {suffix}"),
                _ => suffix,
            }),
        },
        Error::MemoryRead(detail) => Error::MemoryRead(format!("{detail}. {suffix}")),
        Error::Timeout(detail) => Error::Timeout(format!("{detail}. {suffix}")),
        Error::Connection(detail) => Error::Connection(format!("{detail}. {suffix}")),
        other => other,
    }
}

/// Search a memory range for a hexadecimal byte pattern.
pub fn search_memory(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let start_text = args.required_s("search_memory", "start_address")?;
        let end_text = args.required_s("search_memory", "end_address")?;
        let pattern = args.required_s("search_memory", "pattern")?;
        let needle = hex_decode(&pattern)?;

        // A giant pattern would drive a full-range scan whose every window
        // comparison costs megabytes; nothing legitimate needs one.
        if needle.len() > MAX_SEARCH_PATTERN_BYTES {
            return Err(Error::InvalidArgument(format!(
                "search_memory 'pattern' must decode to at most {} bytes",
                MAX_SEARCH_PATTERN_BYTES
            )));
        }

        let start = search_address(&start_text);
        let end = search_address(&end_text);
        check_search_span(start, end)?;
        // A needle longer than the whole range cannot fit; skipping the
        // scan saves every chunk read of the range.
        let found = if needle.is_empty() || end <= start || needle.len() as u64 > end - start {
            None
        } else {
            scan_for_pattern(client, start, end, &needle).await?
        };

        let mut output = Map::new();
        output.insert("address".to_owned(), option_string(found.map(hex_value)));
        output.insert("found".to_owned(), Value::Bool(found.is_some()));
        output.insert("pattern".to_owned(), Value::String(pattern));
        output.insert(
            "search_range".to_owned(),
            Value::String(format!("{start_text}--{end_text}")),
        );
        Ok(ToolOutput::Json(Value::Object(output)))
    })
}

/// The composite inspection tools implemented by this module.
pub fn tools() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "get_context",
            handler: get_context,
        },
        ToolDef {
            name: "get_source_location",
            handler: get_source_location,
        },
        ToolDef {
            name: "evaluate_expression",
            handler: evaluate_expression,
        },
        ToolDef {
            name: "get_system_info",
            handler: get_system_info,
        },
        ToolDef {
            name: "read_string",
            handler: read_string,
        },
        ToolDef {
            name: "dump_memory_formatted",
            handler: dump_memory_formatted,
        },
        ToolDef {
            name: "backtrace",
            handler: backtrace,
        },
        ToolDef {
            name: "disassemble",
            handler: disassemble,
        },
        ToolDef {
            name: "run_until",
            handler: run_until,
        },
        ToolDef {
            name: "snapshot",
            handler: snapshot,
        },
        ToolDef {
            name: "list_functions",
            handler: list_functions,
        },
        ToolDef {
            name: "list_global_variables",
            handler: list_global_variables,
        },
        ToolDef {
            name: "search_memory",
            handler: search_memory,
        },
    ]
}
