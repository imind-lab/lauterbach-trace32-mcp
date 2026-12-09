// SPDX-License-Identifier: Apache-2.0

//! PDF text extraction with a checksum-addressed on-disk cache.
//!
//! The cache stores one file per PDF version, `<root>/<stem>.<md5>.txt`,
//! where the checksum is the MD5 of the PDF file. A cached text is reused
//! when that exact file exists; otherwise the PDF is extracted again. Each
//! entry is replaced atomically through a temporary file in the same
//! directory, and the checksum in the file name makes concurrent extractions
//! of different versions of the same document write different files.
//!
//! `pdftotext` runs as a child process under a deadline. A missing executable
//! yields [`Error::Unsupported`], a deadline breach yields [`Error::Timeout`],
//! and a non-zero exit yields [`Error::Command`] with captured stderr.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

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
        let stem = pdf.file_stem().ok_or_else(|| {
            Error::InvalidArgument(format!(
                "PDF path '{}' has no file name to cache under",
                pdf.display()
            ))
        })?;

        if let Some(text) = cached_text(&self.root, stem, &checksum) {
            return Ok(text);
        }

        let output = run_pdftotext(&self.program, pdf, self.timeout)?;
        let text = String::from_utf8_lossy(&output).into_owned();

        // TOCTOU guard: the checksum above was taken before `pdftotext` ran;
        // a file that changed meanwhile would make its extracted text a
        // half-consistent entry under the old checksum. Only a stable file
        // populates the checksum-addressed cache; the text is returned either
        // way and the next call re-checks and re-extracts.
        if file_md5(pdf).is_ok_and(|after| after == checksum) {
            // Cache entries are addressed by the source PDF's checksum (one
            // atomic rename per entry), so two concurrent extractions of
            // different versions of the same document write different files
            // and can never tear an entry or serve one version's text under
            // another's checksum.
            match write_atomic(&self.cache_path(stem, &checksum), text.as_bytes()) {
                Ok(()) => {
                    // A write prunes the other cached versions of the same
                    // document, so the per-document cache cannot grow without
                    // bound over a firmware's history. A prune failure is
                    // harmless (one stale entry lingers) and best-effort.
                    prune_other_versions(&self.root, stem, &checksum);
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

    /// The cache file the extracted text of `pdf` lives in, whether it
    /// exists yet or not (`<root>/<stem>.<md5>.txt`).
    ///
    /// Returns `None` when the PDF has no file name to cache under or its
    /// checksum cannot be read. Callers that advertise the path (the
    /// documentation tools' `txt_path` field) ask `PdfCache` itself so the
    /// reported name can never drift from the real cache addressing.
    pub fn cache_path_for(&self, pdf: &Path) -> Option<PathBuf> {
        let checksum = file_md5(pdf).ok()?;
        let stem = pdf.file_stem()?;
        Some(content_path(&self.root, stem, &checksum))
    }

    fn cache_path(&self, stem: &std::ffi::OsStr, checksum: &str) -> PathBuf {
        content_path(&self.root, stem, checksum)
    }
}

/// The content-addressed cache file for one PDF version.
fn content_path(root: &Path, stem: &std::ffi::OsStr, checksum: &str) -> PathBuf {
    let mut name = OsString::from(stem);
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
fn prune_other_versions(root: &Path, stem: &std::ffi::OsStr, keep_checksum: &str) {
    // A non-UTF-8 stem cannot match a cache file name we would have written
    // (`content_path` builds it from the same stem, which the rename already
    // handled), so there is nothing to prune.
    let Some(stem) = stem.to_str() else {
        return;
    };
    let prefix = format!("{stem}.");
    let keep = format!("{keep_checksum}.txt");
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file_name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(rest) = file_name.strip_prefix(&prefix) else {
            continue;
        };
        if rest == keep {
            continue;
        }
        // `<md5>.txt` is exactly 36 characters; anything else under the stem
        // prefix (a directory, another file shape) is not a cache version.
        if rest.len() == 36 && rest.ends_with(".txt") {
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

fn cached_text(root: &Path, stem: &std::ffi::OsStr, checksum: &str) -> Option<String> {
    let path = content_path(root, stem, checksum);
    let metadata = fs::metadata(&path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn file_md5(path: &Path) -> Result<String> {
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
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut temp_name = OsString::from(".");
    temp_name.push(file_name);
    temp_name.push(format!(".{}.{counter}.tmp", std::process::id()));
    let temp_path = parent.join(temp_name);

    fs::write(&temp_path, contents).map_err(|error| {
        let _ = fs::remove_file(&temp_path);
        Error::Command(format!(
            "failed to write PDF cache file '{}': {error}",
            path.display()
        ))
    })?;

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
