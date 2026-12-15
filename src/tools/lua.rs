// SPDX-License-Identifier: Apache-2.0

//! Lua tools: `run_lua_script`.
//!
//! The tool executes a Lua script inside TRACE32 into an output buffer of
//! `output_size` bytes. Input and output travel as base64 so arbitrary
//! binary is safe. Size constraints mirror the official T32_ExecuteLua
//! limits: script path ≤ 512 bytes, input < 0x1000 (≤ 4095) bytes, output
//! size 1..=4095, and `12 + path_len + input_len ≤ 15360`.

use base64::Engine as _;
use serde_json::{Value, json};

use crate::error::Error;
use crate::tools::args::Args;
use crate::tools::{ToolContext, ToolDef, ToolFuture, ToolOutput};

const LUA_PATH_MAX: usize = 512;
const LUA_INPUT_MAX: usize = 4095;
const LUA_OUTPUT_MAX: u16 = 4095;
const LUA_TOTAL_BUDGET: usize = 15360;

const BASE64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// Execute a Lua script inside TRACE32.
pub fn run_lua_script(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let script_path = args.required_s("run_lua_script", "script_path")?;
        if script_path.len() > LUA_PATH_MAX {
            return Err(Error::InvalidArgument(
                "run_lua_script requires 'script_path' no longer than 512 bytes".to_owned(),
            ));
        }

        let input = match args.s("input") {
            Some(encoded) => {
                let decoded = BASE64.decode(encoded.as_bytes()).map_err(|_| {
                    Error::InvalidArgument("run_lua_script 'input' must be valid base64".to_owned())
                })?;
                if decoded.len() > LUA_INPUT_MAX {
                    return Err(Error::InvalidArgument(
                        "run_lua_script 'input' decodes to more than 4095 bytes".to_owned(),
                    ));
                }
                decoded
            }
            None => Vec::new(),
        };

        let output_size = args.i64("output_size").unwrap_or(2048);
        if !(1..=i64::from(LUA_OUTPUT_MAX)).contains(&output_size) {
            return Err(Error::InvalidArgument(
                "run_lua_script requires 'output_size' between 1 and 4095".to_owned(),
            ));
        }

        let mode = args.i64("mode").unwrap_or(1);
        let mode = u8::try_from(mode).map_err(|_| {
            Error::InvalidArgument("run_lua_script 'mode' must be between 0 and 255".to_owned())
        })?;

        // Defense in depth: the 512-byte path and 4095-byte input bounds
        // above already keep the total far below the budget, so this is
        // only reached if those bounds are ever relaxed.
        if 12 + script_path.len() + input.len() > LUA_TOTAL_BUDGET {
            return Err(Error::InvalidArgument(
                "run_lua_script request exceeds the 15360-byte total budget".to_owned(),
            ));
        }

        let output = client
            .lua_execute(&script_path, mode, &input, output_size as u16)
            .await?;
        Ok(ToolOutput::Json(json!({
            "script_path": script_path,
            "output": BASE64.encode(&output),
            "output_size": output_size,
        })))
    })
}

/// The Lua tools.
pub fn tools() -> Vec<ToolDef> {
    vec![ToolDef {
        name: "run_lua_script",
        handler: run_lua_script,
    }]
}
