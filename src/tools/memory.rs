// SPDX-License-Identifier: Apache-2.0

//! Memory read/write tools.
//!
//! `read_memory` returns the raw bytes as lowercase hex plus an ASCII
//! rendering; `read_memory_typed` and `write_memory_typed` convert one scalar
//! through the frozen dtype/byteorder table in [`crate::util::typed`], and
//! `write_memory` decodes a hexadecimal byte string. Addresses echo the input
//! text; only the value fields are normalized.
//!
//! Typed reads request exactly the dtype width and right-pad a short response
//! with zeros before decoding, so a truncated target read still yields a
//! deterministic value.

use std::fmt::Write as _;

use serde_json::{Value, json};

use crate::error::{Error, Result};
use crate::model::Address;
use crate::tools::args::Args;
use crate::tools::{ToolContext, ToolDef, ToolFuture, ToolOutput};
use crate::util::{ascii_repr, decode_typed, dtype_width, encode_typed, hex_decode};

/// Frozen error text when `read_memory` has no usable `length`.
const READ_MEMORY_LENGTH: &str = "read_memory requires integer 'length'";

/// Render raw bytes as contiguous lowercase hexadecimal.
fn hex_bytes(data: &[u8]) -> String {
    let mut text = String::with_capacity(data.len() * 2);
    for byte in data {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// Build the `read_memory` result object.
///
/// `address` is the caller's original text; `length` is the number of bytes
/// actually read, which may be smaller than the requested count.
pub fn memory_result(address: &str, data: &[u8]) -> Value {
    json!({
        "address": address,
        "ascii": ascii_repr(data),
        "hex": hex_bytes(data),
        "length": data.len(),
    })
}

/// Decode a typed value after right-padding a short read with zeros.
///
/// The dtype width comes from [`dtype_width`]; bytes beyond the width are
/// ignored. An unknown dtype or byte order produces the frozen argument error.
pub fn decode_padded(dtype: &str, data: &[u8], order: &str) -> Result<Value> {
    let width = dtype_width(dtype)?;
    let mut bytes = data.to_vec();
    bytes.resize(width, 0);
    decode_typed(dtype, &bytes, order)
}

/// Validate a byte-order spelling before any target access.
fn validate_byteorder(order: &str) -> Result<()> {
    match order {
        "little" | "big" => Ok(()),
        other => Err(Error::InvalidArgument(format!(
            "invalid byteorder '{other}' (expected 'little' or 'big')"
        ))),
    }
}

/// Read raw memory and return hex, ASCII, and the actual byte count.
pub fn read_memory(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let address_text = args.required_s("read_memory", "address")?;
        let address = Address::parse(&address_text)?;
        let length = args
            .u64("length")
            .ok_or_else(|| Error::InvalidArgument(READ_MEMORY_LENGTH.to_owned()))?;
        let length = u32::try_from(length)
            .map_err(|_| Error::InvalidArgument("count too large".to_owned()))?;

        let data = client.read_memory(&address, length).await?;
        Ok(ToolOutput::Json(memory_result(&address_text, &data)))
    })
}

/// Read one scalar of the requested dtype and byte order.
pub fn read_memory_typed(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let address_text = args.required_s("read_memory_typed", "address")?;
        let address = Address::parse(&address_text)?;
        let dtype = args.required_s("read_memory_typed", "type")?;
        let width = dtype_width(&dtype)?;
        let order = args.s("byteorder").unwrap_or_else(|| "little".to_owned());
        validate_byteorder(&order)?;

        let data = client.read_memory(&address, width as u32).await?;
        let value = decode_padded(&dtype, &data, &order)?;
        Ok(ToolOutput::Json(json!({
            "address": address_text,
            "type": dtype,
            "value": value,
        })))
    })
}

/// Encode one scalar and write it at the requested address.
pub fn write_memory_typed(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let address_text = args.required_s("write_memory_typed", "address")?;
        let address = Address::parse(&address_text)?;
        let dtype = args.required_s("write_memory_typed", "type")?;
        let value = args.value("value").cloned().ok_or_else(|| {
            Error::InvalidArgument("write_memory_typed requires 'value'".to_owned())
        })?;
        let order = args.s("byteorder").unwrap_or_else(|| "little".to_owned());

        let bytes = encode_typed(&dtype, &value, &order)?;
        client.write_memory(&address, &bytes).await?;
        Ok(ToolOutput::Json(json!({
            "address": address_text,
            "status": "written",
            "type": dtype,
            "value": value,
        })))
    })
}

/// Write a hexadecimal byte string to target memory.
pub fn write_memory(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let address_text = args.required_s("write_memory", "address")?;
        let address = Address::parse(&address_text)?;
        let data_text = args.required_s("write_memory", "data")?;
        let data = hex_decode(&data_text)?;

        client.write_memory(&address, &data).await?;
        Ok(ToolOutput::Json(json!({
            "address": address_text,
            "data_written": data_text,
            "length": data.len(),
        })))
    })
}

/// The memory tools implemented by this module.
pub fn tools() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "read_memory",
            handler: read_memory,
        },
        ToolDef {
            name: "read_memory_typed",
            handler: read_memory_typed,
        },
        ToolDef {
            name: "write_memory_typed",
            handler: write_memory_typed,
        },
        ToolDef {
            name: "write_memory",
            handler: write_memory,
        },
    ]
}
