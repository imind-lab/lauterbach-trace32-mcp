// SPDX-License-Identifier: Apache-2.0

//! Snoop tools: `snoop_pc`.
//!
//! CPU-hang diagnosis (user-reported failure mode: a running target that
//! ignores `break_`). The documented SNOOPer workflow — `SNOOPer.Mode PC`,
//! `SNOOPer.Arm`, a short sampling window, `SNOOPer.OFF`, then
//! `SNOOPer.List` — tells the debugger where the target is actually
//! executing, per core, without needing the debug halt request to work.
//! The tool drives that sequence over the same command channel as
//! `run_command`, reads the list through the same window channel as
//! `get_window_content`, and parses it leniently: the header columns
//! observed on the live debugger (record/run/address/cycle/data/symbol/
//! ti.back) name the fields, every record also carries its raw line, and
//! rows whose column count does not match the header are preserved
//! verbatim instead of dropped. The instance lock is held across the whole
//! sequence (including the sampling window) so concurrent calls cannot
//! interleave PRACTICE commands into the capture.

use std::time::Duration;

use serde_json::{Value, json};

use crate::error::Error;
use crate::tools::args::Args;
use crate::tools::window::print_code_value;
use crate::tools::{ToolContext, ToolFuture, ToolOutput};

const SNOOP_MIN_DURATION_SECS: f64 = 0.1;
const SNOOP_MAX_DURATION_SECS: f64 = 60.0;
const SNOOP_DEFAULT_DURATION_SECS: f64 = 2.0;
const SNOOP_DEFAULT_REQUESTED: i64 = 4096;
/// Same bound as `get_window_content`: one Remote API frame carries at
/// most ~16.6 KB of window text. The accepted range stays `1..=16000`
/// (frozen error message), but the value actually sent for this window is
/// clamped to [`SNOOP_SEND_CAP`] below — see that constant's note.
const SNOOP_REQUESTED_MAX: i64 = 16000;

/// Window command that lists the SNOOPer records, and the largest value any
/// read of that window sends.
///
/// Live verification (docs/live-verification-report.md §22.4) crashed T32
/// R.2023.02 on a 16000-byte `SNOOPer.List` window read; the default 4096
/// read is the observed-safe size, so larger `requested` values are clamped
/// for the wire. Both readers of that window — this tool and the generic
/// `get_window_content`, which accepts any PRACTICE window command — share
/// these two constants so the crash path stays closed in both places.
pub const SNOOP_LIST_COMMAND: &str = "SNOOPer.List";
pub const SNOOP_SEND_CAP: i64 = 4096;

/// Parse the text of a `SNOOPer.List` window into header columns and
/// records.
///
/// The shape follows the live-observed window (docs/live-verification-
/// report.md §20 and §22): a `B::SNOOPer.List` echo line, one header line
/// whose first cell is `record`, a `-`/`*` separator, then data rows.
/// Header cells are separated by `*`; live PC-mode record rows always start
/// with the first two separators (`record*run*...`) and the remaining cells
/// line up under the header's column positions. Extra separators can appear
/// inside that region (a populated `symbol` column is preceded by one), so
/// the row is mapped back to the header column names by fixed-width slicing
/// that trims `*` at the cell edges, with the last column (`ti.back`) allowed
/// to run past the header's width to the end of the line. Rows that do not
/// match either layout are kept verbatim with empty `fields`, and the raw
/// line is always part of the record. Without a header line no records are
/// extracted (the caller reports a note).
pub fn parse_snoop_list(text: &str) -> (Vec<String>, Vec<Value>) {
    let mut columns: Vec<String> = Vec::new();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut records: Vec<Value> = Vec::new();
    for line in text.split('\n') {
        let line = line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Separator lines (only '-' and '*') and the window echo line
        // carry no cells.
        if !trimmed.contains('*') || trimmed.chars().all(|c| c == '-' || c == '*') {
            continue;
        }
        let cells: Vec<&str> = line.split('*').map(str::trim).collect();
        if columns.is_empty() {
            // The header names the columns once; its first cell is
            // `record` on the live debugger.
            if cells.first() == Some(&"record") {
                let chars: Vec<char> = line.chars().collect();
                for (start, end) in header_spans(&chars) {
                    let name: String = chars.get(start..end).unwrap_or(&[]).iter().collect();
                    let name = name.trim();
                    if !name.is_empty() {
                        columns.push(name.to_owned());
                        spans.push((start, end));
                    }
                }
            }
            continue;
        }
        let mut cells = cells;
        // A row ending in '*' contributes a trailing empty cell.
        if cells.last() == Some(&"") {
            cells.pop();
        }
        if cells.iter().all(|cell| cell.is_empty()) {
            continue;
        }
        let fields = if cells.len() == columns.len() {
            Some(
                columns
                    .iter()
                    .zip(&cells)
                    .map(|(name, cell)| (name.clone(), Value::from(*cell)))
                    .collect::<serde_json::Map<String, Value>>(),
            )
        } else {
            parse_fixed_width_row(line, &columns, &spans)
        };
        match fields {
            Some(fields) => records.push(json!({"fields": Value::Object(fields), "raw": line})),
            None => records.push(json!({"fields": {}, "raw": line})),
        }
    }
    (columns, records)
}

/// Column ranges of a `*`-delimited table header, in character indices.
fn header_spans(chars: &[char]) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start = 0;
    for (index, ch) in chars.iter().enumerate() {
        if *ch == '*' {
            spans.push((start, index));
            start = index + 1;
        }
    }
    spans.push((start, chars.len()));
    spans
}

/// Map a live PC-mode record row onto the header's columns.
///
/// Live rows look like `-0000007552* 0*              R:0007799C snoop ...
/// 555.238us`: the `record` and `run` cells are separated by `*`, and the
/// address/cycle/data/symbol/ti.back cells sit at the header's column
/// positions. Additional `*` separators can appear inside the remaining
/// region (live-observed 2026-12-16: a populated `symbol` column is preceded
/// by one, landing at the start of the symbol column's header span); they are
/// trimmed from the sliced values. The last column can be wider than its
/// header cell, so it runs to the end of the line. Returns `None` when the
/// row does not have this shape, so the caller keeps the raw line with empty
/// `fields`.
fn parse_fixed_width_row(
    line: &str,
    columns: &[String],
    spans: &[(usize, usize)],
) -> Option<serde_json::Map<String, Value>> {
    if columns.first().map(String::as_str) != Some("record")
        || columns.get(1).map(String::as_str) != Some("run")
        || columns.len() != spans.len()
    {
        return None;
    }
    let chars: Vec<char> = line.chars().collect();
    let cells: Vec<&str> = line.split('*').map(str::trim).collect();
    // At least `record`, `run`, and the remaining region; extra separators
    // inside the region are fine (see the doc comment). The digit checks and
    // the positional record/run reproduction below reject other shapes.
    if cells.len() < 3 {
        return None;
    }
    let record = cells[0];
    let run = cells[1];
    let record_digits = record.strip_prefix('-').unwrap_or(record);
    if record_digits.is_empty() || !record_digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    if !run.is_empty() && !run.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }

    // Rows without the leading sign (`-`) of a negative record are one column
    // narrower, shifting every later cell one character left relative to the
    // header. Align the header spans to the row by the delta between the
    // first `*` separator on each line, so both signed and unsigned rows map
    // onto the same columns.
    let first_header_star = spans.first().map_or(0, |&(_, end)| end);
    let first_row_star = chars.iter().position(|&ch| ch == '*')?;
    let shift = first_row_star as isize - first_header_star as isize;
    let shifted = |bound: usize| -> usize {
        (bound as isize + shift).clamp(0, chars.len() as isize) as usize
    };

    let mut fields = serde_json::Map::new();
    for (index, (name, &(raw_start, header_end))) in columns.iter().zip(spans).enumerate() {
        let start = shifted(raw_start);
        let end = if index == columns.len() - 1 {
            chars.len()
        } else {
            shifted(header_end)
        };
        let value = if start >= end {
            String::new()
        } else {
            chars[start..end].iter().collect::<String>()
        };
        // A live row's separators land inside the sliced cells: the second
        // `*` ends the `run` cell one column before the header's next
        // separator, and (live-observed 2026-12-16) a separator before a
        // populated `symbol` column starts that column's span. Trimming `*`
        // at both ends is a no-op for cells whose value has none.
        let value = value.trim().trim_matches('*').trim().to_owned();
        fields.insert(name.clone(), Value::from(value));
    }
    if fields.get("record").and_then(Value::as_str) != Some(record)
        || fields.get("run").and_then(Value::as_str) != Some(run)
    {
        return None;
    }
    // A row that yields nothing beyond record/run is not a useful capture;
    // treating it as a fixed-width record could mis-map unrelated content.
    let has_rest = fields.iter().any(|(name, value)| {
        name != "record" && name != "run" && value.as_str().is_some_and(|value| !value.is_empty())
    });
    has_rest.then_some(fields)
}

/// Disarms SNOOPer if the sampling future is dropped after arming without a
/// successful `SNOOPer.OFF` (cancellation during the sampling window, an
/// error from OFF, or dropping mid-Arm).
///
/// The cleanup runs as a detached task that re-acquires the instance slot;
/// the cancelled handler's slot guard is released as its locals drop, so the
/// task can send `SNOOPer.OFF` on the same connection. The session identity
/// captured at arm time is re-checked under the slot lock: if the slot was
/// replaced in the meantime (a dead-session redial or an explicit reconnect),
/// the cleanup sends nothing rather than disarming an unrelated session. The
/// identity is advisory only — a mismatch is silent. Failures are ignored:
/// the cleanup is best-effort and must never panic in `Drop`.
struct DisarmOnDrop {
    slot: crate::tools::instance::ClientSlot,
    /// Session identity of the client that armed SNOOPer (see
    /// [`crate::rcl::RclClient::session_id`]); `0` is never a valid id.
    session_id: u64,
    /// Cleared once the successful `SNOOPer.OFF` completes, so a later
    /// cancellation (during the list read) does not disarm again.
    armed: bool,
}

impl DisarmOnDrop {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for DisarmOnDrop {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // Drop must stay panic-free and never block: without a current
        // runtime, or if the cleanup task cannot be spawned, there is no
        // best-effort disarm left; warn and give up.
        let runtime = match tokio::runtime::Handle::try_current() {
            Ok(runtime) => runtime,
            Err(error) => {
                tracing::warn!(
                    "snoop_pc cleanup could not schedule SNOOPer.OFF (no runtime handle): {error}"
                );
                return;
            }
        };
        let slot = self.slot.clone();
        let session_id = self.session_id;
        // `Handle::spawn` returns an infallible `JoinHandle`; a spawn on a
        // live handle cannot fail, so there is no spawn error to report.
        runtime.spawn(async move {
            let mut guard = slot.lock().await;
            if let Some(client) = guard.as_mut() {
                // Only disarm the session that armed; a replacement session
                // in the slot is left alone.
                if client.session_id() == session_id {
                    let _ = client.execute("SNOOPer.OFF").await;
                }
            }
        });
    }
}

/// Sample where a hung target is executing (SNOOPer in PC mode).
pub fn snoop_pc(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let duration_secs = args.f64("duration").unwrap_or(SNOOP_DEFAULT_DURATION_SECS);
        if !(SNOOP_MIN_DURATION_SECS..=SNOOP_MAX_DURATION_SECS).contains(&duration_secs) {
            return Err(Error::InvalidArgument(format!(
                "snoop_pc requires 'duration' between {SNOOP_MIN_DURATION_SECS} and \
                 {SNOOP_MAX_DURATION_SECS} seconds"
            )));
        }
        let requested = args.i64("requested").unwrap_or(SNOOP_DEFAULT_REQUESTED);
        if !(1..=SNOOP_REQUESTED_MAX).contains(&requested) {
            return Err(Error::InvalidArgument(format!(
                "snoop_pc requires 'requested' between 1 and {SNOOP_REQUESTED_MAX} bytes"
            )));
        }

        client.execute("SNOOPer.Mode PC").await?;
        // Armed from the moment the Arm request is sent: a cancellation
        // during the Arm exchange or the sampling window, or a failing OFF,
        // must still turn SNOOPer off once the slot lock is released. The
        // session identity is captured before arming so the cleanup only
        // disarms this session (see `DisarmOnDrop`).
        let session_id = client.session_id();
        let mut disarm = DisarmOnDrop {
            slot: context.client.clone(),
            session_id,
            armed: true,
        };
        client.execute("SNOOPer.Arm").await?;
        tokio::time::sleep(Duration::from_millis((duration_secs * 1000.0) as u64)).await;
        client.execute("SNOOPer.OFF").await?;
        disarm.disarm();

        let print_code = print_code_value("ascii").expect("ascii is a valid print code");
        let send_requested = requested.min(SNOOP_SEND_CAP);
        let (text, bytes_read) = client
            .window_content(SNOOP_LIST_COMMAND, send_requested as u32, 0, print_code)
            .await?;
        let truncated = bytes_read > 0 && bytes_read >= (send_requested as u32).saturating_sub(1);

        let (columns, records) = parse_snoop_list(&text);
        let mut result = json!({
            "mode": "PC",
            "duration_ms": (duration_secs * 1000.0) as u64,
            "columns": columns,
            "records": records,
            "bytes_read": bytes_read,
            "truncated": truncated,
        });
        if result["records"].as_array().is_none_or(Vec::is_empty) {
            result["note"] = json!(
                "no SNOOPer records were captured; the target may be down or halted, or the device may not support SNOOPer (check get_state)"
            );
        }
        Ok(ToolOutput::Json(result))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = "     record*run*address                *cycle  *data            *symbol                         *ti.back";

    fn window(rows: &[&str]) -> String {
        let mut text = String::from("B::SNOOPer.List\r\n");
        text.push_str(HEADER);
        text.push_str("\r\n-***********\r\n");
        for row in rows {
            text.push_str(row);
            text.push_str("\r\n");
        }
        text
    }

    #[test]
    fn parse_extracts_header_columns_and_field_cells() {
        let text = window(&["        1*RUN*0x000000000040048C*  4231*0x0*main  *0x480"]);
        let (columns, records) = parse_snoop_list(&text);
        assert_eq!(
            columns,
            [
                "record", "run", "address", "cycle", "data", "symbol", "ti.back"
            ]
        );
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["fields"]["address"], json!("0x000000000040048C"));
        assert_eq!(records[0]["fields"]["symbol"], json!("main"));
        assert_eq!(
            records[0]["raw"],
            json!("        1*RUN*0x000000000040048C*  4231*0x0*main  *0x480")
        );
    }

    #[test]
    fn parse_aligns_unsigned_records_to_the_header_columns() {
        // An unsigned record has one fewer leading character than the signed
        // live rows, shifting every subsequent column left by one. The
        // header spans must be shifted by the first `*` delta so the fields
        // do not bleed into the next column.
        let text = window(&["0000007552* 0*              R:0007799C snoop"]);
        let (columns, records) = parse_snoop_list(&text);
        assert_eq!(columns.len(), 7);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["fields"]["record"], json!("0000007552"));
        assert_eq!(records[0]["fields"]["run"], json!("0"));
        assert_eq!(records[0]["fields"]["address"], json!("R:0007799C"));
        assert_eq!(records[0]["fields"]["cycle"], json!("snoop"));
        assert_eq!(records[0]["fields"]["data"], json!(""));
        assert_eq!(records[0]["fields"]["symbol"], json!(""));
        assert_eq!(records[0]["fields"]["ti.back"], json!(""));
    }

    #[test]
    fn parse_skips_empty_rows_and_the_separator() {
        let text = window(&["           *", "           *"]);
        let (columns, records) = parse_snoop_list(&text);
        assert_eq!(columns.len(), 7);
        assert!(records.is_empty());
    }

    #[test]
    fn parse_keeps_mismatched_rows_verbatim() {
        let text = window(&["  unexpected row without cells", "  1*RUN*0x40"]);
        let (columns, records) = parse_snoop_list(&text);
        assert_eq!(columns.len(), 7);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["fields"], json!({}));
        assert_eq!(records[0]["raw"], json!("  1*RUN*0x40"));
    }

    #[test]
    fn parse_without_a_header_returns_no_records() {
        let text = "B::SNOOPer.List\r\n     other*layout\r\n";
        let (columns, records) = parse_snoop_list(text);
        assert!(columns.is_empty());
        assert!(records.is_empty());
    }

    #[test]
    fn parse_maps_the_live_running_state_pc_rows() {
        // Verbatim rows captured from the live debugger (Cortex-A53 pair,
        // PC mode, 2026-12-15; docs/live-verification-report.md section 22).
        let text = window(&[
            "-0000007552* 0*              R:0007799C snoop",
            "-0000007550* 0*              R:0007799C snoop                                                     555.238us",
            "-0000007549* 1*              R:000779A8 snoop                                                     548.660us",
        ]);
        let (columns, records) = parse_snoop_list(&text);
        assert_eq!(
            columns,
            [
                "record", "run", "address", "cycle", "data", "symbol", "ti.back"
            ]
        );
        assert_eq!(records.len(), 3);
        assert_eq!(records[0]["fields"]["record"], json!("-0000007552"));
        assert_eq!(records[0]["fields"]["run"], json!("0"));
        assert_eq!(records[0]["fields"]["address"], json!("R:0007799C"));
        assert_eq!(records[0]["fields"]["cycle"], json!("snoop"));
        assert_eq!(records[0]["fields"]["data"], json!(""));
        assert_eq!(records[0]["fields"]["symbol"], json!(""));
        assert_eq!(records[0]["fields"]["ti.back"], json!(""));
        assert_eq!(
            records[0]["raw"],
            json!("-0000007552* 0*              R:0007799C snoop")
        );
        assert_eq!(records[1]["fields"]["ti.back"], json!("555.238us"));
        assert_eq!(records[2]["fields"]["run"], json!("1"));
        assert_eq!(records[2]["fields"]["ti.back"], json!("548.660us"));
        assert_eq!(
            records[2]["raw"],
            json!(
                "-0000007549* 1*              R:000779A8 snoop                                                     548.660us"
            )
        );
    }

    #[test]
    fn parse_maps_live_rows_with_populated_symbol() {
        // Verbatim rows captured from the live debugger (Cortex-A53 pair,
        // PC mode, 2026-12-16; docs/live-verification-report.md section 23):
        // with the symbol column populated the row carries a third `*`
        // separator before the symbol, and that separator lands at the start
        // of the symbol column's header span.
        let text = window(&[
            "-0000002000* 0*              R:00200800 snoop                    *aer_rec_count_list_ctrl+0x1080",
            "-0000001999* 1*              R:00200800 snoop                    *aer_rec_count_list_ctrl+0x1080",
            "-0000001998* 0*              R:00200800 snoop                    *aer_rec_count_list_ctrl+0x1080  552.942us",
        ]);
        let (columns, records) = parse_snoop_list(&text);
        assert_eq!(
            columns,
            [
                "record", "run", "address", "cycle", "data", "symbol", "ti.back"
            ]
        );
        assert_eq!(records.len(), 3);
        assert_eq!(records[0]["fields"]["record"], json!("-0000002000"));
        assert_eq!(records[0]["fields"]["run"], json!("0"));
        assert_eq!(records[0]["fields"]["address"], json!("R:00200800"));
        assert_eq!(records[0]["fields"]["cycle"], json!("snoop"));
        assert_eq!(records[0]["fields"]["data"], json!(""));
        assert_eq!(
            records[0]["fields"]["symbol"],
            json!("aer_rec_count_list_ctrl+0x1080")
        );
        assert_eq!(records[0]["fields"]["ti.back"], json!(""));
        assert_eq!(records[1]["fields"]["run"], json!("1"));
        assert_eq!(
            records[1]["fields"]["symbol"],
            json!("aer_rec_count_list_ctrl+0x1080")
        );
        assert_eq!(records[2]["fields"]["ti.back"], json!("552.942us"));
        assert_eq!(
            records[0]["raw"],
            json!(
                "-0000002000* 0*              R:00200800 snoop                    *aer_rec_count_list_ctrl+0x1080"
            )
        );
    }
}
