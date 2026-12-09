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
//! Global macros are read with the documented `PRINT &<name>` mechanism:
//! PRACTICE renders `<name>=<value>` into the message area and
//! `T32_GetMessage` (`0x76`) returns and clears that line — there is no
//! official `PRACTICE.GLOBAL.VALUE` command. Macros are written with
//! `GLOBAL &<name>` (an existing macro makes that declaration fail, which
//! is ignored) followed by `&<name>="<value>"` with every double quote
//! doubled, mirroring the official `STRing.ESCapeQuotes` semantics.

use std::time::Duration;

use serde_json::{Value, json};

use crate::error::{Error, Result};
use crate::model::{normalize_register_name, spr_entry};
use crate::rcl::RclClient;
use crate::tools::args::Args;
use crate::tools::register::{spr_read_expression, target_is_aarch64};
use crate::tools::{ToolContext, ToolDef, ToolFuture, ToolOutput};

/// Default bound for `run_practice_script` when no `timeout` argument is
/// given (or it is non-numeric). `run_practice_script` holds the single
/// shared client mutex for its whole duration, so an unbounded default would
/// let one never-ending script block every other tool — including
/// `stop_practice_script`, the documented abort path — indefinitely.
pub const DEFAULT_SCRIPT_TIMEOUT: Duration = Duration::from_secs(300);

/// Hard upper bound for a single blocking tool-call timeout.
///
/// `run_until` polls the target state and `run_practice_script` waits for
/// the script while holding the single shared client mutex; an absurd
/// numeric argument (`1e300`, `inf`) must not translate into a ~100-year
/// lock on every other tool. Any timeout that exceeds — or saturates beyond
/// `Duration`'s range into — this bound clamps to it.
pub const MAX_TOOL_TIMEOUT: Duration = Duration::from_secs(3600);

/// Convert a PRACTICE numeric argument into a bounded timeout.
///
/// JSON numbers and numeric strings (trimmed, like the `run_until_timeout`
/// sibling and the `Args` number accessors) count; absent or non-numeric
/// values fall back to [`DEFAULT_SCRIPT_TIMEOUT`]. Non-positive and NaN
/// values become [`Duration::ZERO`] (do not wait for completion), and values
/// beyond `Duration`'s range saturate to [`Duration::MAX`] before clamping
/// to [`MAX_TOOL_TIMEOUT`].
pub fn practice_script_timeout(timeout: Option<&Value>) -> Option<Duration> {
    let seconds = match timeout {
        Some(Value::Number(number)) => match number.as_f64() {
            Some(seconds) => seconds,
            None => return Some(DEFAULT_SCRIPT_TIMEOUT),
        },
        Some(Value::String(text)) => match text.trim().parse::<f64>() {
            Ok(seconds) => seconds,
            Err(_) => return Some(DEFAULT_SCRIPT_TIMEOUT),
        },
        _ => return Some(DEFAULT_SCRIPT_TIMEOUT),
    };
    Some(duration_from_seconds(seconds))
}

/// Convert a duration in seconds to the saturated, clamped [`Duration`] form.
///
/// Non-positive and NaN values become [`Duration::ZERO`]; anything above
/// [`MAX_TOOL_TIMEOUT`] (including values beyond `Duration`'s range, which
/// saturate to [`Duration::MAX`]) clamps to [`MAX_TOOL_TIMEOUT`]. The two
/// blocking composite tools (`run_until`, `run_practice_script`) hold the
/// shared client mutex for the whole timeout, so the upper bound keeps one
/// call from stalling every other tool.
pub(crate) fn duration_from_seconds(seconds: f64) -> Duration {
    if seconds.is_nan() || seconds <= 0.0 {
        return Duration::ZERO;
    }
    Duration::try_from_secs_f64(seconds)
        .unwrap_or(Duration::MAX)
        .min(MAX_TOOL_TIMEOUT)
}

/// Double every double quote in a macro value.
///
/// PRACTICE's `STRing.ESCapeQuotes` escapes a quote by repeating it, so a
/// value assigned inside a quoted literal must have `"` replaced with `""`.
pub fn escape_quotes(value: &str) -> String {
    value.replace('"', "\"\"")
}

/// Extract `NAME` from a `Register(NAME)` expression.
///
/// The comparison ignores ASCII case and all whitespace, matching the frozen
/// `evaluate_function` fallback rule. Anything else, including an empty name,
/// returns `None`; the name itself keeps its original spelling.
pub fn register_name(expression: &str) -> Option<String> {
    let compact: String = expression
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect();
    let lower = compact.to_ascii_lowercase();
    let inner = lower.strip_prefix("register(")?.strip_suffix(')')?;
    if inner.is_empty() || inner.contains('(') || inner.contains(')') {
        return None;
    }
    Some(compact[9..compact.len() - 1].to_owned())
}

/// Extract a global macro's value from the `PRINT &name` message line.
///
/// PRACTICE renders `PRINT &<name>` as `<name>=<value>` in the message area;
/// the value is everything after the first `name=` prefix, trimmed.
pub fn macro_value(print_line: &str, name: &str) -> Option<String> {
    let line = print_line.trim();
    let prefix = format!("{name}=");
    line.strip_prefix(&prefix)
        .map(|value| value.trim().to_owned())
}

/// The frozen `evaluate_function` `FP` alias note.
pub fn alias_note(name: &str, real: &str, expression: &str) -> String {
    format!("{name} is the AArch64 alias of {real} (frame pointer); read as '{expression}'.")
}

/// The frozen `evaluate_function` SPR fallback note.
pub fn spr_fallback_note(name: &str, expression: &str) -> String {
    format!(
        "Register({name}) is not in the T32 register window (CPU/FPU/VPU only); read via \
         the SPR access class '{expression}' (MRS encoding)."
    )
}

/// Whether a failed evaluation should trigger the AArch64 fallbacks.
fn mentions_unknown_register(error: &Error) -> bool {
    error
        .to_string()
        .to_lowercase()
        .contains("unknown register name")
}

/// Evaluate a function expression and apply the AArch64 alias/SPR fallbacks.
async fn evaluate_function_value(client: &mut RclClient, function: &str) -> Result<Value> {
    match client.evaluate(function).await {
        Ok(result) => Ok(json!({"function": function, "result": result})),
        Err(original) => {
            if !mentions_unknown_register(&original) {
                return Err(original);
            }
            let Some(name) = register_name(function) else {
                return Err(original);
            };
            // The alias/SPR fallbacks only exist on AArch64 targets; gate
            // them on a CPU() probe so non-AArch64 targets keep the plain
            // "unknown register name" error.
            if !target_is_aarch64(client).await {
                return Err(original);
            }

            if let Some(real) = normalize_register_name(&name) {
                let expression = format!("Register({real})");
                return match client.evaluate(&expression).await {
                    Ok(result) => Ok(json!({
                        "alias_of": real,
                        "function": function,
                        "note": alias_note(&name, &real, &expression),
                        "result": result,
                    })),
                    // A failed fallback keeps the original failure.
                    Err(_) => Err(original),
                };
            }

            if let Some((address, bytes)) = spr_entry(&name) {
                let expression = spr_read_expression(address, bytes);
                return match client.evaluate(&expression).await {
                    Ok(result) => Ok(json!({
                        "function": function,
                        "note": spr_fallback_note(&name, &expression),
                        "result": result,
                        "spr": format!("0x{address:05X}"),
                    })),
                    Err(_) => Err(original),
                };
            }

            Err(original)
        }
    }
}

/// Execute an arbitrary PRACTICE command and echo it.
pub fn run_command(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let command = args.required_s("run_command", "command")?;
        client.execute(&command).await?;
        Ok(ToolOutput::Text(format!("Command executed: {command}")))
    })
}

/// Evaluate a PRACTICE function expression with AArch64 register fallbacks.
pub fn evaluate_function(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let function = args.required_s("evaluate_function", "function")?;
        let result = evaluate_function_value(client, &function).await?;
        Ok(ToolOutput::Json(result))
    })
}

/// Run a PRACTICE CMM script as one raw `DO <script_path>` command.
pub fn run_practice_script(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let script_path = args.required_s("run_practice_script", "script_path")?;
        let timeout = practice_script_timeout(args.value("timeout"));
        client
            .execute_practice_with_timeout(&format!("DO {script_path}"), timeout)
            .await?;
        Ok(ToolOutput::Text(format!("Script completed: {script_path}")))
    })
}

/// Read a global PRACTICE macro's decoded value.
pub fn get_practice_macro(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let name = args.required_s("get_practice_macro", "name")?;
        // There is no official command to read a macro value; the documented
        // mechanism is `PRINT &<name>` (renders "name=value" into the
        // message area) followed by `T32_GetMessage`, which returns and
        // clears the *oldest* message line. The message area is a FIFO, so
        // lines left over from earlier output would surface before ours; the
        // official t32apicmd.c pattern first pushes an empty sentinel line
        // with a bare `PRINT` and drains lines until that sentinel arrives.
        client.execute_practice("PRINT").await?;
        loop {
            let line = client.last_message().await?;
            if line.is_empty() {
                break;
            }
        }
        client.execute_practice(&format!("PRINT &{name}")).await?;
        let line = client.last_message().await?;
        let Some(value) = macro_value(&line, &name) else {
            return Err(Error::InvalidArgument(format!(
                "PRACTICE answered with an unrecognized macro line for {name}: {line:?}"
            )));
        };
        Ok(ToolOutput::Json(json!({"name": name, "value": value})))
    })
}

/// Assign a string value to a global PRACTICE macro.
pub fn set_practice_macro(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let name = args.required_s("set_practice_macro", "name")?;
        let value = args.required_s("set_practice_macro", "value")?;

        // Declaring an already existing macro fails; that must not fail the
        // assignment that follows.
        let _ = client.execute_practice(&format!("GLOBAL &{name}")).await;
        let escaped = escape_quotes(&value);
        client
            .execute_practice(&format!("&{name}=\"{escaped}\""))
            .await?;
        Ok(ToolOutput::Json(json!({"name": name, "value": value})))
    })
}

/// The PRACTICE and macro tools implemented by this module.
pub fn tools() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "run_command",
            handler: run_command,
        },
        ToolDef {
            name: "evaluate_function",
            handler: evaluate_function,
        },
        ToolDef {
            name: "run_practice_script",
            handler: run_practice_script,
        },
        ToolDef {
            name: "get_practice_macro",
            handler: get_practice_macro,
        },
        ToolDef {
            name: "set_practice_macro",
            handler: set_practice_macro,
        },
    ]
}
