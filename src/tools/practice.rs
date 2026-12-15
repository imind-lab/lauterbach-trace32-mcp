// SPDX-License-Identifier: Apache-2.0

//! PRACTICE command, function, script, and global-macro tools.
//!
//! `run_command` and `evaluate_function` keep the generic Command/Function
//! operation families; the script and macro tools use the dedicated Practice
//! family so `90..=93` become `PracticeError`. `evaluate_function` adds the
//! AArch64 fallbacks only for a failed `Register(NAME)` whose error mentions
//! `unknown register name` AND whose `CPU()` probe names an AArch64 core:
//! `FP` is retried as `Register(X29)`, and known
//! system registers are read through the SPR access class. A failed fallback
//! returns the original error.
//!
//! Global macros are written through single-line commands — `GLOBAL &<name>`
//! (declaring an already existing macro fails, which is ignored) followed by
//! `&<name>="<value>"` with every double quote doubled, mirroring the
//! official `STRing.ESCapeQuotes` semantics; live-verified on R.2023.02 that
//! single-line definitions really reach the macro table. Reading needs a
//! different path: the single-line command channel never substitutes macro
//! references (`PRINT &x` fails with "operand expected"), so
//! `get_practice_macro` generates a temporary CRLF script whose `DO` prints
//! `mcp-macro=&<name>` and polls the message line for that prefix.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::error::{Error, Result};
use crate::model::script_header::{parse_header, render_args_line, validate_call};
use crate::model::{normalize_register_name, spr_entry};
use crate::rcl::RclClient;
use crate::tools::args::Args;
use crate::tools::register::{spr_read_expression, target_is_aarch64};
use crate::tools::{ToolContext, ToolDef, ToolFuture, ToolOutput};

/// Default bound for `run_practice_script` when no `timeout` argument is
/// given (or it is non-numeric). `run_practice_script` holds the single
/// shared client mutex for its whole duration, so an unbounded default would
/// let one never-ending script block every other tool — including
/// `stop_practice_script`, the documented abort path — indefinitely.
pub const DEFAULT_SCRIPT_TIMEOUT: Duration = Duration::from_secs(300);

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

/// Prefix of the per-call sentinel line pushed before every waited `DO`.
const SCRIPT_SENTINEL_PREFIX: &str = "mcp-script-sentinel-";

/// Process-wide counter making each sentinel line unique across calls.
static SCRIPT_SENTINEL_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Prefix of the value line printed by the generated macro reader script.
pub const MACRO_LINE_PREFIX: &str = "mcp-macro=";

/// How long `get_practice_macro` polls the message line for the reader
/// script's output before giving up (the two-line script finishes in
/// milliseconds on real hardware).
pub const MACRO_POLL_WINDOW: Duration = Duration::from_secs(3);

/// Pause between message-line polls while waiting for the reader script.
const MACRO_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Process-wide counter making each generated reader script unique.
static MACRO_SCRIPT_COUNTER: AtomicU64 = AtomicU64::new(0);

/// The sentinel line text for call number `id` (ids start at 1).
pub fn script_sentinel(id: u64) -> String {
    format!("{SCRIPT_SENTINEL_PREFIX}{id}")
}

/// Allocate the next process-wide script id (ids start at 1).
///
/// The id names the sentinel line and the `%TEMP%` CRLF copy, so both the
/// practice and skill script runners share this counter to keep every
/// generated name unique across concurrent calls.
pub(crate) fn next_script_id() -> u64 {
    SCRIPT_SENTINEL_COUNTER.fetch_add(1, Ordering::Relaxed) + 1
}

/// Whether the buffer contains a bare `\n` (not preceded by `\r`).
///
/// T32 aborts LF-only script files with misleading errors (live-verified on
/// R.2023.02: `GLOBAL &g1=4711` in an LF file fails with "illegal macro
/// name"; a real LF board script from a Linux toolchain never loaded its
/// ELF because the macro assignments parsed wrong).
pub fn has_bare_lf(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .enumerate()
        .any(|(index, byte)| *byte == b'\n' && (index == 0 || bytes[index - 1] != b'\r'))
}

/// Normalize every line ending to CRLF (existing `\r\n` pairs are kept).
pub fn to_crlf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + bytes.len() / 8);
    let mut previous_was_cr = false;
    for &byte in bytes {
        if byte == b'\n' && !previous_was_cr {
            out.push(b'\r');
        }
        out.push(byte);
        previous_was_cr = byte == b'\r';
    }
    out
}

/// Maximum script size the server reads for header validation and CRLF
/// normalization. Larger files are rejected before any contents are read.
pub const MAX_SCRIPT_BYTES: u64 = 16 * 1024 * 1024;

/// Outcome of opening a script path for local inspection.
pub(crate) enum ScriptSource {
    /// A readable regular file within the size cap.
    Read(Vec<u8>),
    /// The path could not be opened (missing, permissions, or another I/O
    /// error). The caller keeps the original path so TRACE32 reports its own
    /// error, matching the frozen "unreadable script is not validated"
    /// behavior.
    Unreadable,
}

/// Reject script paths that are not regular files or exceed the size cap.
fn check_script_metadata(script_path: &Path, metadata: &std::fs::Metadata) -> Result<()> {
    if !metadata.is_file() {
        return Err(Error::InvalidArgument(format!(
            "script path is not a regular file: {}",
            script_path.display()
        )));
    }
    if metadata.len() > MAX_SCRIPT_BYTES {
        return Err(Error::InvalidArgument(format!(
            "script file is too large: {} (limit {MAX_SCRIPT_BYTES} bytes)",
            script_path.display()
        )));
    }
    Ok(())
}

/// Open and read a script without ever blocking on a non-regular file.
///
/// The path is inspected before it is opened: `File::open` on a FIFO with no
/// writer blocks until a writer appears, so the regular-file and size checks
/// must run first. Both checks are repeated through the opened handle so a
/// path swapped between the two steps is never read as a script (a swapped
/// FIFO can still make the open itself block, but no ordinary script path
/// takes that race).
pub(crate) fn read_script_file(script_path: &Path) -> Result<ScriptSource> {
    use std::io::Read as _;

    let metadata = match std::fs::metadata(script_path) {
        Ok(metadata) => metadata,
        Err(_) => return Ok(ScriptSource::Unreadable),
    };
    check_script_metadata(script_path, &metadata)?;

    let mut file = match std::fs::File::open(script_path) {
        Ok(file) => file,
        Err(_) => return Ok(ScriptSource::Unreadable),
    };
    let handle_metadata = match file.metadata() {
        Ok(metadata) => metadata,
        Err(_) => return Ok(ScriptSource::Unreadable),
    };
    check_script_metadata(script_path, &handle_metadata)?;

    let mut bytes = Vec::new();
    if (&mut file)
        .take(MAX_SCRIPT_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return Ok(ScriptSource::Unreadable);
    }
    if bytes.len() as u64 > MAX_SCRIPT_BYTES {
        return Err(Error::InvalidArgument(format!(
            "script file is too large: {} (limit {MAX_SCRIPT_BYTES} bytes)",
            script_path.display()
        )));
    }
    Ok(ScriptSource::Read(bytes))
}

/// Create a fresh temporary script with `create_new` (O_EXCL on Unix).
///
/// The name carries the process id, the per-process script id, and a
/// nanosecond nonce, so two server processes cannot collide and a
/// pre-created file or symlink at any predictable name is never followed or
/// truncated: `create_new` fails instead.
fn write_temp_script(
    prefix: &str,
    id: u64,
    contents: &[u8],
) -> std::io::Result<std::path::PathBuf> {
    use std::io::Write as _;

    let dir = std::env::temp_dir();
    for attempt in 0..8u32 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let path = dir.join(format!(
            "{prefix}-{}-{id}-{nanos}-{attempt}.cmm",
            std::process::id()
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                if let Err(error) = file.write_all(contents) {
                    let _ = std::fs::remove_file(&path);
                    return Err(error);
                }
                return Ok(path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not create a unique temporary script",
    ))
}

/// Removes a temporary script copy when dropped (never in fire-and-forget
/// mode, where T32 may still be reading the file).
pub(crate) struct TempScript(pub(crate) Option<std::path::PathBuf>);

impl Drop for TempScript {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Everything a script call needs to know before the instance lock is taken.
pub(crate) struct PreparedScript {
    /// The path text placed after `DO` (already quoted by the skill tool).
    pub do_path: String,
    /// Rendered `script_args` suffix (empty or leading space).
    pub args_suffix: String,
    /// The CRLF copy to remove once the `DO` has completed.
    pub temp_copy: Option<std::path::PathBuf>,
}

/// The frozen `strict` policy rejection for a skill script.
pub(crate) fn strict_policy_error(report_name: &str) -> Error {
    Error::ScriptPolicy(format!(
        "script '{report_name}' is disabled by the 'strict' execution policy: declare \
         \"strict\": true in its header"
    ))
}

/// Enforce the strict header gate against already-read script bytes.
fn require_strict_source(source: &ScriptSource, report_name: &str) -> Result<()> {
    match source {
        ScriptSource::Unreadable => Err(strict_policy_error(report_name)),
        ScriptSource::Read(bytes) => match parse_header(bytes) {
            Err(error) => Err(Error::InvalidArgument(error)),
            Ok(Some(header)) if header.strict => Ok(()),
            Ok(_) => Err(strict_policy_error(report_name)),
        },
    }
}

/// Validate `script_args` against the script's header and render the DO
/// argument suffix.
///
/// A script the server cannot read is not parsed or validated: the server
/// and the script may not share a filesystem, so the call proceeds as if
/// `script_args` were absent (behavior frozen by `docs/tool-spec.md`
/// §脚本头部声明式校验). A readable script is parsed and the call validated;
/// every failure becomes `ValueError` (`Invalid arguments: ...`) with the
/// frozen messages from §稳定文本.
fn script_arguments_suffix(source: &ScriptSource, args: &Map<String, Value>) -> Result<String> {
    let ScriptSource::Read(bytes) = source else {
        return Ok(String::new());
    };
    let header = parse_header(bytes).map_err(Error::InvalidArgument)?;
    let pairs = validate_call(header.as_ref(), args).map_err(Error::InvalidArgument)?;
    let line = render_args_line(&pairs);
    if line.is_empty() {
        Ok(String::new())
    } else {
        Ok(format!(" {line}"))
    }
}

/// Prepare the strict gate, declarative arguments, and the LF-normalized
/// `DO` path from an already-read script.
///
/// This is pure apart from writing the CRLF copy and must run before the
/// instance lock is taken (callers run it on `spawn_blocking`).
pub(crate) fn prepare_script(
    source: &ScriptSource,
    script_text: &str,
    id: u64,
    script_args: Option<&Map<String, Value>>,
    require_strict: bool,
    report_name: &str,
) -> Result<PreparedScript> {
    if require_strict {
        require_strict_source(source, report_name)?;
    }
    let args_suffix = match script_args {
        Some(script_args) => script_arguments_suffix(source, script_args)?,
        None => String::new(),
    };
    let (do_path, temp_copy) = match source {
        ScriptSource::Unreadable => (script_text.to_owned(), None),
        ScriptSource::Read(bytes) if !has_bare_lf(bytes) => (script_text.to_owned(), None),
        ScriptSource::Read(bytes) => {
            // T32 aborts LF-only scripts (live-verified); run a CRLF copy.
            // A failed copy falls back to the original path so T32 keeps
            // reporting its own errors.
            match write_temp_script("t32-mcp-script", id, &to_crlf(bytes)) {
                Ok(path) => (path.display().to_string(), Some(path)),
                Err(_) => (script_text.to_owned(), None),
            }
        }
    };
    Ok(PreparedScript {
        do_path,
        args_suffix,
        temp_copy,
    })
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

/// Hard upper bound for a single blocking tool-call timeout.
///
/// `run_until` polls the target state and `run_practice_script` waits for
/// the script while holding the single shared client mutex; an absurd
/// numeric argument (`1e300`, `inf`) must not translate into a ~100-year
/// lock on every other tool. Any timeout that exceeds — or saturates beyond
/// `Duration`'s range into — this bound clamps to it.
pub const MAX_TOOL_TIMEOUT: Duration = Duration::from_secs(3600);

/// Convert a PRACTICE numeric argument into a bounded timeout.
///
/// JSON numbers and numeric strings (trimmed, like the `run_until_timeout`
/// sibling and the `Args` number accessors) count; absent or non-numeric
/// values fall back to [`DEFAULT_SCRIPT_TIMEOUT`]. Non-positive and NaN
/// values become [`Duration::ZERO`] (do not wait for completion), and values
/// beyond `Duration`'s range saturate to [`Duration::MAX`] before clamping
/// to [`MAX_TOOL_TIMEOUT`].
pub fn practice_script_timeout(timeout: Option<&Value>) -> Option<Duration> {
    let seconds = match timeout {
        Some(Value::Number(number)) => match number.as_f64() {
            Some(seconds) => seconds,
            None => return Some(DEFAULT_SCRIPT_TIMEOUT),
        },
        Some(Value::String(text)) => match text.trim().parse::<f64>() {
            Ok(seconds) => seconds,
            Err(_) => return Some(DEFAULT_SCRIPT_TIMEOUT),
        },
        _ => return Some(DEFAULT_SCRIPT_TIMEOUT),
    };
    Some(duration_from_seconds(seconds))
}

/// Convert a duration in seconds to the saturated, clamped [`Duration`] form.
///
/// Non-positive and NaN values become [`Duration::ZERO`]; anything above
/// [`MAX_TOOL_TIMEOUT`] (including values beyond `Duration`'s range, which
/// saturate to [`Duration::MAX`]) clamps to [`MAX_TOOL_TIMEOUT`]. The two
/// blocking composite tools (`run_until`, `run_practice_script`) hold the
/// shared client mutex for the whole timeout, so the upper bound keeps one
/// call from stalling every other tool.
pub(crate) fn duration_from_seconds(seconds: f64) -> Duration {
    if seconds.is_nan() || seconds <= 0.0 {
        return Duration::ZERO;
    }
    Duration::try_from_secs_f64(seconds)
        .unwrap_or(Duration::MAX)
        .min(MAX_TOOL_TIMEOUT)
}

/// Double every double quote in a macro value.
///
/// PRACTICE's `STRing.ESCapeQuotes` escapes a quote by repeating it, so a
/// value assigned inside a quoted literal must have `"` replaced with `""`.
pub fn escape_quotes(value: &str) -> String {
    value.replace('"', "\"\"")
}

/// Extract `NAME` from a `Register(NAME)` expression.
///
/// The comparison ignores ASCII case and all whitespace, matching the frozen
/// `evaluate_function` fallback rule. Anything else, including an empty name,
/// returns `None`; the name itself keeps its original spelling.
pub fn register_name(expression: &str) -> Option<String> {
    let compact: String = expression
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect();
    let lower = compact.to_ascii_lowercase();
    let inner = lower.strip_prefix("register(")?.strip_suffix(')')?;
    if inner.is_empty() || inner.contains('(') || inner.contains(')') {
        return None;
    }
    Some(compact[9..compact.len() - 1].to_owned())
}

/// Extract a global macro's value from the reader script's message line.
///
/// The generated script prints `mcp-macro=<value>`; the value is everything
/// after that prefix, trimmed.
pub fn macro_line_value(line: &str) -> Option<String> {
    line.trim()
        .strip_prefix(MACRO_LINE_PREFIX)
        .map(|value| value.trim().to_owned())
}

/// Whether `name` is a safe PRACTICE macro name.
///
/// The name is embedded verbatim into PRACTICE commands and the generated
/// reader script, so only ASCII letters, digits, and underscore are allowed;
/// anything else could inject script source.
pub fn is_valid_macro_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

/// Body of the generated macro reader script.
///
/// Live-verified on R.2023.02: macro references are substituted only inside
/// DO scripts (never on the single-line command channel), and T32 aborts
/// LF-only script files, so the body must use CRLF line endings and must
/// reference the macro inside the quoted `PRINT` argument.
pub fn macro_reader_script(name: &str) -> String {
    format!("PRINT \"{MACRO_LINE_PREFIX}&{name}\"\r\nENDDO\r\n")
}

/// Whether `line` is the reader script's output for an *undefined* macro.
///
/// Live-verified on R.2023.02: referencing an undefined macro inside a
/// quoted `PRINT` argument does not raise a script error — the `&name` text
/// is printed literally, so `mcp-macro=&<name>` means "no such macro".
pub fn is_unsubstituted_macro_line(line: &str, name: &str) -> bool {
    macro_line_value(line).is_some_and(|value| value == format!("&{name}"))
}

/// The frozen `evaluate_function` `FP` alias note.
pub fn alias_note(name: &str, real: &str, expression: &str) -> String {
    format!("{name} is the AArch64 alias of {real} (frame pointer); read as '{expression}'.")
}

/// The frozen `evaluate_function` SPR fallback note.
pub fn spr_fallback_note(name: &str, expression: &str) -> String {
    format!(
        "Register({name}) is not in the T32 register window (CPU/FPU/VPU only); read via \
         the SPR access class '{expression}' (MRS encoding)."
    )
}

/// Whether a failed evaluation should trigger the AArch64 fallbacks.
fn mentions_unknown_register(error: &Error) -> bool {
    error
        .to_string()
        .to_lowercase()
        .contains("unknown register name")
}

/// Evaluate a function expression and apply the AArch64 alias/SPR fallbacks.
async fn evaluate_function_value(client: &mut RclClient, function: &str) -> Result<Value> {
    match client.evaluate(function).await {
        Ok(result) => Ok(json!({"function": function, "result": result})),
        Err(original) => {
            if !mentions_unknown_register(&original) {
                return Err(original);
            }
            let Some(name) = register_name(function) else {
                return Err(original);
            };
            // The alias/SPR fallbacks only exist on AArch64 targets; gate
            // them on a CPU() probe so non-AArch64 targets keep the plain
            // "unknown register name" error.
            if !target_is_aarch64(client).await {
                return Err(original);
            }

            if let Some(real) = normalize_register_name(&name) {
                let expression = format!("Register({real})");
                return match client.evaluate(&expression).await {
                    Ok(result) => Ok(json!({
                        "alias_of": real,
                        "function": function,
                        "note": alias_note(&name, &real, &expression),
                        "result": result,
                    })),
                    // A failed fallback keeps the original failure.
                    Err(_) => Err(original),
                };
            }

            if let Some((address, bytes)) = spr_entry(&name) {
                let expression = spr_read_expression(address, bytes);
                return match client.evaluate(&expression).await {
                    Ok(result) => Ok(json!({
                        "function": function,
                        "note": spr_fallback_note(&name, &expression),
                        "result": result,
                        "spr": format!("0x{address:05X}"),
                    })),
                    Err(_) => Err(original),
                };
            }

            Err(original)
        }
    }
}

/// True when `prompt` is a valid device-prompt prefix: 1..=10 ASCII bytes,
/// each byte an ASCII alphanumeric or part of a `::` pair.
pub fn valid_device_prompt(prompt: &str) -> bool {
    let bytes = prompt.as_bytes();
    if bytes.is_empty() || bytes.len() > 10 {
        return false;
    }
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' => index += 1,
            b':' => {
                if bytes.get(index + 1) != Some(&b':') {
                    return false;
                }
                index += 2;
            }
            _ => return false,
        }
    }
    true
}

/// Execute an arbitrary PRACTICE command and echo it.
pub fn run_command(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let command = args.required_s("run_command", "command")?;
        let device_prompt = args.s("device_prompt");
        if let Some(prompt) = &device_prompt
            && !valid_device_prompt(prompt)
        {
            return Err(Error::InvalidArgument(
                "device_prompt may contain only ASCII letters, digits, and '::' pairs (max 10 characters)"
                    .to_owned(),
            ));
        }
        let executed = match &device_prompt {
            Some(prompt) => format!("{prompt}{command}"),
            None => command,
        };
        client.execute(&executed).await?;
        Ok(ToolOutput::Text(format!("Command executed: {executed}")))
    })
}

/// Evaluate a PRACTICE function expression with AArch64 register fallbacks.
pub fn evaluate_function(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let function = args.required_s("evaluate_function", "function")?;
        let result = evaluate_function_value(client, &function).await?;
        Ok(ToolOutput::Json(result))
    })
}

/// Run a PRACTICE CMM script as one raw `DO <script_path>` command.
///
/// The connection is checked first (frozen error precedence) but the lock is
/// released before the blocking filesystem work: reading the script, the
/// strict/declarative header validation, and the CRLF copy all happen on
/// `spawn_blocking` without holding the instance slot. The lock is taken
/// again only for the RCL exchange itself.
pub fn run_practice_script(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        {
            let slot = context.client.lock().await;
            if slot.is_none() {
                return Err(Error::NotConnected);
            }
        }

        let args = Args::new(arguments);
        let script_path = args.required_s("run_practice_script", "script_path")?;
        let timeout = practice_script_timeout(args.value("timeout"));
        // `script_args` is only consulted when it is a JSON object; any
        // other shape counts as absent (the handler does not schema-validate,
        // matching the shared accessor convention).
        let script_args = match args.value("script_args") {
            Some(Value::Object(map)) => Some(map.clone()),
            _ => None,
        };

        // T32 aborts LF-only scripts; read, validate and normalize off the
        // runtime and without the instance lock.
        let path_text = script_path.clone();
        let prepared = tokio::task::spawn_blocking(move || {
            let source = read_script_file(Path::new(&path_text))?;
            prepare_script(
                &source,
                &path_text,
                next_script_id(),
                script_args.as_ref(),
                false,
                &path_text,
            )
        })
        .await
        .map_err(|error| Error::Command(format!("script preparation task failed: {error}")))??;

        // Keep the CRLF copy alive until `DO` completes. Fire-and-forget
        // calls keep the (uniquely named) file: T32 may still be reading it.
        let _temp = TempScript(if timeout == Some(Duration::ZERO) {
            None
        } else {
            prepared.temp_copy.clone()
        });

        // The caller's path is sent exactly as given (frozen behavior), but
        // the server-generated CRLF copy is quoted: a Windows %TEMP% path can
        // contain spaces, and T32 would split `DO C:\Users\John Smith\...`
        // at the first space. The copy name cannot contain a quote or a
        // control character and still be representable as a DO argument.
        let do_path = match &prepared.temp_copy {
            Some(path) => {
                if prepared.do_path.contains('"')
                    || prepared.do_path.chars().any(|ch| ch.is_ascii_control())
                {
                    let _ = std::fs::remove_file(path);
                    return Err(Error::InvalidArgument(
                        "script path contains an unsupported character".to_owned(),
                    ));
                }
                format!("\"{}\"", prepared.do_path)
            }
            None => prepared.do_path.clone(),
        };

        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;
        run_script_file(
            client,
            &do_path,
            &prepared.args_suffix,
            &script_path,
            timeout,
        )
        .await
    })
}

/// Shared script runner for `run_practice_script` and `run_skill_script`.
///
/// `do_path` is the exact path text placed after `DO` (quoted by the skill
/// tool, raw for `run_practice_script`); `args_suffix` is the rendered
/// declarative argument line. All filesystem and policy work happens in
/// [`prepare_script`] before the caller takes the instance lock.
///
/// Waiting mode (`timeout` > 0) also detects script aborts: T32 answers an
/// aborting script's `DO` with an RCL success and only writes error-typed
/// lines into the message area, so a unique sentinel line is pushed before
/// the `DO` and the area is drained afterwards (see [`ScriptMessageScan`]).
pub(crate) async fn run_script_file(
    client: &mut RclClient,
    do_path: &str,
    args_suffix: &str,
    report_name: &str,
    timeout: Option<Duration>,
) -> Result<ToolOutput> {
    // Fire-and-forget does not wait for the DO response, so there is no
    // completion to verify and no message window to attribute lines to.
    // The success text stays as frozen by the tool contract.
    if timeout == Some(Duration::ZERO) {
        client
            .execute_practice_with_timeout(&format!("DO {do_path}{args_suffix}"), timeout)
            .await?;
        return Ok(ToolOutput::Text(format!("Script completed: {report_name}")));
    }

    let sentinel = script_sentinel(next_script_id());
    client
        .execute_practice(&format!("PRINT \"{sentinel}\""))
        .await?;
    client
        .execute_practice_with_timeout(&format!("DO {do_path}{args_suffix}"), timeout)
        .await?;

    let mut scan = ScriptMessageScan::default();
    let mut repeats = 0usize;
    let mut last: Option<(u16, String)> = None;
    for _ in 0..SCRIPT_MESSAGE_DRAIN_CAP {
        let message = client.message().await?;
        if message.text.is_empty() {
            break;
        }
        scan_script_message(&mut scan, &sentinel, message.kind, &message.text);
        // `T32_GetMessage` has current-line semantics (live-verified on
        // R.2023.02): a stable line repeats identically forever, so a run
        // of identical reads means the line has settled and the rest of
        // the drain cap would only burn round trips.
        let current = (message.kind, message.text);
        if last.as_ref() == Some(&current) {
            repeats += 1;
            if repeats >= 3 {
                break;
            }
        } else {
            repeats = 0;
            last = Some(current);
        }
    }
    if !scan.errors.is_empty() {
        // Live-verified on R.2023.02: an aborted script leaves its
        // PRACTICE stack frame open (PRACTICE.SD() stays > 0;
        // PMACRO.RESet does not close it), which floods every later
        // command with "operand expected" error lines. A top-level
        // ENDDO closes the leftover frame (SD 1 -> 0), so send it before
        // reporting the abort.
        let _ = client.execute_practice("ENDDO").await;
        return Err(Error::Practice(format!(
            "script aborted: {}",
            scan.errors.join("; ")
        )));
    }
    Ok(ToolOutput::Text(format!("Script completed: {report_name}")))
}

/// Read a global PRACTICE macro's decoded value.
pub fn get_practice_macro(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let name = args.required_s("get_practice_macro", "name")?;
        if !is_valid_macro_name(&name) {
            return Err(Error::InvalidArgument(format!(
                "macro name must contain only letters, digits, and '_': {name:?}"
            )));
        }

        // Live-verified on R.2023.02: the single-line command channel never
        // substitutes PRACTICE macro references (`PRINT &x` fails with
        // "operand expected"; `PRINT "&x"` prints literally), so a macro is
        // only readable from inside a DO script. A temporary CRLF reader
        // script is generated and DO'd; its PRINT output becomes the message
        // line.
        let id = MACRO_SCRIPT_COUNTER.fetch_add(1, Ordering::Relaxed) + 1;
        let path = write_temp_script("t32-mcp-macro", id, macro_reader_script(&name).as_bytes())
            .map_err(|error| {
                Error::Practice(format!("cannot write macro reader script: {error}"))
            })?;
        // Remove the reader on every exit path, including `?` errors and the
        // polling timeout.
        let _temp = TempScript(Some(path.clone()));

        // The official T32_GetMessageString example clears the message line
        // with a bare `PRINT` ("delete previous outputs") first, so any
        // error-typed line read after the DO belongs to the reader script
        // itself.
        client.execute_practice("PRINT").await?;
        client
            .execute_practice(&format!("DO \"{}\"", path.display()))
            .await?;

        // `T32_GetMessage` returns the *current* message line (live-verified:
        // 30 identical reads after one PRINT), and the DO response arrives
        // before the script finishes, so poll until the reader script's line
        // shows up.
        let deadline = std::time::Instant::now() + MACRO_POLL_WINDOW;
        loop {
            let message = client.message().await?;
            if is_error_typed(message.kind) {
                break Err(Error::Practice(format!(
                    "macro read failed: {}",
                    message.text.trim()
                )));
            }
            if let Some(value) = macro_line_value(&message.text) {
                if is_unsubstituted_macro_line(&message.text, &name) {
                    break Err(Error::Practice(format!("macro {name} is not defined")));
                }
                break Ok(ToolOutput::Json(json!({"name": name, "value": value})));
            }
            if std::time::Instant::now() >= deadline {
                break Err(Error::Practice(format!(
                    "macro read timed out: no '{MACRO_LINE_PREFIX}...' message line for {name}"
                )));
            }
            tokio::time::sleep(MACRO_POLL_INTERVAL).await;
        }
    })
}

/// Assign a string value to a global PRACTICE macro.
pub fn set_practice_macro(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let name = args.required_s("set_practice_macro", "name")?;
        if !is_valid_macro_name(&name) {
            return Err(Error::InvalidArgument(format!(
                "macro name must contain only letters, digits, and '_': {name:?}"
            )));
        }
        let value = args.required_s("set_practice_macro", "value")?;
        // The definition travels as a single-line PRACTICE command
        // (`&name="value"`), so a control character — a newline above all —
        // would split the line and inject a second command.
        if value.chars().any(char::is_control) {
            return Err(Error::InvalidArgument(
                "macro value must not contain control characters (the definition is a single-line PRACTICE command)"
                    .to_owned(),
            ));
        }

        // Live-verified on R.2023.02: single-line definitions really reach
        // the macro table (a DO script can read them back). Declaring an
        // already existing macro fails; that must not fail the assignment
        // that follows.
        let _ = client.execute_practice(&format!("GLOBAL &{name}")).await;
        let escaped = escape_quotes(&value);
        client
            .execute_practice(&format!("&{name}=\"{escaped}\""))
            .await?;
        Ok(ToolOutput::Json(json!({"name": name, "value": value})))
    })
}

/// The PRACTICE and macro tools implemented by this module.
pub fn tools() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "run_command",
            handler: run_command,
        },
        ToolDef {
            name: "evaluate_function",
            handler: evaluate_function,
        },
        ToolDef {
            name: "run_practice_script",
            handler: run_practice_script,
        },
        ToolDef {
            name: "get_practice_macro",
            handler: get_practice_macro,
        },
        ToolDef {
            name: "set_practice_macro",
            handler: set_practice_macro,
        },
    ]
}
