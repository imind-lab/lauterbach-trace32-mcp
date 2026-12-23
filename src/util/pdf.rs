// SPDX-License-Identifier: Apache-2.0

//! PDF text extraction with a checksum-addressed on-disk cache.
//!
//! The cache stores one file per PDF version,
//! `<root>/<stem>.<dir-token>.<md5>.txt`, where the checksum is the MD5 of
//! the PDF file and the directory token keeps same-named PDFs from
//! different installations apart. A cached text is reused when that exact
//! file exists; otherwise the PDF is extracted again. Each entry is
//! replaced atomically through a temporary file in the same directory, and
//! the checksum in the file name makes concurrent extractions of different
//! versions of the same document write different files.
//!
//! `pdftotext` runs as a child process under a deadline. A missing executable
//! yields [`Error::Unsupported`], a deadline breach yields [`Error::Timeout`],
//! and a non-zero exit yields [`Error::Command`] with captured stderr.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use md5::{Digest, Md5};

use crate::error::{Error, Result};

/// Default deadline for a single `pdftotext` invocation.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);

/// How often the child process is polled while extracting.
const POLL_INTERVAL: Duration = Duration::from_millis(5);

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// On-disk cache for PDF-to-text extraction.
pub struct PdfCache {
    root: PathBuf,
    program: PathBuf,
    timeout: Duration,
}

impl PdfCache {
    /// Create a cache rooted at `root` that invokes `pdftotext` from `PATH`.
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            program: PathBuf::from("pdftotext"),
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// Create a cache that invokes a specific extractor executable.
    ///
    /// Tests use this to inject a fake `pdftotext` without mutating the
    /// process environment. Deployments normally use [`PdfCache::new`].
    pub fn with_pdftotext(root: PathBuf, program: PathBuf) -> Self {
        Self {
            root,
            program,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// Override the per-PDF extraction deadline.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Extracting text from `pdf`, reusing a checksum-addressed cache hit.
    pub fn extract(&self, pdf: &Path) -> Result<String> {
        validate_pdf(pdf)?;

        fs::create_dir_all(&self.root).map_err(|error| {
            Error::Command(format!(
                "failed to create PDF cache directory '{}': {error}",
                self.root.display()
            ))
        })?;

        let checksum = file_md5(pdf)?;
        // The cache name is built from the file stem; a path without one
        // (a bare root) cannot be cached.
        if pdf.file_stem().is_none() {
            return Err(Error::InvalidArgument(format!(
                "PDF path '{}' has no file name to cache under",
                pdf.display()
            )));
        }

        if let Some(text) = cached_text(&self.root, pdf, &checksum) {
            return Ok(text);
        }

        let output = run_pdftotext(&self.program, pdf, self.timeout)?;
        let text = String::from_utf8_lossy(&output).into_owned();

        // TOCTOU guard: the checksum above was taken before `pdftotext` ran;
        // a file that changed meanwhile would make its extracted text a
        // half-consistent entry under the old checksum. Only a stable file
        // populates the checksum-addressed cache; the text is returned either
        // way and the next call re-checks and re-extracts.
        // The recheck bypasses the checksum memo: a memo hit would return
        // the pre-extraction checksum and silently pass the guard.
        if hash_file(pdf).is_ok_and(|after| after == checksum) {
            // Cache entries are addressed by the source PDF's checksum (one
            // atomic rename per entry), so two concurrent extractions of
            // different versions of the same document write different files
            // and can never tear an entry or serve one version's text under
            // another's checksum.
            match write_atomic(&self.cache_path(pdf, &checksum), text.as_bytes()) {
                Ok(()) => {
                    // A write prunes the other cached versions of the same
                    // document, so the per-document cache cannot grow without
                    // bound over a firmware's history. A prune failure is
                    // harmless (one stale entry lingers) and best-effort.
                    prune_other_versions(&self.root, pdf, &checksum);
                }
                // Cache maintenance is best-effort: the extracted text is
                // valid and reusable for this call even when it cannot be
                // persisted (full disk, read-only cache); the next call
                // simply re-extracts.
                Err(error) => tracing::warn!(
                    "PDF cache write failed for '{}': {error}; the text is returned without caching",
                    pdf.display()
                ),
            }
        }
        Ok(text)
    }

    /// An existing cache file for `pdf`, found without hashing the PDF.
    ///
    /// Cache entries are content-addressed (`<root>/<stem>.<md5>.txt`), so
    /// their shape identifies them from the name alone. Listing callers
    /// (the documentation tools' `txt_path` field) use this instead of
    /// [`Self::extract`]'s checksum path, which would read every PDF in the
    /// installation in full on every request. When several versions of one
    /// document exist, the most recently modified entry wins.
    ///
    /// Returns `None` when the PDF has no UTF-8 file name to cache under or
    /// no cache entry currently exists.
    pub fn existing_cache_path(&self, pdf: &Path) -> Option<PathBuf> {
        let stem = pdf.file_stem()?.to_str()?;
        let prefix = format!("{stem}.{}.", parent_token(pdf));
        let mut newest: Option<(SystemTime, PathBuf)> = None;
        for entry in fs::read_dir(&self.root).ok()?.flatten() {
            let Ok(file_name) = entry.file_name().into_string() else {
                continue;
            };
            let Some(rest) = file_name.strip_prefix(&prefix) else {
                continue;
            };
            // `<md5>.txt` is exactly 36 characters; anything else under the
            // stem prefix is not a cache version.
            if rest.len() != 36 || !rest.ends_with(".txt") {
                continue;
            }
            // The first 32 bytes are the checksum; test bytes (not a str
            // slice) so a non-ASCII file name cannot split a character.
            if !rest.as_bytes()[..32].iter().all(u8::is_ascii_hexdigit) {
                continue;
            }
            // Use symlink_metadata so a symlink in the cache directory cannot
            // make a listing advertise a file outside the cache root.
            let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if !metadata.is_file() {
                continue;
            }
            let modified = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            if newest.as_ref().is_none_or(|(time, _)| modified > *time) {
                newest = Some((modified, entry.path()));
            }
        }
        newest.map(|(_, path)| path)
    }

    fn cache_path(&self, pdf: &Path, checksum: &str) -> PathBuf {
        content_path(&self.root, pdf, checksum)
    }
}

/// A short, stable token for the PDF's parent directory.
///
/// Every TRACE32 installation ships the same file names
/// (`api_remote_c.pdf`, ...), so the stem alone cannot key the cache: two
/// installations sharing one cache directory would prune each other's
/// entries on every write. The token namespaces the entries per source
/// directory while the checksum keeps versions of one file apart.
fn parent_token(pdf: &Path) -> String {
    // Resolve the parent directory so the same installation reached through a
    // different spelling (a symlink, or a `/var` vs `/private/var` alias on
    // macOS) maps to the same token for both listing and extraction.
    let parent = pdf
        .parent()
        .map(|parent| {
            fs::canonicalize(parent)
                .unwrap_or_else(|_| parent.to_path_buf())
                .to_string_lossy()
                .into_owned()
        })
        .unwrap_or_default();
    let mut hasher = Md5::new();
    hasher.update(parent.as_bytes());
    let mut token = String::with_capacity(8);
    for byte in &hasher.finalize()[..4] {
        let _ = write!(token, "{byte:02x}");
    }
    token
}

/// The content-addressed cache file for one PDF version.
fn content_path(root: &Path, pdf: &Path, checksum: &str) -> PathBuf {
    let mut name = OsString::from(pdf.file_stem().unwrap_or_default());
    name.push(".");
    name.push(parent_token(pdf));
    name.push(".");
    name.push(checksum);
    name.push(".txt");
    root.join(name)
}

/// Remove every cached version of `stem` other than `keep_checksum`.
///
/// The entry just written is the newest extraction of the document; older
/// revisions accumulate one file per PDF change and would otherwise grow the
/// cache without bound. Purely best-effort: an entry that cannot be removed
/// (read-only cache, concurrent writer) simply lingers. Only files matching
/// the `<stem>.<md5>.txt` shape are touched, so unrelated files in the cache
/// root are left alone.
fn prune_other_versions(root: &Path, pdf: &Path, keep_checksum: &str) {
    // A non-UTF-8 stem cannot match a cache file name we would have written
    // (`content_path` builds it from the same stem, which the rename already
    // handled), so there is nothing to prune.
    let Some(stem) = pdf.file_stem().and_then(|stem| stem.to_str()) else {
        return;
    };
    let prefix = format!("{stem}.{}.", parent_token(pdf));
    // Entries from the token-less legacy format would linger forever once
    // the new prefix stops matching them.
    let legacy_prefix = format!("{stem}.");
    let keep = format!("{keep_checksum}.txt");
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file_name) = entry.file_name().into_string() else {
            continue;
        };
        let is_version = file_name
            .strip_prefix(&prefix)
            .is_some_and(|rest| rest.len() == 36 && rest.ends_with(".txt"));
        // The legacy shape is `<stem>.<md5>.txt`; the new shape's remainder
        // is 45 characters, so the two cannot collide.
        let is_legacy = !is_version
            && file_name
                .strip_prefix(&legacy_prefix)
                .is_some_and(|rest| rest.len() == 36 && rest.ends_with(".txt"));
        if is_version && file_name.strip_prefix(&prefix) == Some(keep.as_str()) {
            continue;
        }
        if is_version || is_legacy {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn validate_pdf(pdf: &Path) -> Result<()> {
    if pdf.as_os_str().is_empty() {
        return Err(Error::InvalidArgument("PDF path is empty".to_owned()));
    }
    if pdf
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(Error::InvalidArgument(format!(
            "PDF path '{}' must not contain '..' components",
            pdf.display()
        )));
    }
    let metadata = fs::metadata(pdf).map_err(|error| {
        Error::InvalidArgument(format!(
            "PDF file '{}' is not accessible: {error}",
            pdf.display()
        ))
    })?;
    if !metadata.is_file() {
        return Err(Error::InvalidArgument(format!(
            "PDF path '{}' is not a regular file",
            pdf.display()
        )));
    }
    Ok(())
}

fn cached_text(root: &Path, pdf: &Path, checksum: &str) -> Option<String> {
    let path = content_path(root, pdf, checksum);
    let metadata = fs::symlink_metadata(&path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// One memoized PDF checksum.
struct ChecksumEntry {
    len: u64,
    modified: Option<SystemTime>,
    checksum: String,
}

/// Process-wide checksum memo keyed by path.
///
/// Listing and searching the documentation scans every PDF; a search then
/// extracts each one, asking for the same checksum again. Without the memo
/// every request re-reads whole PDFs even when all extractions are cached.
/// Entries are invalidated by length and modification time, so a rewritten
/// PDF is re-hashed; a same-length rewrite that also keeps the old mtime
/// (filesystem timestamp granularity) would stay cached until it changes
/// again.
fn checksum_cache() -> &'static Mutex<HashMap<PathBuf, ChecksumEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, ChecksumEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn file_md5(path: &Path) -> Result<String> {
    // A metadata probe lets a memo hit avoid opening (and reading) the PDF;
    // when metadata itself fails, the open below still reports the usual
    // error.
    let probe = fs::metadata(path).ok();
    let len = probe.as_ref().map(std::fs::Metadata::len);
    let modified = probe.as_ref().and_then(|metadata| metadata.modified().ok());
    if let (Some(len), Ok(cache)) = (len, checksum_cache().lock())
        && let Some(entry) = cache.get(path)
        && entry.len == len
        && entry.modified == modified
    {
        return Ok(entry.checksum.clone());
    }

    let hex = hash_file(path)?;
    if let (Some(len), Ok(mut cache)) = (len, checksum_cache().lock()) {
        cache.insert(
            path.to_path_buf(),
            ChecksumEntry {
                len,
                modified,
                checksum: hex.clone(),
            },
        );
    }
    Ok(hex)
}

/// Hash the file as it is right now, bypassing the checksum memo.
///
/// The TOCTOU recheck after `pdftotext` runs must observe the current
/// bytes: a memo hit would return the pre-extraction checksum and
/// silently pass the guard.
fn hash_file(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path).map_err(|error| {
        Error::Command(format!("failed to open PDF '{}': {error}", path.display()))
    })?;
    let mut hasher = Md5::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|error| {
            Error::Command(format!("failed to read PDF '{}': {error}", path.display()))
        })?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }

    let mut hex = String::with_capacity(32);
    for byte in hasher.finalize() {
        let _ = write!(hex, "{byte:02x}");
    }
    Ok(hex)
}

fn write_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    let parent = path.parent().ok_or_else(|| {
        Error::Command(format!(
            "cache path '{}' has no parent directory",
            path.display()
        ))
    })?;
    fs::create_dir_all(parent).map_err(|error| {
        Error::Command(format!(
            "failed to create PDF cache directory '{}': {error}",
            parent.display()
        ))
    })?;

    let file_name = path.file_name().ok_or_else(|| {
        Error::Command(format!("cache path '{}' has no file name", path.display()))
    })?;
    // Create the temporary file with O_EXCL (`create_new`) and an
    // unpredictable suffix so a pre-planted symlink or file at the temporary
    // name can neither redirect the write nor be truncated.
    let mut created = None;
    for _ in 0..16 {
        let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        let mut temp_name = OsString::from(".");
        temp_name.push(file_name);
        temp_name.push(format!(".{}.{counter}.{nanos}.tmp", std::process::id()));
        let temp_path = parent.join(temp_name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
        {
            Ok(file) => {
                created = Some((file, temp_path));
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(Error::Command(format!(
                    "failed to write PDF cache file '{}': {error}",
                    path.display()
                )));
            }
        }
    }
    let Some((mut temp_file, temp_path)) = created else {
        return Err(Error::Command(format!(
            "failed to create a temporary PDF cache file for '{}'",
            path.display()
        )));
    };
    if let Err(error) = temp_file
        .write_all(contents)
        .and_then(|()| temp_file.flush())
    {
        drop(temp_file);
        let _ = fs::remove_file(&temp_path);
        return Err(Error::Command(format!(
            "failed to write PDF cache file '{}': {error}",
            path.display()
        )));
    }
    drop(temp_file);

    fs::rename(&temp_path, path).map_err(|error| {
        let _ = fs::remove_file(&temp_path);
        Error::Command(format!(
            "failed to replace PDF cache file '{}': {error}",
            path.display()
        ))
    })
}

fn run_pdftotext(program: &Path, pdf: &Path, timeout: Duration) -> Result<Vec<u8>> {
    let mut command = Command::new(program);
    command
        .arg("-layout")
        .arg(pdf)
        .arg("-")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(Error::Unsupported(format!(
                "pdftotext executable '{}' was not found; install poppler-utils or provide a valid path",
                program.display()
            )));
        }
        Err(error) => {
            return Err(Error::Command(format!(
                "failed to start pdftotext '{}': {error}",
                program.display()
            )));
        }
    };

    let stdout = match child.stdout.take() {
        Some(pipe) => pipe,
        None => {
            terminate(&mut child);
            return Err(Error::Command(
                "failed to capture pdftotext stdout".to_owned(),
            ));
        }
    };
    let stderr = match child.stderr.take() {
        Some(pipe) => pipe,
        None => {
            terminate(&mut child);
            return Err(Error::Command(
                "failed to capture pdftotext stderr".to_owned(),
            ));
        }
    };

    // Drain both pipes concurrently so a chatty child cannot block on a full
    // pipe buffer while the parent waits for it to exit.
    let stdout_reader = std::thread::spawn(move || read_pipe(stdout));
    let stderr_reader = std::thread::spawn(move || read_pipe(stderr));

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    break None;
                }
                std::thread::sleep(POLL_INTERVAL);
            }
            Err(error) => {
                terminate(&mut child);
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(Error::Command(format!(
                    "failed while waiting for pdftotext: {error}"
                )));
            }
        }
    };

    let Some(status) = status else {
        terminate(&mut child);
        let _ = stdout_reader.join();
        let _ = stderr_reader.join();
        return Err(Error::Timeout(format!(
            "pdftotext did not finish within {timeout:?}"
        )));
    };

    let stdout = match stdout_reader.join() {
        Ok(Ok(bytes)) => bytes,
        _ => Vec::new(),
    };
    let stderr = match stderr_reader.join() {
        Ok(Ok(bytes)) => bytes,
        _ => Vec::new(),
    };

    if !status.success() {
        let detail = String::from_utf8_lossy(&stderr);
        let detail = detail.trim();
        let suffix = if detail.is_empty() {
            String::new()
        } else {
            format!(": {detail}")
        };
        return Err(Error::Command(format!(
            "pdftotext failed with {status}{suffix}"
        )));
    }

    Ok(stdout)
}

fn read_pipe(mut pipe: impl Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    pipe.read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn terminate(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_pdf(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        std::env::temp_dir().join(format!(
            "t32-mcp-pdf-md5-{label}-{}-{nanos}.pdf",
            std::process::id()
        ))
    }

    #[test]
    fn checksums_are_memoized_by_length_and_modification_time() {
        let path = temp_pdf("memo");
        fs::write(&path, b"%PDF-1.4 first").expect("write pdf");
        let first = file_md5(&path).expect("hash first version");

        // A same-size rewrite may keep the timestamp (coarse granularity);
        // force a different length so invalidation is observable.
        fs::write(&path, b"%PDF-1.4 second version").expect("rewrite pdf");
        let second = file_md5(&path).expect("hash second version");
        assert_ne!(first, second, "a changed PDF must be re-hashed");
        assert_eq!(second, file_md5(&path).expect("hash cached version"));

        let _ = fs::remove_file(&path);
    }

    #[cfg(unix)]
    #[test]
    fn an_unchanged_pdf_is_not_reopened_on_a_memo_hit() {
        use std::os::unix::fs::PermissionsExt;

        let path = temp_pdf("unreadable");
        fs::write(&path, b"%PDF-1.4 memo").expect("write pdf");
        let first = file_md5(&path).expect("hash pdf");

        // Metadata still succeeds, but opening for read does not. A memo hit
        // must return the recorded checksum without opening the file.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).expect("chmod pdf");
        let cached = file_md5(&path).expect("memo hit must not reopen the file");
        assert_eq!(first, cached);

        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("restore chmod");
        let _ = fs::remove_file(&path);
    }
}
