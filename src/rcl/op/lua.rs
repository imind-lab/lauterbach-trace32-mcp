// SPDX-License-Identifier: Apache-2.0

use crate::error::{ApiFamily, Error, Result};
use crate::wire::RequestFormat;

use super::{COMMAND_DEVICE, OPTION_LUA_EXECUTE, RclClient};

impl RclClient {
    /// Execute a Lua script inside TRACE32.
    ///
    /// Sends `0x74/0xB0` (`T32_ExecuteLua`) in the long form: no generic
    /// length field, then `filename_len:u16`, `input_len:u16`,
    /// `output_len:u16`, `mode:u8`, one reserved byte, and the filename
    /// followed directly by the raw input bytes. The reserved byte matches
    /// the official `T32_ExecuteLua` (hremote.c): `mode` is written at
    /// `OUTBUFFER[10]` and the filename starts at `OUTBUFFER[12]`, so byte
    /// 11 travels with the message; the total length is
    /// `12 + filename_len + input_len`. The response is `output_len` bytes
    /// of script output, truncated by the client to what actually arrived.
    /// The `filename` and `input` lengths must fit their `u16` wire fields
    /// (the tool layer enforces far tighter bounds; this guards direct
    /// library use against silent truncation).
    pub async fn lua_execute(
        &mut self,
        filename: &str,
        mode: u8,
        input: &[u8],
        output_size: u16,
    ) -> Result<Vec<u8>> {
        if filename.len() > u16::MAX as usize {
            return Err(Error::InvalidArgument(
                "lua_execute filename exceeds the 65535-byte wire field".to_owned(),
            ));
        }
        if input.len() > u16::MAX as usize {
            return Err(Error::InvalidArgument(
                "lua_execute input exceeds the 65535-byte wire field".to_owned(),
            ));
        }
        let mut payload = Vec::with_capacity(11 + filename.len() + input.len());
        payload.extend_from_slice(&(filename.len() as u16).to_le_bytes());
        payload.extend_from_slice(&(input.len() as u16).to_le_bytes());
        payload.extend_from_slice(&output_size.to_le_bytes());
        payload.push(mode);
        payload.push(0); // reserved byte between mode and filename
        payload.extend_from_slice(filename.as_bytes());
        payload.extend_from_slice(input);

        let response = self
            .transact(
                COMMAND_DEVICE,
                OPTION_LUA_EXECUTE,
                payload,
                RequestFormat::Raw,
            )
            .await?;
        if response.status != 0 {
            // The official `T32_ExecuteLua` reads only the status byte on
            // failure (hremote.c: `T32_Errno = INBUFFER[2]`); the payload is
            // script output, not error text, so never render it as detail.
            return Err(Error::from_status(ApiFamily::State, response.status, None));
        }

        let count = response.payload.len().min(usize::from(output_size));
        Ok(response.payload[..count].to_vec())
    }
}
