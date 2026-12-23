// SPDX-License-Identifier: Apache-2.0

use std::time::Duration;

use serde_json::Value;

use crate::error::{ApiFamily, Error, Result};
use crate::model::decode_eval_result;
use crate::rcl::status::status_error;
use crate::wire::{RequestFormat, Response};

use super::{
    COMMAND_EXECUTE_PRACTICE, MAX_PACKET_SIZE, PRACTICE_EXECUTE_COMMAND, PRACTICE_EXECUTE_FUNCTION,
    PRACTICE_STATE, PRACTICE_STOP, RclClient, ensure_success,
};

impl RclClient {
    /// Executes one PRACTICE command and returns its error text.
    ///
    /// `T32_ExecuteCommand` runs under the client's configured timeout; use
    /// [`Self::execute_with_timeout`] to override it (or to wait without a
    /// deadline).
    pub async fn execute(&mut self, cmd: &str) -> Result<String> {
        self.execute_with_timeout(cmd, Some(self.timeout)).await
    }

    /// Executes one PRACTICE command under an explicit timeout.
    ///
    /// `None` means "no deadline" (a far-future deadline, so the transport
    /// signatures stay unchanged). `Some(Duration::ZERO)` is fire-and-forget:
    /// the command is still transmitted under a short send grace period, but
    /// no response is waited for or required (tool-spec `run_practice_script`
    /// `≤0 → 0 超时，不等待完成`). Status errors use the `Command` family.
    pub async fn execute_with_timeout(
        &mut self,
        cmd: &str,
        timeout: Option<Duration>,
    ) -> Result<String> {
        self.execute_family(ApiFamily::Command, cmd, timeout).await
    }

    /// Executes one PRACTICE command with status errors in the `Practice`
    /// family (used for macro declarations, assignments, and CMM scripts).
    pub async fn execute_practice(&mut self, cmd: &str) -> Result<String> {
        self.execute_practice_with_timeout(cmd, Some(self.timeout))
            .await
    }

    /// [`Self::execute_practice`] under an explicit timeout.
    pub async fn execute_practice_with_timeout(
        &mut self,
        cmd: &str,
        timeout: Option<Duration>,
    ) -> Result<String> {
        self.execute_family(ApiFamily::Practice, cmd, timeout).await
    }

    /// Evaluates a PRACTICE expression and decodes the typed result.
    ///
    /// Status errors use the `Function` family.
    pub async fn evaluate(&mut self, expr: &str) -> Result<Value> {
        self.evaluate_family(ApiFamily::Function, expr).await
    }

    /// Shared `T32_ExecuteCommand` path with an operation family and timeout.
    async fn execute_family(
        &mut self,
        family: ApiFamily,
        cmd: &str,
        timeout: Option<Duration>,
    ) -> Result<String> {
        let (payload, format) = text_request(cmd);
        let response = self
            .transact_with_timeout(
                COMMAND_EXECUTE_PRACTICE,
                PRACTICE_EXECUTE_COMMAND,
                payload,
                format,
                timeout,
            )
            .await?;
        let response = practice_success(family, response)?;
        Ok(function_result_text(&response.payload).unwrap_or_default())
    }

    /// Shared `T32_ExecuteFunction` path with an operation family.
    async fn evaluate_family(&mut self, family: ApiFamily, expr: &str) -> Result<Value> {
        let (payload, format) = text_request(expr);
        let response = self
            .transact(
                COMMAND_EXECUTE_PRACTICE,
                PRACTICE_EXECUTE_FUNCTION,
                payload,
                format,
            )
            .await?;
        let response = practice_success(family, response)?;
        decode_function_result(family, &response.payload)
    }

    /// Stop the running PRACTICE state machine.
    ///
    /// Sends `0x72/0x00` (`T32_Stop`) with an empty payload. Useful to break
    /// out of a long-running `run_practice_script`. A stopped script leaves
    /// the target in whatever state it reached; there is no resume. The
    /// official `T32_Stop` returns "0 or 1 for ok", so status 1 is success.
    pub async fn stop_practice(&mut self) -> Result<()> {
        let response = self
            .transact(
                COMMAND_EXECUTE_PRACTICE,
                PRACTICE_STOP,
                Vec::new(),
                RequestFormat::Compact,
            )
            .await?;
        if response.status > 1 {
            return Err(status_error(ApiFamily::State, &response));
        }
        Ok(())
    }

    /// Query whether the PRACTICE state machine is running.
    ///
    /// Sends `0x72/0x03` (`T32_GetPracticeState`) with an empty payload; the
    /// single response byte is the running flag.
    pub async fn practice_state(&mut self) -> Result<bool> {
        let response = self
            .transact(
                COMMAND_EXECUTE_PRACTICE,
                PRACTICE_STATE,
                Vec::new(),
                RequestFormat::Compact,
            )
            .await?;
        match ensure_success(ApiFamily::State, response)?.payload.first() {
            Some(0) => Ok(false),
            Some(_) => Ok(true),
            None => Err(Error::Api {
                code: 0,
                detail: Some("empty practice_state response".to_owned()),
            }),
        }
    }
}

/// Returns the response on success, or the structured PRACTICE error.
///
/// `0x72/0x04` and `0x72/0x05` responses keep their layout on failure
/// (`docs/protocol-spec.md` §3.3 and §3.3.1): the text length is the `u32` at
/// payload offset 4 and the text starts at payload offset 8. Those offsets are
/// relative to the RCL payload, i.e. they are `T32_INBUFFER[8]` and
/// `T32_INBUFFER[12]` in the official C API.
pub(super) fn practice_success(family: ApiFamily, response: Response) -> Result<Response> {
    if response.status == 0 {
        Ok(response)
    } else {
        Err(practice_status_error(family, &response))
    }
}

/// Builds the typed error for a failed `0x04`/`0x05` response.
///
/// The detail is the lossy UTF-8, trimmed text field at payload offset 8, with
/// its length taken from payload offset 4 and clamped to the available bytes.
/// An empty or too-short field falls back to [`status_error`] so the mapping's
/// default text is still produced.
fn practice_status_error(family: ApiFamily, response: &Response) -> Error {
    let payload = &response.payload;
    if payload.len() >= 8 {
        let length = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]) as usize;
        let available = payload.len() - 8;
        let end = 8 + length.min(available);
        let text = String::from_utf8_lossy(&payload[8..end]).trim().to_owned();
        if !text.is_empty() {
            return Error::from_status(family, response.status, Some(text));
        }
    }
    status_error(family, response)
}

/// The compact `len` byte counts command, option, `BufferSize`, text, and NUL:
/// `2 + 4 + text.len() + 1` (`docs/protocol-spec.md` §2.1 and §3.3). Text uses
/// the compact envelope while that value fits its `u8` field.
const COMPACT_TEXT_MAX: usize = 255 - 6 - 1;

/// Builds the payload and wire form shared by `execute` and `evaluate`.
///
/// The payload is `BufferSize:u32 = 2048 | text | NUL`. The compact envelope
/// is used while its length byte fits ([`COMPACT_TEXT_MAX`]); longer text uses
/// `Long16`.
pub(super) fn text_request(text: &str) -> (Vec<u8>, RequestFormat) {
    let mut payload = Vec::with_capacity(5 + text.len());
    payload.extend_from_slice(&MAX_PACKET_SIZE.to_le_bytes());
    payload.extend_from_slice(text.as_bytes());
    payload.push(0);

    let format = if text.len() <= COMPACT_TEXT_MAX {
        RequestFormat::Compact
    } else {
        RequestFormat::Long16
    };
    (payload, format)
}

/// Extracts `(result_type, text)` from an `ExecuteFunction` response.
///
/// Per `docs/protocol-spec.md` §3.3.1, `payload[0..4]` is the result type,
/// `payload[4..8]` the text length, and the text starts at payload offset 8.
/// `None` means fewer than eight fixed bytes were present.
fn function_result(payload: &[u8]) -> Option<(u32, String)> {
    if payload.len() < 8 {
        return None;
    }
    let result_type = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
    let result_size = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]) as usize;
    let available = payload.len() - 8;
    let length = result_size.min(available);
    Some((
        result_type,
        String::from_utf8_lossy(&payload[8..8 + length]).into_owned(),
    ))
}

/// Returns the result text of an `ExecuteCommand` response, or an empty
/// string when the response is too short to carry it.
fn function_result_text(payload: &[u8]) -> Option<String> {
    function_result(payload).map(|(_, text)| text)
}

/// Decodes an `ExecuteFunction` payload through [`decode_eval_result`].
pub(super) fn decode_function_result(family: ApiFamily, payload: &[u8]) -> Result<Value> {
    let (result_type, text) =
        function_result(payload).ok_or_else(|| truncated_function_response(family))?;
    Ok(decode_eval_result(result_type, &text))
}

/// Builds the malformed-response error for the operation family.
fn truncated_function_response(family: ApiFamily) -> Error {
    let message = "truncated function response".to_owned();
    match family {
        ApiFamily::Variable => Error::Variable(message),
        ApiFamily::Practice => Error::Practice(message),
        ApiFamily::Command => Error::Command(message),
        _ => Error::Function(message),
    }
}
