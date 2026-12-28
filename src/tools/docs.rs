// SPDX-License-Identifier: Apache-2.0

//! TRACE32 documentation tools.
//!
//! `list_trace32_docs` scans `<t32_dir>/pdf` for official manuals and reports
//! their category, size, and text-cache path; `search_trace32_docs` extracts
//! (or reuses cached) PDF text and returns case-insensitive substring hits
//! with short snippets. Both handlers require an active session — the frozen
//! contract checks the connection even though these tools only touch local
//! files — but release the client mutex before any filesystem scan or
//! `pdftotext` invocation, which runs on a blocking thread.
//!
//! A document's category is the file-name prefix before the first `_`, or
//! `other` when the name has no underscore. The optional `category` filter is
//! a case-insensitive prefix match on that category.
//!
//! Snippets are at most five non-overlapping matches per document. Each one
//! keeps up to 80 characters on either side of the match on UTF-8 boundaries,
//! trims the window, and renders line breaks as ` | `. Empty queries include
//! every extractable document without a `snippets` field.

use std::fs;
use std::path::PathBuf;

use serde_json::{Map, Value, json};

use crate::error::{Error, Result};
use crate::tools::args::Args;
use crate::tools::{ToolContext, ToolFuture, ToolOutput};
use crate::util::PdfCache;

/// Characters of context kept on each side of a match.
const SNIPPET_CONTEXT: usize = 80;
/// Maximum number of snippets reported per document.
const MAX_SNIPPETS: usize = 5;

/// One PDF document discovered under `<t32_dir>/pdf`.
struct DocEntry {
    category: String,
    name: String,
    pdf_path: PathBuf,
    size_kb: u64,
    txt_path: Option<PathBuf>,
}

impl DocEntry {
    /// Build the frozen document JSON object.
    fn to_json(&self) -> Map<String, Value> {
        let mut object = Map::new();
        object.insert("category".to_owned(), Value::String(self.category.clone()));
        object.insert("name".to_owned(), Value::String(self.name.clone()));
        object.insert(
            "pdf_path".to_owned(),
            Value::String(self.pdf_path.to_string_lossy().into_owned()),
        );
        object.insert("size_kb".to_owned(), Value::from(self.size_kb));
        if let Some(txt_path) = &self.txt_path {
            object.insert(
                "txt_path".to_owned(),
                Value::String(txt_path.to_string_lossy().into_owned()),
            );
        }
        object
    }
}

/// The category derived from a documentation file name.
///
/// The prefix before the first `_` is kept verbatim (it may be empty); names
/// without an underscore are `other`.
fn doc_category(name: &str) -> String {
    match name.split_once('_') {
        Some((prefix, _)) => prefix.to_owned(),
        None => "other".to_owned(),
    }
}

/// Remove `.` and resolve `..` components lexically, without touching the
/// filesystem.
///
/// A configured `T32SYS` may contain a `..` component (e.g.
/// `/opt/t32/../t32`), and paths built from the raw join are rejected by the
/// PDF cache's traversal guard, silently emptying every search while the
/// listing still shows files. Canonicalizing instead would resolve symlinks
/// and change every reported `pdf_path` (`/var` → `/private/var` on macOS),
/// so only the lexical form is normalized.
fn normalize_path(path: &std::path::Path) -> PathBuf {
    use std::path::Component;

    let is_absolute = path.is_absolute();
    // A relative path starting with `..` cannot be lexically collapsed in
    // place; anchor it at the current directory first so the whole `..` chain
    // resolves to a concrete path that contains no `..` components (which the
    // PDF cache's traversal guard rejects). Paths that do not start with `..`
    // keep their original relative form.
    let mut normalized = if !is_absolute
        && path
            .components()
            .find(|component| !matches!(component, Component::CurDir))
            .is_some_and(|component| matches!(component, Component::ParentDir))
    {
        std::env::current_dir().unwrap_or_default()
    } else {
        PathBuf::new()
    };
    let absolute = is_absolute || normalized.is_absolute();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() && !absolute {
                    normalized.push(component.as_os_str());
                }
                // Above the root, `..` is a no-op rather than a literal
                // component that would later fail the cache guard.
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

/// A document name the `trace32://docs/<name>` reader will serve.
///
/// Kept next to the tool listing so both surfaces agree: a colon is a
/// drive/stream qualifier and separators are path components, so files with
/// such names exist on disk but can never be read as a resource.
pub(crate) fn valid_document_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains(':')
        && name.to_ascii_lowercase().ends_with(".pdf")
}

/// Scan `<t32_dir>/pdf` for documents the `trace32://docs/<name>` reader
/// would serve, using the same discovery rule as the MCP resource listing in
/// `src/mcp/resources.rs::list`: an entry counts when its name passes
/// [`valid_document_name`] and its canonicalized path stays inside the
/// resolved `pdf/` directory and is a file. In-directory symlinks are
/// therefore followed and escaping ones skipped, exactly like the resource
/// listing and its reader.
///
/// Entries that cannot be read are skipped, and a missing directory yields an
/// empty list. Results are sorted by file name in byte order. Takes only the
/// paths it reads so the caller can move it into
/// [`tokio::task::spawn_blocking`].
fn scan_docs_in(t32_dir: &std::path::Path, cache: &PdfCache) -> Vec<DocEntry> {
    let pdf_dir = normalize_path(&t32_dir.join("pdf"));
    let mut docs = Vec::new();

    let Ok(canonical_pdf_dir) = pdf_dir.canonicalize() else {
        return docs;
    };
    let Ok(entries) = fs::read_dir(&pdf_dir) else {
        return docs;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        // Advertise only names the resource reader accepts (a colon is a
        // drive/stream qualifier, separators are path components); this is
        // the same predicate the resource listing applies, so a file named
        // `.pdf` (no extension for `Path::extension`, but a valid document
        // name) is listed by both surfaces.
        if !valid_document_name(file_name) {
            continue;
        }
        // Follow symlinks and require containment, exactly like `read` and
        // the resource listing: an entry is listed only when it resolves to
        // a file inside pdf/.
        let Ok(canonical) = path.canonicalize() else {
            continue;
        };
        if !canonical.starts_with(&canonical_pdf_dir) || !canonical.is_file() {
            continue;
        }
        let name = file_name.to_owned();
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        // The real cache file is `<stem>.<directory token>.<md5>.txt`
        // (PdfCache's content addressing plus the directory token that
        // separates same-named PDFs from different roots); the path is
        // found by name, without hashing the whole PDF on every listing.
        let txt_path = cache.existing_cache_path(&path);

        docs.push(DocEntry {
            category: doc_category(&name),
            name,
            pdf_path: path,
            size_kb: metadata.len() / 1024,
            txt_path,
        });
    }

    docs.sort_by(|left, right| left.name.as_bytes().cmp(right.name.as_bytes()));
    docs
}

/// Fail with [`Error::NotConnected`] unless a session is open, without holding
/// the client mutex beyond the check.
async fn ensure_connected(context: &ToolContext) -> Result<()> {
    let slot = context.client.lock().await;
    if slot.is_none() {
        return Err(Error::NotConnected);
    }
    Ok(())
}

/// List the installed PDF manuals, optionally filtered by category prefix.
pub fn list_trace32_docs(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        ensure_connected(&context).await?;
        let args = Args::new(arguments);
        let filter = args.s("category");

        let mut docs = Vec::new();
        let t32_dir = context.config.t32_dir.clone();
        let cache_dir = context.config.cache_dir.clone();
        // Directory scanning is blocking filesystem work; keep it off the
        // async runtime (CLAUDE.md rule 3).
        let scanned = tokio::task::spawn_blocking(move || {
            let cache = PdfCache::new(cache_dir);
            scan_docs_in(&t32_dir, &cache)
        })
        .await
        .map_err(|error| Error::Connection(format!("document scan task failed: {error}")))?;
        for doc in scanned {
            if let Some(filter) = &filter
                && !doc
                    .category
                    .to_lowercase()
                    .starts_with(&filter.to_lowercase())
            {
                continue;
            }
            docs.push(Value::Object(doc.to_json()));
        }
        let total = docs.len();
        Ok(ToolOutput::Json(json!({"docs": docs, "total": total})))
    })
}

/// Search extracted PDF text for a case-insensitive substring.
pub fn search_trace32_docs(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        ensure_connected(&context).await?;
        let args = Args::new(arguments);
        let query = args.required_s("search_trace32_docs", "query")?;

        let cache_dir = context.config.cache_dir.clone();
        let program = context.pdf_program.clone();
        let search_query = query.clone();
        let t32_dir = context.config.t32_dir.clone();

        // Both the directory scan and the `pdftotext` extraction are blocking;
        // keep both off the async runtime (CLAUDE.md rule 3).
        let (matches, failed, total) = tokio::task::spawn_blocking(move || {
            let cache = match program {
                Some(program) => PdfCache::with_pdftotext(cache_dir, program),
                None => PdfCache::new(cache_dir),
            };
            let docs = scan_docs_in(&t32_dir, &cache);
            let total = docs.len();
            let mut matches = Vec::new();
            let mut failed = 0usize;
            for doc in docs {
                // A document that cannot be extracted is skipped; the other
                // results are still returned.
                let Ok(text) = cache.extract(&doc.pdf_path) else {
                    failed += 1;
                    continue;
                };
                let snippets = snippets_for(&text, &search_query);
                // A non-empty query only reports documents with at least one
                // hit; an empty query reports every extractable document,
                // which then carries no `snippets` field at all.
                if search_query.is_empty() || !snippets.is_empty() {
                    matches.push((doc, snippets));
                }
            }
            (matches, failed, total)
        })
        .await
        .map_err(|error| Error::Connection(format!("document search task failed: {error}")))?;
        // A query that returns nothing because every extraction failed is
        // indistinguishable from "not found" for the caller; leave a trace
        // so an operator can see the extraction pipeline is broken.
        if failed > 0 && matches.is_empty() && total > 0 {
            tracing::warn!(
                "document search matched none of {total} documents: {failed} extraction(s) failed"
            );
        }

        let mut results = Vec::with_capacity(matches.len());
        for (doc, snippets) in matches {
            let mut object = doc.to_json();
            // `snippets` only appears when there is at least one excerpt
            // (`docs/tool-spec.md` §search_trace32_docs).
            if !snippets.is_empty() {
                object.insert("snippets".to_owned(), json!(snippets));
            }
            results.push(Value::Object(object));
        }
        let total = results.len();
        Ok(ToolOutput::Json(
            json!({"query": query, "results": results, "total": total}),
        ))
    })
}

/// Collect up to [`MAX_SNIPPETS`] non-overlapping snippets for `query`.
///
/// Matching is case-insensitive. An empty query yields no snippets; the
/// caller still includes the document in the result.
fn snippets_for(text: &str, query: &str) -> Vec<String> {
    if query.is_empty() {
        return Vec::new();
    }
    let needle = query.to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }

    let lowered = LoweredText::new(text);
    let mut snippets = Vec::new();
    let mut from = 0usize;
    while snippets.len() < MAX_SNIPPETS {
        let Some(offset) = lowered.text[from..].find(&needle) else {
            break;
        };
        let lower_start = from + offset;
        let lower_end = lower_start + needle.len();
        let start = lowered.original_index(lower_start);
        let end = lowered.original_index(lower_end);
        snippets.push(snippet_around(text, start, end));
        from = lower_end;
    }
    snippets
}

/// A lowercased copy of a text plus the mapping from lowered byte offsets back
/// to the original text's byte offsets.
///
/// Lowercasing can change a character's UTF-8 length (and expand one character
/// into several), so searching the original bytes with a lowercased needle
/// would not be safe. The map records, for every byte of the lowered text, the
/// original character index it came from; one sentinel entry maps the end of
/// the lowered text to the end of the original text.
struct LoweredText {
    text: String,
    map: Vec<usize>,
}

impl LoweredText {
    fn new(original: &str) -> Self {
        let mut text = String::with_capacity(original.len());
        let mut map = Vec::with_capacity(original.len() + 1);
        for (index, character) in original.char_indices() {
            for lowered in character.to_lowercase() {
                text.push(lowered);
                for _ in 0..lowered.len_utf8() {
                    map.push(index);
                }
            }
        }
        map.push(original.len());
        Self { text, map }
    }

    /// The original byte offset corresponding to a lowered byte offset.
    fn original_index(&self, lowered_index: usize) -> usize {
        self.map[lowered_index]
    }
}

/// Render the window around `text[start..end]` as one snippet.
fn snippet_around(text: &str, start: usize, end: usize) -> String {
    let window_start = steps_back(text, start, SNIPPET_CONTEXT);
    let window_end = steps_forward(text, end, SNIPPET_CONTEXT);
    text[window_start..window_end]
        .trim()
        .replace("\r\n", " | ")
        .replace('\n', " | ")
}

/// Move `index` back at most `steps` characters, staying on UTF-8 boundaries.
fn steps_back(text: &str, mut index: usize, steps: usize) -> usize {
    for _ in 0..steps {
        match text[..index].chars().next_back() {
            Some(character) => index -= character.len_utf8(),
            None => break,
        }
    }
    index
}

/// Move `index` forward at most `steps` characters, staying on UTF-8
/// boundaries.
fn steps_forward(text: &str, mut index: usize, steps: usize) -> usize {
    for _ in 0..steps {
        match text[index..].chars().next() {
            Some(character) => index += character.len_utf8(),
            None => break,
        }
    }
    index
}
