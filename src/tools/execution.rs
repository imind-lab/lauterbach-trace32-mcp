// SPDX-License-Identifier: Apache-2.0

//! Target execution-control tools.
//!
//! Every handler first requires an active session, then sends one PRACTICE
//! command (`Go`, `Break`, `Step`, `Step.Asm`, `Step.Hll`, `Step.Over`,
//! `Go.Up`, `Go.Return`). Except for `go`, the result includes the current
//! PC and the symbol/source location derived from it. Those sub-queries are
//! best-effort: a failed lookup only nulls the corresponding field.
//!
//! `go_return` falls back to `Go.Up` when TRACE32 reports that it cannot
//! determine a return point; the fallback is flagged with `fallback` and the
//! frozen explanatory `note`.

use serde_json::{Map, Value};

use crate::error::{Error, Result};
use crate::rcl::RclClient;
use crate::tools::composite;
use crate::tools::{
    ToolContext, ToolDef, ToolFuture, ToolOutput, go_return_blocked_message, target_running_message,
};
use crate::util::{hex_value, parse_int};

/// Frozen explanatory note appended to a `go_return` fallback result.
const GO_RETURN_NOTE: &str = "Go.Return was rejected by TRACE32 (no/too many return points in this function); fell back to Go.Up (leave the current function and return to its caller).";

/// Best-effort current execution location.
///
/// All fields degrade to `None` independently; reading a location never fails
/// the surrounding tool call.
#[derive(Debug, Clone, Default)]
pub struct Location {
    pub pc: Option<String>,
    pub function: Option<String>,
    pub source_file: Option<String>,
    pub source_line: Option<u64>,
}

impl Location {
    /// Insert the four location fields into a JSON object.
    pub fn insert_into(&self, map: &mut Map<String, Value>) {
        map.insert("pc".to_owned(), option_string(&self.pc));
        map.insert("function".to_owned(), option_string(&self.function));
        map.insert("source_file".to_owned(), option_string(&self.source_file));
        map.insert(
            "source_line".to_owned(),
            self.source_line.map_or(Value::Null, Value::from),
        );
    }
}

/// Best-effort symbol/source position for one address.
///
/// All fields degrade to `None` independently; a lookup never fails the
/// surrounding tool call.
#[derive(Debug, Clone, Default)]
pub(crate) struct SymbolLocation {
    pub(crate) function: Option<String>,
    pub(crate) source_file: Option<String>,
    pub(crate) source_line: Option<u64>,
}

impl SymbolLocation {
    /// Insert `function`, `source_file`, and `source_line` into a JSON object.
    pub(crate) fn insert_into(&self, map: &mut Map<String, Value>) {
        map.insert(
            "function".to_owned(),
            self.function.clone().map_or(Value::Null, Value::String),
        );
        map.insert(
            "source_file".to_owned(),
            self.source_file.clone().map_or(Value::Null, Value::String),
        );
        map.insert(
            "source_line".to_owned(),
            self.source_line.map_or(Value::Null, Value::from),
        );
    }
}

/// Read the current PC and resolve its function and source position.
///
/// The PC comes from `Register(PC)` and is rendered as `0x` plus minimal
/// lowercase hex. The symbol queries use the official PRACTICE helpers
/// `sYmbol.FUNCTION`, `sYmbol.SOURCEFILE`, and `sYmbol.SOURCELINE` with the
/// address written as `D:0x{pc:x}` (see `~/t32/help.t32`). A failed query, an
/// empty/whitespace string, or source line `0` becomes `None`. This function
/// never returns an error.
pub(crate) async fn read_location(client: &mut RclClient) -> Location {
    let Some(pc) = client
        .evaluate("Register(PC)")
        .await
        .ok()
        .and_then(|value| value_u64(&value))
    else {
        return Location::default();
    };

    let symbol = symbol_location(client, &format!("D:0x{pc:x}")).await;
    Location {
        pc: Some(hex_value(pc)),
        function: symbol.function,
        source_file: symbol.source_file,
        source_line: symbol.source_line,
    }
}

/// Resolve a function name and source position for an address expression.
///
/// `address` is a PRACTICE address operand (for example `D:0x1000`). Each
/// query is best-effort: a failed evaluation, an empty/whitespace string, or
/// source line `0` becomes `None`. This function never returns an error.
pub(crate) async fn symbol_location(client: &mut RclClient, address: &str) -> SymbolLocation {
    let function = eval_text(client, &format!("sYmbol.FUNCTION({address})")).await;
    let source_file = eval_text(client, &format!("sYmbol.SOURCEFILE({address})")).await;
    let source_line = client
        .evaluate(&format!("sYmbol.SOURCELINE({address})"))
        .await
        .ok()
        .and_then(|value| value_u64(&value))
        .filter(|line| *line != 0);

    SymbolLocation {
        function,
        source_file,
        source_line,
    }
}

/// Run a PRACTICE command and read the resulting location.
async fn run_and_locate(client: &mut RclClient, command: &str) -> Result<Location> {
    client.execute(command).await?;
    Ok(read_location(client).await)
}

/// Build an execution result object with action, status, and location fields.
fn location_map(action: &str, status: &str, location: Location) -> Map<String, Value> {
    let mut output = Map::new();
    output.insert("action".to_owned(), Value::String(action.to_owned()));
    output.insert("status".to_owned(), Value::String(status.to_owned()));
    location.insert_into(&mut output);
    output
}

/// Wrap [`location_map`] into a JSON tool output.
fn location_output(action: &str, status: &str, location: Location) -> ToolOutput {
    ToolOutput::Json(Value::Object(location_map(action, status, location)))
}

/// Evaluate an expression and turn its text into a non-empty string.
async fn eval_text(client: &mut RclClient, expression: &str) -> Option<String> {
    client
        .evaluate(expression)
        .await
        .ok()
        .and_then(|value| value_text(&value))
}

/// Convert a PRACTICE function result into a trimmed, non-empty string.
pub(crate) fn value_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => {
            let trimmed = text.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// Convert a PRACTICE function result into an unsigned integer.
pub(crate) fn value_u64(value: &Value) -> Option<u64> {
    match value {
        Value::Number(number) => number.as_u64().or_else(|| {
            number
                .as_i64()
                .and_then(|signed| u64::try_from(signed).ok())
        }),
        Value::String(text) => parse_int(text)
            .ok()
            .and_then(|number| u64::try_from(number).ok()),
        _ => None,
    }
}

fn option_string(value: &Option<String>) -> Value {
    value.clone().map_or(Value::Null, Value::String)
}

/// Resume or start program execution.
pub fn go(context: ToolContext, _arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;
        client.execute("Go").await?;
        Ok(ToolOutput::Json(
            serde_json::json!({"action": "go", "status": "running"}),
        ))
    })
}

/// Halt the target and report the halt location.
///
/// The `Break` command is sent with a bounded retry (bug #11, mirroring the
/// `run_until` timeout branch): a "target running" rejection can be
/// transient (live-observed in bug #8 — one rejection, then success), so it
/// is retried [`BREAK_ATTEMPTS`] times with [`BREAK_RETRY_DELAY`] between
/// attempts. Any other error surfaces immediately. When the rejection
/// persists, the error is rewritten into the halt-specific envelope: the
/// generic "target running" suggestion ("Call 'break_' first") contradicts
/// the failing action itself, and the live failure mode (a session left the
/// target running on a degraded debug link; every halt rejected for ~3 s
/// until a power cycle) needs recovery guidance instead.
pub fn break_(context: ToolContext, _arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let mut halted = false;
        let mut last_error: Option<Error> = None;
        for attempt in 0..composite::BREAK_ATTEMPTS {
            if attempt > 0 {
                tokio::time::sleep(composite::BREAK_RETRY_DELAY).await;
            }
            match client.execute("Break").await {
                Ok(_) => {
                    halted = true;
                    break;
                }
                Err(error) => {
                    let transient = target_running_message(&error.to_string());
                    last_error = Some(error);
                    if !transient {
                        break;
                    }
                }
            }
        }

        if !halted {
            let error = last_error.expect("the retry loop ran at least once");
            if target_running_message(&error.to_string()) {
                return Err(Error::Command(format!(
                    "halt was rejected while the target is running: {error}"
                )));
            }
            return Err(error);
        }

        let location = read_location(client).await;
        Ok(location_output("break", "halted", location))
    })
}

/// Step in the current HLL/assembly mode.
pub fn step(context: ToolContext, _arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;
        let location = run_and_locate(client, "Step").await?;
        Ok(location_output("step", "completed", location))
    })
}

/// Step one assembly instruction.
pub fn step_asm(context: ToolContext, _arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;
        let location = run_and_locate(client, "Step.Asm").await?;
        Ok(location_output("step_asm", "completed", location))
    })
}

/// Step one high-level source line.
pub fn step_hll(context: ToolContext, _arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;
        let location = run_and_locate(client, "Step.Hll").await?;
        Ok(location_output("step_hll", "completed", location))
    })
}

/// Step over the current function call.
pub fn step_over(context: ToolContext, _arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;
        let location = run_and_locate(client, "Step.Over").await?;
        Ok(location_output("step_over", "completed", location))
    })
}

/// Run until the current function returns to its caller.
pub fn go_up(context: ToolContext, _arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;
        let location = run_and_locate(client, "Go.Up").await?;
        Ok(location_output("go_up", "completed", location))
    })
}

/// Return immediately from the current function, falling back to `Go.Up`.
pub fn go_return(context: ToolContext, _arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let mut fell_back = false;
        match client.execute("Go.Return").await {
            Ok(_) => {}
            Err(error) => {
                if !go_return_blocked_message(&error.to_string()) {
                    return Err(error);
                }
                // The fallback's own error wins over the original rejection.
                client.execute("Go.Up").await?;
                fell_back = true;
            }
        }

        let location = read_location(client).await;
        let mut output = location_map("go_return", "completed", location);
        if fell_back {
            output.insert("fallback".to_owned(), Value::String("go_up".to_owned()));
            output.insert("note".to_owned(), Value::String(GO_RETURN_NOTE.to_owned()));
        }
        Ok(ToolOutput::Json(Value::Object(output)))
    })
}

/// The execution-control tools implemented by this module.
pub fn tools() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "go",
            handler: go,
        },
        ToolDef {
            name: "break_",
            handler: break_,
        },
        ToolDef {
            name: "step",
            handler: step,
        },
        ToolDef {
            name: "step_asm",
            handler: step_asm,
        },
        ToolDef {
            name: "step_hll",
            handler: step_hll,
        },
        ToolDef {
            name: "step_over",
            handler: step_over,
        },
        ToolDef {
            name: "go_up",
            handler: go_up,
        },
        ToolDef {
            name: "go_return",
            handler: go_return,
        },
    ]
}
