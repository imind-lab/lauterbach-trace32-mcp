// SPDX-License-Identifier: Apache-2.0

//! PRACTICE command and function evaluation tools, including the AArch64
//! register fallbacks.

use serde_json::{Value, json};

use crate::error::{Error, Result};
use crate::model::{normalize_register_name, spr_entry};
use crate::rcl::RclClient;
use crate::tools::args::Args;
use crate::tools::register::{spr_read_expression, target_is_aarch64};
use crate::tools::{ToolContext, ToolFuture, ToolOutput};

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

/// True when `prompt` is a valid device-prompt prefix: 1..=10 ASCII bytes,
/// each byte an ASCII alphanumeric or part of a `::` pair.
pub fn valid_device_prompt(prompt: &str) -> bool {
    let bytes = prompt.as_bytes();
    if bytes.is_empty() || bytes.len() > 10 {
        return false;
    }
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' => index += 1,
            b':' => {
                if bytes.get(index + 1) != Some(&b':') {
                    return false;
                }
                index += 2;
            }
            _ => return false,
        }
    }
    true
}

/// Execute an arbitrary PRACTICE command and echo it.
pub fn run_command(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let command = args.required_s("run_command", "command")?;
        let device_prompt = args.s("device_prompt");
        if let Some(prompt) = &device_prompt
            && !valid_device_prompt(prompt)
        {
            return Err(Error::InvalidArgument(
                "device_prompt may contain only ASCII letters, digits, and '::' pairs (max 10 characters)"
                    .to_owned(),
            ));
        }
        let executed = match &device_prompt {
            Some(prompt) => format!("{prompt}{command}"),
            None => command,
        };
        client.execute(&executed).await?;
        Ok(ToolOutput::Text(format!("Command executed: {executed}")))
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
