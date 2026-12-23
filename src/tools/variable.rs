// SPDX-License-Identifier: Apache-2.0

//! Source-level variable tools.
//!
//! `read_variable` returns `Var.VALUE(<name>)` decoded by the shared PRACTICE
//! result table. `write_variable` normalizes the incoming JSON value before
//! building the `Var.Assign <name>=<value>` text: strings go through
//! [`parse_int`](crate::util::parse_int) as `i64`, then `u64`, then a finite
//! `f64`; integer literals wider than 64 bits stay verbatim (an f64 detour
//! would silently rewrite their digits), strings that match none of those
//! forms remain strings, and other JSON values are passed through unchanged.
//! JSON numbers are serialized canonically and kept strings are sent raw.

use serde_json::{Value, json};

use crate::error::Error;
use crate::tools::args::Args;
use crate::tools::{ToolContext, ToolDef, ToolFuture, ToolOutput};
use crate::util::parse_int;

/// Whether `name` is safe to splice into `Var.VALUE(<name>)` /
/// `Var.Assign <name>=...`.
///
/// TRACE32's expression channel accepts function calls, so an unvalidated
/// name would let a Read-class tool execute target code under the readonly
/// policy. The allowed set covers identifier, member, scope and array-index
/// forms (`main\counter`, `s.field`, `arr[3]`, `ns::var`) while excluding
/// parentheses, quotes, operators and whitespace.
pub fn valid_variable_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().all(|character| {
            character.is_ascii_alphanumeric()
                || matches!(character, '_' | '.' | ':' | '\\' | '[' | ']')
        })
}

/// The frozen `ValueError` message for a rejected variable name.
pub fn invalid_variable_name(name: &str) -> Error {
    Error::InvalidArgument(format!(
        "invalid variable name: {name:?} (allowed: ASCII letters, digits, and '_ . : \\ [ ]' characters)"
    ))
}

/// Build the `{name, value}` result shared by the read and write tools.
pub fn variable_result(name: &str, value: Value) -> Value {
    json!({
        "name": name,
        "value": value,
    })
}

/// Normalize one `write_variable` value.
///
/// Strings are parsed in order as `i64`, `u64`, then a finite `f64`; an
/// integer literal that fits neither the `i64` nor the `u64` range is kept
/// verbatim instead of taking a lossy `f64` detour, and a string that matches
/// none of those is kept verbatim. Every non-string JSON value is returned
/// unchanged.
pub fn normalize_write_value(value: &Value) -> Value {
    let Value::String(text) = value else {
        return value.clone();
    };

    if let Ok(number) = parse_int(text) {
        if let Ok(signed) = i64::try_from(number) {
            return Value::from(signed);
        }
        if let Ok(unsigned) = u64::try_from(number) {
            return Value::from(unsigned);
        }
        // Wider than 64 bits: an f64 detour would silently rewrite the
        // digits (18446744073709551617 -> 1.8446744073709552e19), so the
        // literal is sent verbatim for TRACE32's own arithmetic to read.
        return value.clone();
    }

    match text.trim().parse::<f64>() {
        Ok(float) if float.is_finite() => Value::from(float),
        _ => value.clone(),
    }
}

/// Render a normalized value as the right-hand side of `Var.Assign`.
///
/// Kept strings are sent raw; every other JSON value uses its canonical JSON
/// text (`42` → `"42"`, `1.5` → `"1.5"`, `true` → `"true"`).
pub fn assignment_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Read one scalar program variable.
pub fn read_variable(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let name = args.required_s("read_variable", "name")?;
        if !valid_variable_name(&name) {
            return Err(invalid_variable_name(&name));
        }
        let value = client.read_variable(&name).await?;
        Ok(ToolOutput::Json(variable_result(&name, value)))
    })
}

/// Write one scalar program variable.
pub fn write_variable(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let name = args.required_s("write_variable", "name")?;
        if !valid_variable_name(&name) {
            return Err(invalid_variable_name(&name));
        }
        let value = args
            .value("value")
            .cloned()
            .ok_or_else(|| Error::InvalidArgument("write_variable requires 'value'".to_owned()))?;

        let normalized = normalize_write_value(&value);
        if normalized
            .as_str()
            .is_some_and(|text| text.chars().any(char::is_control))
        {
            return Err(Error::InvalidArgument(
                "write_variable string value must not contain control characters".to_owned(),
            ));
        }
        client
            .write_variable(&name, &assignment_text(&normalized))
            .await?;
        Ok(ToolOutput::Json(variable_result(&name, normalized)))
    })
}

/// The variable tools implemented by this module.
pub fn tools() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "read_variable",
            handler: read_variable,
        },
        ToolDef {
            name: "write_variable",
            handler: write_variable,
        },
    ]
}
