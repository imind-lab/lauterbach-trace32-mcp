// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the trace record decoder (`model::tracerecord`).
//!
//! `trace_record_bytes` maps a mask to the record size (`popcount × 4`),
//! `decode_trace_records` walks the raw record stream and decodes only the
//! bit groups selected by the mask (docs protocol bit-group table: bit 0
//! status, 1 external data, 2+3 timestamp, 4+5 physical address, 6 physical
//! access, 8+9 logical address, 10 logical access, 12+13 data, 14 bus info,
//! 16..=31 port data). Fields whose group is not selected stay `None`, and
//! decoding never panics on a truncated buffer.

use lauterbach_trace32_mcp::model::tracerecord::{
    CycleType, TraceRecord, decode_trace_records, trace_record_bytes, trace_state_name,
};

#[test]
fn trace_record_bytes_counts_selected_groups() {
    assert_eq!(trace_record_bytes(0xFFFF), 64);
    assert_eq!(trace_record_bytes(0x710C), 24);
    assert_eq!(trace_record_bytes(0), 0);
}

#[test]
fn trace_state_name_maps_the_four_states() {
    assert_eq!(trace_state_name(0), "switched off");
    assert_eq!(trace_state_name(1), "armed");
    assert_eq!(trace_state_name(2), "triggered");
    assert_eq!(trace_state_name(3), "recording ended");
}

/// The raw bytes of one record for mask 0x7D (bits 0, 2, 3, 4, 5, 6).
///
/// Each chunk's first byte doubles as its identity: bit 0 → status, bit 2 →
/// timestamp low 32, bit 3 → timestamp high 32, bits 4+5 → physical address
/// low/high 32, bit 6 → physical access.
const ONE_RECORD_7D: [u8; 24] = [
    // bit 0: status = 1
    1, 0, 0, 0, // bit 2: timestamp low = 2
    2, 0, 0, 0, // bit 3: timestamp high = 3
    3, 0, 0, 0, // bit 4: phys_addr low = 4
    4, 0, 0, 0, // bit 5: phys_addr high = 5
    5, 0, 0, 0, // bit 6: phys_access = 6
    6, 0, 0, 0,
];

#[test]
fn decode_trace_records_picks_masked_fields() {
    let mask = 0x7D;
    let mut raw = Vec::new();
    for _ in 0..5 {
        raw.extend_from_slice(&ONE_RECORD_7D);
    }

    let records = decode_trace_records(mask, &raw);
    assert_eq!(records.len(), 5);
    let record = &records[0];

    assert_eq!(record.status, 1);
    assert_eq!(record.timestamp, Some(0x0000_0003_0000_0002));
    assert_eq!(record.phys_addr, Some(0x0000_0005_0000_0004));
    assert_eq!(record.phys_access, Some(6));
    // Fields whose groups are not selected stay None.
    assert_eq!(record.external_data, None);
    assert_eq!(record.logical_addr, None);
    assert_eq!(record.logical_access, None);
    assert_eq!(record.data, None);
    assert_eq!(record.bus_mask, None);
    assert_eq!(record.cycle_type, None);
    assert_eq!(record.bus_width, None);
    assert_eq!(record.port_data, None);

    // Every record decodes identically; the walk must produce all five.
    assert_eq!(records[1].status, 1);
    assert_eq!(records[4].phys_access, Some(6));
}

#[test]
fn decode_trace_records_keeps_cycle_type_bits() {
    let mask = 0x4000; // bit 14 only: byte0 bus_mask, byte1 cycle flags, byte2 width.
    let raw = [0xA0, 0b0100_0111, 0x40, 0x00];
    let records = decode_trace_records(mask, &raw);
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record.bus_mask, Some(0xA0));
    assert_eq!(
        record.cycle_type,
        Some(CycleType {
            data: true,
            program: true,
            first_cycle: true,
            breakpoint: false,
            write: true,
        })
    );
    assert_eq!(record.bus_width, Some(0x40));
}

#[test]
fn decode_trace_records_negative_status_is_kept() {
    let mask = 0x0001; // bit 0 only: four bytes, first is the status.
    let raw = [0xFF, 0xFF, 0xFF, 0xFF];
    let records = decode_trace_records(mask, &raw);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].status, -1);
}

#[test]
fn decode_trace_records_is_safe_on_truncated_input() {
    // Mask 0x030D selects bits 0, 2, 3, 8, 9: five chunks × 4 bytes = 20
    // bytes per record. Feed a partial trailing record (2 full records plus
    // 5 bytes); the decoder must not panic and must still give the complete
    // leading records.
    let mask = 0x030D;
    let mut raw = Vec::new();
    for _ in 0..3 {
        // chunk identity: 1 for bit 0, 2/3 for timestamp, 8/9 for logical addr
        raw.extend_from_slice(&[1, 0, 0, 0]);
        raw.extend_from_slice(&[2, 0, 0, 0]);
        raw.extend_from_slice(&[3, 0, 0, 0]);
        raw.extend_from_slice(&[8, 0, 0, 0]);
        raw.extend_from_slice(&[9, 0, 0, 0]);
    }
    raw.truncate(45); // two full records plus 5 bytes of the third
    let records = decode_trace_records(mask, &raw);
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].status, 1);
    assert_eq!(records[0].logical_addr, Some(0x0000_0009_0000_0008));
    assert_eq!(records[1].status, 1);

    let empty = decode_trace_records(mask, &[]);
    assert!(empty.is_empty());
}

#[test]
fn decode_trace_records_collects_port_data() {
    // Bits 16, 17, 31 only.
    let mask = (1 << 16) | (1 << 17) | (1 << 31);
    let raw = [9, 0, 0, 0, 9, 0, 0, 0, 9, 0, 0, 0];
    let records = decode_trace_records(mask, &raw);
    assert_eq!(records.len(), 1);
    let record = &records[0];
    let port = record.port_data.as_ref().expect("port_data selected");
    assert_eq!(port, &vec![9, 9, 9]);
    // status defaults to 0 when bit 0 is not selected.
    assert_eq!(record.status, 0);
    assert_eq!(record.timestamp, None);
}

#[test]
fn decode_trace_records_splits_data_bytes_across_bit_12_and_13() {
    // bit 12 = data[0..4], bit 13 = data[4..8]. `data` carries the bytes of
    // whichever of the two chunks are selected.
    let mask12 = 0x1000;
    let raw = [1, 2, 3, 4];
    let records = decode_trace_records(mask12, &raw);
    assert_eq!(records[0].data, Some(vec![1, 2, 3, 4]));

    let mask13 = 0x3000;
    let raw = [1, 2, 3, 4, 5, 6, 7, 8];
    let records = decode_trace_records(mask13, &raw);
    assert_eq!(records[0].data, Some(vec![1, 2, 3, 4, 5, 6, 7, 8]));
}

#[test]
fn decode_trace_records_keeps_external_data_group() {
    // bit 1: external trace data / flow control byte.
    let mask = 0x0003; // bits 0 and 1.
    let raw = [0, 0, 0, 0, 10, 11, 12, 13];
    let records: Vec<TraceRecord> = decode_trace_records(mask, &raw);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].external_data, Some([10, 11, 12, 13]));
    assert_eq!(records[0].status, 0);
}

#[test]
fn decode_trace_records_combines_status_timestamp_and_logical() {
    // Full mask: one record of 64 bytes, every group selected with a distinct
    // first byte; assert the full field set in one walk.
    let mask = 0xFFFF;
    let mut raw = Vec::with_capacity(64);
    for bit in 0..16u8 {
        raw.extend_from_slice(&[bit, 0, 0, 0]);
    }
    let records = decode_trace_records(mask, &raw);
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record.status, 0);
    assert_eq!(record.external_data, Some([1, 0, 0, 0]));
    assert_eq!(record.timestamp, Some(0x0000_0003_0000_0002));
    assert_eq!(record.phys_addr, Some(0x0000_0005_0000_0004));
    assert_eq!(record.phys_access, Some(6));
    assert_eq!(record.logical_addr, Some(0x0000_0009_0000_0008));
    assert_eq!(record.logical_access, Some(10));
    assert_eq!(record.data, Some(vec![12, 0, 0, 0, 13, 0, 0, 0]));
    assert_eq!(record.bus_mask, Some(14));
    // bit 14 chunk = [14, 0, 0, 0]: byte1 (cycle flags) is zero.
    assert_eq!(
        record.cycle_type,
        Some(CycleType {
            data: false,
            program: false,
            first_cycle: false,
            breakpoint: false,
            write: false,
        })
    );
    assert_eq!(record.bus_width, Some(0));
}
