// SPDX-License-Identifier: Apache-2.0

//! Breakpoint management tools.
//!
//! `set_breakpoint` creates a typed breakpoint through the Remote API object
//! interface and enriches the result with a best-effort symbol/source
//! location. `list_breakpoints` renders every listed breakpoint and resolves
//! each address independently. `delete_breakpoint` first checks that a
//! breakpoint exists, deletes it, and then verifies that it disappeared;
//! listing failures never block the deletion itself.
//!
//! `set_breakpoint_at_symbol` accepts an address literal directly or resolves
//! a symbol name through `sYmbol` lookup. Address matching in the delete and
//! list paths compares only the numeric value, so an access-class difference
//! (`D:0x1000` vs `0x1000`) does not matter.

use serde_json::{Map, Value};

use crate::error::Error;
use crate::model::{Address, Breakpoint, BreakpointImpl, BreakpointKind};
use crate::tools::args::Args;
use crate::tools::execution::symbol_location;
use crate::tools::symbol::{symbol_not_found, symbol_without_address};
use crate::tools::{ToolContext, ToolDef, ToolFuture, ToolOutput};

/// Frozen note for a `set_breakpoint_at_symbol` address literal.
pub const ADDRESS_LITERAL_NOTE: &str =
    "The 'symbol' argument is an address literal; it was used directly as the breakpoint address.";

/// Compare two addresses by their numeric value.
///
/// The access class, machine, and space prefixes are deliberately ignored so
/// that `D:0x1000` matches `0x1000`; this is the rule used by
/// `delete_breakpoint` and the post-delete verification.
pub fn address_matches(left: &Address, right: &Address) -> bool {
    left.value == right.value
}

/// Parse `symbol` as an address literal, if it is one.
pub fn literal_address(symbol: &str) -> Option<Address> {
    Address::parse(symbol).ok()
}

/// Frozen `delete_breakpoint` error when no breakpoint exists.
pub fn no_breakpoint_message(address_text: &str) -> String {
    format!(
        "No breakpoint exists at {address_text}; nothing to delete (T32 would report a fake \
         success here). Use list_breakpoints to see the real breakpoints."
    )
}

/// Frozen `delete_breakpoint` error when the breakpoint is still listed.
pub fn still_listed_message(address_text: &str) -> String {
    format!(
        "TRACE32 reported success but the breakpoint at {address_text} is still listed; \
         deletion did not take effect."
    )
}

/// Build a breakpoint result object with the frozen display text.
fn set_breakpoint_result(
    address_text: &str,
    breakpoint: &Breakpoint,
    type_text: &str,
    impl_text: &str,
) -> Value {
    let mut output = Map::new();
    output.insert("address".to_owned(), Value::String(address_text.to_owned()));
    output.insert("breakpoint".to_owned(), Value::String(breakpoint.display()));
    output.insert("function".to_owned(), Value::Null);
    output.insert("impl".to_owned(), Value::String(impl_text.to_owned()));
    output.insert("source_file".to_owned(), Value::Null);
    output.insert("source_line".to_owned(), Value::Null);
    output.insert("type".to_owned(), Value::String(type_text.to_owned()));
    Value::Object(output)
}

/// Create a typed breakpoint at an address.
pub fn set_breakpoint(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let address_text = args.required_s("set_breakpoint", "address")?;
        let address = Address::parse(&address_text)?;

        let type_text = args.s("type").unwrap_or_else(|| "PROGRAM".to_owned());
        let kind = BreakpointKind::parse(&type_text)?;
        let impl_text = args.s("impl").unwrap_or_else(|| "AUTO".to_owned());
        let imp = BreakpointImpl::parse(&impl_text)?;

        // The symbol lookups use the parsed address value (`D:0x{value:x}`),
        // not the raw input text: an input that already carries an access
        // class (e.g. `D:0x5f180`) must not produce the invalid expression
        // `sYmbol.FUNCTION(D:D:0x5f180)`.
        let address_value = address.value;
        let breakpoint = Breakpoint {
            address,
            kind,
            imp,
            size: args.u64("size"),
            action: 0,
            enabled: args.b("enabled").unwrap_or(true),
            core: resolve_set_breakpoint_core(args.i64("core"))?,
        };
        client.set_breakpoint(&breakpoint).await?;

        let location = symbol_location(client, &format!("D:0x{address_value:x}")).await;
        let mut output = set_breakpoint_result(&address_text, &breakpoint, &type_text, &impl_text);
        if let Value::Object(map) = &mut output {
            location.insert_into(map);
        }
        Ok(ToolOutput::Json(output))
    })
}

/// Resolve the `set_breakpoint` `core` argument for the `CO` tag.
///
/// Negative values mean "no explicit core" (never sent), mirroring the
/// register tools' convention; values above `u32::MAX` are an argument error
/// rather than a silent `as` truncation.
fn resolve_set_breakpoint_core(value: Option<i64>) -> Result<Option<u32>, Error> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value < 0 {
        return Ok(None);
    }
    u32::try_from(value).map(Some).map_err(|_| {
        Error::InvalidArgument("set_breakpoint requires 'core' between 0 and 4294967295".to_owned())
    })
}

/// List every breakpoint with its resolved symbol/source location.
///
/// The value helper is shared with `snapshot`; a listing failure propagates so
/// the composite tool can degrade the field to `null`.
pub(crate) async fn list_breakpoints_value(
    client: &mut crate::rcl::RclClient,
) -> crate::error::Result<Value> {
    let breakpoints = client.list_breakpoints().await?;
    let mut items = Vec::with_capacity(breakpoints.len());
    for breakpoint in &breakpoints {
        let address = format!("D:0x{:x}", breakpoint.address.value);
        let location = symbol_location(client, &address).await;
        let mut item = Map::new();
        item.insert("breakpoint".to_owned(), Value::String(breakpoint.display()));
        location.insert_into(&mut item);
        items.push(Value::Object(item));
    }
    Ok(Value::Array(items))
}

/// List every breakpoint with its resolved symbol/source location.
pub fn list_breakpoints(context: ToolContext, _arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        Ok(ToolOutput::Json(list_breakpoints_value(client).await?))
    })
}

/// Delete the breakpoint at an address and verify that it disappeared.
pub fn delete_breakpoint(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let address_text = args.required_s("delete_breakpoint", "address")?;
        let address = Address::parse(&address_text)?;

        // A failed pre-list degrades to an unverified delete rather than
        // blocking the operation.
        let before = client.list_breakpoints().await.ok();

        // The delete object must carry the breakpoint's own kind: TRACE32
        // matches the deletion against the type that was created, and a
        // PROGRAM-typed delete object leaves data breakpoints (READ/WRITE/RW)
        // in place. A PROGRAM and a READ breakpoint can coexist at the same
        // address, so delete every kind present, not just the first. When
        // the pre-list failed (degraded delete), delete every kind: a delete
        // object for a kind that does not exist is TRACE32's harmless "fake
        // success", but skipping the data kinds could leave a real data
        // breakpoint in place while reporting success.
        let kinds: Vec<BreakpointKind> = match &before {
            Some(list) => {
                let mut kinds = Vec::new();
                for breakpoint in list {
                    if address_matches(&breakpoint.address, &address)
                        && !kinds.contains(&breakpoint.kind)
                    {
                        kinds.push(breakpoint.kind);
                    }
                }
                if kinds.is_empty() {
                    return Err(Error::Breakpoint(no_breakpoint_message(&address_text)));
                }
                kinds
            }
            None => vec![
                BreakpointKind::Program,
                BreakpointKind::Read,
                BreakpointKind::Write,
                BreakpointKind::ReadWrite,
            ],
        };
        for kind in &kinds {
            client.delete_breakpoint(&address, *kind).await?;
        }

        // Only a breakpoint of a kind this call targeted that is still listed
        // counts as a failed delete; a different kind appearing concurrently
        // is not this call's failure.
        if before.is_some()
            && let Ok(after) = client.list_breakpoints().await
            && after.iter().any(|breakpoint| {
                address_matches(&breakpoint.address, &address) && kinds.contains(&breakpoint.kind)
            })
        {
            return Err(Error::Breakpoint(still_listed_message(&address_text)));
        }

        Ok(ToolOutput::Text(format!(
            "Breakpoint at {address_text} deleted."
        )))
    })
}

/// Set a breakpoint at a symbol name or address literal.
pub fn set_breakpoint_at_symbol(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let symbol = args.required_s("set_breakpoint_at_symbol", "symbol")?;
        let type_text = args.s("type").unwrap_or_else(|| "PROGRAM".to_owned());
        let kind = BreakpointKind::parse(&type_text)?;
        let impl_text = args.s("impl").unwrap_or_else(|| "AUTO".to_owned());
        let imp = BreakpointImpl::parse(&impl_text)?;

        let (address, literal) = match literal_address(&symbol) {
            Some(address) => (address, true),
            None => {
                let found = client.symbol_by_name(&symbol).await?;
                let resolved = found.ok_or_else(|| symbol_not_found(&symbol))?;
                let address = resolved
                    .address
                    .ok_or_else(|| symbol_without_address(&symbol))?;
                (address, false)
            }
        };

        // The requested type/impl (defaulting to PROGRAM/AUTO) drive both the
        // object sent to TRACE32 and the frozen display text. The breakpoint
        // is always enabled and has no size or core selection.
        let breakpoint = Breakpoint {
            address,
            kind,
            imp,
            size: None,
            action: 0,
            enabled: true,
            core: None,
        };
        client.set_breakpoint(&breakpoint).await?;

        let mut output = Map::new();
        output.insert(
            "address".to_owned(),
            Value::String(breakpoint.address.display()),
        );
        output.insert("breakpoint".to_owned(), Value::String(breakpoint.display()));
        output.insert("enabled".to_owned(), Value::Bool(true));
        output.insert("impl".to_owned(), Value::String(impl_text));
        output.insert("symbol".to_owned(), Value::String(symbol));
        output.insert("type".to_owned(), Value::String(type_text));
        if literal {
            output.insert(
                "note".to_owned(),
                Value::String(ADDRESS_LITERAL_NOTE.to_owned()),
            );
        }
        Ok(ToolOutput::Json(Value::Object(output)))
    })
}

/// The breakpoint tools implemented by this module.
pub fn tools() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "set_breakpoint",
            handler: set_breakpoint,
        },
        ToolDef {
            name: "list_breakpoints",
            handler: list_breakpoints,
        },
        ToolDef {
            name: "delete_breakpoint",
            handler: delete_breakpoint,
        },
        ToolDef {
            name: "set_breakpoint_at_symbol",
            handler: set_breakpoint_at_symbol,
        },
    ]
}
