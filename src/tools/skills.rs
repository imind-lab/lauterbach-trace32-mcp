// SPDX-License-Identifier: Apache-2.0

//! Skill script execution: the `run_skill_script` tool.
//!
//! A skill is a directory with a valid name containing a `SKILL.md` and an
//! optional `scripts/*.cmm` tree (see [`crate::skills`]). This tool resolves
//! `skill_name`/`script_name` against the configured roots and runs the
//! canonical script through the shared [`run_script_file`] runner, with the
//! path always sent as one quoted `DO` argument so roots containing spaces
//! keep working.
//!
//! Under the `strict` execution policy the tool is whitelisted but gated by
//! the script's own header: only a script declaring `"strict": true` is
//! allowed to reach T32, and a denial sends no RCL request at all.
//!
//! Discovery, canonicalization and the script read can block on slow or
//! NFS-backed roots. They run on `spawn_blocking` and before the instance
//! lock is taken, so one slow skill never stalls the runtime worker or
//! blocks the other tools of the same instance. The dispatch layer repeats
//! the strict header gate before any lazy connection (see
//! [`preflight_strict`]).

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::config::Config;
use crate::error::{Error, Result};
use crate::skills::{SkillCatalog, t32_path_text, valid_name};
use crate::tools::args::Args;
use crate::tools::policy::ExecutionPolicy;
use crate::tools::practice::{
    PreparedScript, next_script_id, practice_script_timeout, prepare_script, read_script_file,
    run_script_file, strict_policy_error,
};
use crate::tools::{ToolContext, ToolFuture};

/// Message for a script path that cannot be represented inside the quoted
/// `DO` argument (frozen by `docs/tool-spec.md`).
const UNSUPPORTED_PATH_MESSAGE: &str = "skill script path contains an unsupported character";

/// Resolve and prepare a skill script.
///
/// Runs on `spawn_blocking`; every filesystem step (catalog discovery,
/// canonicalization, read, strict gate, CRLF copy) happens here, before the
/// caller takes the instance lock.
fn prepare_skill_script(
    config: &Config,
    skill_name: &str,
    script_name: &str,
    script_args: Option<&serde_json::Map<String, Value>>,
) -> Result<PreparedScript> {
    let catalog = SkillCatalog::new(config.skills.clone());
    let skills = catalog.skills();
    let Some(skill) = skills.iter().find(|skill| skill.name == skill_name) else {
        let configured = if skills.is_empty() {
            "none".to_owned()
        } else {
            skills
                .iter()
                .map(|skill| skill.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        return Err(Error::InvalidArgument(format!(
            "unknown skill '{skill_name}' (configured skills: {configured})"
        )));
    };
    let script_path = catalog.script_path(skill, script_name)?;

    // The catalog guarantees a canonical UTF-8 path without quotes or
    // control characters; re-check the text that actually reaches the
    // quoted DO argument (the LF-normalized copy can differ).
    let script_text = script_path
        .to_str()
        .ok_or_else(|| Error::InvalidArgument(UNSUPPORTED_PATH_MESSAGE.to_owned()))?;
    let source = read_script_file(&script_path)?;
    let report_name = format!("{skill_name}/{script_name}");
    let require_strict = config.execution_policy == ExecutionPolicy::Strict;
    let prepared = prepare_script(
        &source,
        script_text,
        next_script_id(),
        script_args,
        require_strict,
        &report_name,
    )?;

    // Canonicalization on Windows yields an extended-length path; send
    // TRACE32 the ordinary form instead.
    let do_path = t32_path_text(&prepared.do_path);
    if do_path.contains('"')
        || do_path
            .chars()
            .any(|character| character.is_ascii_control())
    {
        // The CRLF copy (if one was just written) belongs to a call that is
        // now rejected; remove it here because the caller's `TempScript`
        // guard is only built after this function returns successfully.
        if let Some(path) = &prepared.temp_copy {
            let _ = std::fs::remove_file(path);
        }
        return Err(Error::InvalidArgument(UNSUPPORTED_PATH_MESSAGE.to_owned()));
    }
    Ok(PreparedScript {
        do_path: format!("\"{do_path}\""),
        ..prepared
    })
}

/// Run a PRACTICE CMM script from a configured skill directory.
pub fn run_skill_script(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        // The connection check precedes every argument check, like the rest
        // of the session-bound tools. The lock is released immediately: the
        // skill filesystem work below must not hold the instance slot.
        {
            let slot = context.client.lock().await;
            if slot.is_none() {
                return Err(Error::NotConnected);
            }
        }

        let args = Args::new(arguments);
        let skill_name = args.required_s("run_skill_script", "skill_name")?;
        let script_name = args.required_s("run_skill_script", "script_name")?;
        if !valid_name(&skill_name) {
            return Err(Error::InvalidArgument(format!(
                "skill name must contain only letters, digits, '_' and '-': \"{skill_name}\""
            )));
        }
        if !valid_name(&script_name) {
            return Err(Error::InvalidArgument(format!(
                "script name must contain only letters, digits, '_' and '-': \"{script_name}\""
            )));
        }
        let timeout = practice_script_timeout(args.value("timeout"));
        let script_args = match args.value("script_args") {
            Some(Value::Object(map)) => Some(map.clone()),
            _ => None,
        };

        if context.config.skills.is_empty() {
            return Err(Error::InvalidArgument(
                "no skills are configured (pass --skills <dir> or set T32_SKILLS)".to_owned(),
            ));
        }
        let config: Arc<Config> = Arc::clone(&context.config);
        let skill_name_for_task = skill_name.clone();
        let script_name_for_task = script_name.clone();
        let prepared = tokio::task::spawn_blocking(move || {
            prepare_skill_script(
                &config,
                &skill_name_for_task,
                &script_name_for_task,
                script_args.as_ref(),
            )
        })
        .await
        .map_err(|error| Error::Command(format!("skill preparation task failed: {error}")))??;

        // The uniquely named CRLF copy lives on disk at least until the DO
        // response is consumed (T32's DO response can arrive before the
        // script finishes reading it); after `run_script_file` returned
        // successfully it is removed best-effort so a successful call does
        // not leak temp files. A failed script keeps the copy.

        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;
        let report_name = format!("{skill_name}/{script_name}");
        let result = run_script_file(
            client,
            &prepared.do_path,
            &prepared.args_suffix,
            &report_name,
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

/// Strict-policy header gate usable before a lazy connection is opened.
///
/// Mirrors the handler's resolution, but only reports a certain policy
/// denial (unreadable file, missing header, or `"strict"` not `true`).
/// Argument or resolution errors return `Ok(())` so the handler keeps its
/// established error precedence (connection first, then arguments), and a
/// malformed header keeps its `ValueError`. Runs on `spawn_blocking`.
pub(crate) fn preflight_strict(config: &Config, arguments: &Value) -> Result<()> {
    if config.execution_policy != ExecutionPolicy::Strict || config.skills.is_empty() {
        return Ok(());
    }
    let args = Args::new(arguments.clone());
    let (Some(skill_name), Some(script_name)) = (args.s("skill_name"), args.s("script_name"))
    else {
        return Ok(());
    };
    if !valid_name(&skill_name) || !valid_name(&script_name) {
        return Ok(());
    }
    let catalog = SkillCatalog::new(config.skills.clone());
    let skills = catalog.skills();
    let Some(skill) = skills.iter().find(|skill| skill.name == skill_name) else {
        return Ok(());
    };
    let Ok(script_path) = catalog.script_path(skill, &script_name) else {
        return Ok(());
    };
    let Ok(source) = read_script_file(Path::new(&script_path)) else {
        return Ok(());
    };
    match &source {
        crate::tools::practice::ScriptSource::Read(bytes) => {
            use crate::model::script_header::parse_header;
            match parse_header(bytes) {
                Ok(Some(header)) if header.strict => Ok(()),
                Ok(_) => Err(strict_policy_error(&format!("{skill_name}/{script_name}"))),
                // A malformed header is a ValueError, returned here so the
                // gate rejects it before any lazy connection is opened,
                // matching the handler's parse error without dialing.
                Err(error) => Err(Error::InvalidArgument(error)),
            }
        }
        crate::tools::practice::ScriptSource::Unreadable => {
            Err(strict_policy_error(&format!("{skill_name}/{script_name}")))
        }
    }
}
