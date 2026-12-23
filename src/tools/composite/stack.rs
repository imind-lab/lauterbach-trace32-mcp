// SPDX-License-Identifier: Apache-2.0

use std::fmt::Write as _;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::time::{Instant, sleep};

use crate::error::{Error, Result};
use crate::model::Address;
use crate::rcl::RclClient;
use crate::tools::args::Args;
use crate::tools::disasm;
use crate::tools::execution::{Location, read_location, symbol_location, value_u64};
use crate::tools::practice::duration_from_seconds;
use crate::tools::{ToolContext, ToolFuture, ToolOutput, target_running_message};
use crate::util::{hex_value, parse_int};

use super::{
    BREAK_ATTEMPTS, BREAK_RETRY_DELAY, DISASSEMBLE_NOTE, PC_FALLBACK_WARNING,
    RUN_UNTIL_BREAK_FAILED_NOTE, RUN_UNTIL_STOPPED_ELSEWHERE_NOTE, RUN_UNTIL_TIMEOUT_NOTE,
    option_string, plain_address,
};

/// Delay between `run_until` target-state polls.
const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Default number of frames returned by `backtrace`.
pub(super) const BACKTRACE_DEPTH: usize = 20;

/// Hard upper bound for a single `backtrace` walk.
///
/// The walk issues several RCL round trips per frame while holding the shared
/// client mutex; an unbounded depth would stall every other tool.
const MAX_BACKTRACE_DEPTH: usize = 1024;

/// Read `Register(PC)` and report its numeric value.
pub(super) async fn register_pc(client: &mut RclClient) -> Option<u64> {
    client
        .evaluate("Register(PC)")
        .await
        .ok()
        .and_then(|value| value_u64(&value))
}

/// Read one register and render it as `0x` plus minimal lowercase hex.
pub(super) async fn register_hex(client: &mut RclClient, name: &str) -> Option<String> {
    client
        .evaluate(&format!("Register({name})"))
        .await
        .ok()
        .and_then(|value| value_u64(&value))
        .map(hex_value)
}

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

/// Walk up to `depth` frames, restoring the original frame position.
///
/// A frame is `Register(PC)` plus its symbol/source position. The walk stops
/// when the PC read fails, when `Frame.Up` fails, or when `depth` frames have
/// been collected. Every successful `Frame.Up` is followed by one
/// `Frame.Down` attempt; a single failed `Frame.Down` does not stop the
/// remaining restores, so one failure cannot leave later frames raised for
/// subsequent tools on this connection.
pub(super) async fn backtrace_value(client: &mut RclClient, depth: usize) -> Result<Value> {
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
