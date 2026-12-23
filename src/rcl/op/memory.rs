// SPDX-License-Identifier: Apache-2.0

use crate::error::{ApiFamily, Error, Result};
use crate::model::Address;
use crate::wire::RequestFormat;

use super::{
    COMMAND_DEVICE, MAX_MEMORY_READ_TOTAL, MAX_PACKET_SIZE, MEMORY_LENGTH, OPTION_MEMORY_READ,
    OPTION_MEMORY_WRITE, RclClient, chunk_len, ensure_success,
};

impl RclClient {
    /// Reads `len` bytes of target memory in [`MAX_PACKET_SIZE`] chunks.
    ///
    /// The access class maps `None`/`D` to the data class (`0`) and `P` to the
    /// program class (`1`); every other class is an invalid argument. A zero
    /// length returns an empty vector without sending a request; a length
    /// above [`MAX_MEMORY_READ_TOTAL`] is rejected before anything is sent
    /// (it would otherwise chunk into tens of thousands of round trips). A
    /// response shorter than the requested chunk is returned as received and
    /// ends the read; extra response bytes beyond the chunk are ignored.
    pub async fn read_memory(&mut self, addr: &Address, len: u32) -> Result<Vec<u8>> {
        if len == 0 {
            return Ok(Vec::new());
        }
        if len > MAX_MEMORY_READ_TOTAL {
            return Err(Error::InvalidArgument(format!(
                "read_memory 'length' above {MAX_MEMORY_READ_TOTAL} bytes is not supported"
            )));
        }
        let access = memory_access(addr)?;
        // Validate the whole requested range before sending any chunk: a
        // range crossing the 32-bit address boundary must fail with no
        // partial request, not after earlier chunks were already exchanged.
        let last_address = addr
            .value
            .checked_add(u64::from(len) - 1)
            .ok_or_else(|| Error::InvalidArgument("memory address overflow".to_owned()))?;
        u32_address(addr.value)?;
        u32_address(last_address)?;
        let mut address_value = addr.value;
        let mut remaining = len;
        let mut data = Vec::new();

        while remaining > 0 {
            let chunk = chunk_len(remaining);
            let request_address = u32_address(address_value)?;
            let payload = memory_payload(request_address, access, chunk as u16);
            let response = self
                .transact(
                    COMMAND_DEVICE,
                    OPTION_MEMORY_READ,
                    payload,
                    RequestFormat::CompactLen(MEMORY_LENGTH),
                )
                .await?;
            let response = ensure_success(ApiFamily::MemoryRead, response)?;

            let received = response.payload.len().min(chunk as usize);
            data.extend_from_slice(&response.payload[..received]);
            if received < chunk as usize {
                break;
            }

            address_value = address_value
                .checked_add(u64::from(chunk))
                .ok_or_else(|| Error::InvalidArgument("memory address overflow".to_owned()))?;
            remaining -= chunk;
        }
        Ok(data)
    }

    /// Writes target memory in [`MAX_PACKET_SIZE`] chunks.
    ///
    /// Every request keeps the fixed length byte `10`; the data follows the
    /// eight fixed bytes and is not counted by that byte. Empty data is a
    /// no-op. A total above [`MAX_MEMORY_READ_TOTAL`] is rejected before
    /// anything is sent, symmetric with [`Self::read_memory`]. The access
    /// class mapping is the same as [`Self::read_memory`].
    pub async fn write_memory(&mut self, addr: &Address, data: &[u8]) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        if data.len() > MAX_MEMORY_READ_TOTAL as usize {
            return Err(Error::InvalidArgument(format!(
                "write_memory 'data' above {MAX_MEMORY_READ_TOTAL} bytes is not supported"
            )));
        }
        let access = memory_access(addr)?;
        // Reject a range crossing the 32-bit address boundary upfront so no
        // earlier chunk is written before the out-of-range tail is noticed.
        let last_address = addr
            .value
            .checked_add(data.len() as u64 - 1)
            .ok_or_else(|| Error::InvalidArgument("memory address overflow".to_owned()))?;
        u32_address(addr.value)?;
        u32_address(last_address)?;
        let mut address_value = addr.value;
        let mut offset = 0usize;

        while offset < data.len() {
            let chunk = (data.len() - offset).min(MAX_PACKET_SIZE as usize);
            let request_address = u32_address(address_value)?;
            let mut payload = memory_payload(request_address, access, chunk as u16);
            payload.extend_from_slice(&data[offset..offset + chunk]);

            let response = self
                .transact(
                    COMMAND_DEVICE,
                    OPTION_MEMORY_WRITE,
                    payload,
                    RequestFormat::CompactLen(MEMORY_LENGTH),
                )
                .await?;
            ensure_success(ApiFamily::MemoryWrite, response)?;

            address_value = address_value
                .checked_add(chunk as u64)
                .ok_or_else(|| Error::InvalidArgument("memory address overflow".to_owned()))?;
            offset += chunk;
        }
        Ok(())
    }
}

/// Converts a memory address into the 32-bit field used by `0x74/0x30`/`31`.
pub(super) fn u32_address(value: u64) -> Result<u32> {
    u32::try_from(value).map_err(|_| {
        Error::InvalidArgument(format!(
            "address 0x{value:x} does not fit in the 32-bit Remote API address field"
        ))
    })
}

/// Maps [`Address::access`] to the `T32_ReadMemory`/`T32_WriteMemory` class.
fn memory_access(address: &Address) -> Result<u8> {
    match address.access.as_deref() {
        None | Some("D") => Ok(0),
        Some("P") => Ok(1),
        Some(other) => Err(Error::InvalidArgument(format!(
            "unsupported memory access class '{other}' (expected D or P)"
        ))),
    }
}

/// Builds the eight fixed bytes of a memory request.
fn memory_payload(address: u32, access: u8, size: u16) -> Vec<u8> {
    let mut payload = Vec::with_capacity(8);
    payload.extend_from_slice(&address.to_le_bytes());
    payload.push(access);
    payload.push(0x00);
    payload.extend_from_slice(&size.to_le_bytes());
    payload
}
