// SPDX-License-Identifier: Apache-2.0

//! Script preparation: source reading, CRLF normalization, header validation,
//! and timeout parsing shared by `run_practice_script` and `run_skill_script`.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Map, Value};

use crate::error::{Error, Result};
use crate::model::script_header::{parse_header, render_args_line, validate_call};

/// Default bound for `run_practice_script` when no `timeout` argument is
/// given (or it is non-numeric). `run_practice_script` holds the single
/// shared client mutex for its whole duration, so an unbounded default would
/// let one never-ending script block every other tool — including
/// `stop_practice_script`, the documented abort path — indefinitely.
pub const DEFAULT_SCRIPT_TIMEOUT: Duration = Duration::from_secs(300);

/// Prefix of the per-call sentinel line pushed before every waited `DO`.
const SCRIPT_SENTINEL_PREFIX: &str = "mcp-script-sentinel-";

/// Process-wide counter making each sentinel line unique across calls.
static SCRIPT_SENTINEL_COUNTER: AtomicU64 = AtomicU64::new(0);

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
pub(super) fn write_temp_script(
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

/// Removes a temporary script when dropped (used for the macro reader, whose
/// output has already been observed before it is dropped).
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
    /// The generated CRLF copy passed to `DO`, kept on disk because T32's
    /// `DO` response can arrive before the script has finished reading it.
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
