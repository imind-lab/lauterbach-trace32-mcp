// SPDX-License-Identifier: Apache-2.0

use serde_json::{Map, Value};

use crate::error::{Error, Result};
use crate::model::{RegisterWidth, normalize_register_name, spr_entry};
use crate::rcl::RclClient;
use crate::tools::args::Args;
use crate::tools::{ToolContext, ToolFuture, ToolOutput};

use super::CURRENT_EL_MESSAGE;
use super::codec::{RegisterUnit, encode_register_value, fp_note, register_object, spr_write_note};
use super::focus::{core_echo, resolve_core, restore_core_focus, send_core, switch_core_focus};
use super::probe::{is_register_not_found, probe_unit, target_is_aarch64};

/// Write one CPU/FPU/VPU register and return the resulting register object.
pub fn write_register(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut connected = context.connected().await?;
        let client = connected.client();

        let args = Args::new(arguments);
        let name = args.required_s("write_register", "name")?;
        let value = args
            .value("value")
            .cloned()
            .ok_or_else(|| Error::InvalidArgument("write_register requires 'value'".to_owned()))?;
        let raw_core = args.i64("core");
        let core = resolve_core(raw_core)?;
        let selected_core = send_core(core);

        let register = match client.read_register_on(&name, selected_core).await {
            Ok(register) => register,
            Err(error) if is_register_not_found(&error) => {
                // The fallbacks only exist on AArch64 targets; on any other
                // architecture the original "register not found" error is
                // the truth and retrying X29/SPR writes would only mislead.
                if target_is_aarch64(client).await {
                    return Ok(ToolOutput::Json(
                        write_fallback_object(client, &name, core, raw_core, &value, error).await?,
                    ));
                }
                return Err(error);
            }
            Err(error) => return Err(error),
        };
        let unit = probe_unit(client, &name).await;
        let (bytes, written) = encode_register_value(unit, register.width, &value)?;
        client
            .write_register_on(&name, selected_core, &bytes)
            .await?;

        let echoed = core_echo(raw_core, register.core);
        Ok(ToolOutput::Json(register_object(
            register.name.as_deref().or(Some(name.as_str())),
            unit,
            echoed,
            written,
        )))
    })
}

/// The SPR access-class write expression for `address`, little-endian
/// `value` bytes (`d.l` for four bytes, `d.q` for eight, mirroring the read
/// fallback's [`spr_read_expression`](super::codec::spr_read_expression)).
///
/// The DATA command form `<access>(spr:0x…):<value>` follows the official
/// DATA write syntax; it carries a real-hardware integration-pending note
/// alongside protocol-spec §5.3's `"XX"` verification TODO.
fn spr_write_expression(address: u32, value: &[u8]) -> String {
    let access = if value.len() == 4 { "l" } else { "q" };
    let numeric = if value.len() == 4 {
        u64::from(u32::from_le_bytes(
            value.try_into().expect("4-byte SPR value"),
        ))
    } else {
        u64::from_le_bytes(value.try_into().expect("8-byte SPR value"))
    };
    format!("d.{access}(spr:0x{address:05X}):0x{numeric:X}")
}

/// Write `value` to `name` through the AArch64 fallbacks after a failed
/// window read: a known SPR goes through the SPR access class, and the `FP`
/// alias through `X29`.
async fn write_fallback_object(
    client: &mut RclClient,
    name: &str,
    core: Option<i16>,
    echoed: Option<i64>,
    value: &Value,
    original: Error,
) -> Result<Value> {
    if name.trim().eq_ignore_ascii_case("CurrentEL") {
        return Err(Error::Register(CURRENT_EL_MESSAGE.to_owned()));
    }

    if let Some((address, bytes)) = spr_entry(name) {
        let width = match bytes {
            4 => RegisterWidth::R32,
            8 => RegisterWidth::R64,
            other => {
                return Err(Error::Register(format!(
                    "SPR '{name}' has an unsupported width of {other} bytes"
                )));
            }
        };
        let (encoded, written) = encode_register_value(RegisterUnit::Spr, width, value)?;
        let expression = spr_write_expression(address, &encoded);
        // The SPR write follows PowerView's core focus like the read, so an
        // explicit core switches (and restores) the focus around the write.
        let previous = switch_core_focus(client, core).await?;
        let write_result = client.execute_practice(&expression).await;
        restore_core_focus(client, previous).await;
        write_result.map_err(|inner| {
            Error::RegisterNotFound(format!(
                "register '{name}' not found; SPR write '{expression}' also failed: {inner}"
            ))
        })?;
        let mut object = Map::new();
        if let Some(core) = echoed {
            object.insert("core".to_owned(), Value::from(core));
        }
        object.insert("name".to_owned(), Value::String(name.to_owned()));
        object.insert(
            "note".to_owned(),
            Value::String(spr_write_note(&expression, core)),
        );
        object.insert("spr".to_owned(), Value::String(format!("0x{address:05X}")));
        object.insert(
            "unit".to_owned(),
            Value::String(RegisterUnit::Spr.as_str().to_owned()),
        );
        object.insert("value".to_owned(), written);
        object.insert("width".to_owned(), Value::from((bytes * 8) as u64));
        return Ok(Value::Object(object));
    }

    if let Some(real) = normalize_register_name(name) {
        let register = client
            .read_register_on(&real, send_core(core))
            .await
            .map_err(|inner| {
                Error::RegisterNotFound(format!(
                    "register '{name}' not found; alias write '{real}' could not read the register: {inner}"
                ))
            })?;
        let (bytes, written) = encode_register_value(RegisterUnit::Cpu, register.width, value)?;
        client
            .write_register_on(&real, send_core(core), &bytes)
            .await
            .map_err(|inner| {
                Error::RegisterNotFound(format!(
                    "register '{name}' not found; alias write '{real}' also failed: {inner}"
                ))
            })?;
        let echoed = core_echo(echoed, register.core);
        let mut object = register_object(Some(name), RegisterUnit::Cpu, echoed, written);
        if let Value::Object(map) = &mut object {
            map.insert("alias_of".to_owned(), Value::String(real.clone()));
            map.insert("note".to_owned(), Value::String(fp_note(name)));
        }
        return Ok(object);
    }

    Err(original)
}

/// A JSON number as `f64`, or the frozen `expected a float` error.
pub(super) fn json_float(value: &Value) -> Result<f64> {
    match value {
        Value::Number(number) => number
            .as_f64()
            .ok_or_else(|| Error::InvalidArgument("expected a float".to_owned())),
        _ => Err(Error::InvalidArgument("expected a float".to_owned())),
    }
}

/// A JSON integer as an integer, if possible.
///
/// Only integer JSON numbers are accepted: integral floats such as `5.0`,
/// strings, and booleans are not integers for the register write path.
pub(super) fn json_integer(value: &Value) -> Option<i128> {
    let Value::Number(number) = value else {
        return None;
    };
    number
        .as_i64()
        .map(i128::from)
        .or_else(|| number.as_u64().map(i128::from))
}

/// The frozen `float` range check shared with the memory type encoder.
pub(super) fn check_f32_range(value: f64) -> Result<()> {
    if value.is_finite() && (value > f64::from(f32::MAX) || value < f64::from(f32::MIN)) {
        return Err(Error::InvalidArgument(
            "value out of range for 'float' (±3.4028235e38)".to_owned(),
        ));
    }
    Ok(())
}
