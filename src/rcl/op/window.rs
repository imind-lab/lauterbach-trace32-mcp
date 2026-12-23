// SPDX-License-Identifier: Apache-2.0

use crate::error::{ApiFamily, Error, Result};
use crate::wire::RequestFormat;

use super::{COMMAND_DEVICE, OPTION_WINDOW_CONTENT, RclClient, ensure_success};

impl RclClient {
    /// Read the text content of a opened TRACE32 window.
    ///
    /// Sends `0x74/0x70` (`T32_GetWindowContent`) with the requested byte
    /// count, offset, print code (`0x41` ASCII, `0x42` ASCII explicit, `0x43`
    /// ASCII with prompt, `0x44` CSV, `0x45` XML) and a NUL-terminated
    /// window-opening PRACTICE command. The response leads with the actual
    /// byte count (clamped to `requested - 1` by the server); the text is
    /// decoded lossily and truncated to that count. Returns the decoded text
    /// together with the actual (clamped) byte count: the lossy conversion
    /// can change the string's byte length, so callers must report the
    /// server's count, not `text.len()`.
    pub async fn window_content(
        &mut self,
        command: &str,
        requested: u32,
        offset: u32,
        print_code: u32,
    ) -> Result<(String, u32)> {
        // The length byte is part of the Compact envelope; a command that
        // does not fit must be an argument error, not a wrapped length that
        // desynchronizes the protocol.
        let length = u8::try_from(15 + command.len()).map_err(|_| {
            Error::InvalidArgument(format!(
                "window command is too long ({} bytes; the RCL length byte allows at most 240)",
                command.len()
            ))
        })?;
        let mut payload = Vec::with_capacity(12 + command.len() + 1);
        payload.extend_from_slice(&requested.to_le_bytes());
        payload.extend_from_slice(&offset.to_le_bytes());
        payload.extend_from_slice(&print_code.to_le_bytes());
        payload.extend_from_slice(command.as_bytes());
        payload.push(0);

        let response = self
            .transact(
                COMMAND_DEVICE,
                OPTION_WINDOW_CONTENT,
                payload,
                RequestFormat::CompactLen(length),
            )
            .await?;
        let response = ensure_success(ApiFamily::State, response)?;

        let actual = if response.payload.len() >= 4 {
            u32::from_le_bytes(response.payload[0..4].try_into().expect("4 bytes"))
        } else {
            0
        };
        // The official `T32_GetWindowContent` clamps the server's count at
        // `requested - 1` when it is `>= requested` (the caller's buffer must
        // keep one byte for the NUL); mirror that so an oversized reply
        // cannot overflow the reported length.
        let actual = if actual >= requested {
            requested.saturating_sub(1)
        } else {
            actual
        };
        // A payload shorter than the count field has no text bytes at all;
        // slicing unconditionally at offset 4 would panic.
        let text_bytes = response.payload.get(4..).unwrap_or(&[]);
        let end = (actual as usize).min(text_bytes.len());
        Ok((
            String::from_utf8_lossy(&text_bytes[..end]).into_owned(),
            actual,
        ))
    }
}
