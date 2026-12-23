// SPDX-License-Identifier: Apache-2.0

use crate::error::{ApiFamily, Result};
use crate::model::{Address, Breakpoint, BreakpointImpl, BreakpointKind};
use crate::wire::{RequestFormat, Writer};

use super::{
    BREAKPOINT_LIST_FILTER, BREAKPOINT_RECORD_LEN, COMMAND_DEVICE, OPTION_BREAKPOINT_LIST,
    OPTION_BREAKPOINT_WRITE, RclClient, ensure_success, object_length,
};

impl RclClient {
    /// Writes a breakpoint object (`set` byte `1`).
    pub async fn set_breakpoint(&mut self, bp: &Breakpoint) -> Result<()> {
        self.write_breakpoint_object(1, bp).await
    }

    /// Lists the breakpoints currently configured in TRACE32.
    ///
    /// The response payload is `count:u16` followed by 13-byte records; an
    /// incomplete trailing record is ignored.
    pub async fn list_breakpoints(&mut self) -> Result<Vec<Breakpoint>> {
        let response = self
            .transact(
                COMMAND_DEVICE,
                OPTION_BREAKPOINT_LIST,
                vec![BREAKPOINT_LIST_FILTER, 0x00],
                RequestFormat::Compact,
            )
            .await?;
        let response = ensure_success(ApiFamily::BreakpointRead, response)?;
        Ok(decode_breakpoint_list(&response.payload))
    }

    /// Deletes the breakpoint at `addr` (`set` byte `0`), carrying the
    /// breakpoint's own kind: the delete object must match the type of the
    /// breakpoint that was created, or TRACE32 leaves data breakpoints
    /// (READ/WRITE/RW) in place while a PROGRAM-typed delete reports success.
    pub async fn delete_breakpoint(&mut self, addr: &Address, kind: BreakpointKind) -> Result<()> {
        let bp = Breakpoint {
            address: addr.clone(),
            kind,
            imp: BreakpointImpl::Auto,
            size: None,
            action: 0,
            enabled: true,
            core: None,
        };
        self.write_breakpoint_object(0, &bp).await
    }

    /// Sends a breakpoint object with the given `set` flag.
    async fn write_breakpoint_object(&mut self, set: u8, bp: &Breakpoint) -> Result<()> {
        let mut writer = Writer::new();
        bp.encode(&mut writer)?;
        let block = writer.into_inner();

        let mut payload = Vec::with_capacity(2 + block.len());
        payload.push(set);
        payload.push(0x00);
        payload.extend_from_slice(&block);
        let length = object_length(&payload)?;

        let response = self
            .transact(
                COMMAND_DEVICE,
                OPTION_BREAKPOINT_WRITE,
                payload,
                RequestFormat::CompactLen(length),
            )
            .await?;
        ensure_success(ApiFamily::BreakpointWrite, response)?;
        Ok(())
    }
}

/// Decodes the `count:u16` + 13-byte-record breakpoint list payload.
fn decode_breakpoint_list(payload: &[u8]) -> Vec<Breakpoint> {
    if payload.len() < 2 {
        return Vec::new();
    }
    let count = usize::from(u16::from_le_bytes([payload[0], payload[1]]));
    let available = (payload.len() - 2) / BREAKPOINT_RECORD_LEN;
    let mut breakpoints = Vec::with_capacity(count.min(available));

    let mut offset = 2;
    for _ in 0..count {
        if payload.len() - offset < BREAKPOINT_RECORD_LEN {
            break;
        }
        let record = &payload[offset..offset + BREAKPOINT_RECORD_LEN];
        let address = u64::from(u32::from_le_bytes([
            record[0], record[1], record[2], record[3],
        ]));
        let enabled = record[4] & 0x01 != 0;
        let kind_code = u32::from_le_bytes([record[5], record[6], record[7], record[8]]);
        let aux_code = u32::from_le_bytes([record[9], record[10], record[11], record[12]]);

        breakpoints.push(Breakpoint {
            address: Address {
                access: None,
                machine: None,
                space: None,
                value: address,
            },
            kind: breakpoint_kind(kind_code),
            imp: breakpoint_impl(aux_code),
            size: None,
            action: 0,
            enabled,
            core: None,
        });
        offset += BREAKPOINT_RECORD_LEN;
    }
    breakpoints
}

/// Maps a breakpoint-list type code; unknown codes degrade to `Program`.
fn breakpoint_kind(code: u32) -> BreakpointKind {
    match code {
        0x02 => BreakpointKind::Read,
        0x04 => BreakpointKind::Write,
        0x06 => BreakpointKind::ReadWrite,
        _ => BreakpointKind::Program,
    }
}

/// Maps a breakpoint-list auxiliary code to the implementation; unknown codes
/// degrade to `Auto`.
fn breakpoint_impl(code: u32) -> BreakpointImpl {
    match code {
        0x01 => BreakpointImpl::Soft,
        0x02 => BreakpointImpl::OnChip,
        0x04 => BreakpointImpl::Hard,
        0x08 => BreakpointImpl::Mark,
        _ => BreakpointImpl::Auto,
    }
}
