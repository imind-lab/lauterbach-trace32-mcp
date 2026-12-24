// SPDX-License-Identifier: Apache-2.0

//! Message-area scanning for script-abort detection.

/// Upper bound on `T32_GetMessage` reads after a script completes.
///
/// T32 reports a script abort only through the message area (the `DO`
/// command itself answers with an RCL success; `api_remote_c.pdf` `T32_Cmd`:
/// "Errors caused while executing the command are not reported … use the
/// call `T32_GetMessage()` and check the message type"). `0x76` has
/// current-line semantics on R.2023.02 (live-verified: consecutive reads
/// keep returning the same line until it is cleared), so the sentinel may
/// stay invisible for many reads while older lines repeat. The bound keeps
/// a stale or busy message area from stalling the tool; reaching it without
/// a verdict counts as success (documented in `docs/tool-spec.md`).
pub const SCRIPT_MESSAGE_DRAIN_CAP: usize = 512;

/// Message-type bits that mark an error line: `2` (Error) | `16` (Error
/// Information).
///
/// The official `T32_GetMessage` types (`api_remote_c.pdf`, R.2023.02) are a
/// combinable `uint16_t` bitmask: `0` OK (the message text must be ignored),
/// `1` General Information, `2` Error, `8` Status Information, `16` Error
/// Information, `32` Temporary Display, `64` Temporary Information. There is
/// no separate Warning bit, and only `2` and `16` abort a script; unknown
/// bits alone are not aborts either. The audit table lives in
/// `docs/message-channel-audit.md` §2.
pub const MESSAGE_ERROR_TYPE_BITS: u16 = 2 | 16;

/// Whether an official `T32_GetMessage` type is an error: bit `2` (Error) or
/// bit `16` (Error Information) set.
///
/// The types are a combinable bitmask, so combinations that include either
/// error bit (`18`, `26`, `2 | 64`, ...) abort; `0`/`1`/`8`/`32`/`64` and
/// unknown bits alone do not (see `docs/message-channel-audit.md` §2).
pub fn is_error_typed(kind: u16) -> bool {
    kind & MESSAGE_ERROR_TYPE_BITS != 0
}

/// State of the post-script message-area scan (pure; unit-tested).
#[derive(Debug, Default)]
pub struct ScriptMessageScan {
    /// Whether the sentinel line has been read; lines read before it belong
    /// to older activity and are ignored.
    pub seen_sentinel: bool,
    /// Distinct error lines read after the sentinel, in first-seen order.
    pub errors: Vec<String>,
}

/// Record one message-area line read after a `DO` completed.
///
/// Lines before the sentinel are dropped. After the sentinel, every line
/// whose type has an error bit set contributes its trimmed text; exact
/// duplicates (T32 returns each line once per open AREA window) and blank
/// lines are skipped.
pub fn scan_script_message(scan: &mut ScriptMessageScan, sentinel: &str, kind: u16, text: &str) {
    if !scan.seen_sentinel {
        if text == sentinel {
            scan.seen_sentinel = true;
        }
        return;
    }
    if !is_error_typed(kind) {
        return;
    }
    let trimmed = text.trim();
    if trimmed.is_empty() || scan.errors.iter().any(|error| error == trimmed) {
        return;
    }
    scan.errors.push(trimmed.to_owned());
}
