// SPDX-License-Identifier: Apache-2.0

//! Contract tests for MCP resources: the `trace32://docs/<file>` PDF
//! resources, the `trace32://skills` catalog and its per-skill entries, and
//! the `trace32://hints` resource.
//!
//! Every test drives a real in-process server over a duplex pipe.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rmcp::RoleClient;
use rmcp::ServiceExt;
use rmcp::model::{ClientConfig, ReadResourceRequestParams, ReadResourceResult, ResourceContents};
use rmcp::service::{RunningService, ServiceError};

use lauterbach_trace32_mcp::config::{Config, Protocol};
use lauterbach_trace32_mcp::mcp::T32Server;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

/// Self-cleaning temporary directory; the project deliberately avoids adding a
/// temp-file dependency for tests.
struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let unique = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "lauterbach-trace32-mcp-{label}-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn test_config(t32_dir: PathBuf, hints: Option<PathBuf>) -> Config {
    Config {
        host: "127.0.0.1".to_owned(),
        port: 1,
        protocol: Protocol::Tcp,
        timeout: Duration::from_millis(50),
        execution_policy: lauterbach_trace32_mcp::tools::policy::ExecutionPolicy::Unrestricted,
        t32_dir: t32_dir.clone(),
        hints,
        cache_dir: t32_dir.join("cache"),
        skills: Vec::new(),
        bind: None,
        token: None,
        allow_origins: Vec::new(),
        instances: Vec::new(),
        verbose: 0,
    }
}

async fn connect_server(server: T32Server) -> RunningService<RoleClient, ClientConfig> {
    let (server_transport, client_transport) = tokio::io::duplex(4096);
    tokio::spawn(async move {
        if let Ok(server) = rmcp::serve_server(server, server_transport).await {
            let _ = server.waiting().await;
        }
    });
    ClientConfig::default()
        .serve(client_transport)
        .await
        .expect("client should initialize")
}

async fn connect(config: Config) -> RunningService<RoleClient, ClientConfig> {
    connect_server(T32Server::new(config)).await
}

fn only_text(result: ReadResourceResult, expected_uri: &str) -> String {
    assert_eq!(
        result.contents.len(),
        1,
        "expected exactly one content item"
    );
    match result
        .contents
        .into_iter()
        .next()
        .expect("one content item")
    {
        ResourceContents::TextResourceContents { uri, text, .. } => {
            assert_eq!(uri, expected_uri);
            text
        }
        other => panic!("expected text resource contents, got {other:?}"),
    }
}

fn make_skill(root: &std::path::Path, name: &str, skill_md: &str) {
    let dir = root.join(name);
    fs::create_dir_all(&dir).expect("create skill directory");
    fs::write(dir.join("SKILL.md"), skill_md).expect("write SKILL.md");
}

fn mcp_error_message(result: Result<ReadResourceResult, ServiceError>) -> String {
    match result {
        Err(ServiceError::McpError(error)) => error.message.to_string(),
        other => panic!("expected an MCP error, got {other:?}"),
    }
}

#[tokio::test]
async fn list_resources_includes_a_file_named_exactly_dot_pdf() {
    // `Path::extension()` returns None for a file named `.pdf` (a leading dot
    // with no other dot is a hidden file with no extension), but the reader
    // accepts the name, so the listing must advertise it — the listing must
    // never under-report a servable document.
    let dir = TempDir::new("resource-dot-pdf");
    let pdf_dir = dir.path().join("pdf");
    fs::create_dir_all(&pdf_dir).expect("create pdf dir");
    fs::write(pdf_dir.join(".pdf"), b"%PDF-1.4 fake").expect("write .pdf");
    fs::write(pdf_dir.join("a.pdf"), b"%PDF-1.4 fake").expect("write a");

    let client = connect(test_config(dir.path().to_path_buf(), None)).await;
    let result = client.list_resources(None).await.expect("list resources");

    let uris: Vec<&str> = result
        .resources
        .iter()
        .map(|resource| resource.uri.as_str())
        .collect();
    assert!(
        uris.contains(&"trace32://docs/.pdf"),
        "a servable file named `.pdf` must be listed: {uris:?}"
    );
    assert!(
        uris.contains(&"trace32://docs/a.pdf"),
        "the regular document must still be listed: {uris:?}"
    );

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn list_resources_includes_pdf_documents_and_hints() {
    let dir = TempDir::new("resource-list");
    let pdf_dir = dir.path().join("pdf");
    fs::create_dir_all(&pdf_dir).expect("create pdf dir");
    fs::write(pdf_dir.join("b.PDF"), b"%PDF-1.4 fake").expect("write b");
    fs::write(pdf_dir.join("a.pdf"), b"%PDF-1.4 fake").expect("write a");
    fs::write(pdf_dir.join("readme.txt"), b"not a pdf").expect("write readme");

    let client = connect(test_config(dir.path().to_path_buf(), None)).await;
    let result = client.list_resources(None).await.expect("list resources");

    let uris: Vec<&str> = result
        .resources
        .iter()
        .map(|resource| resource.uri.as_str())
        .collect();
    assert_eq!(
        uris,
        vec![
            "trace32://docs/a.pdf",
            "trace32://docs/b.PDF",
            "trace32://hints"
        ]
    );

    let first_pdf = &result.resources[0];
    assert_eq!(first_pdf.name, "a.pdf");
    assert_eq!(first_pdf.mime_type.as_deref(), Some("text/plain"));
    assert!(
        first_pdf
            .description
            .as_deref()
            .is_some_and(|description| description.to_lowercase().contains("trace32")),
        "description: {:?}",
        first_pdf.description
    );

    let hints = &result.resources[2];
    assert_eq!(hints.name, "Debugging hints");
    assert_eq!(hints.mime_type.as_deref(), Some("text/markdown"));

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn list_resources_without_pdf_directory_returns_only_hints() {
    let dir = TempDir::new("resource-list-empty");
    let client = connect(test_config(dir.path().to_path_buf(), None)).await;

    let result = client.list_resources(None).await.expect("list resources");
    assert_eq!(result.resources.len(), 1);
    assert_eq!(result.resources[0].uri, "trace32://hints");

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn list_resources_places_the_skill_catalog_between_docs_and_hints() {
    let dir = TempDir::new("skills-list");
    let pdf_dir = dir.path().join("pdf");
    fs::create_dir_all(&pdf_dir).expect("create pdf dir");
    fs::write(pdf_dir.join("manual.pdf"), b"%PDF-1.4 fake").expect("write manual");
    let root = dir.path().join("skills");
    make_skill(&root, "empty", "# Empty skill\n");
    make_skill(&root, "alpha", "# Alpha skill\n");

    let mut config = test_config(dir.path().to_path_buf(), None);
    config.skills = vec![root];
    // Resources are not gated by the execution policy.
    config.execution_policy = lauterbach_trace32_mcp::tools::policy::ExecutionPolicy::Strict;
    let client = connect(config).await;

    let result = client.list_resources(None).await.expect("list resources");
    let uris: Vec<&str> = result
        .resources
        .iter()
        .map(|resource| resource.uri.as_str())
        .collect();
    assert_eq!(
        uris,
        vec![
            "trace32://docs/manual.pdf",
            "trace32://skills",
            "trace32://skills/alpha",
            "trace32://skills/empty",
            "trace32://hints",
        ]
    );

    let catalog = &result.resources[1];
    assert_eq!(catalog.name, "Skills");
    assert_eq!(
        catalog.description.as_deref(),
        Some("Skills configured for this TRACE32 session.")
    );
    assert_eq!(catalog.mime_type.as_deref(), Some("text/markdown"));

    let alpha = &result.resources[2];
    assert_eq!(alpha.name, "alpha");
    assert_eq!(alpha.description.as_deref(), Some("TRACE32 skill 'alpha'."));
    assert_eq!(alpha.mime_type.as_deref(), Some("text/markdown"));

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn skills_manifest_resource_returns_the_catalog_text() {
    let dir = TempDir::new("skills-manifest");
    let root = dir.path().join("skills");
    make_skill(&root, "empty", "# Empty skill\n");
    make_skill(&root, "alpha", "# Alpha skill\n");

    let mut config = test_config(dir.path().to_path_buf(), None);
    config.skills = vec![root];
    let client = connect(config).await;

    let result = client
        .read_resource(ReadResourceRequestParams::new("trace32://skills"))
        .await
        .expect("read skills manifest");
    assert_eq!(
        only_text(result, "trace32://skills"),
        "# TRACE32 skills\n\n- alpha: scripts: none\n- empty: scripts: none\n"
    );

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn skill_resource_reads_skill_md_verbatim() {
    let dir = TempDir::new("skills-read");
    let root = dir.path().join("skills");
    make_skill(&root, "alpha", "# Alpha skill\n\nRead me first.\n");

    let mut config = test_config(dir.path().to_path_buf(), None);
    config.skills = vec![root];
    let client = connect(config).await;

    let result = client
        .read_resource(ReadResourceRequestParams::new("trace32://skills/alpha"))
        .await
        .expect("read skill document");
    assert_eq!(
        only_text(result, "trace32://skills/alpha"),
        "# Alpha skill\n\nRead me first.\n"
    );

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn skill_resource_errors_are_reported_with_frozen_messages() {
    let dir = TempDir::new("skills-errors");
    let root = dir.path().join("skills");
    make_skill(&root, "alpha", "# Alpha skill\n");

    let mut config = test_config(dir.path().to_path_buf(), None);
    config.skills = vec![root];
    let client = connect(config).await;

    for uri in [
        "trace32://skills/",
        "trace32://skills/bad.name",
        "trace32://skills/../alpha",
        "trace32://skills/alpha/extra",
    ] {
        let message = mcp_error_message(
            client
                .read_resource(ReadResourceRequestParams::new(uri))
                .await,
        );
        assert_eq!(message, format!("Unknown resource URI: {uri}"));
    }

    let message = mcp_error_message(
        client
            .read_resource(ReadResourceRequestParams::new("trace32://skills/beta"))
            .await,
    );
    assert_eq!(message, "skill 'beta' is not configured");

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn skills_manifest_read_requires_at_least_one_root() {
    let dir = TempDir::new("skills-none");
    let client = connect(test_config(dir.path().to_path_buf(), None)).await;

    let message = mcp_error_message(
        client
            .read_resource(ReadResourceRequestParams::new("trace32://skills"))
            .await,
    );
    assert_eq!(message, "no skills are configured");

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn skill_resources_are_discovered_fresh_on_every_call() {
    let dir = TempDir::new("skills-refresh");
    let root = dir.path().join("skills");
    fs::create_dir_all(&root).expect("create skills root");

    let mut config = test_config(dir.path().to_path_buf(), None);
    config.skills = vec![root.clone()];
    let client = connect(config).await;

    let before = client.list_resources(None).await.expect("list resources");
    let before_uris: Vec<&str> = before
        .resources
        .iter()
        .map(|resource| resource.uri.as_str())
        .collect();
    assert_eq!(before_uris, vec!["trace32://skills", "trace32://hints"]);

    make_skill(&root, "late", "# Late skill\n");

    let after = client
        .list_resources(None)
        .await
        .expect("list resources again");
    let after_uris: Vec<&str> = after
        .resources
        .iter()
        .map(|resource| resource.uri.as_str())
        .collect();
    assert_eq!(
        after_uris,
        vec![
            "trace32://skills",
            "trace32://skills/late",
            "trace32://hints"
        ]
    );

    let manifest = client
        .read_resource(ReadResourceRequestParams::new("trace32://skills"))
        .await
        .expect("read skills manifest");
    assert_eq!(
        only_text(manifest, "trace32://skills"),
        "# TRACE32 skills\n\n- late: scripts: none\n"
    );

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn hints_resource_is_empty_when_no_hints_are_configured() {
    let dir = TempDir::new("hints-none");
    let client = connect(test_config(dir.path().to_path_buf(), None)).await;

    let result = client
        .read_resource(ReadResourceRequestParams::new("trace32://hints"))
        .await
        .expect("read hints");
    assert_eq!(only_text(result, "trace32://hints"), "");

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn hints_resource_reads_a_configured_file() {
    let dir = TempDir::new("hints-file");
    let hints = dir.path().join("hints.md");
    fs::write(&hints, "Break at main before reading memory.\n").expect("write hints");

    let client = connect(test_config(dir.path().to_path_buf(), Some(hints.clone()))).await;
    let result = client
        .read_resource(ReadResourceRequestParams::new("trace32://hints"))
        .await
        .expect("read hints");
    assert_eq!(
        only_text(result, "trace32://hints"),
        "Break at main before reading memory.\n"
    );

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn hints_resource_reads_agents_md_from_a_configured_directory() {
    let dir = TempDir::new("hints-dir");
    let hints = dir.path().join("hints");
    fs::create_dir_all(&hints).expect("create hints dir");
    fs::write(hints.join("AGENTS.md"), "Use D: addresses for data.").expect("write AGENTS.md");

    let client = connect(test_config(dir.path().to_path_buf(), Some(hints.clone()))).await;
    let result = client
        .read_resource(ReadResourceRequestParams::new("trace32://hints"))
        .await
        .expect("read hints");
    assert_eq!(
        only_text(result, "trace32://hints"),
        "Use D: addresses for data."
    );

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn hints_directory_without_agents_md_yields_empty_text() {
    let dir = TempDir::new("hints-dir-empty");
    let hints = dir.path().join("hints");
    fs::create_dir_all(&hints).expect("create hints dir");
    fs::write(hints.join("other.md"), "not the convention").expect("write other file");

    let client = connect(test_config(dir.path().to_path_buf(), Some(hints))).await;
    let result = client
        .read_resource(ReadResourceRequestParams::new("trace32://hints"))
        .await
        .expect("an absent AGENTS.md is not an error");
    assert_eq!(only_text(result, "trace32://hints"), "");

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn hints_resource_is_re_resolved_on_every_read() {
    let dir = TempDir::new("hints-refresh");
    let hints = dir.path().join("hints.md");
    fs::write(&hints, "first version").expect("write hints");

    let client = connect(test_config(dir.path().to_path_buf(), Some(hints.clone()))).await;

    let first = client
        .read_resource(ReadResourceRequestParams::new("trace32://hints"))
        .await
        .expect("read hints");
    assert_eq!(only_text(first, "trace32://hints"), "first version");

    fs::write(&hints, "second version").expect("edit hints");
    let second = client
        .read_resource(ReadResourceRequestParams::new("trace32://hints"))
        .await
        .expect("read hints again");
    assert_eq!(only_text(second, "trace32://hints"), "second version");

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn hints_resource_error_names_the_unreadable_path_and_io_error() {
    let dir = TempDir::new("hints-missing");
    let missing = dir.path().join("does-not-exist.md");
    let client = connect(test_config(dir.path().to_path_buf(), Some(missing.clone()))).await;

    let result = client
        .read_resource(ReadResourceRequestParams::new("trace32://hints"))
        .await;
    match result {
        Err(ServiceError::McpError(error)) => {
            let message = error.message.to_lowercase();
            assert!(
                message.contains(&missing.to_string_lossy().to_lowercase()),
                "error must name the configured path: {}",
                error.message
            );
            assert!(
                message.contains("os error"),
                "error must include the IO error: {}",
                error.message
            );
        }
        other => panic!("expected an MCP error, got {other:?}"),
    }

    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn document_reads_reject_traversal_missing_files_and_non_pdf_names() {
    let dir = TempDir::new("docs-errors");
    let pdf_dir = dir.path().join("pdf");
    fs::create_dir_all(&pdf_dir).expect("create pdf dir");
    fs::write(pdf_dir.join("real.pdf"), b"%PDF-1.4 fake").expect("write real pdf");
    fs::write(dir.path().join("secret.pdf"), b"secret outside pdf/").expect("write secret");

    let client = connect(test_config(dir.path().to_path_buf(), None)).await;

    for uri in [
        "trace32://docs/../secret.pdf",
        "trace32://docs/nope.pdf",
        "trace32://docs/",
        "trace32://docs/readme.txt",
        "trace32://docs/sub/real.pdf",
        "trace32://docs/C:secret.pdf",
        "trace32://elsewhere",
    ] {
        let result = client
            .read_resource(ReadResourceRequestParams::new(uri))
            .await;
        assert!(
            matches!(result, Err(ServiceError::McpError(_))),
            "expected an MCP error for {uri}, got {result:?}"
        );
    }

    client.cancel().await.expect("cancel client");
}

#[cfg(unix)]
#[tokio::test]
async fn document_names_may_contain_dot_dot_within_one_entry() {
    // `v1..2.pdf` is a single, harmless directory entry. Rejecting a `..`
    // substring would advertise the file in the listing while making its URI
    // unreadable; containment is enforced by the canonicalize + starts_with
    // check instead.
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new("docs-dotdot-name");
    let pdf_dir = dir.path().join("pdf");
    fs::create_dir_all(&pdf_dir).expect("create pdf dir");
    fs::write(pdf_dir.join("v1..2.pdf"), b"%PDF-1.4 fake").expect("write versioned pdf");

    let stub = dir.path().join("fake-pdftotext");
    fs::write(&stub, "#!/bin/sh\nprintf 'versioned text'\n").expect("write stub");
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).expect("make stub executable");

    let server = T32Server::new(test_config(dir.path().to_path_buf(), None)).with_pdftotext(stub);
    let client = connect_server(server).await;

    let listing = client.list_resources(None).await.expect("list resources");
    assert!(
        listing
            .resources
            .iter()
            .any(|resource| resource.uri == "trace32://docs/v1..2.pdf"),
        "the listing advertises the entry: {:?}",
        listing
            .resources
            .iter()
            .map(|resource| resource.uri.as_str())
            .collect::<Vec<_>>()
    );

    let result = client
        .read_resource(ReadResourceRequestParams::new("trace32://docs/v1..2.pdf"))
        .await
        .expect("read the versioned document");
    assert_eq!(
        only_text(result, "trace32://docs/v1..2.pdf"),
        "versioned text"
    );

    client.cancel().await.expect("cancel client");
}

#[cfg(unix)]
#[tokio::test]
async fn listing_omits_document_names_the_reader_rejects() {
    // A colon is legal in a Unix file name but is a drive/stream qualifier
    // for the reader. Advertising it would hand clients a documented
    // resource whose read always fails.
    let dir = TempDir::new("docs-colon-name");
    let pdf_dir = dir.path().join("pdf");
    fs::create_dir_all(&pdf_dir).expect("create pdf dir");
    fs::write(pdf_dir.join("debug:v1.pdf"), b"%PDF-1.4 fake").expect("write colon pdf");
    fs::write(pdf_dir.join("plain.pdf"), b"%PDF-1.4 fake").expect("write plain pdf");

    let server = T32Server::new(test_config(dir.path().to_path_buf(), None));
    let client = connect_server(server).await;

    let listing = client.list_resources(None).await.expect("list resources");
    let uris: Vec<&str> = listing
        .resources
        .iter()
        .map(|resource| resource.uri.as_str())
        .collect();
    assert!(
        uris.contains(&"trace32://docs/plain.pdf"),
        "the readable entry stays listed: {uris:?}"
    );
    assert!(
        !uris.contains(&"trace32://docs/debug:v1.pdf"),
        "the unreadable entry is omitted: {uris:?}"
    );

    let result = client
        .read_resource(ReadResourceRequestParams::new(
            "trace32://docs/debug:v1.pdf",
        ))
        .await;
    assert!(
        matches!(result, Err(ServiceError::McpError(_))),
        "the reader still rejects the name, got {result:?}"
    );

    client.cancel().await.expect("cancel client");
}

#[cfg(unix)]
#[tokio::test]
async fn document_read_extracts_text_through_the_pdf_cache_seam() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new("docs-extract");
    let pdf_dir = dir.path().join("pdf");
    fs::create_dir_all(&pdf_dir).expect("create pdf dir");
    fs::write(pdf_dir.join("manual.pdf"), b"%PDF-1.4 fake").expect("write manual pdf");

    // A stub extractor standing in for pdftotext: `PdfCache::extract` invokes
    // it with `-layout <pdf> -` and captures stdout.
    let stub = dir.path().join("fake-pdftotext");
    fs::write(&stub, "#!/bin/sh\nprintf 'extracted manual text'\n").expect("write stub");
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).expect("make stub executable");

    let server = T32Server::new(test_config(dir.path().to_path_buf(), None)).with_pdftotext(stub);
    let client = connect_server(server).await;

    let result = client
        .read_resource(ReadResourceRequestParams::new("trace32://docs/manual.pdf"))
        .await
        .expect("read document");
    assert_eq!(
        only_text(result, "trace32://docs/manual.pdf"),
        "extracted manual text"
    );

    client.cancel().await.expect("cancel client");
}

#[cfg(unix)]
#[tokio::test]
async fn document_reads_reject_symlinks_that_escape_the_pdf_directory() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new("docs-symlink");
    let pdf_dir = dir.path().join("pdf");
    fs::create_dir_all(&pdf_dir).expect("create pdf dir");
    let secret = dir.path().join("secret.pdf");
    fs::write(&secret, b"secret outside pdf/").expect("write secret");

    let link = pdf_dir.join("escape.pdf");
    if symlink(&secret, &link).is_err() {
        // Symlinks are unavailable in this environment; nothing to test.
        return;
    }

    let client = connect(test_config(dir.path().to_path_buf(), None)).await;
    let result = client
        .read_resource(ReadResourceRequestParams::new("trace32://docs/escape.pdf"))
        .await;
    assert!(
        matches!(result, Err(ServiceError::McpError(_))),
        "a symlink out of pdf/ must not be served: {result:?}"
    );

    client.cancel().await.expect("cancel client");
}

#[cfg(unix)]
#[tokio::test]
async fn list_resources_follows_in_directory_symlinks_and_excludes_escaping_ones() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new("docs-list-symlink");
    let pdf_dir = dir.path().join("pdf");
    fs::create_dir_all(&pdf_dir).expect("create pdf dir");

    // A real document inside pdf/.
    fs::write(pdf_dir.join("real.pdf"), b"%PDF-1.4 fake").expect("write real");
    // An in-directory symlink: resolves inside pdf/, so read serves it and
    // list must advertise it.
    if symlink(pdf_dir.join("real.pdf"), pdf_dir.join("linked.pdf")).is_err() {
        // Symlinks are unavailable in this environment; nothing to test.
        return;
    }
    // An escaping symlink: resolves outside pdf/, so read rejects it and list
    // must NOT advertise it.
    let secret = dir.path().join("secret.pdf");
    fs::write(&secret, b"secret outside pdf/").expect("write secret");
    if symlink(&secret, pdf_dir.join("escape.pdf")).is_err() {
        return;
    }

    let client = connect(test_config(dir.path().to_path_buf(), None)).await;
    let result = client.list_resources(None).await.expect("list resources");

    let uris: Vec<&str> = result
        .resources
        .iter()
        .map(|resource| resource.uri.as_str())
        .collect();
    assert!(
        uris.contains(&"trace32://docs/real.pdf"),
        "the real document must be listed: {uris:?}"
    );
    assert!(
        uris.contains(&"trace32://docs/linked.pdf"),
        "an in-directory symlink that read serves must be listed: {uris:?}"
    );
    assert!(
        !uris.contains(&"trace32://docs/escape.pdf"),
        "a symlink escaping pdf/ must not be listed: {uris:?}"
    );

    client.cancel().await.expect("cancel client");
}
