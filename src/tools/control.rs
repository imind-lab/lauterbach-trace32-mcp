// SPDX-License-Identifier: Apache-2.0

//! Target control tools: `reset_cpu`, `stop_practice_script` and
//! `get_practice_state`.
//!
//! `reset_cpu` brings the emulation up after a crash and resets the core
//! registers; it is not how a running program is stopped (`break_` is).
//! `stop_practice_script` stops the running PRACTICE state machine, and
//! `get_practice_state` reports whether one is running.

use serde_json::{Value, json};

use crate::error::Error;
use crate::tools::{ToolContext, ToolDef, ToolFuture, ToolOutput};

/// Reset the target CPU and bring the emulation up.
pub fn reset_cpu(context: ToolContext, _arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;
        client.reset_cpu().await?;
        Ok(ToolOutput::Json(json!({"ok": true})))
    })
}

/// Stop the running PRACTICE state machine.
pub fn stop_practice_script(context: ToolContext, _arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;
        client.stop_practice().await?;
        Ok(ToolOutput::Json(json!({"ok": true})))
    })
}

/// Report whether the PRACTICE state machine is running.
pub fn get_practice_state(context: ToolContext, _arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;
        let running = client.practice_state().await?;
        Ok(ToolOutput::Json(json!({"running": running})))
    })
}

/// The target control tools.
pub fn tools() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "reset_cpu",
            handler: reset_cpu,
        },
        ToolDef {
            name: "stop_practice_script",
            handler: stop_practice_script,
        },
        ToolDef {
            name: "get_practice_state",
            handler: get_practice_state,
        },
    ]
}
