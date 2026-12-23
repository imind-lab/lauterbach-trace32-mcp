// SPDX-License-Identifier: Apache-2.0

use serde_json::{Value, json};

use crate::error::Error;
use crate::rcl::RclClient;
use crate::tools::args::Args;
use crate::tools::{ToolContext, ToolFuture, ToolOutput};

/// Default `sYmbol.COUNT` filter.
const DEFAULT_SYMBOL_FILTER: &str = "*";

/// Whether `filter` is safe to splice into `sYmbol.COUNT("<filter>")`.
///
/// TRACE32 evaluates the quoted argument as an expression, so quotes and
/// expression operators would let a Read-class tool run arbitrary PRACTICE
/// under the readonly policy. The allowed set covers symbol wildcards and
/// scope paths (`main*`, `g_*`, `module\*`, `a?b`).
pub fn valid_symbol_filter(filter: &str) -> bool {
    filter.chars().all(|character| {
        character.is_ascii_alphanumeric()
            || matches!(
                character,
                '_' | '.' | ':' | '*' | '?' | '-' | '<' | '>' | '$' | '\\' | '/'
            )
    })
}

/// The frozen `ValueError` message for a rejected symbol filter.
pub fn invalid_symbol_filter(filter: &str) -> Error {
    Error::InvalidArgument(format!(
        "invalid symbol filter: {filter:?} (allowed: ASCII letters, digits, and \
         '_ . : * ? - < > $ \\ /' characters)"
    ))
}

/// Build the `sYmbol.COUNT` PRACTICE expression.
///
/// Live-observed 2026-12-16 (agent-feedback round, R.2023.02): the
/// wildcard argument must be double-quoted — the single-quoted form
/// counts nothing (`sYmbol.COUNT('*')` evaluates to 0 while
/// `sYmbol.COUNT("*")` returns the real symbol count).
/// `valid_symbol_filter` rejects quotes, so splicing into double quotes
/// stays injection-safe.
pub fn symbol_count_expression(filter: &str) -> String {
    format!("sYmbol.COUNT(\"{filter}\")")
}

/// The frozen `list_functions`/`list_global_variables` note.
pub fn symbol_count_note(filter: &str, kind: &str) -> String {
    format!(
        "TRACE32 PRACTICE provides no indexed symbol iteration, so `items` is always empty. \
         `count` = sYmbol.COUNT(\"{filter}\") counts ALL symbol types matching the filter \
         (functions, variables and labels alike), not the number of {kind}. Use \
         query_symbol_by_name to look up individual symbols."
    )
}

/// Build the `list_functions`/`list_global_variables` result.
pub fn symbol_count_result(filter: &str, count: u64, kind: &str) -> Value {
    json!({
        "count": count,
        "filter": filter,
        "items": [],
        "note": symbol_count_note(filter, kind),
    })
}

/// Decode a `sYmbol.COUNT` result; failed or non-integer values count as 0.
fn count_from_value(value: &Value) -> u64 {
    value
        .as_u64()
        .or_else(|| value.as_i64().and_then(|signed| u64::try_from(signed).ok()))
        .unwrap_or(0)
}

/// Count symbols matching a filter (shared by the two list tools).
async fn count_symbols(client: &mut RclClient, filter: &str) -> u64 {
    client
        .evaluate(&symbol_count_expression(filter))
        .await
        .ok()
        .map_or(0, |value| count_from_value(&value))
}

/// Count the symbols matching a wildcard filter.
pub fn list_functions(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let filter = args
            .s("filter")
            .unwrap_or_else(|| DEFAULT_SYMBOL_FILTER.to_owned());
        if !valid_symbol_filter(&filter) {
            return Err(invalid_symbol_filter(&filter));
        }
        let count = count_symbols(client, &filter).await;
        Ok(ToolOutput::Json(symbol_count_result(
            &filter,
            count,
            "functions",
        )))
    })
}

/// Count the global-variable symbols matching a wildcard filter.
pub fn list_global_variables(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let filter = args
            .s("filter")
            .unwrap_or_else(|| DEFAULT_SYMBOL_FILTER.to_owned());
        if !valid_symbol_filter(&filter) {
            return Err(invalid_symbol_filter(&filter));
        }
        let count = count_symbols(client, &filter).await;
        Ok(ToolOutput::Json(symbol_count_result(
            &filter,
            count,
            "global variables",
        )))
    })
}
