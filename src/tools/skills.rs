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

use serde_json::Value;

use crate::error::Error;
use crate::skills::{SkillCatalog, t32_path_text, valid_name};
use crate::tools::args::Args;
use crate::tools::policy::ExecutionPolicy;
use crate::tools::practice::{
    next_script_id, practice_script_timeout, run_script_file, script_path_for_t32,
};
use crate::tools::{ToolContext, ToolDef, ToolFuture};

/// Message for a script path that cannot be represented inside the quoted
/// `DO` argument (frozen by `docs/tool-spec.md`).
const UNSUPPORTED_PATH_MESSAGE: &str = "skill script path contains an unsupported character";

/// Run a PRACTICE CMM script from a configured skill directory.
pub fn run_skill_script(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        // The connection check precedes every argument check, like the rest
        // of the session-bound tools.
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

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
            Some(Value::Object(map)) => Some(map),
            _ => None,
        };

        if context.config.skills.is_empty() {
            return Err(Error::InvalidArgument(
                "no skills are configured (pass --skills <dir> or set T32_SKILLS)".to_owned(),
            ));
        }
        let catalog = SkillCatalog::new(context.config.skills.clone());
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
        let script_path = catalog.script_path(skill, &script_name)?;

        // The catalog guarantees a canonical UTF-8 path without quotes or
        // control characters; re-check the text that actually reaches the
        // quoted DO argument (the LF-normalized copy can differ).
        let script_text = script_path
            .to_str()
            .ok_or_else(|| Error::InvalidArgument(UNSUPPORTED_PATH_MESSAGE.to_owned()))?;
        let do_path = script_path_for_t32(script_text, next_script_id());
        // Canonicalization on Windows yields an extended-length path; send
        // TRACE32 the ordinary form instead.
        let do_path = t32_path_text(&do_path);
        if do_path.contains('"')
            || do_path
                .chars()
                .any(|character| character.is_ascii_control())
        {
            return Err(Error::InvalidArgument(UNSUPPORTED_PATH_MESSAGE.to_owned()));
        }
        let do_path = format!("\"{do_path}\"");
        let report_name = format!("{skill_name}/{script_name}");
        let require_strict = context.config.execution_policy == ExecutionPolicy::Strict;
        run_script_file(
            client,
            &script_path,
            &do_path,
            &report_name,
            script_args,
            timeout,
            require_strict,
        )
        .await
    })
}

/// The skill script tool implemented by this module.
pub fn tools() -> Vec<ToolDef> {
    vec![ToolDef {
        name: "run_skill_script",
        handler: run_skill_script,
    }]
}
