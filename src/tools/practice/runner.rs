// SPDX-License-Identifier: Apache-2.0

//! Script execution: `run_practice_script` and the shared script runner.

use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use crate::error::{Error, Result};
use crate::rcl::RclClient;
use crate::tools::args::Args;
use crate::tools::{ToolContext, ToolFuture, ToolOutput};

use super::messages::{SCRIPT_MESSAGE_DRAIN_CAP, ScriptMessageScan, scan_script_message};
use super::script::{
    next_script_id, practice_script_timeout, prepare_script, read_script_file, script_sentinel,
};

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

        // The CRLF copy lives on disk at least until the `DO` response is
        // consumed: T32's `DO` response can arrive before the script
        // finishes reading the file, so removing it right after `DO` could
        // race the debugger. Once `run_script_file` returned successfully
        // (response consumed, message drain finished) the copy is removed
        // best-effort so a waiting call does not leak temp files; a failed
        // script keeps the copy (the debugger may still read it, and the
        // abort path sends `ENDDO` after the failure). The unique name
        // prevents overwriting anything.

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
        let result = run_script_file(
            client,
            &do_path,
            &prepared.args_suffix,
            &script_path,
            timeout,
        )
        .await;
        // Success: the response and the drain are consumed, so the CRLF copy
        // can go. Deletion failure must never change the script result. On
        // any error the copy stays: the debugger may still read it.
        // Fire-and-forget (zero timeout) returns before the DO response is
        // consumed, so its copy is intentionally kept (no completion to
        // attribute); only waiting-mode successes clean up.
        if result.is_ok()
            && timeout != Some(Duration::ZERO)
            && let Some(path) = prepared.temp_copy
        {
            let _ = std::fs::remove_file(path);
        }
        result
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
    for _ in 0..SCRIPT_MESSAGE_DRAIN_CAP {
        // The DO already succeeded; a failing message read (a transient
        // transport error) must not turn the completed script into a failed
        // call. Stop draining on the first error and keep the verdict from
        // the lines already read (none -> success, error lines -> abort).
        let message = match client.message().await {
            Ok(message) => message,
            Err(_) => break,
        };
        if message.text.is_empty() {
            break;
        }
        scan_script_message(&mut scan, &sentinel, message.kind, &message.text);
        // Do not stop on repeated identical lines: T32_GetMessage returns the
        // current line once per open AREA window, so the same line legitimately
        // repeats, and a later read may still surface a different error line.
        // The drain continues until the line is empty or the cap is reached;
        // error deduplication keeps repeated lines from inflating the report.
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
