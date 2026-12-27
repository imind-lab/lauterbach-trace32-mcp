// SPDX-License-Identifier: Apache-2.0

use serde_json::{Map, Value, json};

use crate::error::{Error, Result};
use crate::model::Address;
use crate::rcl::{MAX_PACKET_SIZE, RclClient};
use crate::tools::args::Args;
use crate::tools::{ToolContext, ToolFuture, ToolOutput};
use crate::util::{hex_decode, hex_dump, hex_value, parse_int};

use super::{option_string, plain_address};

/// Hard upper bound for one `search_memory` range, in bytes.
///
/// The scan reads the range in 2048-byte chunks (~8Ki round trips worst case);
/// larger ranges are rejected instead of stalling the shared client mutex.
const MAX_SEARCH_SPAN: u64 = 16 * 1024 * 1024;

/// Upper bound on the decoded `search_memory` pattern.
const MAX_SEARCH_PATTERN_BYTES: usize = 1024 * 1024;

/// Find the first occurrence of `needle` in `haystack`.
///
/// An empty needle never matches (the memory search treats an empty pattern
/// as "not found"), an oversized needle returns `None`, and overlapping
/// matches report their earliest start.
pub fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Parse a `search_memory` boundary.
///
/// The typed address grammar is tried first so access-class forms
/// (`D:0x1000`, `P:0x2000`) resolve to their numeric value instead of
/// silently becoming `0`; any other parse failure maps to `0`, and the `i128`
/// result is truncated to `u64` with Rust's wrapping `as` conversion (so `-1`
/// becomes `u64::MAX`, as documented).
pub fn search_address(text: &str) -> u64 {
    if let Ok(address) = Address::parse(text) {
        return address.value;
    }
    parse_int(text).map_or(0, |value| value as u64)
}

/// Reject `search_memory` ranges too large to scan in one call.
///
/// `end <= start` is not an error here; the caller reports `found=false` for
/// it, matching the frozen contract.
pub fn check_search_span(start: u64, end: u64) -> Result<()> {
    if end.saturating_sub(start) > MAX_SEARCH_SPAN {
        return Err(Error::InvalidArgument(format!(
            "search_memory range is larger than {MAX_SEARCH_SPAN} bytes; \
             narrow start/end or use read_memory for targeted reads"
        )));
    }
    Ok(())
}

/// Reject `search_memory` bounds the Remote API cannot address.
///
/// The memory-read request carries a 32-bit address field, so a start or end
/// above `u32::MAX` can never be served: without this check the first chunk
/// read fails with an opaque error after the scan already started. `search_address`
/// keeps its frozen u64-wrapping parse (`-1` becomes `u64::MAX`); the tool call
/// is what gets rejected, before any read is issued.
pub fn check_search_bounds(start: u64, end: u64) -> Result<()> {
    const MAX_SEARCH_ADDRESS: u64 = u32::MAX as u64;
    if start > MAX_SEARCH_ADDRESS || end > MAX_SEARCH_ADDRESS {
        return Err(Error::InvalidArgument(format!(
            "search_memory bounds must fit the 32-bit Remote API address field \
             (start {start:#x}, end {end:#x}, limit {MAX_SEARCH_ADDRESS:#x}); \
             narrow the range to addresses the debugger can read"
        )));
    }
    Ok(())
}

/// Build the `dump_memory_formatted` result.
pub fn dump_result(address: &str, base: u64, data: &[u8]) -> Value {
    json!({
        "address": address,
        "dump": hex_dump(data, base),
        "length": data.len(),
    })
}

/// Build the `read_string` result, truncating by Unicode scalar values.
///
/// `length` is the byte length of the truncated string (`String::len`), not
/// its character count.
pub fn string_result(address: &str, text: &str, max_length: usize) -> Value {
    let truncated: String = text.chars().take(max_length).collect();
    json!({
        "address": address,
        "length": truncated.len(),
        "string": truncated,
    })
}

/// Read a NUL-terminated C string from target memory.
pub fn read_string(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut connected = context.connected().await?;
        let client = connected.client();

        let args = Args::new(arguments);
        let address_text = args.required_s("read_string", "address")?;
        let address = Address::parse(&address_text)?;
        let max_length = args
            .u64("max_length")
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or(256);

        let value = client
            .evaluate(&format!("Data.STRing(D:0x{:x})", address.value))
            .await?;
        let text = match value {
            Value::String(text) => text,
            other => serde_json::to_string(&other).unwrap_or_default(),
        };
        Ok(ToolOutput::Json(string_result(
            &address.display(),
            &text,
            max_length,
        )))
    })
}

/// Read target memory and render it as a canonical hexdump.
pub fn dump_memory_formatted(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut connected = context.connected().await?;
        let client = connected.client();

        let args = Args::new(arguments);
        let address_text = args.required_s("dump_memory_formatted", "address")?;
        let address = Address::parse(&address_text)?;
        let length = args.u64("length").unwrap_or(256);
        let length = u32::try_from(length)
            .map_err(|_| Error::InvalidArgument("count too large".to_owned()))?;

        let data = client.read_memory(&address, length).await?;
        // The dump's display base is the parsed address value, so an
        // access-class form labels its rows with the real addresses instead
        // of falling back to zero.
        let base = address.value;
        Ok(ToolOutput::Json(dump_result(&address_text, base, &data)))
    })
}

/// Scan `start..end` in [`MAX_PACKET_SIZE`] chunks for the first pattern hit.
///
/// The last `needle.len() - 1` bytes of each window are carried into the next
/// read so a pattern spanning a chunk boundary is still found. Memory read
/// errors propagate.
async fn scan_for_pattern(
    client: &mut RclClient,
    start: u64,
    end: u64,
    needle: &[u8],
) -> Result<Option<u64>> {
    if needle.is_empty() || end <= start {
        return Ok(None);
    }

    let mut address = start;
    let mut carry: Vec<u8> = Vec::new();
    while address < end {
        let remaining = end - address;
        let chunk_len = remaining.min(u64::from(MAX_PACKET_SIZE));
        // `chunk_len` is at most `MAX_PACKET_SIZE`, so this conversion cannot
        // fail; the clamping keeps the function panic-free regardless.
        let chunk_len = u32::try_from(chunk_len).unwrap_or(MAX_PACKET_SIZE);
        let chunk = match client.read_memory(&plain_address(address), chunk_len).await {
            Ok(chunk) => chunk,
            Err(error) => {
                return Err(search_read_error(error, start, end, address, needle.len()));
            }
        };

        let prefix = carry.len() as u64;
        let mut window = std::mem::take(&mut carry);
        window.extend_from_slice(&chunk);
        if let Some(index) = find_subslice(&window, needle) {
            let hit = address.wrapping_sub(prefix).wrapping_add(index as u64);
            return Ok(Some(hit));
        }

        let keep = needle.len() - 1;
        let split = window.len().saturating_sub(keep);
        carry = window.split_off(split);
        if chunk.is_empty() {
            break;
        }
        address = address.wrapping_add(chunk.len() as u64);
    }
    Ok(None)
}

/// Turn a failed scan chunk into an actionable error without changing its
/// error category (so the API-16 bus-error suggestion still applies).
///
/// A scan can run for tens of seconds over the 16 MiB limit before hitting an
/// unmapped address. The old error was only "TRACE32 API error 16: " with no
/// indication that the partial scan had no match and where to continue.
fn search_read_error(
    error: Error,
    start: u64,
    end: u64,
    failed_at: u64,
    needle_len: usize,
) -> Error {
    let scanned = failed_at.saturating_sub(start);
    let total = end.saturating_sub(start);
    let overlap = (needle_len.saturating_sub(1)) as u64;
    let resume = failed_at.saturating_sub(overlap).max(start);
    let suffix = format!(
        "search_memory could not read the chunk starting at {failed_at:#x}: scanned \
         {scanned} of {total} bytes from {start:#x} to {end:#x} before the error. \
         The search is incomplete; do not treat it as a confirmed not-found. If the \
         read failure is transient or the range has a gap, retry with start_address \
         {resume:#x} (it re-reads up to {overlap} bytes before the fault to keep \
         patterns that cross the chunk boundary) and the same end_address, or narrow \
         the range around the inaccessible area."
    );
    match error {
        Error::Api { code, detail } => Error::Api {
            code,
            detail: Some(match detail {
                Some(detail) if !detail.is_empty() => format!("{detail}. {suffix}"),
                _ => suffix,
            }),
        },
        Error::MemoryRead(detail) => Error::MemoryRead(format!("{detail}. {suffix}")),
        Error::Timeout(detail) => Error::Timeout(format!("{detail}. {suffix}")),
        Error::Connection(detail) => Error::Connection(format!("{detail}. {suffix}")),
        other => other,
    }
}

/// Search a memory range for a hexadecimal byte pattern.
pub fn search_memory(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut connected = context.connected().await?;
        let client = connected.client();

        let args = Args::new(arguments);
        let start_text = args.required_s("search_memory", "start_address")?;
        let end_text = args.required_s("search_memory", "end_address")?;
        let pattern = args.required_s("search_memory", "pattern")?;
        let needle = hex_decode(&pattern)?;

        // A giant pattern would drive a full-range scan whose every window
        // comparison costs megabytes; nothing legitimate needs one.
        if needle.len() > MAX_SEARCH_PATTERN_BYTES {
            return Err(Error::InvalidArgument(format!(
                "search_memory 'pattern' must decode to at most {} bytes",
                MAX_SEARCH_PATTERN_BYTES
            )));
        }

        let start = search_address(&start_text);
        let end = search_address(&end_text);
        check_search_span(start, end)?;
        // The Remote API memory-read request carries a 32-bit address field, so
        // a bound above it can never be served; reject before the first chunk
        // read instead of failing mid-scan with an opaque error.
        check_search_bounds(start, end)?;
        // A needle longer than the whole range cannot fit; skipping the
        // scan saves every chunk read of the range.
        let found = if needle.is_empty() || end <= start || needle.len() as u64 > end - start {
            None
        } else {
            scan_for_pattern(client, start, end, &needle).await?
        };

        let mut output = Map::new();
        output.insert("address".to_owned(), option_string(found.map(hex_value)));
        output.insert("found".to_owned(), Value::Bool(found.is_some()));
        output.insert("pattern".to_owned(), Value::String(pattern));
        output.insert(
            "search_range".to_owned(),
            Value::String(format!("{start_text}--{end_text}")),
        );
        Ok(ToolOutput::Json(Value::Object(output)))
    })
}
