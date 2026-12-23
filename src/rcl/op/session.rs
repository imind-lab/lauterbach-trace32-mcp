// SPDX-License-Identifier: Apache-2.0

use crate::error::{ApiFamily, Error, Result};
use crate::rcl::status::TargetState;
use crate::wire::RequestFormat;

use super::{
    COMMAND_DEVICE, COMMAND_GET_MESSAGE, COMMAND_PING, OPTION_GET_STATE, OPTION_RESET, RclClient,
    RemoteMessage, ensure_success,
};

impl RclClient {
    /// Checks connectivity with `T32_Ping` (`0x73/0x00`).
    pub async fn ping(&mut self) -> Result<()> {
        let response = self
            .transact(COMMAND_PING, 0x00, Vec::new(), RequestFormat::Compact)
            .await?;
        ensure_success(ApiFamily::Ping, response)?;
        Ok(())
    }

    /// Reads the debugger state with `T32_GetState` (`0x74/0x10`).
    pub async fn target_state(&mut self) -> Result<TargetState> {
        let response = self
            .transact(
                COMMAND_DEVICE,
                OPTION_GET_STATE,
                Vec::new(),
                RequestFormat::Compact,
            )
            .await?;
        let response = ensure_success(ApiFamily::State, response)?;
        match response.payload.first() {
            Some(state) => Ok(TargetState(u64::from(*state))),
            None => Err(Error::Api {
                code: 0,
                detail: Some("empty get_state response".to_owned()),
            }),
        }
    }

    /// Reset the target CPU: `SYStem.UP` plus `Register.RESet`.
    ///
    /// Sends `0x74/0x11` (`T32_ResetCPU`, "Prepare for Emulation") with an
    /// empty payload. This re-establishes control of a crashed target and
    /// brings the emulation up; it is not how a running program is stopped
    /// (`break_` is).
    pub async fn reset_cpu(&mut self) -> Result<()> {
        let response = self
            .transact(
                COMMAND_DEVICE,
                OPTION_RESET,
                Vec::new(),
                RequestFormat::Compact,
            )
            .await?;
        ensure_success(ApiFamily::State, response)?;
        Ok(())
    }

    /// Reads the most recent TRACE32 message line and its type (`0x76/0x00`).
    ///
    /// The payload starts with a four-byte little-endian message type stored
    /// as a `uint16_t` by the official `T32_GetMessage`, followed by the text
    /// up to the first NUL. Payloads shorter than four bytes carry no type
    /// (kind `0`) and their text starts at offset 0.
    pub async fn message(&mut self) -> Result<RemoteMessage> {
        let response = self
            .transact(
                COMMAND_GET_MESSAGE,
                0x00,
                Vec::new(),
                RequestFormat::Compact,
            )
            .await?;
        let response = ensure_success(ApiFamily::GetMessage, response)?;
        Ok(decode_message(&response.payload))
    }

    /// Reads the most recent TRACE32 message text (`0x76/0x00`).
    ///
    /// This is [`Self::message`] with the type code discarded.
    pub async fn last_message(&mut self) -> Result<String> {
        Ok(self.message().await?.text)
    }
}

/// Extracts the type and text of a `T32_GetMessage` response.
///
/// Per the official `T32_GetMessage` (`hremote.c`), the response payload holds
/// a four-byte little-endian `uint32_t` message type at offset 0 and the
/// NUL-terminated message text at offset 4. The C API copies the type into a
/// `uint16_t`, so the value is truncated to its low 16 bits. A payload
/// shorter than four bytes has no type field (`kind = 0`), and its text
/// starts at offset 0.
fn decode_message(payload: &[u8]) -> RemoteMessage {
    let (kind, text) = if payload.len() >= 4 {
        let raw = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
        (raw as u16, &payload[4..])
    } else {
        (0, payload)
    };
    let end = text
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(text.len());
    RemoteMessage {
        kind,
        text: String::from_utf8_lossy(&text[..end]).into_owned(),
    }
}
