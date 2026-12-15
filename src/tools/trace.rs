// SPDX-License-Identifier: Apache-2.0

//! Trace analysis tools: `get_trace_state` and `read_trace`.
//!
//! `get_trace_state` reports the buffer state of a trace type (switched off,
//! armed, triggered, recording ended) together with its capacity and the
//! stored record range. `read_trace` fetches records as raw bytes through
//! [`RclClient::trace_read`] and decodes them with
//! [`decode_trace_records`]; only the bit groups selected by the `mask` are
//! present in each record, and a nonzero record `status` is kept, not
//! dropped.

use serde_json::{Value, json};

use crate::error::Error;
use crate::model::tracerecord::{CycleType, TraceRecord, decode_trace_records, trace_state_name};
use crate::tools::args::Args;
use crate::tools::{ToolContext, ToolDef, ToolFuture, ToolOutput};

/// The mask selects record field bits 0..=31; the decoder consumes only
/// those, so wider masks would silently drop chunks.
const TRACE_FIELD_MASK_MAX: u64 = 0xFFFF_FFFF;

/// Render one decoded trace record as JSON.
///
/// `status` is always present; every other field appears only when its bit
/// group was selected by the mask. Addresses render as 16-digit lowercase
/// hex strings so consecutive records line up for the reader.
pub fn record_to_json(record: &TraceRecord) -> Value {
    let mut result = serde_json::Map::new();
    result.insert("status".to_owned(), json!(record.status));
    if let Some(external_data) = record.external_data {
        result.insert("external_data".to_owned(), json!(external_data));
    }
    if let Some(timestamp) = record.timestamp {
        result.insert("timestamp".to_owned(), json!(timestamp));
    }
    if let Some(phys_addr) = record.phys_addr {
        result.insert("phys_addr".to_owned(), json!(format!("0x{phys_addr:016x}")));
    }
    if let Some(phys_access) = record.phys_access {
        result.insert("phys_access".to_owned(), json!(phys_access));
    }
    if let Some(logical_addr) = record.logical_addr {
        result.insert(
            "logical_addr".to_owned(),
            json!(format!("0x{logical_addr:016x}")),
        );
    }
    if let Some(logical_access) = record.logical_access {
        result.insert("logical_access".to_owned(), json!(logical_access));
    }
    if let Some(data) = &record.data {
        result.insert("data".to_owned(), json!(data));
    }
    if let Some(bus_mask) = record.bus_mask {
        result.insert("bus_mask".to_owned(), json!(bus_mask));
    }
    if let Some(cycle_type) = record.cycle_type {
        result.insert("cycle_type".to_owned(), cycle_type_to_json(cycle_type));
    }
    if let Some(bus_width) = record.bus_width {
        result.insert("bus_width".to_owned(), json!(bus_width));
    }
    if let Some(port_data) = &record.port_data {
        result.insert("port_data".to_owned(), json!(port_data));
    }
    Value::Object(result)
}

/// Render the bus cycle type flags as a five-key boolean object.
pub fn cycle_type_to_json(cycle_type: CycleType) -> Value {
    json!({
        "data": cycle_type.data,
        "program": cycle_type.program,
        "first_cycle": cycle_type.first_cycle,
        "breakpoint": cycle_type.breakpoint,
        "write": cycle_type.write,
    })
}

/// Read the buffer state of a trace type.
pub fn get_trace_state(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let tracetype = args.i64("tracetype").unwrap_or(0).try_into().map_err(|_| {
            Error::InvalidArgument("tracetype must be between 0 and 255".to_owned())
        })?;

        let (state, size, min, max) = client.trace_state(tracetype).await?;
        Ok(ToolOutput::Json(json!({
            "tracetype": tracetype,
            "state": state,
            "state_name": trace_state_name(state),
            "size": size,
            "record_min": min,
            "record_max": max,
        })))
    })
}

/// Read and decode trace records of a trace type.
pub fn read_trace(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let tracetype = args.i64("tracetype").unwrap_or(0).try_into().map_err(|_| {
            Error::InvalidArgument("tracetype must be between 0 and 255".to_owned())
        })?;
        // The official `T32_ReadTrace` takes an `int32_t` start record that is
        // transmitted as `uint32_t`; accept the full 2^32 wire domain plus the
        // signed int32 range so negative starts (from-end addressing) work.
        let start_record = args.i64("start_record").unwrap_or(0);
        if start_record < i32::MIN as i64 || start_record > u32::MAX as i64 {
            return Err(Error::InvalidArgument(
                "start_record must fit the signed or unsigned 32-bit record domain".to_owned(),
            ));
        }
        let start_wire = start_record as u32;
        let count = args.i64("count").unwrap_or(16);
        if !(1..=65535).contains(&count) {
            return Err(Error::InvalidArgument(
                "read_trace requires 'count' between 1 and 65535".to_owned(),
            ));
        }
        let mask = args.u64("mask").unwrap_or(0xFFFF);
        if mask > TRACE_FIELD_MASK_MAX {
            return Err(Error::InvalidArgument(
                "read_trace 'mask' must fit the 32 record field bits".to_owned(),
            ));
        }
        if mask == 0 {
            return Err(Error::InvalidArgument(
                "read_trace 'mask' must select at least one record field bit".to_owned(),
            ));
        }
        let mask = mask as u32;

        let raw = client
            .trace_read(tracetype, start_wire, count as u16, mask)
            .await?;
        let records: Vec<Value> = decode_trace_records(mask, &raw)
            .iter()
            .map(record_to_json)
            .collect();
        Ok(ToolOutput::Json(json!({
            "tracetype": tracetype,
            "start_record": start_record,
            "count": count,
            "records": records,
        })))
    })
}

/// The trace analysis tools.
pub fn tools() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "get_trace_state",
            handler: get_trace_state,
        },
        ToolDef {
            name: "read_trace",
            handler: read_trace,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_to_json_omits_unselected_field_groups() {
        let record = TraceRecord {
            status: 0,
            external_data: None,
            timestamp: Some(0x0000_0003_0000_0002),
            phys_addr: None,
            phys_access: None,
            logical_addr: Some(0x9),
            logical_access: None,
            data: None,
            bus_mask: None,
            cycle_type: None,
            bus_width: None,
            port_data: None,
        };
        let value = record_to_json(&record);
        assert_eq!(value["status"], json!(0));
        assert_eq!(value["timestamp"], json!(0x0000_0003_0000_0002u64));
        assert_eq!(value["logical_addr"], json!("0x0000000000000009"));
        assert!(value.get("phys_addr").is_none());
        assert!(value.get("data").is_none());
    }

    #[test]
    fn record_to_json_renders_masked_groups_and_addresses_as_hex() {
        let record = TraceRecord {
            status: -1,
            external_data: Some([1, 2, 3, 4]),
            timestamp: Some(0),
            phys_addr: Some(0x1234_5678_9abc_def0),
            phys_access: Some(7),
            logical_addr: Some(0x0000_1000),
            logical_access: Some(8),
            data: Some(vec![0xAA, 0xBB]),
            bus_mask: Some(0xA0),
            cycle_type: Some(CycleType {
                data: true,
                program: false,
                first_cycle: true,
                breakpoint: false,
                write: true,
            }),
            bus_width: Some(32),
            port_data: Some(vec![1, 2]),
        };
        let value = record_to_json(&record);
        assert_eq!(value["status"], json!(-1));
        assert_eq!(value["external_data"], json!([1, 2, 3, 4]));
        assert_eq!(value["phys_addr"], json!("0x123456789abcdef0"));
        assert_eq!(value["phys_access"], json!(7));
        assert_eq!(value["logical_addr"], json!("0x0000000000001000"));
        assert_eq!(value["logical_access"], json!(8));
        assert_eq!(value["data"], json!([0xAA, 0xBB]));
        assert_eq!(value["bus_mask"], json!(0xA0));
        assert_eq!(
            value["cycle_type"],
            json!({"data": true, "program": false, "first_cycle": true,
                   "breakpoint": false, "write": true})
        );
        assert_eq!(value["bus_width"], json!(32));
        assert_eq!(value["port_data"], json!([1, 2]));
    }
}
