// SPDX-License-Identifier: Apache-2.0

use crate::error::{ApiFamily, Error, Result};
use crate::model::trace_record_bytes;
use crate::wire::RequestFormat;

use super::{
    COMMAND_DEVICE, OPTION_TRACE_READ, OPTION_TRACE_STATE, RclClient, TRACE_READ_BLOCK,
    TRACE_READ_LENGTH, TRACE_STATE_LENGTH, ensure_success,
};

impl RclClient {
    /// Reads the current trace state of a trace type.
    ///
    /// Sends `0x74/0x82` (`T32_GetTraceState`) with a `[tracetype, 0]`
    /// payload. The response carries `state` as a `u8`, then the record
    /// `total` and the `min`/`max` record numbers as little-endian `u32`
    /// values (official `T32_GetTraceState` response layout).
    pub async fn trace_state(&mut self, tracetype: u8) -> Result<(u8, u32, u32, u32)> {
        let response = self
            .transact(
                COMMAND_DEVICE,
                OPTION_TRACE_STATE,
                vec![tracetype, 0],
                RequestFormat::CompactLen(TRACE_STATE_LENGTH),
            )
            .await?;
        let response = ensure_success(ApiFamily::State, response)?;

        if response.payload.len() < 16 {
            return Err(Error::Api {
                code: 0,
                detail: Some("short get_trace_state response".to_owned()),
            });
        }
        let state = response.payload[0];
        let size = u32::from_le_bytes(response.payload[4..8].try_into().expect("4 bytes"));
        let min = u32::from_le_bytes(response.payload[8..12].try_into().expect("4 bytes"));
        let max = u32::from_le_bytes(response.payload[12..16].try_into().expect("4 bytes"));
        Ok((state, size, min, max))
    }

    /// Reads trace records of a trace type.
    ///
    /// Sends `0x74/0x83` (`T32_ReadTrace`) requests, each bounded to
    /// [`TRACE_READ_BLOCK`] bytes of record data (the official `LINE_SBLOCK`;
    /// `4096 / mask byte count` records per request), until `count` records
    /// are collected. The payload is `[tracetype, 0, start:u32, mask:u32,
    /// count:u16]` with the fixed length byte 14; the response is the raw
    /// record stream, decoded by the tool layer. A response shorter than the
    /// requested chunk means the trace buffer ran out: the whole records that
    /// arrived are kept and the read stops instead of skipping the missing
    /// ones; payload bytes beyond the requested chunk are dropped, like
    /// [`Self::read_memory`] ignores extra response bytes.
    pub async fn trace_read(
        &mut self,
        tracetype: u8,
        start: u32,
        count: u16,
        mask: u32,
    ) -> Result<Vec<u8>> {
        let record_bytes = trace_record_bytes(mask);
        let per_chunk: u32 = match record_bytes {
            0 => u32::from(count), // nothing to decode; a single request suffices
            bytes => (TRACE_READ_BLOCK / bytes).max(1).min(u32::from(count)),
        };

        let mut remaining = u32::from(count);
        let mut next_start = start;
        let mut records = Vec::new();
        while remaining > 0 {
            let chunk_count = remaining.min(per_chunk);
            let mut payload = Vec::with_capacity(12);
            payload.extend_from_slice(&[tracetype, 0]);
            payload.extend_from_slice(&next_start.to_le_bytes());
            payload.extend_from_slice(&mask.to_le_bytes());
            payload.extend_from_slice(&(chunk_count as u16).to_le_bytes());

            let response = self
                .transact(
                    COMMAND_DEVICE,
                    OPTION_TRACE_READ,
                    payload,
                    RequestFormat::CompactLen(TRACE_READ_LENGTH),
                )
                .await?;
            let response = ensure_success(ApiFamily::State, response)?;
            if record_bytes == 0 {
                // mask 0 selects no record fields: there is nothing to
                // decode or advance on (the single request still runs,
                // matching the official API shape).
                records.extend_from_slice(&response.payload);
                remaining -= chunk_count;
                continue;
            }

            let record_bytes = record_bytes as usize;
            let expected = chunk_count as usize * record_bytes;
            if response.payload.len() >= expected {
                records.extend_from_slice(&response.payload[..expected]);
            } else {
                let whole = response.payload.len() / record_bytes * record_bytes;
                records.extend_from_slice(&response.payload[..whole]);
                break;
            }

            // The record number wraps mod 2^32, matching the official
            // `(uint32_t) StartRecord` semantics.
            next_start = next_start.wrapping_add(chunk_count);
            remaining -= chunk_count;
        }
        Ok(records)
    }
}
