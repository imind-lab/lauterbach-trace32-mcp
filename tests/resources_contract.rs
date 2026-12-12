// SPDX-License-Identifier: Apache-2.0

//! Contract tests for MCP resources: the `trace32://docs/<file>` PDF
//! resources and the `trace32://hints` resource.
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
