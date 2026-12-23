// SPDX-License-Identifier: Apache-2.0

//! Register read/write tools.
//!
//! The Remote API register object carries no unit, so `read_register`
//! classifies a register with the official PRACTICE probes in order:
//! `FPU(<name>)` success means FPU, otherwise `VPU(<name>)` success means VPU,
//! otherwise CPU. Probe failures are ignored.
//!
//! On AArch64 the register window only lists CPU/FPU/VPU registers. When the
//! object error says `register not found`, `read_register` retries the frozen
//! `FP` → `X29` alias and the known system registers through the SPR access
//! class (`d.l`/`d.q(spr:0x…)`); `CurrentEL` returns the frozen conclusion
//! instead, and every other unknown name keeps the original error.
//!
//! Values are decoded as unsigned little-endian integers for CPU/VPU/SPR and
//! as `f32`/`f64` for FPU (non-finite floats become JSON `null`); FPU widths
//! other than R32/R64 fall back to the integer view. `write_register` encodes
//! a JSON number back into 32 or 64 bits and rejects wider registers.

use std::collections::HashSet;

use serde_json::{Map, Number, Value};

use crate::error::{Error, Result};
use crate::model::{RegisterWidth, normalize_register_name, spr_entry};
use crate::rcl::RclClient;
use crate::tools::args::Args;
use crate::tools::execution::value_text;
use crate::tools::{ToolContext, ToolDef, ToolFuture, ToolOutput};

/// Upper bound on the number of names enumerated from `Register.LIST`.
pub const REGISTER_LIST_LIMIT: usize = 4096;

/// Frozen conclusion for the unreadable `CurrentEL` register.
pub const CURRENT_EL_MESSAGE: &str = "CurrentEL is not exposed by this TRACE32/per through either the register window or the \
     SPR access class (architecture MRS encoding S3_0_C4_C2_2 = 0x30422). Read ESR_EL1 / \
     FAR_EL1 / ELR_EL1 / SPSR_EL1, or the CPSR.M field, to determine the exception level.";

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

/// Convert the tool's `core` argument into the `CO` tag value.
///
/// Negative values mean "no explicit core" and are not sent; the argument is
/// still echoed by the tool result.
pub fn send_core(core: Option<i16>) -> Option<u16> {
    core.filter(|value| *value >= 0).map(|value| value as u16)
}

/// Resolve the tool's `core` argument for the wire.
///
/// `None` and negative values mean "no explicit core" (nothing is sent, and
/// the frozen convention echoes the raw argument instead). Values in
/// `0..=i16::MAX` are sent as the `CO` tag; anything above `i16::MAX` is an
/// argument error rather than a silent `as` truncation.
pub fn resolve_core(value: Option<i64>) -> Result<Option<i16>> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value < 0 {
        return Ok(None);
    }
    i16::try_from(value).map(Some).map_err(|_| {
        Error::InvalidArgument("register tools require 'core' between 0 and 32767".to_owned())
    })
}

/// Choose the `core` value echoed by a register result.
///
/// An explicit argument wins; otherwise the core decoded from the register
/// object is used.
pub fn core_echo(argument: Option<i64>, object: Option<u16>) -> Option<i64> {
    argument.or_else(|| object.map(i64::from))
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

/// Whether a probe error reflects a transport or target-state condition
/// rather than a definitive answer from the target.
///
/// Probe outcomes are cached for the session, so a timeout, dropped
/// connection, target-running/down rejection, or unknown API status must
/// never be recorded as "this register is CPU": a later call after the
/// transient condition clears would otherwise stay misclassified until the
/// connection is redialed.
fn is_transient_probe_error(error: &Error) -> bool {
    if matches!(
        error,
        Error::Connection(_)
            | Error::Timeout(_)
            | Error::Desync
            | Error::NotConnected
            | Error::Api { .. }
    ) {
        return true;
    }
    let text = error.to_string().to_lowercase();
    [
        "target running",
        "t32_err_std_running",
        "not running",
        "t32_err_std_notrunning",
        "timeout",
        "t32_err_std_failed",
        "failed (113)",
        "t32_err_std_fatal",
        "fatal (255)",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

/// Probe the official PRACTICE functions to classify a register.
///
/// `FPU(<name>)` is tried first, then `VPU(<name>)`; every probe error is
/// ignored and a name for which both fail is a CPU register. Only definitive
/// outcomes are remembered in the session probe cache; transient failures
/// are retried on the next call.
async fn probe_unit(client: &mut RclClient, name: &str) -> RegisterUnit {
    // The name is interpolated into a `FPU(name)` / `VPU(name)` expression,
    // and the register tools are Read-class: only plain identifiers are
    // probed, so a hostile name can never turn the probe into arbitrary
    // PRACTICE evaluation. A name that is not an identifier gets the CPU
    // classification both probes failing would give.
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return unit_from_probes(false, false);
    }
    // The classification is session-stable: a cached probe keeps repeated
    // read_all_registers/snapshot calls from spending two evaluates per
    // register again (the cache lives in the client, so a redial starts
    // fresh).
    if let Some((fpu_ok, vpu_ok)) = client.unit_probe(name) {
        return unit_from_probes(fpu_ok, vpu_ok);
    }
    let mut definitive = true;
    let fpu_ok = match client.evaluate(&format!("FPU({name})")).await {
        Ok(_) => true,
        Err(error) => {
            definitive &= !is_transient_probe_error(&error);
            false
        }
    };
    let vpu_ok = if fpu_ok {
        false
    } else {
        match client.evaluate(&format!("VPU({name})")).await {
            Ok(_) => true,
            Err(error) => {
                definitive &= !is_transient_probe_error(&error);
                false
            }
        }
    };
    if definitive {
        client.remember_unit_probe(name, (fpu_ok, vpu_ok));
    }
    unit_from_probes(fpu_ok, vpu_ok)
}

/// Whether a failed register read should trigger the AArch64 fallbacks.
///
/// T32 answers an unknown register name with register-family status 92
/// ("function-specific error FN3"), which [`Error::from_status`] maps to
/// [`Error::RegisterNotFound`]; older paths and mock peers spell it out as
/// "register not found". Both forms must trigger the fallback — live
/// verification showed the FN3 form is what real R.2023.02 targets send.
fn is_register_not_found(error: &Error) -> bool {
    matches!(error, Error::RegisterNotFound(_))
        || error
            .to_string()
            .to_lowercase()
            .contains("register not found")
}

/// Whether the target is an AArch64 (A64) core.
///
/// The SPR access class and the `FP` alias only exist on AArch64, so the
/// fallbacks are gated on an ISA probe: a register-object read of `X29`.
/// `X`-named registers only exist on AArch64, and the read uses the very
/// API the fallback retries, so a success is authoritative. The previous
/// probe — evaluating `Register(CurrentEL)` — is rejected by real R.2023.02
/// Cortex-A53 targets ("unknown register name: CURRENTEL"), which made the
/// fallbacks unreachable on live hardware (live-verified bug). A failed
/// probe (target down, running, or a non-AArch64 register-not-found) keeps
/// the original error instead of sending AArch64-only expressions to the
/// wrong target.
pub(crate) async fn target_is_aarch64(client: &mut RclClient) -> bool {
    // The ISA does not change during a session; remembering the probe
    // keeps a later fallback (or another failed register in the same
    // enumeration) from re-reading X29. A transient failure (target down or
    // running, timeout, dropped connection) is not an ISA answer and must
    // not be cached as false, or fallbacks would stay disabled for the rest
    // of the session after the target recovers.
    if let Some(cached) = client.aarch64_probe() {
        return cached;
    }
    match client.read_register_on("X29", None).await {
        Ok(_) => {
            client.remember_aarch64(true);
            true
        }
        Err(error) => {
            if !is_transient_probe_error(&error) {
                client.remember_aarch64(false);
            }
            false
        }
    }
}

/// Decode the core focus reported by `CORE()`.
///
/// The wire result is a decimal with one trailing dot; the practice decoder
/// turns `0.` into the number `0`, but a server handing back the raw text
/// still decodes. Cores are non-negative and at most `i16::MAX`; anything
/// else (other JSON types, non-numeric text) is not a usable focus and
/// returns `None` rather than silently becoming core 0.
pub fn focus_from_value(value: &Value) -> Option<i16> {
    match value {
        Value::Number(_) => value
            .as_i64()
            .and_then(|focus| i16::try_from(focus).ok())
            .filter(|focus| *focus >= 0),
        Value::String(text) => text
            .trim()
            .trim_end_matches('.')
            .parse::<i16>()
            .ok()
            .filter(|focus| *focus >= 0),
        _ => None,
    }
}

/// Query PowerView's current core focus with `CORE()`.
///
/// Live-verified on R.2023.02 (A53 SMP): `CORE()` evaluates to the focus
/// core as a decimal with one trailing dot (`0.`). A focus that cannot be
/// queried or decoded makes a cross-core SPR access fail loudly instead of
/// silently reading the focus core while labeling it with the requested
/// core.
async fn current_core_focus(client: &mut RclClient) -> Result<i16> {
    let value = client.evaluate("CORE()").await.map_err(|error| {
        Error::Register(format!(
            "cross-core SPR access could not query the current core focus (CORE()): {error}"
        ))
    })?;
    focus_from_value(&value).ok_or_else(|| {
        Error::Register(format!(
            "cross-core SPR access could not decode the core focus reported by CORE(): {value}"
        ))
    })
}

/// Switch PowerView's core focus to `core` for an SPR access.
///
/// Live-verified on R.2023.02 A53 SMP (bug #9): SPR access-class expressions
/// (`d.l`/`d.q(spr:…)`) always follow the debugger's *current* core focus —
/// the register object's `CO` tag has no effect on that path (unlike window
/// register reads, which honor `CO`). An explicit `core` therefore queries
/// the focus with `CORE()` and switches with `CORE <n>.`; the returned value
/// is the previous focus, which the caller must pass to
/// [`restore_core_focus`] after the access — including on its error paths.
/// `None` means no switch happened (no explicit core, or the focus already
/// matched) and nothing needs restoring.
async fn switch_core_focus(client: &mut RclClient, core: Option<i16>) -> Result<Option<i16>> {
    let Some(core) = core else {
        return Ok(None);
    };

    let focus = current_core_focus(client).await?;
    if focus == core {
        return Ok(None);
    }

    client
        .execute(&format!("CORE {core}."))
        .await
        .map_err(|error| {
            Error::Register(format!(
                "switching the core focus to core {core} for the SPR access failed: {error}"
            ))
        })?;
    Ok(Some(focus))
}

/// Return PowerView's core focus to `previous` after an SPR access.
///
/// A failed restore stays failed and is dropped, matching the `Frame.Down`
/// restore behavior in `backtrace`: the access result is more informative
/// than the restore failure, and later tools observe the switched focus
/// rather than a silently inconsistent session.
async fn restore_core_focus(client: &mut RclClient, previous: Option<i16>) {
    if let Some(focus) = previous {
        let _ = client.execute(&format!("CORE {focus}.")).await;
    }
}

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

/// Write one CPU/FPU/VPU register and return the resulting register object.
pub fn write_register(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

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

/// The SPR access-class write expression for `address`, little-endian
/// `value` bytes (`d.l` for four bytes, `d.q` for eight, mirroring the read
/// fallback's [`spr_read_expression`]).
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
fn json_float(value: &Value) -> Result<f64> {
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
fn json_integer(value: &Value) -> Option<i128> {
    let Value::Number(number) = value else {
        return None;
    };
    number
        .as_i64()
        .map(i128::from)
        .or_else(|| number.as_u64().map(i128::from))
}

/// The frozen `float` range check shared with the memory type encoder.
fn check_f32_range(value: f64) -> Result<()> {
    if value.is_finite() && (value > f64::from(f32::MAX) || value < f64::from(f32::MIN)) {
        return Err(Error::InvalidArgument(
            "value out of range for 'float' (±3.4028235e38)".to_owned(),
        ));
    }
    Ok(())
}

/// Render a float as a JSON number, or `null` when JSON cannot carry it.
fn float_value(value: f64) -> Value {
    Number::from_f64(value).map_or(Value::Null, Value::Number)
}

/// The register tools implemented by this module.
pub fn tools() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "read_register",
            handler: read_register,
        },
        ToolDef {
            name: "read_all_registers",
            handler: read_all_registers,
        },
        ToolDef {
            name: "write_register",
            handler: write_register,
        },
    ]
}
