// SPDX-License-Identifier: Apache-2.0

use serde_json::{Map, Number, Value};

use crate::error::{Error, Result};
use crate::model::RegisterWidth;
use crate::tools::execution::value_text;

use super::write::{check_f32_range, json_float, json_integer};

/// The unit a register belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisterUnit {
    /// General-purpose CPU register.
    Cpu,
    /// Floating-point register.
    Fpu,
    /// Vector-processing register.
    Vpu,
    /// AArch64 system register read through the SPR access class.
    Spr,
}

impl RegisterUnit {
    /// Frozen result spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            RegisterUnit::Cpu => "CPU",
            RegisterUnit::Fpu => "FPU",
            RegisterUnit::Vpu => "VPU",
            RegisterUnit::Spr => "SPR",
        }
    }
}

/// Classify a register from the two PRACTICE probe outcomes.
///
/// `FPU` wins over `VPU`, which wins over the CPU default.
pub fn unit_from_probes(fpu_ok: bool, vpu_ok: bool) -> RegisterUnit {
    if fpu_ok {
        RegisterUnit::Fpu
    } else if vpu_ok {
        RegisterUnit::Vpu
    } else {
        RegisterUnit::Cpu
    }
}

/// Build the official SPR read expression.
///
/// Four-byte registers use `d.l`; every other documented width uses `d.q`.
/// The address is printed as `0x` plus at least five uppercase hex digits.
pub fn spr_read_expression(address: u32, bytes: usize) -> String {
    let access = if bytes == 4 { "l" } else { "q" };
    format!("d.{access}(spr:0x{address:05X})")
}

/// The frozen `read_register` SPR fallback note, with one variant per core
/// argument.
///
/// Without `core` the SPR expression follows PowerView's current focus and
/// the note invites the caller to pass `core`; an explicit `core` is honored
/// by a temporary focus switch (see [`run_with_core_focus`]), which the note
/// must state instead of the old "echoed only" wording.
pub fn spr_note(expression: &str, core: Option<i16>) -> String {
    let core_tail = match core {
        None => {
            "The SPR read follows PowerView's current core focus; pass `core` to read \
                 a specific core."
        }
        Some(_) => {
            "The SPR read follows PowerView's core focus, so the explicit `core` is \
                    honored by temporarily switching the focus and restoring it afterwards."
        }
    };
    format!(
        "AArch64 system registers are not in the T32 register window (CPU/FPU/VPU only); \
         read via the SPR access class: {expression} (SPR address = MRS encoding \
         op0<<16|op1<<12|CRn<<8|CRm<<4|op2). {core_tail}"
    )
}

/// The frozen `read_register` `FP` alias note.
pub fn fp_note(name: &str) -> String {
    format!(
        "{name} is the AArch64 alias of X29 (frame pointer) — the same physical register; \
         the T32 register window only lists X29."
    )
}

/// Decode the low 64 bits of a register value as an unsigned little-endian
/// integer.
///
/// R32 uses four bytes and R64 eight; wider registers contribute only their
/// low 64 bits. A short buffer is zero-padded rather than rejected.
pub fn decode_integer_value(width: RegisterWidth, bytes: &[u8]) -> u64 {
    let length = width.byte_len().min(8);
    let mut buffer = [0u8; 8];
    let copied = length.min(bytes.len());
    buffer[..copied].copy_from_slice(&bytes[..copied]);
    u64::from_le_bytes(buffer)
}

/// Decode one register value for its unit and width.
///
/// CPU/VPU/SPR values are unsigned integers. FPU values are `f32` for R32 and
/// `f64` for R64; non-finite floats become `null`, and other FPU widths fall
/// back to the integer value.
pub fn decode_register_value(unit: RegisterUnit, width: RegisterWidth, bytes: &[u8]) -> Value {
    match (unit, width) {
        (RegisterUnit::Fpu, RegisterWidth::R32) => {
            let mut buffer = [0u8; 4];
            let copied = buffer.len().min(bytes.len());
            buffer[..copied].copy_from_slice(&bytes[..copied]);
            float_value(f64::from(f32::from_le_bytes(buffer)))
        }
        (RegisterUnit::Fpu, RegisterWidth::R64) => {
            let mut buffer = [0u8; 8];
            let copied = buffer.len().min(bytes.len());
            buffer[..copied].copy_from_slice(&bytes[..copied]);
            float_value(f64::from_le_bytes(buffer))
        }
        _ => Value::from(decode_integer_value(width, bytes)),
    }
}

/// Build the ordinary register result object.
///
/// `core` is echoed when present, `name` is inserted only when the target
/// returned one, `unit` is always present because it comes from the PRACTICE
/// probes rather than the wire, and the value key is `fvalue` for FPU and
/// `value` for every other unit.
pub fn register_object(
    name: Option<&str>,
    unit: RegisterUnit,
    core: Option<i64>,
    value: Value,
) -> Value {
    let mut object = Map::new();
    if let Some(core) = core {
        object.insert("core".to_owned(), Value::from(core));
    }
    if let Some(name) = name {
        object.insert("name".to_owned(), Value::String(name.to_owned()));
    }
    object.insert("unit".to_owned(), Value::String(unit.as_str().to_owned()));
    let key = if unit == RegisterUnit::Fpu {
        "fvalue"
    } else {
        "value"
    };
    object.insert(key.to_owned(), value);
    Value::Object(object)
}

/// Build the `Register.LIST` PRACTICE expression for the next name.
pub fn register_list_expression(previous: &str) -> String {
    format!("Register.LIST(\"{previous}\")")
}

/// Extract a non-empty register name from a `Register.LIST` result.
pub fn next_register_name(value: &Value) -> Option<String> {
    value_text(value)
}

/// Encode a journal number into the register value bytes and the value echoed
/// back to the caller.
///
/// FPU registers accept any JSON number: R32 narrows to `f32` with the frozen
/// float range check, R64 stores `f64`. CPU/VPU registers accept integer JSON
/// numbers only (no integral floats, strings, or booleans) and store their
/// two's-complement little-endian form within the register width. Widths above
/// 64 bits are a register error because the Remote API's register object only
/// supports 32/64-bit writes through this tool.
pub fn encode_register_value(
    unit: RegisterUnit,
    width: RegisterWidth,
    value: &Value,
) -> Result<(Vec<u8>, Value)> {
    if width.byte_len() > 8 {
        return Err(Error::Register(format!(
            "register is {} bits wide; only 32-bit and 64-bit registers can be written",
            width.byte_len() * 8
        )));
    }

    match unit {
        RegisterUnit::Fpu => {
            let number = json_float(value)?;
            if width == RegisterWidth::R32 {
                check_f32_range(number)?;
                let narrowed = number as f32;
                let bytes = narrowed.to_le_bytes().to_vec();
                Ok((bytes, float_value(f64::from(narrowed))))
            } else {
                let bytes = number.to_le_bytes().to_vec();
                Ok((bytes, float_value(number)))
            }
        }
        RegisterUnit::Cpu | RegisterUnit::Vpu | RegisterUnit::Spr => {
            let number = json_integer(value)
                .ok_or_else(|| Error::InvalidArgument("expected an integer".to_owned()))?;
            check_integer_width_range(number, width).map_err(|message| {
                Error::InvalidArgument(format!(
                    "value {number} out of range for a {}-bit register ({message})",
                    width.byte_len() * 8
                ))
            })?;
            let raw = (number as u64).to_le_bytes();
            let bytes = raw[..width.byte_len()].to_vec();
            let echoed = decode_register_value(unit, width, &bytes);
            Ok((bytes, echoed))
        }
    }
}

/// Whether `number` fits the two's-complement range of `width` bits.
///
/// The range is `-2^(b-1) ..= 2^b-1`, the same low-`b`-bit window the
/// previous wrapping cast accepted — only the out-of-width values that used
/// to wrap silently are now rejected (negative values keep their documented
/// two's-complement encoding).
fn check_integer_width_range(
    number: i128,
    width: RegisterWidth,
) -> std::result::Result<(), String> {
    let bits = (width.byte_len() * 8) as i128;
    let minimum = -(1i128 << (bits - 1));
    let maximum = (1i128 << bits) - 1;
    if number < minimum || number > maximum {
        return Err(format!("{minimum}..={maximum}"));
    }
    Ok(())
}

/// The frozen `write_register` SPR fallback note, with one variant per core
/// argument (mirroring [`spr_note`]).
pub fn spr_write_note(expression: &str, core: Option<i16>) -> String {
    let core_tail = match core {
        None => {
            "The SPR write follows PowerView's current core focus; pass `core` to write \
                 a specific core."
        }
        Some(_) => {
            "The SPR write follows PowerView's core focus, so the explicit `core` is \
                    honored by temporarily switching the focus and restoring it afterwards."
        }
    };
    format!(
        "AArch64 system registers are not in the T32 register window (CPU/FPU/VPU only); \
         written via the SPR access class: {expression} (SPR address = MRS encoding \
         op0<<16|op1<<12|CRn<<8|CRm<<4|op2). {core_tail}"
    )
}

/// Render a float as a JSON number, or `null` when JSON cannot carry it.
fn float_value(value: f64) -> Value {
    Number::from_f64(value).map_or(Value::Null, Value::Number)
}
