// SPDX-License-Identifier: Apache-2.0

//! MCP resources: TRACE32 documentation PDFs, configured skills, and user
//! debugging hints.
//!
//! Three URI families are exposed:
//!
//! * `trace32://docs/<filename>` maps to a `*.pdf` file directly inside
//!   `<t32_dir>/pdf`. The name is used as the resource identity and is checked
//!   so a request can never escape that directory, including through symlinks.
//! * `trace32://skills` returns the manifest of every skill discovered under
//!   the configured roots, and `trace32://skills/<name>` serves that skill's
//!   `SKILL.md`. Discovery is repeated on every call so operator changes are
//!   visible without a restart.
//! * `trace32://hints` returns the hint text configured at startup: a file's
//!   contents, or `AGENTS.md` inside a hint directory.
//!
//! PDF text extraction is delegated to [`PdfCache`], which caches extracted
//! text on disk; the blocking `pdftotext` call runs under
//! [`tokio::task::spawn_blocking`].

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use rmcp::ErrorData as McpError;
use rmcp::model::{ReadResourceResponse, ReadResourceResult, Resource, ResourceContents};

use crate::config::Config;
use crate::skills::{SKILLS_PREFIX, SKILLS_URI, SkillCatalog, valid_name};
use crate::util::pdf::PdfCache;

/// URI of the user-supplied debugging hints resource.
pub const HINTS_URI: &str = "trace32://hints";

/// Prefix of every TRACE32 documentation resource URI.
pub const DOCS_PREFIX: &str = "trace32://docs/";

/// MIME type of extracted PDF text, used for both the listing and the read
/// of every documentation resource: `read` always serves the pdftotext
/// extraction, never the binary PDF, so the listing must not claim
/// `application/pdf`.
const EXTRACTED_TEXT_MIME: &str = "text/plain";

/// MIME type advertised (and returned) for the hints resource.
const HINTS_MIME: &str = "text/markdown";

/// MIME type advertised (and returned) for the skills resources.
const SKILLS_MIME: &str = "text/markdown";

/// Outcome of resolving the hints path.
///
/// Keeping the distinction between "not configured" and "configured but
/// unreadable" lets the instructions stay silent in both cases while the
/// resource read can report the unreadable path, including its IO error, as a
/// proper MCP error.
#[derive(Debug)]
pub enum Hints {
    /// No hints path was configured.
    NotConfigured,
    /// The hints text was read successfully (possibly empty).
    Loaded(String),
    /// A hints path was configured but could not be read.
    Unreadable { path: PathBuf, error: String },
}

impl Hints {
    /// Resolve the configured hints path.
    ///
    /// A directory contributes its `AGENTS.md`; a missing `AGENTS.md` inside an
    /// otherwise readable directory yields an empty hint text. Any other
    /// access failure is remembered as [`Hints::Unreadable`] instead of
    /// panicking or aborting startup.
    pub fn load(path: Option<&Path>) -> Self {
        let Some(path) = path else {
            return Self::NotConfigured;
        };
        match load_hint_text(path) {
            Ok(text) => Self::Loaded(text),
            Err(error) => Self::Unreadable {
                path: path.to_path_buf(),
                error,
            },
        }
    }

    /// The hint text, when it was loaded successfully.
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Loaded(text) => Some(text),
            Self::NotConfigured | Self::Unreadable { .. } => None,
        }
    }
}

fn load_hint_text(path: &Path) -> Result<String, String> {
    let metadata = fs::metadata(path).map_err(|error| error.to_string())?;
    if metadata.is_file() {
        return fs::read(path)
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .map_err(|error| error.to_string());
    }
    if metadata.is_dir() {
        return match fs::read(path.join("AGENTS.md")) {
            Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
            Err(error) => Err(error.to_string()),
        };
    }
    Err("path is neither a regular file nor a directory".to_owned())
}

/// List the available resources.
///
/// Documentation entries are the `*.pdf` files directly inside
/// `<t32_dir>/pdf` (case-insensitive extension) that [`read`] would serve:
/// symlinks are followed and the resolved target must stay inside `pdf/` and
/// be a file, so the listing never under-reports a servable in-directory
/// symlink nor over-reports an escaping one. Entries are sorted by filename.
/// A missing or unreadable `pdf/` directory simply contributes no
/// documentation entries. When at least one skill root is configured, the
/// `trace32://skills` manifest and one entry per discovered skill (sorted by
/// name) follow the documents. The hints resource is always included, last.
pub fn list(config: &Config) -> Vec<Resource> {
    let mut names: Vec<String> = Vec::new();

    let pdf_dir = config.t32_dir.join("pdf");
    if let Ok(canonical_pdf_dir) = pdf_dir.canonicalize()
        && let Ok(entries) = fs::read_dir(&pdf_dir)
    {
        for entry in entries.flatten() {
            let path = entry.path();
            let is_pdf = path
                .extension()
                .is_some_and(|extension| extension.to_string_lossy().eq_ignore_ascii_case("pdf"));
            if !is_pdf {
                continue;
            }
            // Follow symlinks and require containment, exactly like
            // `read`: an entry is advertised only when it resolves to a
            // file inside pdf/, so the listing never under-reports a
            // servable in-directory symlink nor over-reports an escaping
            // one.
            let Ok(canonical) = path.canonicalize() else {
                continue;
            };
            if !canonical.starts_with(&canonical_pdf_dir) || !canonical.is_file() {
                continue;
            }
            if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
                // Advertise only names the reader will serve: a Unix file
                // named `debug:v1.pdf` is a legal directory entry but
                // `validate_document_name` rejects it (drive/stream
                // qualifier), and a listed resource that cannot be read is a
                // hard error for clients that iterate the listing.
                if validate_document_name(name).is_ok() {
                    names.push(name.to_owned());
                }
            }
        }
    }

    names.sort();

    // Discovery is repeated for every listing so skills added or removed
    // after startup appear without a restart.
    let skills = if config.skills.is_empty() {
        Vec::new()
    } else {
        SkillCatalog::new(config.skills.clone()).skills()
    };

    let mut resources = Vec::with_capacity(names.len() + skills.len() + 2);
    for name in names {
        resources.push(
            Resource::new(format!("{DOCS_PREFIX}{name}"), name.clone())
                .with_description(format!(
                    "TRACE32 documentation '{name}' from the installation's pdf directory."
                ))
                .with_mime_type(EXTRACTED_TEXT_MIME),
        );
    }
    if !config.skills.is_empty() {
        resources.push(
            Resource::new(SKILLS_URI, "Skills")
                .with_description("Skills configured for this TRACE32 session.")
                .with_mime_type(SKILLS_MIME),
        );
        for skill in skills {
            resources.push(
                Resource::new(format!("{SKILLS_PREFIX}{}", skill.name), skill.name.clone())
                    .with_description(format!("TRACE32 skill '{}'.", skill.name))
                    .with_mime_type(SKILLS_MIME),
            );
        }
    }
    resources.push(
        Resource::new(HINTS_URI, "Debugging hints")
            .with_description("Debugging hints supplied by the user for this TRACE32 session.")
            .with_mime_type(HINTS_MIME),
    );
    resources
}

/// Read one resource by URI.
///
/// `hints_path` is resolved fresh on every hints read so an operator can edit
/// the hint file mid-session and see the new text without a restart. Skill
/// discovery is likewise repeated on every read. `pdf_program` overrides the
/// `pdftotext` executable (tests inject a stub); `None` uses the default
/// `pdftotext` from `PATH`.
pub async fn read(
    config: &Config,
    hints_path: Option<&Path>,
    pdf_program: Option<&Path>,
    uri: &str,
) -> Result<ReadResourceResponse, McpError> {
    if uri == HINTS_URI {
        // Hint loading touches the filesystem; keep it off the async
        // worker (the document extraction below already runs blocking).
        let hints_path = hints_path.map(Path::to_path_buf);
        let text = tokio::task::spawn_blocking(move || match Hints::load(hints_path.as_deref()) {
            Hints::NotConfigured => Ok(String::new()),
            Hints::Loaded(text) => Ok(text),
            Hints::Unreadable { path, error } => Err(McpError::resource_not_found(
                format!(
                    "hints resource path '{}' is not readable: {error}",
                    path.display()
                ),
                None,
            )),
        })
        .await
        .map_err(|error| {
            McpError::internal_error(format!("hints read task failed: {error}"), None)
        })??;
        return Ok(text_result(uri, HINTS_MIME, text));
    }

    if uri == SKILLS_URI {
        if config.skills.is_empty() {
            return Err(McpError::resource_not_found(
                "no skills are configured",
                None,
            ));
        }
        // Skill discovery walks the skills roots on disk.
        let skills = config.skills.clone();
        let manifest = tokio::task::spawn_blocking(move || SkillCatalog::new(skills).manifest())
            .await
            .map_err(|error| {
                McpError::internal_error(format!("skills listing task failed: {error}"), None)
            })?;
        return Ok(text_result(uri, SKILLS_MIME, manifest));
    }

    if let Some(name) = uri.strip_prefix(SKILLS_PREFIX) {
        if !valid_name(name) {
            return Err(McpError::resource_not_found(
                format!("Unknown resource URI: {uri}"),
                None,
            ));
        }
        let skills = config.skills.clone();
        let skill_name = name.to_owned();
        let text = tokio::task::spawn_blocking(move || {
            let catalog = SkillCatalog::new(skills);
            let Some(skill) = catalog.find(&skill_name) else {
                return Err(McpError::resource_not_found(
                    format!("skill '{skill_name}' is not configured"),
                    None,
                ));
            };
            catalog.skill_md(&skill).map_err(|error| {
                McpError::resource_not_found(
                    format!("skill '{skill_name}' is not readable: {error}"),
                    None,
                )
            })
        })
        .await
        .map_err(|error| {
            McpError::internal_error(format!("skill read task failed: {error}"), None)
        })??;
        return Ok(text_result(uri, SKILLS_MIME, text));
    }

    let Some(name) = uri.strip_prefix(DOCS_PREFIX) else {
        return Err(McpError::resource_not_found(
            format!("Unknown resource URI: {uri}"),
            None,
        ));
    };
    validate_document_name(name)?;

    // Canonicalizing resolves symlinks and touches the filesystem; an
    // entry that points outside `pdf/` must never be served even though its
    // name looked innocent.
    let pdf_dir = config.t32_dir.join("pdf");
    let canonical_pdf = {
        let pdf_dir = pdf_dir.clone();
        let doc_name = name.to_owned();
        tokio::task::spawn_blocking(move || -> Result<PathBuf, McpError> {
            let canonical_dir = pdf_dir.canonicalize().map_err(|_| {
                McpError::resource_not_found(
                    format!(
                        "TRACE32 document directory not found: {}",
                        pdf_dir.display()
                    ),
                    None,
                )
            })?;
            let canonical_pdf = pdf_dir.join(&doc_name).canonicalize().map_err(|_| {
                McpError::resource_not_found(
                    format!("TRACE32 document not found: {doc_name}"),
                    None,
                )
            })?;
            if !canonical_pdf.starts_with(&canonical_dir) {
                return Err(McpError::resource_not_found(
                    format!(
                        "TRACE32 document '{doc_name}' resolves outside the installation's pdf directory"
                    ),
                    None,
                ));
            }
            if !canonical_pdf.is_file() {
                return Err(McpError::resource_not_found(
                    format!("TRACE32 document not found: {doc_name}"),
                    None,
                ));
            }
            Ok(canonical_pdf)
        })
        .await
        .map_err(|error| {
            McpError::internal_error(
                format!("document lookup task failed for '{name}': {error}"),
                None,
            )
        })??
    };

    let cache_dir = config.cache_dir.clone();
    let program = pdf_program.map(Path::to_path_buf);
    let text = tokio::task::spawn_blocking(move || {
        let cache = match program {
            Some(program) => PdfCache::with_pdftotext(cache_dir, program),
            None => PdfCache::new(cache_dir),
        };
        cache.extract(&canonical_pdf)
    })
    .await
    .map_err(|error| {
        McpError::internal_error(
            format!("PDF extraction task failed for '{name}': {error}"),
            None,
        )
    })?
    .map_err(|error| {
        McpError::internal_error(
            format!("Failed to extract text from TRACE32 document '{name}': {error}"),
            None,
        )
    })?;

    Ok(text_result(uri, EXTRACTED_TEXT_MIME, text))
}

/// Reject names that are empty, contain a path separator, are drive-qualified
/// (`:`), or are not PDFs.
///
/// A `..` substring is allowed: the name is one directory entry, and a real
/// traversal (`..`, `../x`, `..\x`) contains a separator or is caught by the
/// canonicalize + `starts_with` containment check in [`read`]. Rejecting a
/// substring instead would advertise files such as `v1..2.pdf` that can
/// never be read.
fn validate_document_name(name: &str) -> Result<(), McpError> {
    if crate::tools::docs::valid_document_name(name) {
        Ok(())
    } else {
        Err(McpError::resource_not_found(
            format!("Invalid TRACE32 document name: '{name}'"),
            None,
        ))
    }
}

fn text_result(uri: &str, mime_type: &str, text: String) -> ReadResourceResponse {
    ReadResourceResponse::Complete(ReadResourceResult::new(vec![
        ResourceContents::TextResourceContents {
            uri: uri.to_owned(),
            mime_type: Some(mime_type.to_owned()),
            text,
            meta: None,
        },
    ]))
}
