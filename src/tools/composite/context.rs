// SPDX-License-Identifier: Apache-2.0

use serde_json::{Map, Value, json};

use crate::config::Config;
use crate::error::{Error, Result};
use crate::model::Address;
use crate::rcl::RclClient;
use crate::tools::args::Args;
use crate::tools::connection::state_name;
use crate::tools::execution::{read_location, symbol_location};
use crate::tools::policy::ExecutionPolicy;
use crate::tools::register::{all_registers_value, focus_from_value};
use crate::tools::{ToolContext, ToolFuture, ToolOutput, json_to_hex};
use crate::util::hex_value;

use super::option_string;
use super::stack::{register_hex, register_pc};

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

/// Collect the full target context; every field degrades independently.
pub(super) async fn context_value(client: &mut RclClient) -> Result<Value> {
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
pub(super) async fn system_info_value(client: &mut RclClient) -> Result<Value> {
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
pub(super) async fn system_status_value(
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
