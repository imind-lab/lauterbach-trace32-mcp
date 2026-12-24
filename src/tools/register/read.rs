// SPDX-License-Identifier: Apache-2.0

use std::collections::HashSet;

use serde_json::{Map, Value};

use crate::error::{Error, Result};
use crate::model::{normalize_register_name, spr_entry};
use crate::rcl::RclClient;
use crate::tools::args::Args;
use crate::tools::{ToolContext, ToolFuture, ToolOutput};

use super::codec::{
    RegisterUnit, decode_register_value, fp_note, next_register_name, register_list_expression,
    register_object, spr_note, spr_read_expression,
};
use super::focus::{core_echo, resolve_core, restore_core_focus, send_core, switch_core_focus};
use super::probe::{is_register_not_found, probe_unit, target_is_aarch64};
use super::{CURRENT_EL_MESSAGE, REGISTER_LIST_LIMIT};

/// Read one register through the ordinary path and the AArch64 fallbacks.
///
/// `core` is the resolved wire selection; `echoed` is the raw argument echoed
/// by the result (negative arguments are never sent but still echoed).
async fn read_register_object(
    client: &mut RclClient,
    name: &str,
    core: Option<i16>,
    echoed: Option<i64>,
) -> Result<Value> {
    let selected_core = send_core(core);
    let register = match client.read_register_on(name, selected_core).await {
        Ok(register) => register,
        Err(error) if is_register_not_found(&error) => {
            // The fallbacks only exist on AArch64 targets; on any other
            // architecture the original "register not found" error is the
            // truth and retrying X29/SPR expressions would only mislead.
            if target_is_aarch64(client).await {
                return fallback_object(client, name, core, echoed, error).await;
            }
            return Err(error);
        }
        Err(error) => return Err(error),
    };

    let unit = probe_unit(client, name).await;
    let echoed = core_echo(echoed, register.core);
    // Live R.2023.02 (agent-feedback round, 2026-12-16): register-object
    // reads carry no NM name tag, so the wire name is None on the real
    // target; fall back to the requested name — write_register always
    // echoes its name and the read results must match.
    Ok(register_object(
        register.name.as_deref().or(Some(name)),
        unit,
        echoed,
        decode_register_value(unit, register.width, &register.bytes),
    ))
}

/// Resolve `CurrentEL`, a known SPR, or the `FP` alias after a failed read.
async fn fallback_object(
    client: &mut RclClient,
    name: &str,
    core: Option<i16>,
    echoed: Option<i64>,
    original: Error,
) -> Result<Value> {
    if name.trim().eq_ignore_ascii_case("CurrentEL") {
        return Err(Error::Register(CURRENT_EL_MESSAGE.to_owned()));
    }

    if let Some((address, bytes)) = spr_entry(name) {
        let expression = spr_read_expression(address, bytes);
        // The SPR expression follows PowerView's core focus, not the `CO`
        // tag, so an explicit core needs a temporary focus switch.
        let previous = switch_core_focus(client, core).await?;
        let result = client.evaluate(&expression).await;
        restore_core_focus(client, previous).await;
        return match result {
            Ok(value) => {
                let mut object = Map::new();
                if let Some(core) = echoed {
                    object.insert("core".to_owned(), Value::from(core));
                }
                object.insert("name".to_owned(), Value::String(name.to_owned()));
                object.insert(
                    "note".to_owned(),
                    Value::String(spr_note(&expression, core)),
                );
                object.insert("spr".to_owned(), Value::String(format!("0x{address:05X}")));
                object.insert(
                    "unit".to_owned(),
                    Value::String(RegisterUnit::Spr.as_str().to_owned()),
                );
                object.insert("value".to_owned(), value);
                object.insert("width".to_owned(), Value::from((bytes * 8) as u64));
                Ok(Value::Object(object))
            }
            Err(inner) => Err(Error::RegisterNotFound(format!(
                "register '{name}' not found; SPR fallback '{expression}' also failed: {inner}"
            ))),
        };
    }

    if let Some(real) = normalize_register_name(name) {
        return match client.read_register_on(&real, send_core(core)).await {
            Ok(register) => {
                let echoed = core_echo(echoed, register.core);
                let mut object = register_object(
                    Some(name),
                    RegisterUnit::Cpu,
                    echoed,
                    decode_register_value(RegisterUnit::Cpu, register.width, &register.bytes),
                );
                if let Value::Object(map) = &mut object {
                    map.insert("alias_of".to_owned(), Value::String(real.clone()));
                    map.insert("note".to_owned(), Value::String(fp_note(name)));
                }
                Ok(object)
            }
            Err(inner) => Err(Error::RegisterNotFound(format!(
                "register '{name}' not found; alias read '{real}' also failed: {inner}"
            ))),
        };
    }

    Err(original)
}

/// Read one CPU/FPU/VPU register, with AArch64 alias/SPR fallbacks.
pub fn read_register(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let name = args.required_s("read_register", "name")?;
        let raw_core = args.i64("core");
        let core = resolve_core(raw_core)?;
        let object = read_register_object(client, &name, core, raw_core).await?;
        Ok(ToolOutput::Json(object))
    })
}

/// Enumerate and read registers, optionally filtered by core and unit.
///
/// `raw_core` is the tool's raw argument: it is resolved for the wire (an
/// out-of-range value is an argument error before any request) and echoed
/// verbatim by every register object, matching the single-register tools.
/// The value helper is shared with `snapshot`, which requests every register
/// with neither filter; a failed enumeration propagates so the composite tool
/// can degrade the field to `null`.
pub(crate) async fn all_registers_value(
    client: &mut RclClient,
    raw_core: Option<i64>,
    unit_filter: Option<RegisterUnit>,
) -> Result<Value> {
    let core = resolve_core(raw_core)?;
    let names = enumerate_register_names(client).await?;
    let mut registers = Vec::new();
    for name in names {
        // A register that cannot be read keeps its slot as `null`, so a
        // partial enumeration is distinguishable from a complete one
        // (docs/tool-spec.md: the failed element is `null`). With a unit
        // filter active the failed read's unit is unknown, so it cannot be
        // attributed to the requested unit and is omitted instead; a
        // filtered result therefore contains register objects only.
        let object = match read_register_object(client, &name, core, raw_core).await {
            Ok(object) => object,
            Err(error)
                if matches!(
                    error,
                    Error::Connection(_) | Error::Timeout(_) | Error::Desync | Error::NotConnected
                ) =>
            {
                return Err(error);
            }
            Err(_) => {
                if unit_filter.is_none() {
                    registers.push(Value::Null);
                }
                continue;
            }
        };
        if let Some(filter) = unit_filter {
            let matches = object
                .get("unit")
                .and_then(Value::as_str)
                .is_some_and(|unit| unit == filter.as_str());
            if !matches {
                continue;
            }
        }
        registers.push(object);
    }
    Ok(Value::Array(registers))
}

/// Enumerate and read registers, optionally filtered by core and unit.
pub fn read_all_registers(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let raw_core = args.i64("core");
        let unit_filter = match args.s("unit") {
            Some(raw) => Some(parse_unit(&raw)?),
            None => None,
        };

        Ok(ToolOutput::Json(
            all_registers_value(client, raw_core, unit_filter).await?,
        ))
    })
}

/// Enumerate names through `Register.LIST`, stopping on empty/repeat/limit.
async fn enumerate_register_names(client: &mut RclClient) -> Result<Vec<String>> {
    let mut names: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut previous = String::new();

    loop {
        let expression = register_list_expression(&previous);
        let value = match client.evaluate(&expression).await {
            Ok(value) => value,
            Err(error) => {
                if names.is_empty() {
                    return Err(as_register_error(error));
                }
                break;
            }
        };
        let Some(name) = next_register_name(&value) else {
            break;
        };
        if !seen.insert(name.clone()) {
            break;
        }
        names.push(name.clone());
        if names.len() >= REGISTER_LIST_LIMIT {
            break;
        }
        previous = name;
    }

    Ok(names)
}

/// Map an enumeration failure onto the register error family.
fn as_register_error(error: Error) -> Error {
    match error {
        Error::Register(_) | Error::RegisterNotFound(_) | Error::RegisterParameter(_) => error,
        other => Error::Register(other.to_string()),
    }
}

/// Parse the optional `unit` filter.
fn parse_unit(value: &str) -> Result<RegisterUnit> {
    let trimmed = value.trim();
    if trimmed.eq_ignore_ascii_case("CPU") {
        Ok(RegisterUnit::Cpu)
    } else if trimmed.eq_ignore_ascii_case("FPU") {
        Ok(RegisterUnit::Fpu)
    } else if trimmed.eq_ignore_ascii_case("VPU") {
        Ok(RegisterUnit::Vpu)
    } else {
        Err(Error::InvalidArgument(format!(
            "invalid register unit '{value}' (expected CPU, FPU or VPU)"
        )))
    }
}
