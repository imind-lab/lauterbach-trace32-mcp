// SPDX-License-Identifier: Apache-2.0

//! Target-state labels and status-code decoding for the typed RCL client.
//!
//! [`TargetState`] wraps the first payload byte of `T32_GetState`
//! (`0x74/0x10`). Its text labels follow the official `T32_GetState`
//! semantics (`docs/protocol-spec.md` §6.4): `0` is `down`, `1` is
//! `bootstall` (x86 only), `2` is `stopped`, and `3` is `running`; any other
//! value is `state_<n>`.
//!
//! [`status_error`] turns a nonzero-status [`Response`] into a typed
//! [`Error`] using [`Error::from_status`] for operations whose error payload is
//! raw text starting at payload offset 0 (for example ping, state, memory, and
//! message failures). The text before the first NUL, decoded lossily and
//! trimmed, becomes the error detail. The structured PRACTICE `0x72/0x04` and
//! `0x72/0x05` responses instead carry their text at payload offset 8 after a
//! `u32` length at offset 4; `rcl::op` extracts that field itself before
//! calling [`Error::from_status`], so it never goes through [`status_error`].

use crate::error::{ApiFamily, Error};
use crate::wire::Response;

/// A decoded `T32_GetState` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetState(pub u64);

impl TargetState {
    /// The frozen `state_name` label for this value.
    ///
    /// Codes 0-3 follow the official `T32_GetState` semantics; every other
    /// value is `state_<n>`, matching the labels the tools emit
    /// (docs/tool-spec.md).
    pub fn as_str(&self) -> String {
        match self.0 {
            0 => "down".to_owned(),
            1 => "bootstall".to_owned(),
            2 => "stopped".to_owned(),
            3 => "running".to_owned(),
            other => format!("state_{other}"),
        }
    }

    /// Whether execution is stopped (official state `2`), the state in which
    /// memory and register access is safe.
    pub fn is_stopped(&self) -> bool {
        self.0 == 2
    }
}

/// Builds the typed error for a nonzero-status response whose payload is raw
/// text starting at offset 0.
///
/// This covers ping, state, memory, and similar responses. It is not used for
/// `0x72/0x04`/`0x05`, whose structured payload keeps a `u32` length at offset
/// 4 and the text at offset 8; `rcl::op` extracts that field directly.
///
/// `family` resolves the function-specific `90..=93` codes through the
/// operation that produced them (see [`Error::from_status`]). The detail text
/// is taken from the response payload up to the first NUL, interpreted as
/// lossy UTF-8 and trimmed; an empty result leaves the detail absent so the
/// mapping's default text applies.
pub fn status_error(family: ApiFamily, response: &Response) -> Error {
    Error::from_status(family, response.status, detail_text(&response.payload))
}

/// Extracts the NUL-terminated, trimmed detail text from a response payload.
fn detail_text(payload: &[u8]) -> Option<String> {
    let end = payload
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(payload.len());
    let text = String::from_utf8_lossy(&payload[..end]).trim().to_owned();
    if text.is_empty() { None } else { Some(text) }
}
