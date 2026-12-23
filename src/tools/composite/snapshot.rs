// SPDX-License-Identifier: Apache-2.0

use serde_json::{Map, Value};

use crate::error::Error;
use crate::tools::args::Args;
use crate::tools::breakpoint::list_breakpoints_value;
use crate::tools::register::all_registers_value;
use crate::tools::{ToolContext, ToolFuture, ToolOutput};

use super::context::{context_value, system_info_value};
use super::stack::{BACKTRACE_DEPTH, backtrace_value};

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
