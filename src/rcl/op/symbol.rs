// SPDX-License-Identifier: Apache-2.0

use crate::error::{ApiFamily, Error, Result};
use crate::model::{
    Address, Symbol, symbol_by_address_request, symbol_name_from_response, symbol_name_request,
};
use crate::wire::{Reader, RequestFormat};

use super::memory::u32_address;
use super::{
    COMMAND_DEVICE, OPTION_SYMBOL_BY_ADDRESS, OPTION_SYMBOL_QUERY, RclClient, SYMBOL_QUERY_LENGTH,
    ensure_success,
};

impl RclClient {
    /// Queries a symbol object by name (`0x74/0x68`).
    ///
    /// An empty response, or one that decodes to no name and no other tags,
    /// means the symbol was not found.
    pub async fn symbol_by_name(&mut self, name: &str) -> Result<Option<Symbol>> {
        checked_padded_length(name)?;
        let block = symbol_name_request(name)?;
        let message_size = block
            .len()
            .checked_add(6)
            .and_then(|size| u16::try_from(size).ok())
            .ok_or_else(|| symbol_message_too_long(block.len()))?;

        let mut payload = Vec::with_capacity(2 + block.len());
        payload.extend_from_slice(&message_size.to_le_bytes());
        payload.extend_from_slice(&block);

        let response = self
            .transact(
                COMMAND_DEVICE,
                OPTION_SYMBOL_QUERY,
                payload,
                RequestFormat::CompactLen(SYMBOL_QUERY_LENGTH),
            )
            .await?;
        let response = ensure_success(ApiFamily::Symbol, response)?;
        if response.payload.is_empty() {
            return Ok(None);
        }

        let symbol = Symbol::decode(&mut Reader::new(&response.payload))?;
        let empty = symbol.name.is_empty()
            && symbol.address.is_none()
            && symbol.size.is_none()
            && symbol.path.is_none();
        Ok(if empty { None } else { Some(symbol) })
    }

    /// Queries the symbol name at an address (`0x74/0x67`).
    ///
    /// An empty name means the address is not a symbol start, so the result
    /// is `None`; otherwise the symbol carries the requested address.
    pub async fn symbol_by_address(&mut self, addr: &Address) -> Result<Option<Symbol>> {
        let payload = symbol_by_address_request(u32_address(addr.value)?, 256);
        let response = self
            .transact(
                COMMAND_DEVICE,
                OPTION_SYMBOL_BY_ADDRESS,
                payload,
                RequestFormat::Compact,
            )
            .await?;
        let response = ensure_success(ApiFamily::Symbol, response)?;

        let name = symbol_name_from_response(&response.payload);
        Ok(if name.is_empty() {
            None
        } else {
            Some(Symbol {
                name,
                address: Some(addr.clone()),
                size: None,
                path: None,
            })
        })
    }
}

/// Ensures a `NM` name field (length plus NUL, padded to even) fits the
/// object codec's `u16` length.
fn checked_padded_length(name: &str) -> Result<usize> {
    let unpadded = name
        .len()
        .checked_add(1)
        .ok_or_else(|| name_too_long(name.len()))?;
    let padded = unpadded
        .checked_add(unpadded % 2)
        .ok_or_else(|| name_too_long(name.len()))?;
    if padded > usize::from(u16::MAX) {
        return Err(name_too_long(name.len()));
    }
    Ok(padded)
}

fn name_too_long(length: usize) -> Error {
    Error::InvalidArgument(format!(
        "name is too long for the RCL object encoding ({length} bytes; the name field is 16-bit)"
    ))
}

fn symbol_message_too_long(length: usize) -> Error {
    Error::InvalidArgument(format!(
        "symbol query message is too long ({length} bytes; the msgsize field is 16-bit)"
    ))
}
