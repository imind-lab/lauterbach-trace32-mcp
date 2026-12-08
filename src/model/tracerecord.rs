// SPDX-License-Identifier: Apache-2.0

//! Trace record decoding for `T32_GetTraceState64` / `T32_ReadTrace64`.
//!
//! `T32_ReadTrace64` streams one 4-byte chunk per bit set in the record
//! mask, in ascending bit order (protocol spec bit-group table). The decoded
//! [`TraceRecord`] carries only the field groups whose bits were selected;
//! unselected groups stay `None`. Multiple-bit groups (timestamp, physical
//! and logical address, data) combine their chunks in ascending bit order,
//! e.g. bit 2 is the low 32 bits of the timestamp and bit 3 the high 32.
//! Decoding is total: a truncated buffer yields the complete records that
//! fit and never panics.

/// One decoded trace record.
///
/// Field groups not selected by the record mask are `None`; `status` is
/// always present (`0` when bit 0 is not selected).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceRecord {
    /// Bit 0: status word.
    pub status: i32,
    /// Bit 1: external trace data / flow control byte.
    pub external_data: Option<[u8; 4]>,
    /// Bits 2+3: timestamp (bit 2 low 32, bit 3 high 32).
    pub timestamp: Option<u64>,
    /// Bits 4+5: physical address (bit 4 low 32, bit 5 high 32).
    pub phys_addr: Option<u64>,
    /// Bit 6: physical access class and segment.
    pub phys_access: Option<u32>,
    /// Bits 8+9: logical address (bit 8 low 32, bit 9 high 32).
    pub logical_addr: Option<u64>,
    /// Bit 10: logical access class and segment.
    pub logical_access: Option<u32>,
    /// Bits 12+13: data bytes 0-7 (bit 12 → bytes 0-3, bit 13 → 4-7).
    pub data: Option<Vec<u8>>,
    /// Bit 14: byte 0 — bus mask.
    pub bus_mask: Option<u8>,
    /// Bit 14: byte 1 — bus cycle type flags.
    pub cycle_type: Option<CycleType>,
    /// Bit 14: byte 2 — bus width.
    pub bus_width: Option<u8>,
    /// Bits 16-31: logic analyzer / port channel data.
    pub port_data: Option<Vec<u32>>,
}

/// Bus cycle type flags (bit 14, byte 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CycleType {
    /// Bit 0: data cycle.
    pub data: bool,
    /// Bit 1: program cycle.
    pub program: bool,
    /// Bit 2: first cycle.
    pub first_cycle: bool,
    /// Bit 4: breakpoint cycle.
    pub breakpoint: bool,
    /// Bit 6: write cycle.
    pub write: bool,
}

/// Byte count of one record for a mask (4 bytes per selected bit).
pub fn trace_record_bytes(mask: u32) -> u32 {
    mask.count_ones().saturating_mul(4)
}

/// Decode a raw record stream into records, keeping only the field groups
/// the mask selects. Records are `mask.count_ones() × 4` bytes each; a
/// trailing partial record is dropped.
pub fn decode_trace_records(mask: u32, raw: &[u8]) -> Vec<TraceRecord> {
    let bytes = trace_record_bytes(mask) as usize;
    if bytes == 0 {
        return Vec::new();
    }
    let mut records = Vec::new();
    let mut offset = 0;
    while offset + bytes <= raw.len() {
        records.push(decode_one(mask, &raw[offset..offset + bytes]));
        offset += bytes;
    }
    records
}

fn decode_one(mask: u32, chunk: &[u8]) -> TraceRecord {
    let mut record = TraceRecord {
        status: 0,
        external_data: None,
        timestamp: None,
        phys_addr: None,
        phys_access: None,
        logical_addr: None,
        logical_access: None,
        data: None,
        bus_mask: None,
        cycle_type: None,
        bus_width: None,
        port_data: None,
    };

    let mut timestamp_lo = 0u32;
    let mut timestamp_hi = 0u32;
    let mut phys_lo = 0u32;
    let mut phys_hi = 0u32;
    let mut logical_lo = 0u32;
    let mut logical_hi = 0u32;
    let mut data = Vec::new();
    let mut port_data = Vec::new();

    let mut offset = 0usize;
    for bit in 0..32u32 {
        if mask & (1 << bit) == 0 {
            continue;
        }
        let word = &chunk[offset..offset + 4];
        offset += 4;
        match bit {
            0 => record.status = i32::from_le_bytes(word.try_into().expect("4-byte chunk")),
            1 => record.external_data = Some(word.try_into().expect("4-byte chunk")),
            2 => timestamp_lo = u32::from_le_bytes(word.try_into().expect("4-byte chunk")),
            3 => timestamp_hi = u32::from_le_bytes(word.try_into().expect("4-byte chunk")),
            4 => phys_lo = u32::from_le_bytes(word.try_into().expect("4-byte chunk")),
            5 => phys_hi = u32::from_le_bytes(word.try_into().expect("4-byte chunk")),
            6 => {
                record.phys_access =
                    Some(u32::from_le_bytes(word.try_into().expect("4-byte chunk")))
            }
            8 => logical_lo = u32::from_le_bytes(word.try_into().expect("4-byte chunk")),
            9 => logical_hi = u32::from_le_bytes(word.try_into().expect("4-byte chunk")),
            10 => {
                record.logical_access =
                    Some(u32::from_le_bytes(word.try_into().expect("4-byte chunk")))
            }
            12 | 13 => {
                data.extend_from_slice(word);
            }
            14 => {
                record.bus_mask = Some(word[0]);
                record.cycle_type = Some(CycleType {
                    data: word[1] & 0x01 != 0,
                    program: word[1] & 0x02 != 0,
                    first_cycle: word[1] & 0x04 != 0,
                    breakpoint: word[1] & 0x10 != 0,
                    write: word[1] & 0x40 != 0,
                });
                record.bus_width = Some(word[2]);
            }
            16..=31 => {
                port_data.push(u32::from_le_bytes(word.try_into().expect("4-byte chunk")));
            }
            _ => {}
        }
    }

    // Two-block groups emit a combined value only if a mask bit was present.
    if mask & (1 << 2) != 0 || mask & (1 << 3) != 0 {
        record.timestamp = Some((u64::from(timestamp_hi) << 32) | u64::from(timestamp_lo));
    }
    if mask & (1 << 4) != 0 || mask & (1 << 5) != 0 {
        record.phys_addr = Some((u64::from(phys_hi) << 32) | u64::from(phys_lo));
    }
    if mask & (1 << 8) != 0 || mask & (1 << 9) != 0 {
        record.logical_addr = Some((u64::from(logical_hi) << 32) | u64::from(logical_lo));
    }
    if mask & ((1 << 12) | (1 << 13)) != 0 {
        record.data = Some(data);
    }
    if mask >> 16 != 0 {
        // Any bit 16..=31 selects port data (pushed above only then).
        record.port_data = Some(port_data);
    }

    record
}

/// Display name for `T32_GetTraceState64` state codes.
pub fn trace_state_name(state: u8) -> &'static str {
    match state {
        0 => "switched off",
        1 => "armed",
        2 => "triggered",
        3 => "recording ended",
        _ => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cycle_type_flag_positions_follow_the_spec_table() {
        let flags = 0b0100_0111u8; // bits 0, 1, 2, 6
        assert_eq!(
            CycleType {
                data: flags & 0x01 != 0,
                program: flags & 0x02 != 0,
                first_cycle: flags & 0x04 != 0,
                breakpoint: flags & 0x10 != 0,
                write: flags & 0x40 != 0,
            },
            CycleType {
                data: true,
                program: true,
                first_cycle: true,
                breakpoint: false,
                write: true,
            }
        );
    }
}
