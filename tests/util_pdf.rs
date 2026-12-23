// SPDX-License-Identifier: Apache-2.0

//! Contract tests for `util::pdf::PdfCache`.
//!
//! The extraction tests never depend on a real `pdftotext`: a fake shell
//! executable is created inside each temporary directory and passed to the
//! cache through `PdfCache::with_pdftotext`. This keeps the tests hermetic and
//! avoids mutating the process environment while tests run in parallel.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
// `Duration`/`Instant` are used by the deadline tests, which are Unix-only
// (they run a fake shell extractor); keep the imports per-platform so the
// Windows build has no unused-import errors under `clippy -D warnings`.
#[cfg(unix)]
use std::time::{Duration, Instant};

use lauterbach_trace32_mcp::error::Error;
use lauterbach_trace32_mcp::util::PdfCache;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let unique = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "t32-mcp-util-pdf-{label}-{}-{nanos}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temporary directory");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[cfg(unix)]
fn fake_pdftotext(dir: &Path, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let path = dir.join("fake-pdftotext");
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write fake pdftotext");
    let mut permissions = fs::metadata(&path)
        .expect("stat fake pdftotext")
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&path, permissions).expect("make fake pdftotext executable");
    path
}

#[cfg(unix)]
fn md5_hex(bytes: &[u8]) -> String {
    use md5::{Digest, Md5};

    let digest = Md5::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The cache file name `PdfCache` derives for one PDF version:
/// `<stem>.<dir-token>.<md5>.txt`. The directory token (first 8 hex of the
/// parent directory path's MD5) keeps same-stemmed PDFs from different
/// installations from sharing or pruning each other's entries.
#[cfg(unix)]
fn cache_name(pdf: &Path, content: &[u8]) -> String {
    let stem = pdf
        .file_stem()
        .and_then(|stem| stem.to_str())
        .expect("pdf file stem");
    let parent = pdf
        .parent()
        .map(|parent| {
            fs::canonicalize(parent)
                .unwrap_or_else(|_| parent.to_path_buf())
                .to_string_lossy()
                .into_owned()
        })
        .unwrap_or_default();
    let token = &md5_hex(parent.as_bytes())[..8];
    format!("{stem}.{token}.{}.txt", md5_hex(content))
}

#[cfg(unix)]
fn write_pdf(root: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let docs = root.join("docs");
    fs::create_dir_all(&docs).expect("create docs directory");
    let pdf = docs.join(name);
    fs::write(&pdf, bytes).expect("write fake pdf");
    pdf
}

#[cfg(unix)]
#[test]
fn extraction_writes_cache_files_and_reuses_them_on_checksum_hit() {
    let dir = TempDir::new("hit");
    let pdf = write_pdf(dir.path(), "manual.pdf", b"%PDF-1.7 payload");
    let tool = fake_pdftotext(dir.path(), "printf 'hello from pdf\\n'");
    let cache_root = dir.path().join("cache");
    let cache = PdfCache::with_pdftotext(cache_root.clone(), tool.clone());

    let first = cache.extract(&pdf).expect("first extraction");
    assert_eq!(first, "hello from pdf\n");

    // The cache entry is addressed by the source directory and checksum: one
    // file per PDF version, so a concurrent extraction of another version can
    // never tear the entry or mislabel it.
    let text_path = cache_root.join(cache_name(&pdf, b"%PDF-1.7 payload"));
    assert_eq!(fs::read_to_string(&text_path).unwrap(), first);
    assert!(!cache_root.join("manual.txt").exists());
    assert!(!cache_root.join("manual.md5").exists());

    // Replace the extractor with one that would produce different text. A
    // checksum-addressed hit must return the cached text without running it.
    fs::write(&tool, "#!/bin/sh\nprintf 'changed output\\n'\n").expect("rewrite fake tool");
    let second = cache.extract(&pdf).expect("cached extraction");
    assert_eq!(second, first);
}

#[cfg(unix)]
#[test]
fn cache_entries_are_addressed_by_the_pdf_checksum() {
    let dir = TempDir::new("addressed");
    let pdf = write_pdf(dir.path(), "manual.pdf", b"%PDF-1.7 payload");
    let tool = fake_pdftotext(dir.path(), "printf 'first text\\n'");
    let cache_root = dir.path().join("cache");
    let cache = PdfCache::with_pdftotext(cache_root.clone(), tool.clone());

    assert_eq!(cache.extract(&pdf).unwrap(), "first text\n");
    let addressed = cache_root.join(cache_name(&pdf, b"%PDF-1.7 payload"));
    assert_eq!(fs::read_to_string(&addressed).unwrap(), "first text\n");

    // A leftover legacy checksum file must not affect caching.
    fs::write(
        cache_root.join("manual.md5"),
        "00000000000000000000000000000000",
    )
    .unwrap();

    fs::write(&tool, "#!/bin/sh\nprintf 'second text\\n'\n").expect("rewrite fake tool");
    assert_eq!(
        cache.extract(&pdf).unwrap(),
        "first text\n",
        "cache hit ignores the legacy md5"
    );
    assert_ne!(
        fs::read_to_string(&addressed).unwrap(),
        "second text\n",
        "the legacy md5 file must not invalidate the addressed entry"
    );
}

#[cfg(unix)]
#[test]
fn pdf_content_change_invalidates_the_cache() {
    let dir = TempDir::new("pdf-change");
    let pdf = write_pdf(dir.path(), "manual.pdf", b"%PDF first revision");
    let tool = fake_pdftotext(dir.path(), "printf 'first\\n'");
    let cache = PdfCache::with_pdftotext(dir.path().join("cache"), tool.clone());

    assert_eq!(cache.extract(&pdf).unwrap(), "first\n");
    fs::write(&pdf, b"%PDF second revision").unwrap();
    fs::write(&tool, "#!/bin/sh\nprintf 'second\\n'\n").unwrap();
    // A new source checksum addresses a new cache entry, so the changed PDF
    // is re-extracted instead of serving the stale text.
    assert_eq!(cache.extract(&pdf).unwrap(), "second\n");
}

#[cfg(unix)]
#[test]
fn missing_pdftotext_returns_a_typed_unsupported_error() {
    let dir = TempDir::new("missing-tool");
    let pdf = write_pdf(dir.path(), "manual.pdf", b"%PDF payload");
    let cache = PdfCache::with_pdftotext(
        dir.path().join("cache"),
        dir.path().join("definitely-not-pdftotext"),
    );

    match cache.extract(&pdf) {
        Err(Error::Unsupported(message)) => {
            assert!(
                message.contains("pdftotext"),
                "message should name the missing tool: {message}"
            );
        }
        other => panic!("expected Unsupported error, got {other:?}"),
    }
    assert!(
        !dir.path()
            .join("cache")
            .join(cache_name(&pdf, b"%PDF payload"))
            .exists()
    );
}

#[cfg(unix)]
#[test]
fn a_pdf_replaced_between_checksum_and_extraction_is_not_cached() {
    // TOCTOU guard: the checksum that addresses the cache entry is taken
    // before `pdftotext` runs; if the PDF is swapped while the child reads
    // it, the extracted text belongs to a different file than the one the
    // checksum names. Such a half-consistent entry must not be written —?the
    // text is still returned, and the next call re-checks and re-extracts.
    let dir = TempDir::new("toctou");
    let pdf = write_pdf(dir.path(), "manual.pdf", b"%PDF original");
    // The fake extractor swaps the file it extracts (argument 2 is the PDF,
    // after the `-layout` flag) before printing its text.
    let tool = fake_pdftotext(
        dir.path(),
        "printf 'extracted text\\n'; printf '%%PDF replaced' > \"$2\"",
    );
    let cache_root = dir.path().join("cache");
    let cache = PdfCache::with_pdftotext(cache_root.clone(), tool);

    assert_eq!(cache.extract(&pdf).unwrap(), "extracted text\n");
    assert!(
        !cache_root.join(cache_name(&pdf, b"%PDF original")).exists(),
        "the half-consistent entry must not be cached"
    );
    assert!(!cache_root.join(cache_name(&pdf, b"%PDF replaced")).exists());
}

#[cfg(unix)]
#[test]
fn cache_write_failures_are_best_effort() {
    // A cache that cannot be written into (e.g. a full disk or a read-only
    // cache directory) must not fail the extraction: the text is valid and
    // reusable for this call, and the next call simply re-extracts. Only a
    // cache directory that cannot even be created stays a hard error.
    let dir = TempDir::new("write-fail");
    let pdf = write_pdf(dir.path(), "manual.pdf", b"%PDF payload");
    let tool = fake_pdftotext(dir.path(), "printf 'text\\n'");
    let cache_root = dir.path().join("cache");
    fs::create_dir_all(&cache_root).unwrap();
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = fs::metadata(&cache_root).unwrap().permissions();
    permissions.set_mode(0o555);
    fs::set_permissions(&cache_root, permissions).unwrap();

    let cache = PdfCache::with_pdftotext(cache_root.clone(), tool);
    assert_eq!(cache.extract(&pdf).unwrap(), "text\n");
    assert!(!cache_root.join(cache_name(&pdf, b"%PDF payload")).exists());
}

#[cfg(unix)]
#[test]
fn stale_cache_versions_are_pruned_keeping_the_newest() {
    // Each PDF revision addresses a new cache entry; a write prunes the
    // other versions of the same document so the per-document cache cannot
    // grow without bound over a firmware's history.
    let dir = TempDir::new("prune");
    let pdf = write_pdf(dir.path(), "manual.pdf", b"%PDF v1");
    let tool = fake_pdftotext(dir.path(), "printf 'first\\n'");
    let cache_root = dir.path().join("cache");
    let cache = PdfCache::with_pdftotext(cache_root.clone(), tool);

    assert_eq!(cache.extract(&pdf).unwrap(), "first\n");
    let v1 = cache_root.join(cache_name(&pdf, b"%PDF v1"));
    assert!(v1.exists(), "the first version's entry exists");

    fs::write(&pdf, b"%PDF v2").unwrap();
    assert_eq!(cache.extract(&pdf).unwrap(), "first\n");
    let v2 = cache_root.join(cache_name(&pdf, b"%PDF v2"));
    assert!(v2.exists(), "the new version's entry is written");
    assert!(!v1.exists(), "the stale version's entry is pruned");
}

#[cfg(unix)]
#[test]
fn pdftotext_timeout_returns_a_typed_timeout_error() {
    let dir = TempDir::new("timeout");
    let pdf = write_pdf(dir.path(), "manual.pdf", b"%PDF payload");
    let tool = fake_pdftotext(dir.path(), "exec sleep 5");
    let cache_root = dir.path().join("cache");
    let cache =
        PdfCache::with_pdftotext(cache_root.clone(), tool).with_timeout(Duration::from_millis(150));

    let started = Instant::now();
    let error = cache.extract(&pdf).expect_err("extraction must time out");
    assert!(
        matches!(error, Error::Timeout(_)),
        "expected Timeout error, got {error:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "timeout took {:?}",
        started.elapsed()
    );
    assert!(!cache_root.join(cache_name(&pdf, b"%PDF payload")).exists());
}

#[cfg(unix)]
#[test]
fn pdftotext_failure_returns_a_typed_command_error_and_caches_nothing() {
    let dir = TempDir::new("failure");
    let pdf = write_pdf(dir.path(), "manual.pdf", b"%PDF payload");
    let tool = fake_pdftotext(dir.path(), "echo 'broken pdf' >&2; exit 3");
    let cache_root = dir.path().join("cache");
    let cache = PdfCache::with_pdftotext(cache_root.clone(), tool);

    match cache.extract(&pdf) {
        Err(Error::Command(message)) => {
            assert!(
                message.contains("broken pdf"),
                "stderr should be surfaced: {message}"
            );
        }
        other => panic!("expected Command error, got {other:?}"),
    }
    assert!(!cache_root.join(cache_name(&pdf, b"%PDF payload")).exists());
    assert!(!cache_root.join("manual.md5").exists());
}

#[cfg(unix)]
#[test]
fn empty_extraction_output_is_cached() {
    let dir = TempDir::new("empty");
    let pdf = write_pdf(dir.path(), "empty.pdf", b"%PDF payload");
    let tool = fake_pdftotext(dir.path(), ":");
    let cache_root = dir.path().join("cache");
    let cache = PdfCache::with_pdftotext(cache_root.clone(), tool);

    assert_eq!(cache.extract(&pdf).unwrap(), "");
    assert_eq!(
        fs::read_to_string(cache_root.join(cache_name(&pdf, b"%PDF payload"))).unwrap(),
        ""
    );
}

#[cfg(unix)]
#[test]
fn same_stemmed_pdfs_in_different_directories_keep_their_own_entries() {
    // Every TRACE32 installation ships the same file names, so two installs
    // can share one cache directory (a shared `--cache-dir`); the directory
    // token in the cache name must keep their entries from pruning each
    // other on every write.
    let dir = TempDir::new("same-stem");
    let docs_a = dir.path().join("install-a/docs");
    let docs_b = dir.path().join("install-b/docs");
    fs::create_dir_all(&docs_a).expect("create docs a");
    fs::create_dir_all(&docs_b).expect("create docs b");
    let pdf_a = docs_a.join("api_remote_c.pdf");
    let pdf_b = docs_b.join("api_remote_c.pdf");
    fs::write(&pdf_a, b"%PDF install a").expect("write a");
    fs::write(&pdf_b, b"%PDF install b").expect("write b");
    let tool = fake_pdftotext(dir.path(), "printf 'text\\n'");
    let cache_root = dir.path().join("cache");
    let cache = PdfCache::with_pdftotext(cache_root.clone(), tool);

    assert_eq!(cache.extract(&pdf_a).unwrap(), "text\n");
    assert_eq!(cache.extract(&pdf_b).unwrap(), "text\n");
    assert!(
        cache_root
            .join(cache_name(&pdf_a, b"%PDF install a"))
            .exists(),
        "install A keeps its entry"
    );
    assert!(
        cache_root
            .join(cache_name(&pdf_b, b"%PDF install b"))
            .exists(),
        "install B keeps its entry after install A's prune"
    );
}

#[cfg(unix)]
#[test]
fn cache_lookups_do_not_follow_symlinks() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new("symlink");
    let pdf = write_pdf(dir.path(), "manual.pdf", b"%PDF payload");
    let tool = fake_pdftotext(dir.path(), "printf 'fresh\\n'");
    let cache_root = dir.path().join("cache");
    let cache = PdfCache::with_pdftotext(cache_root.clone(), tool.clone());

    let entry = cache_root.join(cache_name(&pdf, b"%PDF payload"));
    fs::create_dir_all(&cache_root).expect("create cache dir");
    let outside = dir.path().join("outside.txt");
    fs::write(&outside, "secret target\n").expect("write outside file");
    symlink(&outside, &entry).expect("plant symlink cache entry");

    assert_eq!(
        cache.existing_cache_path(&pdf),
        None,
        "listing must not advertise a symlink cache entry"
    );
    assert_eq!(
        cache
            .extract(&pdf)
            .expect("extract through planted symlink"),
        "fresh\n",
        "a planted symlink must not serve its target's contents"
    );
    assert_eq!(
        fs::read_to_string(&outside).unwrap(),
        "secret target\n",
        "a cache write must not overwrite the symlink's target"
    );
    let metadata = fs::symlink_metadata(&entry).unwrap();
    assert!(
        metadata.is_file(),
        "the atomic rename must replace the symlink with a regular cache file"
    );
    assert_eq!(fs::read_to_string(&entry).unwrap(), "fresh\n");

    // A new symlink planted after the extraction must also be rejected on read.
    fs::remove_file(&entry).unwrap();
    fs::write(&outside, "poisoned\n").unwrap();
    symlink(&outside, &entry).unwrap();
    assert_eq!(
        cache.extract(&pdf).expect("extract with poisoned symlink"),
        "fresh\n",
        "a symlink entry must be ignored rather than read"
    );
}

#[test]
fn rejects_parent_dir_components_before_touching_the_pdf() {
    let dir = TempDir::new("traversal");
    let root = dir.path();
    let pdf = root.join("sub").join("..").join("real.pdf");
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("real.pdf"), b"%PDF payload").unwrap();

    // The executable does not exist, but traversal validation must fail first.
    let cache = PdfCache::with_pdftotext(root.join("cache"), root.join("no-tool"));
    match cache.extract(&pdf) {
        Err(Error::InvalidArgument(message)) => {
            assert!(message.contains(".."), "message={message}");
        }
        other => panic!("expected InvalidArgument, got {other:?}"),
    }
    assert!(!root.join("cache").exists());
}

#[test]
fn rejects_non_files_and_missing_paths() {
    let dir = TempDir::new("non-file");
    let root = dir.path();
    let directory = root.join("a-directory");
    fs::create_dir_all(&directory).unwrap();
    fs::write(root.join("real.pdf"), b"%PDF payload").unwrap();
    let cache = PdfCache::with_pdftotext(root.join("cache"), root.join("no-tool"));

    for path in [directory, root.join("missing.pdf")] {
        match cache.extract(&path) {
            Err(Error::InvalidArgument(message)) => {
                assert!(
                    message.contains("file"),
                    "message should explain the file requirement: {message}"
                );
            }
            other => panic!("expected InvalidArgument for {path:?}, got {other:?}"),
        }
    }
}

#[cfg(unix)]
#[test]
fn unusable_cache_root_returns_a_typed_error() {
    let dir = TempDir::new("bad-root");
    let pdf = write_pdf(dir.path(), "manual.pdf", b"%PDF payload");
    let tool = fake_pdftotext(dir.path(), "printf 'text\\n'");
    let root_file = dir.path().join("cache-is-a-file");
    fs::write(&root_file, b"not a directory").unwrap();
    let cache = PdfCache::with_pdftotext(root_file, tool);

    match cache.extract(&pdf) {
        Err(Error::Command(message)) => {
            assert!(
                message.contains("cache"),
                "message should mention the cache directory: {message}"
            );
        }
        other => panic!("expected Command error, got {other:?}"),
    }
}

#[cfg(not(unix))]
#[test]
fn extraction_tests_skip_without_unix_fake_executables() {
    eprintln!("skipping PDF extraction tests: fake shell executables require Unix permissions");
}
