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

/// The path whose `DO` reaches T32 for `script_path`.
///
/// LF-only scripts are transparently converted: a CRLF-normalized copy is
/// written to `%TEMP%\t32-mcp-script-<id>.cmm` and its path returned. CRLF
/// (or newline-free) scripts, unreadable files, and copy-write failures all
/// fall back to the original path so T32 keeps reporting its own errors.
pub fn script_path_for_t32(script_path: &str, id: u64) -> String {
    let Ok(raw) = std::fs::read(script_path) else {
        return script_path.to_owned();
    };
    if !has_bare_lf(&raw) {
        return script_path.to_owned();
    }
    let copy = std::env::temp_dir().join(format!("t32-mcp-script-{id}.cmm"));
    match std::fs::write(&copy, to_crlf(&raw)) {
        Ok(()) => copy.display().to_string(),
        Err(_) => script_path.to_owned(),
    }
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

/// Validate `script_args` against the script's header and render the DO
/// argument suffix.
///
/// A script the server cannot read is not parsed or validated: the server
/// and the script may not share a filesystem, so the call proceeds as if
/// `script_args` were absent (behavior frozen by `docs/tool-spec.md`
/// §脚本头部声明式校验). A readable script is parsed and the call validated;
/// every failure becomes `ValueError` (`Invalid arguments: ...`) with the
/// frozen messages from §稳定文本.
fn script_arguments_suffix(script_path: &Path, args: &Map<String, Value>) -> Result<String> {
    let Ok(bytes) = std::fs::read(script_path) else {
        return Ok(String::new());
    };
    let header = parse_header(&bytes).map_err(Error::InvalidArgument)?;
    let pairs = validate_call(header.as_ref(), args).map_err(Error::InvalidArgument)?;
    let line = render_args_line(&pairs);
    if line.is_empty() {
        Ok(String::new())
    } else {
        Ok(format!(" {line}"))
    }
}

/// Run a PRACTICE CMM script as one raw `DO <script_path>` command.
///
/// Argument parsing and the LF-normalized `do_path` are prepared here; the
/// shared execution (header validation, sentinel/drain, abort cleanup,
/// success text) lives in [`run_script_file`].
pub fn run_practice_script(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let script_path = args.required_s("run_practice_script", "script_path")?;
        let timeout = practice_script_timeout(args.value("timeout"));
        // `script_args` is only consulted when it is a JSON object; any
        // other shape counts as absent (the handler does not schema-validate,
        // matching the shared accessor convention).
        let script_args = match args.value("script_args") {
            Some(Value::Object(map)) => Some(map),
            _ => None,
        };

        // T32 aborts LF-only scripts (see [`script_path_for_t32`]); run a
        // CRLF copy when needed so scripts from Linux toolchains just work.
        let do_path = script_path_for_t32(&script_path, next_script_id());
        run_script_file(
            client,
            Path::new(&script_path),
            &do_path,
            &script_path,
            script_args,
            timeout,
            false,
        )
        .await
    })
}

/// Enforce the `strict` execution policy's skill-script header gate.
///
/// The resolved script file is read and parsed: a malformed header keeps the
/// regular header parse error (`ValueError`), while a missing header, a
/// `"strict"` value other than `true`, or an unreadable file is a
/// `ScriptPolicy` rejection. The caller runs this before any RCL request, so
/// a refused script never reaches T32.
fn require_strict_header(script_path: &Path, report_name: &str) -> Result<()> {
    let message = || {
        Error::ScriptPolicy(format!(
            "script '{report_name}' is disabled by the 'strict' execution policy: declare \
             \"strict\": true in its header"
        ))
    };
    let bytes = std::fs::read(script_path).map_err(|_| message())?;
    match parse_header(&bytes) {
        Err(error) => Err(Error::InvalidArgument(error)),
        Ok(Some(header)) if header.strict => Ok(()),
        Ok(_) => Err(message()),
    }
}

/// Shared script runner for `run_practice_script` and `run_skill_script`.
///
/// `script_path` is the file whose header is validated; `do_path` is the
/// exact path text placed after `DO` (quoted by the skill tool, raw for
/// `run_practice_script`); `report_name` is the success-text subject. With
/// `require_strict`, a header that does not declare `"strict": true` is
/// refused before any request is sent.
///
/// Waiting mode (`timeout` > 0) also detects script aborts: T32 answers an
/// aborting script's `DO` with an RCL success and only writes error-typed
/// lines into the message area, so a unique sentinel line is pushed before
/// the `DO` and the area is drained afterwards (see [`ScriptMessageScan`]).
pub(crate) async fn run_script_file(
    client: &mut RclClient,
    script_path: &Path,
    do_path: &str,
    report_name: &str,
    script_args: Option<&Map<String, Value>>,
    timeout: Option<Duration>,
    require_strict: bool,
) -> Result<ToolOutput> {
    if require_strict {
        require_strict_header(script_path, report_name)?;
    }
    // Declarative header validation and argument passing (P0-2/P0-3 in
    // `docs/official-t32mcp-review.md`; behavior frozen by
    // `docs/tool-spec.md` §脚本头部声明式校验). Only `script_args`
    // invocations reach the filesystem; without it the pre-header
    // behavior is unchanged byte-for-byte.
    let args_suffix = match script_args {
        Some(script_args) => script_arguments_suffix(script_path, script_args)?,
        None => String::new(),
    };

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
    for _ in 0..SCRIPT_MESSAGE_DRAIN_CAP {
        let message = client.message().await?;
        if message.text.is_empty() {
            break;
        }
        scan_script_message(&mut scan, &sentinel, message.kind, &message.text);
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
        let path = std::env::temp_dir().join(format!("t32-mcp-macro-{id}.cmm"));
        std::fs::write(&path, macro_reader_script(&name)).map_err(|error| {
            Error::Practice(format!("cannot write macro reader script: {error}"))
        })?;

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
        let result = loop {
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
        };
        let _ = std::fs::remove_file(&path);
        result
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
