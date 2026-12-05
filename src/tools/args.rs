// SPDX-License-Identifier: Apache-2.0

//! Argument accessors shared by every tool handler.
//!
//! The server deliberately does not validate arguments against the JSON
//! schema; each handler reads the values it needs through these helpers,
//! whose coercion rules are frozen by `docs/tool-spec.md` §参数校验约定:
//!
//! * string accessors accept strings verbatim, numbers as their canonical
//!   decimal text, and booleans as `"true"`/`"false"`; `null`, objects and
//!   arrays count as absent;
//! * integer accessors accept integral JSON numbers and numeric strings
//!   through [`parse_int`](crate::util::parse_int), range-checked for the
//!   requested type; fractional numbers, booleans and other types are absent;
//! * floating-point accessors accept JSON numbers and trimmed strings parsed
//!   by Rust's `f64` (so `"NaN"`/`"inf"` are accepted and hex strings are
//!   not);
//! * boolean accessors accept only JSON `true`/`false`.
//!
//! A JSON value that is not an object is treated as an empty argument map.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::error::{Error, Result};
use crate::util::parse_int;

/// Typed, read-only view over one tool invocation's argument object.
#[derive(Debug, Clone, Default)]
pub struct Args {
    values: BTreeMap<String, Value>,
}

impl Args {
    /// Build a view over `value`; non-object values yield an empty map.
    pub fn new(value: Value) -> Self {
        match value {
            Value::Object(map) => Self {
                values: map.into_iter().collect(),
            },
            _ => Self::default(),
        }
    }

    /// Read a string argument with the frozen coercion rules.
    ///
    /// JSON strings are returned unchanged, numbers become their canonical
    /// decimal text (`5` → `"5"`, `5.0` → `"5.0"`), and booleans become
    /// `"true"`/`"false"`. Every other value counts as absent.
    pub fn s(&self, key: &str) -> Option<String> {
        match self.values.get(key)? {
            Value::String(text) => Some(text.clone()),
            Value::Number(number) => Some(number.to_string()),
            Value::Bool(flag) => Some(flag.to_string()),
            _ => None,
        }
    }

    /// Read a required string argument.
    ///
    /// The frozen failure message is
    /// `tool '<tool>' requires a string argument '<key>'`.
    pub fn required_s(&self, tool: &str, key: &str) -> Result<String> {
        self.s(key).ok_or_else(|| {
            Error::InvalidArgument(format!("tool '{tool}' requires a string argument '{key}'"))
        })
    }

    /// Read a signed 64-bit integer argument.
    ///
    /// Integral JSON numbers and numeric strings are accepted; fractional
    /// numbers, booleans, and values outside the `i64` range are absent.
    pub fn i64(&self, key: &str) -> Option<i64> {
        match self.values.get(key)? {
            Value::Number(number) => number.as_i64(),
            Value::String(text) => parse_int(text)
                .ok()
                .and_then(|number| i64::try_from(number).ok()),
            _ => None,
        }
    }

    /// Read an unsigned 64-bit integer argument.
    ///
    /// Integral JSON numbers and numeric strings are accepted; negative,
    /// fractional, and out-of-range values are absent.
    pub fn u64(&self, key: &str) -> Option<u64> {
        match self.values.get(key)? {
            Value::Number(number) => number.as_u64(),
            Value::String(text) => parse_int(text)
                .ok()
                .and_then(|number| u64::try_from(number).ok()),
            _ => None,
        }
    }

    /// Read a floating-point argument.
    ///
    /// JSON numbers are accepted as-is; strings are trimmed and parsed by
    /// Rust's `f64` (which accepts `"NaN"` and `"inf"` but rejects hex text).
    pub fn f64(&self, key: &str) -> Option<f64> {
        match self.values.get(key)? {
            Value::Number(number) => number.as_f64(),
            Value::String(text) => text.trim().parse::<f64>().ok(),
            _ => None,
        }
    }

    /// Read a boolean argument; only JSON booleans are accepted.
    pub fn b(&self, key: &str) -> Option<bool> {
        match self.values.get(key)? {
            Value::Bool(flag) => Some(*flag),
            _ => None,
        }
    }

    /// Read the raw JSON value; an absent key or `null` is `None`.
    pub fn value(&self, key: &str) -> Option<&Value> {
        match self.values.get(key)? {
            Value::Null => None,
            value => Some(value),
        }
    }
}
