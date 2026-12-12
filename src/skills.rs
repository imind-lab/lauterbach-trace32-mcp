// SPDX-License-Identifier: Apache-2.0

//! Skill directory discovery and access.
//!
//! A skill is a directory with a valid name (`[A-Za-z0-9_-]+`) containing a
//! `SKILL.md` document and, optionally, `scripts/*.cmm` PRACTICE scripts.
//! Roots are configured through `--skills`/`T32_SKILLS`; discovery re-reads
//! the filesystem on every call so an operator can add or remove skills
//! mid-session.
//!
//! Paths are validated by canonicalization: a skill directory or script that
//! resolves outside its configured root is never listed or served.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::Error;

/// URI of the skill catalog resource.
pub const SKILLS_URI: &str = "trace32://skills";

/// Prefix of every per-skill resource URI.
pub const SKILLS_PREFIX: &str = "trace32://skills/";

/// Document marking a directory as a skill.
pub const SKILL_FILE: &str = "SKILL.md";

/// Directory holding a skill's PRACTICE scripts.
pub const SCRIPTS_DIR: &str = "scripts";

/// Extension of an executable skill script, compared ASCII case-insensitively.
pub const SCRIPT_EXTENSION: &str = "cmm";

/// Message for a script path that cannot be represented safely.
const UNSUPPORTED_PATH_MESSAGE: &str = "skill script path contains an unsupported character";

/// Strip a Windows extended-length path prefix for the TRACE32 side.
///
/// `fs::canonicalize` on Windows yields `\\?\C:\...` or
/// `\\?\UNC\server\share\...`. TRACE32's PRACTICE path parser is not known
/// to accept those prefixes, so they are normalized back to ordinary path
/// form before the text is placed in a `DO` argument. Every other path
/// (ordinary drive paths, plain UNC paths, POSIX paths) is returned
/// unchanged.
pub fn t32_path_text(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        path.to_owned()
    }
}

/// Whether `name` is a non-empty run of ASCII letters, digits, `_` and `-`.
///
/// Skill and script names become URI components and filesystem path
/// components, so anything else (separators, dots, whitespace, non-ASCII) is
/// rejected up front.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// One discovered skill.
#[derive(Debug, Clone)]
pub struct Skill {
    pub name: String,
    /// Canonical directory containing [`SKILL_FILE`].
    pub dir: PathBuf,
    /// Available script names (file stems), sorted.
    pub scripts: Vec<String>,
}

/// The set of skill roots configured for this server.
#[derive(Debug, Clone, Default)]
pub struct SkillCatalog {
    roots: Vec<PathBuf>,
}

impl SkillCatalog {
    pub fn new(roots: Vec<PathBuf>) -> Self {
        Self { roots }
    }

    /// Discover every skill under the configured roots.
    ///
    /// Roots are visited in configuration order; the first valid definition
    /// of a name wins. The result is sorted by name.
    pub fn skills(&self) -> Vec<Skill> {
        let mut found: BTreeMap<String, Skill> = BTreeMap::new();
        for root in &self.roots {
            let Ok(root) = root.canonicalize() else {
                continue;
            };
            let Ok(entries) = fs::read_dir(&root) else {
                continue;
            };
            for entry in entries.flatten() {
                let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if !valid_name(&name) {
                    continue;
                }
                let dir = entry.path();
                if !dir.is_dir() {
                    continue;
                }
                let Ok(dir) = dir.canonicalize() else {
                    continue;
                };
                // `symlink_metadata` does not follow a final symlink, so a
                // `SKILL.md` symlinked outside the root counts as absent.
                let has_skill_file = fs::symlink_metadata(dir.join(SKILL_FILE))
                    .is_ok_and(|metadata| metadata.is_file());
                if !dir.starts_with(&root) || !has_skill_file {
                    continue;
                }
                found.entry(name.clone()).or_insert_with(|| Skill {
                    name,
                    scripts: script_files(&dir).into_keys().collect(),
                    dir,
                });
            }
        }
        found.into_values().collect()
    }

    /// Find one skill by name.
    pub fn find(&self, name: &str) -> Option<Skill> {
        self.skills().into_iter().find(|skill| skill.name == name)
    }

    /// Resolve a listed script of `skill` to its canonical path.
    ///
    /// The caller-supplied name is checked before touching the filesystem, the
    /// name must be one the discovery pass listed, and the resolved path must
    /// stay inside the skill directory. Every failure is reported as
    /// [`Error::InvalidArgument`] with frozen text.
    pub fn script_path(&self, skill: &Skill, script_name: &str) -> Result<PathBuf, Error> {
        if !valid_name(script_name) {
            return Err(Error::InvalidArgument(format!(
                "script name must contain only letters, digits, '_' and '-': \"{script_name}\""
            )));
        }
        if !skill.scripts.iter().any(|name| name == script_name) {
            let available = if skill.scripts.is_empty() {
                "none".to_owned()
            } else {
                skill.scripts.join(", ")
            };
            return Err(Error::InvalidArgument(format!(
                "skill '{}' has no script '{}' (available: {available})",
                skill.name, script_name
            )));
        }

        let unsupported = || Error::InvalidArgument(UNSUPPORTED_PATH_MESSAGE.to_owned());
        let entries = fs::read_dir(skill.dir.join(SCRIPTS_DIR)).map_err(|_| unsupported())?;
        let mut candidate = None;
        for entry in entries.flatten() {
            let path = entry.path();
            let is_cmm = path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case(SCRIPT_EXTENSION));
            if is_cmm && path.file_stem().and_then(|stem| stem.to_str()) == Some(script_name) {
                candidate = Some(path);
                break;
            }
        }
        let candidate = candidate.ok_or_else(unsupported)?;
        // Canonicalizing resolves symlinks; a script pointing outside the
        // skill directory must never be returned.
        let canonical = candidate.canonicalize().map_err(|_| unsupported())?;
        let skill_dir = skill.dir.canonicalize().map_err(|_| unsupported())?;
        if !canonical.starts_with(&skill_dir) {
            return Err(unsupported());
        }
        let text = canonical.to_str().ok_or_else(unsupported)?;
        if text.contains('"') || text.chars().any(|character| character.is_ascii_control()) {
            return Err(unsupported());
        }
        Ok(canonical)
    }

    /// Read `<skill>/SKILL.md` as lossy UTF-8.
    ///
    /// Containment is re-checked at read time: the document may have been
    /// replaced between discovery and this call, so its canonical target must
    /// still stay inside the canonical skill directory.
    pub fn skill_md(&self, skill: &Skill) -> Result<String, String> {
        let path = skill.dir.join(SKILL_FILE);
        let canonical_dir = skill
            .dir
            .canonicalize()
            .map_err(|error| format!("cannot read {}: {error}", skill.dir.display()))?;
        let canonical = path
            .canonicalize()
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        if !canonical.starts_with(&canonical_dir) {
            return Err(format!(
                "{} resolves outside the skill directory",
                path.display()
            ));
        }
        fs::read(&canonical)
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .map_err(|error| format!("cannot read {}: {error}", path.display()))
    }

    /// Render the catalog manifest shown by the `trace32://skills` resource.
    pub fn manifest(&self) -> String {
        let skills = self.skills();
        if skills.is_empty() {
            return "# TRACE32 skills\n\nNo skills were discovered in the configured directories.\n"
                .to_owned();
        }
        let mut text = String::from("# TRACE32 skills\n\n");
        for skill in skills {
            let scripts = if skill.scripts.is_empty() {
                "none".to_owned()
            } else {
                skill.scripts.join(", ")
            };
            text.push_str(&format!("- {}: scripts: {scripts}\n", skill.name));
        }
        text
    }
}

/// Direct regular `*.cmm` entries of `<skill_dir>/scripts`, canonicalized,
/// contained by `skill_dir`, and keyed by file stem.
fn script_files(skill_dir: &Path) -> BTreeMap<String, PathBuf> {
    let mut files = BTreeMap::new();
    let Ok(entries) = fs::read_dir(skill_dir.join(SCRIPTS_DIR)) else {
        return files;
    };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let path = entry.path();
        let is_cmm = path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case(SCRIPT_EXTENSION));
        if !is_cmm {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        if !valid_name(stem) {
            continue;
        }
        let Ok(canonical) = path.canonicalize() else {
            continue;
        };
        if !canonical.starts_with(skill_dir) {
            continue;
        }
        files.insert(stem.to_owned(), canonical);
    }
    files
}
