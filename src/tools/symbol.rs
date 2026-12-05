// SPDX-License-Identifier: Apache-2.0

//! Debug-symbol query tools.
//!
//! `query_symbol_by_name` treats a missing symbol as a `SymbolError` and a
//! resolved symbol as `{address, name, path, size}` with the address rendered
//! by the address model. `query_symbol_by_address` always succeeds when the
//! query does: an empty name only means the address is not a symbol start, so
//! the result keeps `name: ""`, nulls `path`/`size`, and adds the frozen
//! `client_note`.

use serde_json::{Map, Value, json};

use crate::error::Error;
use crate::model::{Address, Symbol};
use crate::tools::args::Args;
use crate::tools::{ToolContext, ToolDef, ToolFuture, ToolOutput};

/// Frozen explanation for an address that is not a symbol start.
pub const CLIENT_NOTE: &str = "An empty name means the address is not at a symbol's start address (TRACE32 only \
     names exact symbol starts), not that the lookup failed. Use get_context or \
     query_symbol_by_name to identify the containing function.";

/// Build the `query_symbol_by_name` error for a missing symbol.
pub fn symbol_not_found(symbol: &str) -> Error {
    Error::Symbol(format!(
        "cannot resolve symbol '{symbol}': symbol not found"
    ))
}

/// Build the `query_symbol_by_name` error for a symbol without an address.
pub fn symbol_without_address(symbol: &str) -> Error {
    Error::Symbol(format!("symbol '{symbol}' resolved without an address"))
}

/// Build the `query_symbol_by_name` result object.
///
/// The address uses the address model's display form (null when absent); an
/// empty returned name is reported as null. `path` and `size` are null when
/// absent.
pub fn symbol_by_name_result(symbol: &Symbol) -> Value {
    let address = symbol
        .address
        .as_ref()
        .map_or(Value::Null, |address| Value::String(address.display()));
    let name = if symbol.name.is_empty() {
        Value::Null
    } else {
        Value::String(symbol.name.clone())
    };
    let path = symbol
        .path
        .as_ref()
        .map_or(Value::Null, |path| Value::String(path.clone()));

    json!({
        "address": address,
        "name": name,
        "path": path,
        "size": symbol.size,
    })
}

/// Build the `query_symbol_by_address` result object.
///
/// `address_text` is echoed verbatim. `name` is the returned name or an empty
/// string; `path` and `size` are always null for this query. The frozen
/// `client_note` is added when the name is empty, null, or whitespace-only.
pub fn symbol_by_address_result(address_text: &str, name: &str) -> Value {
    let mut output = Map::new();
    output.insert("address".to_owned(), Value::String(address_text.to_owned()));
    output.insert("name".to_owned(), Value::String(name.to_owned()));
    output.insert("path".to_owned(), Value::Null);
    output.insert("size".to_owned(), Value::Null);
    if name.trim().is_empty() {
        output.insert(
            "client_note".to_owned(),
            Value::String(CLIENT_NOTE.to_owned()),
        );
    }
    Value::Object(output)
}

/// Query a debug symbol by name.
pub fn query_symbol_by_name(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let name = args.required_s("query_symbol_by_name", "name")?;
        let symbol = client.symbol_by_name(&name).await?;
        match symbol {
            Some(symbol) => Ok(ToolOutput::Json(symbol_by_name_result(&symbol))),
            None => Err(symbol_not_found(&name)),
        }
    })
}

/// Query the debug symbol at an address.
pub fn query_symbol_by_address(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let address_text = args.required_s("query_symbol_by_address", "address")?;
        let address = Address::parse(&address_text)?;
        let symbol = client.symbol_by_address(&address).await?;
        let name = symbol.map(|symbol| symbol.name).unwrap_or_default();
        Ok(ToolOutput::Json(symbol_by_address_result(
            &address_text,
            &name,
        )))
    })
}

/// The symbol tools implemented by this module.
pub fn tools() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "query_symbol_by_name",
            handler: query_symbol_by_name,
        },
        ToolDef {
            name: "query_symbol_by_address",
            handler: query_symbol_by_address,
        },
    ]
}
