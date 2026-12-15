// SPDX-License-Identifier: Apache-2.0

//! Window tools: `get_window_content`.
//!
//! The tool opens (or brings to front) the window named by the PRACTICE
//! `command` and reads up to `requested` bytes of its text, starting at
//! `offset`. The `print_code` selects the text format (ASCII, ASCII with
//! explicit spaces, ASCII with prompt, CSV, XML). Truncation is reported so
//! callers can page with a new offset.

use serde_json::{Value, json};

use crate::error::Error;
use crate::tools::args::Args;
use crate::tools::{ToolContext, ToolDef, ToolFuture, ToolOutput};

const WINDOW_COMMAND_MAX: usize = 240;
const WINDOW_DEFAULT_REQUESTED: i64 = 4096;
/// One Remote API frame carries at most ~16.6 KB of window text
/// (`MAX_FRAME_BODY`), so a larger request can only produce an oversized
/// single-frame reply — a protocol violation that closes the connection.
/// The request is clamped to what one frame can return; `truncated` then
/// drives paging with `offset`.
const WINDOW_REQUESTED_MAX: i64 = 16000;

/// Map a `print_code` name to its official numeric value.
///
/// Code: `ascii` 0x41, `asciie` 0x42, `asciip` 0x43, `csv` 0x44, `xml` 0x45.
pub fn print_code_value(name: &str) -> Option<u32> {
    match name {
        "ascii" => Some(0x41),
        "asciie" => Some(0x42),
        "asciip" => Some(0x43),
        "csv" => Some(0x44),
        "xml" => Some(0x45),
        _ => None,
    }
}

/// Map a numeric print code back to its canonical name for the result.
pub fn print_code_name(code: u32) -> &'static str {
    match code {
        0x41 => "ascii",
        0x42 => "asciie",
        0x43 => "asciip",
        0x44 => "csv",
        0x45 => "xml",
        _ => "ascii",
    }
}

/// Read the text content of a TRACE32 window.
pub fn get_window_content(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let command = args.required_s("get_window_content", "command")?;
        if command.len() > WINDOW_COMMAND_MAX {
            return Err(Error::InvalidArgument(
                "get_window_content requires 'command' no longer than 240 bytes".to_owned(),
            ));
        }

        let requested_value = args.i64("requested").unwrap_or(WINDOW_DEFAULT_REQUESTED);
        if !(1..=65535).contains(&requested_value) {
            return Err(Error::InvalidArgument(
                "get_window_content requires 'requested' between 1 and 65535".to_owned(),
            ));
        }
        let offset = args.i64("offset").unwrap_or(0).max(0);
        if offset > u32::MAX as i64 {
            return Err(Error::InvalidArgument(
                "get_window_content 'offset' must be between 0 and 4294967295".to_owned(),
            ));
        }
        let code = args.s("print_code").unwrap_or_else(|| "ascii".to_owned());
        let Some(print_code) = print_code_value(&code) else {
            return Err(Error::InvalidArgument(
                "get_window_content 'print_code' must be one of ascii, asciie, asciip, csv, xml"
                    .to_owned(),
            ));
        };

        let requested = requested_value.min(WINDOW_REQUESTED_MAX);

        let (text, bytes_read) = client
            .window_content(&command, requested as u32, offset as u32, print_code)
            .await?;
        // Truncation needs at least one byte read: an empty window must not
        // report truncation just because requested=1 makes the bare
        // comparison `bytes_read >= requested - 1` trivially true.
        let truncated = bytes_read > 0 && bytes_read >= (requested as u32).saturating_sub(1);
        Ok(ToolOutput::Json(json!({
            "command": command,
            "offset": offset,
            "print_code": print_code_name(print_code),
            "text": text,
            "bytes_read": bytes_read,
            "truncated": truncated,
        })))
    })
}

/// The window tools.
pub fn tools() -> Vec<ToolDef> {
    vec![ToolDef {
        name: "get_window_content",
        handler: get_window_content,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn print_code_values_follow_the_official_table() {
        assert_eq!(print_code_value("ascii"), Some(0x41));
        assert_eq!(print_code_value("asciie"), Some(0x42));
        assert_eq!(print_code_value("asciip"), Some(0x43));
        assert_eq!(print_code_value("csv"), Some(0x44));
        assert_eq!(print_code_value("xml"), Some(0x45));
        assert_eq!(print_code_value("yaml"), None);
        assert_eq!(print_code_value(""), None);
    }

    #[test]
    fn print_code_names_round_trip() {
        assert_eq!(print_code_name(0x41), "ascii");
        assert_eq!(print_code_name(0x42), "asciie");
        assert_eq!(print_code_name(0x43), "asciip");
        assert_eq!(print_code_name(0x44), "csv");
        assert_eq!(print_code_name(0x45), "xml");
        assert_eq!(print_code_name(0x99), "ascii", "unknown codes default");
    }
}
