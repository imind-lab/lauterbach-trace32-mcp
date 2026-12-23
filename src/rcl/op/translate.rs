// SPDX-License-Identifier: Apache-2.0

use crate::error::{ApiFamily, Error, Result};
use crate::model::Address;
use crate::wire::{Reader, RequestFormat, Writer};

use super::{
    ADDRESS_QUERY_FIXED, ADDRESS_QUERY_ID, COMMAND_DEVICE, OPTION_ADDRESS_QUERY, RclClient,
    T32_FN1, ensure_success,
};

impl RclClient {
    /// Translates a logical/linear address to physical, or vice versa
    /// (`0x74/0x37`).
    ///
    /// `translation` selects the direction: `0x1` physical, `0x2` logical,
    /// `0x3` linear (official `T32_AddrTranslatePhysical` style constants).
    /// The payload is the fixed `[id][msgsize][translation]` header followed
    /// by the A64 address block; `msgsize` is the total message length, like
    /// the `msgsize` field of `symbol_by_name`.
    pub async fn address_translate(
        &mut self,
        address: &Address,
        translation: u16,
    ) -> Result<Address> {
        let block = {
            let mut writer = Writer::new();
            address.encode(0, &mut writer)?;
            writer.into_inner()
        };
        let message_size = u16::try_from(ADDRESS_QUERY_FIXED + block.len())
            .map_err(|_| Error::InvalidArgument("address translate block too large".to_owned()))?;

        let mut payload = Vec::with_capacity(6 + block.len());
        payload.extend_from_slice(&ADDRESS_QUERY_ID.to_le_bytes());
        payload.extend_from_slice(&message_size.to_le_bytes());
        payload.extend_from_slice(&translation.to_le_bytes());
        payload.extend_from_slice(&block);

        let response = self
            .transact(
                COMMAND_DEVICE,
                OPTION_ADDRESS_QUERY,
                payload,
                RequestFormat::CompactLen(2),
            )
            .await?;
        // `0x5A` (FN1) is the official "address translation failed" status;
        // `Error::Api.code` is a `u8`, so the official constant 0x10b0 is
        // kept in the detail text only.
        if response.status == T32_FN1 {
            return Err(Error::Api {
                code: T32_FN1,
                detail: Some("MMU translation failed".to_owned()),
            });
        }
        let response = ensure_success(ApiFamily::State, response)?;
        Address::decode(&mut Reader::new(&response.payload))
    }
}
