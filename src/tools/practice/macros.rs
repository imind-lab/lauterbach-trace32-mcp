// SPDX-License-Identifier: Apache-2.0

//! Global PRACTICE macro read/write tools and their escaping/parsing helpers.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use crate::error::Error;
use crate::tools::args::Args;
use crate::tools::{ToolContext, ToolFuture, ToolOutput};

use super::TempScript;
use super::messages::is_error_typed;
use super::script::write_temp_script;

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

/// Double every double quote in a macro value.
///
/// PRACTICE's `STRing.ESCapeQuotes` escapes a quote by repeating it, so a
/// value assigned inside a quoted literal must have `"` replaced with `""`.
pub fn escape_quotes(value: &str) -> String {
    value.replace('"', "\"\"")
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

/// Read a global PRACTICE macro's decoded value.
pub fn get_practice_macro(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut connected = context.connected().await?;
        let client = connected.client();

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
            // The documented window must hold even when one `T32_GetMessage`
            // response is delayed: bound every wait with the *remaining*
            // window instead of letting the client's (much longer) per-request
            // timeout run to its deadline.
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let message = match tokio::time::timeout(remaining, client.message()).await {
                Ok(result) => result?,
                Err(_) => {
                    break Err(Error::Practice(format!(
                        "macro read timed out: no '{MACRO_LINE_PREFIX}...' message line for {name}"
                    )));
                }
            };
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
        let mut connected = context.connected().await?;
        let client = connected.client();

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
