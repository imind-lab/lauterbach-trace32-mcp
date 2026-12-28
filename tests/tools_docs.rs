// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the TRACE32 documentation tools.
//!
//! `list_trace32_docs` and `search_trace32_docs` only read local files, but the
//! frozen contract still requires an active session, so every test opens a
//! loopback RCL client. The mock server completes the wire handshake and then
//! records anything the client sends: the documentation handlers must never
//! issue RCL requests.
//!
//! Search tests inject a fake `pdftotext` shell script through the
//! `ToolContext.pdf_program` field; the script prints the PDF file itself, so
//! the fake PDFs hold exactly the extracted text the test expects.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use md5::{Digest, Md5};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use lauterbach_trace32_mcp::config::{Config, Protocol};
use lauterbach_trace32_mcp::error::Error;
use lauterbach_trace32_mcp::rcl::RclClient;
use lauterbach_trace32_mcp::tools::instance::ClientSlot;
use lauterbach_trace32_mcp::tools::{self, ToolContext, ToolOutput};

const NOT_CONNECTED: &str = "Not connected to a TRACE32 debugger. Call the 'connect' tool first.";

// ---------------------------------------------------------------------------
// Temporary directories and fake extractors
// ---------------------------------------------------------------------------

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

/// Self-cleaning temporary directory; the project deliberately avoids adding a
/// temp-file dependency for tests.
struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let unique = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "lauterbach-trace32-mcp-docs-{label}-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Run a shell script that reads `$2` (the PDF path passed between `-layout`
/// and `-`) and prints it as the extracted text.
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

// ---------------------------------------------------------------------------
// Loopback RCL client
// ---------------------------------------------------------------------------

const CLIENT_TCP_VERSION: u32 = 0x0100_0000;
const CLIENT_RCL_VERSION: u32 = 0x0100_0000;
const INTF_RCL: u16 = 0x0001;

fn frame(body: lauterbach_trace32_mcp::wire::FrameBody, data: Vec<u8>) -> Vec<u8> {
    lauterbach_trace32_mcp::wire::Frame { body, data }
        .encode()
        .unwrap()
}

fn server_info_frame() -> Vec<u8> {
    let mut data = Vec::with_capacity(12);
    data.extend_from_slice(&CLIENT_TCP_VERSION.to_le_bytes());
    data.extend_from_slice(&INTF_RCL.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&CLIENT_RCL_VERSION.to_le_bytes());
    frame(lauterbach_trace32_mcp::wire::FrameBody::Other(0x0002), data)
}

async fn read_tcp_frame(stream: &mut TcpStream) -> (u32, Vec<u8>) {
    let mut header = [0u8; 8];
    stream.read_exact(&mut header).await.unwrap();
    let length = u32::from_le_bytes(header[0..4].try_into().unwrap()) as usize;
    let message_type = u32::from_le_bytes(header[4..8].try_into().unwrap());

    let mut data = vec![0u8; length];
    stream.read_exact(&mut data).await.unwrap();
    let padded = (8 + length + 7) & !7;
    let padding = padded - 8 - length;
    if padding > 0 {
        let mut pad = vec![0u8; padding];
        stream.read_exact(&mut pad).await.unwrap();
    }
    (message_type, data)
}

async fn tcp_handshake(stream: &mut TcpStream) {
    let (message_type, body) = read_tcp_frame(stream).await;
    assert_eq!(message_type, 0x0001, "client-info frame type");
    assert_eq!(body.len(), 32, "client-info payload is fixed at 32 bytes");
    assert_eq!(&body[0..4], &CLIENT_TCP_VERSION.to_le_bytes());
    assert_eq!(&body[4..6], &INTF_RCL.to_le_bytes());
    assert_eq!(&body[8..12], &CLIENT_RCL_VERSION.to_le_bytes());

    stream.write_all(&server_info_frame()).await.unwrap();

    // `RclClient::connect` sends T32_Attach(T32_DEV_ICE) right after
    // the handshake (protocol-spec §1.1 step 4); accept it here so the
    // test's scripted traffic and 1-based request ids stay unchanged.
    let (message_type, body) = read_tcp_frame(stream).await;
    assert_eq!(message_type, 0x0010, "attach request frame");
    assert_eq!(body, vec![0x02, 0x71, 0x01, 0x01], "T32_Attach request");
    stream
        .write_all(&frame(
            lauterbach_trace32_mcp::wire::FrameBody::Response,
            vec![0x00, 0x01],
        ))
        .await
        .unwrap();
}

async fn bind_tcp() -> (TcpListener, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

async fn connect_client(port: u16) -> RclClient {
    RclClient::connect("127.0.0.1", port, Protocol::Tcp, Duration::from_secs(2))
        .await
        .unwrap()
}

/// Mock server that completes the handshake and counts every byte the client
/// sends afterwards. Documentation handlers must send nothing.
async fn idle_server() -> (u16, tokio::task::JoinHandle<usize>) {
    let (listener, port) = bind_tcp().await;
    let handle = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let mut total = 0usize;
        let mut buffer = [0u8; 64];
        loop {
            match stream.read(&mut buffer).await {
                Ok(0) => break,
                Ok(read) => total += read,
                Err(_) => break,
            }
        }
        total
    });
    (port, handle)
}

// ---------------------------------------------------------------------------
// Shared handler harness
// ---------------------------------------------------------------------------

fn test_config(t32_dir: &Path, cache_dir: &Path) -> Config {
    Config {
        host: "127.0.0.1".to_owned(),
        port: 1,
        protocol: Protocol::Tcp,
        timeout: Duration::from_millis(500),
        execution_policy: lauterbach_trace32_mcp::tools::policy::ExecutionPolicy::Unrestricted,
        t32_dir: t32_dir.to_path_buf(),
        hints: None,
        cache_dir: cache_dir.to_path_buf(),
        skills: Vec::new(),
        bind: None,
        token: None,
        allow_origins: Vec::new(),
        instances: Vec::new(),
        verbose: 0,
    }
}

/// A connected handler context plus the mock server that owns its socket.
struct Session {
    context: ToolContext,
    server: tokio::task::JoinHandle<usize>,
}

impl Session {
    async fn new(t32_dir: &Path, cache_dir: &Path, pdf_program: Option<PathBuf>) -> Self {
        let (port, server) = idle_server().await;
        let client = connect_client(port).await;
        Self {
            context: ToolContext {
                client: ClientSlot::with_client(port, Some(client)),
                config: Arc::new(test_config(t32_dir, cache_dir)),
                pdf_program,
            },
            server,
        }
    }

    /// Close the session and return how many bytes the handler sent.
    async fn finish(self) -> usize {
        let Session { context, server } = self;
        {
            let mut slot = context.client.lock().await;
            if let Some(mut client) = slot.take() {
                client.disconnect().await.expect("disconnect must succeed");
            }
        }
        server.await.expect("mock server task must finish")
    }
}

fn context_without_client(t32_dir: &Path, cache_dir: &Path) -> ToolContext {
    ToolContext {
        client: ClientSlot::standalone(1),
        config: Arc::new(test_config(t32_dir, cache_dir)),
        pdf_program: None,
    }
}

async fn call(name: &str, context: &ToolContext, arguments: Value) -> Result<ToolOutput, Error> {
    let definition = tools::registry()
        .iter()
        .find(|definition| definition.name == name)
        .expect("tool must be registered");
    let fresh = ToolContext {
        client: context.client.clone(),
        config: Arc::clone(&context.config),
        pdf_program: context.pdf_program.clone(),
    };
    (definition.handler)(fresh, arguments).await
}

fn json_output(output: ToolOutput) -> Value {
    match output {
        ToolOutput::Json(value) => value,
        ToolOutput::Text(text) => panic!("expected JSON output, got text: {text}"),
    }
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// The cache file name `PdfCache` derives for one PDF version:
/// `<stem>.<dir-token>.<md5>.txt`; must match `PdfCache`'s content
/// addressing (the directory token keeps same-stemmed PDFs from different
/// installations apart).
fn md5_hex(bytes: &[u8]) -> String {
    let mut hasher = Md5::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

/// The cache file name for one PDF: stem + directory token + content MD5.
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

// ---------------------------------------------------------------------------
// list_trace32_docs
// ---------------------------------------------------------------------------

#[tokio::test]
async fn lists_pdf_files_sorted_with_category_size_and_cache_path() {
    let temp = TempDir::new("list");
    let t32 = temp.path().join("t32");
    let pdf_dir = t32.join("pdf");
    fs::create_dir_all(&pdf_dir).expect("create pdf dir");
    let cache = temp.path().join("cache");
    fs::create_dir_all(&cache).expect("create cache dir");

    // Regular PDFs: only regular files whose extension is `pdf`, case-
    // insensitively, count.
    fs::write(pdf_dir.join("debugger_user_manual.pdf"), vec![b'x'; 2500])
        .expect("write debugger manual");
    fs::write(pdf_dir.join("b_debug.pdf"), vec![b'x'; 100]).expect("write b_debug");
    fs::write(pdf_dir.join("a_xyz_extra.pdf"), vec![b'y'; 1024]).expect("write a_xyz_extra");
    fs::write(pdf_dir.join("plain.pdf"), vec![b'z'; 2048]).expect("write plain");
    fs::write(pdf_dir.join("upper.PDF"), b"upper").expect("write upper.PDF");

    // Noise that must not appear in the listing.
    fs::write(pdf_dir.join("notes.txt"), b"ignored").expect("write notes.txt");
    fs::write(pdf_dir.join("manual.pdf.bak"), b"ignored").expect("write manual.pdf.bak");
    fs::create_dir(pdf_dir.join("folder.pdf")).expect("create folder.pdf");

    // A pre-existing text cache is reported through `txt_path`, named with
    // the source directory token and the PDF's content checksum
    // (`<stem>.<dir-token>.<md5>.txt`) so different versions of the same
    // document cache under different files.
    let b_debug_cache = cache_name(&pdf_dir.join("b_debug.pdf"), &[b'x'; 100]);
    fs::write(cache.join(&b_debug_cache), "cached text").expect("write cache txt");

    let session = Session::new(&t32, &cache, None).await;
    let value = json_output(
        call("list_trace32_docs", &session.context, json!({}))
            .await
            .expect("list_trace32_docs must succeed"),
    );

    let expected = json!({
        "docs": [
            {
                "category": "a",
                "name": "a_xyz_extra.pdf",
                "pdf_path": path_text(&pdf_dir.join("a_xyz_extra.pdf")),
                "size_kb": 1,
            },
            {
                "category": "b",
                "name": "b_debug.pdf",
                "pdf_path": path_text(&pdf_dir.join("b_debug.pdf")),
                "size_kb": 0,
                "txt_path": path_text(&cache.join(&b_debug_cache)),
            },
            {
                "category": "debugger",
                "name": "debugger_user_manual.pdf",
                "pdf_path": path_text(&pdf_dir.join("debugger_user_manual.pdf")),
                "size_kb": 2,
            },
            {
                "category": "other",
                "name": "plain.pdf",
                "pdf_path": path_text(&pdf_dir.join("plain.pdf")),
                "size_kb": 2,
            },
            {
                "category": "other",
                "name": "upper.PDF",
                "pdf_path": path_text(&pdf_dir.join("upper.PDF")),
                "size_kb": 0,
            }
        ],
        "total": 5
    });
    assert_eq!(value, expected);

    // Category filtering is a case-insensitive prefix match on the category.
    let filtered = json_output(
        call(
            "list_trace32_docs",
            &session.context,
            json!({"category": "DeBuG"}),
        )
        .await
        .expect("filtered listing must succeed"),
    );
    assert_eq!(filtered["total"], json!(1));
    assert_eq!(
        filtered["docs"][0]["name"],
        json!("debugger_user_manual.pdf")
    );

    let no_match = json_output(
        call(
            "list_trace32_docs",
            &session.context,
            json!({"category": "zzz"}),
        )
        .await
        .expect("empty filtered listing must succeed"),
    );
    assert_eq!(no_match, json!({"docs": [], "total": 0}));

    assert_eq!(session.finish().await, 0, "listing must not use the wire");
}

#[tokio::test]
async fn listing_matches_pdf_extensions_case_insensitively() {
    // The MCP resource listing (src/mcp/resources.rs) matches `.pdf`
    // case-insensitively, so `controller.PDF` must be discoverable here too.
    let temp = TempDir::new("pdf-case");
    let t32 = temp.path().join("t32");
    let pdf_dir = t32.join("pdf");
    fs::create_dir_all(&pdf_dir).expect("create pdf dir");
    let cache = temp.path().join("cache");

    fs::write(pdf_dir.join("controller.PDF"), b"x").expect("write controller.PDF");
    fs::write(pdf_dir.join("manual.Pdf"), b"y").expect("write manual.Pdf");
    fs::write(pdf_dir.join("notes.txt"), b"ignored").expect("write notes.txt");

    let session = Session::new(&t32, &cache, None).await;
    let value = json_output(
        call("list_trace32_docs", &session.context, json!({}))
            .await
            .expect("listing must succeed"),
    );

    assert_eq!(value["total"], json!(2));
    let names: Vec<&str> = value["docs"]
        .as_array()
        .expect("docs must be an array")
        .iter()
        .map(|doc| doc["name"].as_str().expect("name string"))
        .collect();
    assert_eq!(names, vec!["controller.PDF", "manual.Pdf"]);
    assert_eq!(session.finish().await, 0, "listing must not use the wire");
}

#[tokio::test]
async fn missing_pdf_directory_is_an_empty_listing_not_an_error() {
    let temp = TempDir::new("missing-pdf");
    let t32 = temp.path().join("t32");
    fs::create_dir_all(&t32).expect("create t32 dir");
    let cache = temp.path().join("cache");

    let session = Session::new(&t32, &cache, None).await;
    let value = json_output(
        call("list_trace32_docs", &session.context, json!({}))
            .await
            .expect("a missing pdf directory must not fail"),
    );
    assert_eq!(value, json!({"docs": [], "total": 0}));
    assert_eq!(session.finish().await, 0);
}

#[cfg(unix)]
#[tokio::test]
async fn list_trace32_docs_follows_in_directory_symlinks_like_the_resource_listing() {
    // The `trace32://docs` resource listing follows in-directory symlinks
    // (canonicalize + containment); the tool listing must advertise the same
    // servable set, or an agent enumerating before searching concludes that
    // symlinked manuals are not installed.
    use std::os::unix::fs::symlink;

    let temp = TempDir::new("list-symlink");
    let t32 = temp.path().join("t32");
    let pdf_dir = t32.join("pdf");
    fs::create_dir_all(&pdf_dir).expect("create pdf dir");
    fs::write(pdf_dir.join("real.pdf"), b"%PDF-1.4 fake").expect("write real");

    // An in-directory symlink: resolves inside pdf/, so read serves it.
    if symlink(pdf_dir.join("real.pdf"), pdf_dir.join("linked.pdf")).is_err() {
        return; // Symlinks unavailable in this environment.
    }
    // An escaping symlink: resolves outside pdf/, so read rejects it.
    let secret = temp.path().join("secret.pdf");
    fs::write(&secret, b"secret outside pdf/").expect("write secret");
    if symlink(&secret, pdf_dir.join("escape.pdf")).is_err() {
        return;
    }

    let session = Session::new(&t32, &temp.path().join("cache"), None).await;
    let value = json_output(
        call("list_trace32_docs", &session.context, json!({}))
            .await
            .expect("list must succeed"),
    );

    let names: Vec<&str> = value["docs"]
        .as_array()
        .expect("docs must be an array")
        .iter()
        .map(|doc| doc["name"].as_str().expect("name string"))
        .collect();
    assert!(
        names.contains(&"real.pdf"),
        "the real document must be listed: {names:?}"
    );
    assert!(
        names.contains(&"linked.pdf"),
        "an in-directory symlink that read serves must be listed: {names:?}"
    );
    assert!(
        !names.contains(&"escape.pdf"),
        "an escaping symlink must not be listed: {names:?}"
    );
    assert_eq!(session.finish().await, 0, "listing must not use the wire");
}

#[tokio::test]
async fn list_trace32_docs_includes_a_file_named_exactly_dot_pdf() {
    // `Path::extension()` returns None for a file named `.pdf` (a leading dot
    // with no other dot is a hidden file with no extension), while the reader
    // accepts the name (`valid_document_name` only checks the suffix). The
    // listing must not under-report a servable document.
    let temp = TempDir::new("dot-pdf");
    let t32 = temp.path().join("t32");
    let pdf_dir = t32.join("pdf");
    fs::create_dir_all(&pdf_dir).expect("create pdf dir");
    fs::write(pdf_dir.join(".pdf"), b"%PDF-1.4 fake").expect("write .pdf");
    fs::write(pdf_dir.join("good.pdf"), b"good").expect("write good.pdf");

    let session = Session::new(&t32, &temp.path().join("cache"), None).await;
    let value = json_output(
        call("list_trace32_docs", &session.context, json!({}))
            .await
            .expect("list must succeed"),
    );

    let names: Vec<&str> = value["docs"]
        .as_array()
        .expect("docs must be an array")
        .iter()
        .map(|doc| doc["name"].as_str().expect("name string"))
        .collect();
    assert_eq!(names, vec![".pdf", "good.pdf"], "sorted by byte order");
    assert_eq!(session.finish().await, 0, "listing must not use the wire");
}

#[cfg(unix)]
#[tokio::test]
async fn unreadable_document_names_are_not_advertised_by_the_tool_listing() {
    // A colon in a file name is legal on Unix but a drive/stream qualifier
    // for the `trace32://docs/<name>` reader; the resource listing already
    // filters such names, and the tool listing must agree instead of
    // advertising documents that can never be read.
    let temp = TempDir::new("unreadable-name");
    let t32 = temp.path().join("t32");
    let pdf_dir = t32.join("pdf");
    fs::create_dir_all(&pdf_dir).expect("create pdf dir");
    fs::write(pdf_dir.join("good.pdf"), b"good").expect("write good.pdf");
    fs::write(pdf_dir.join("debug:v1.pdf"), b"colon").expect("write colon name");

    let session = Session::new(&t32, &temp.path().join("cache"), None).await;
    let value = json_output(
        call("list_trace32_docs", &session.context, json!({}))
            .await
            .expect("list must succeed"),
    );
    assert_eq!(value["total"], json!(1));
    assert_eq!(value["docs"][0]["name"], json!("good.pdf"));
    assert_eq!(session.finish().await, 0, "listing must not use the wire");
}

// ---------------------------------------------------------------------------
// search_trace32_docs
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[tokio::test]
async fn search_finds_case_insensitive_matches_and_skips_extraction_failures() {
    let temp = TempDir::new("search");
    let t32 = temp.path().join("t32");
    let pdf_dir = t32.join("pdf");
    fs::create_dir_all(&pdf_dir).expect("create pdf dir");
    let cache = temp.path().join("cache");
    fs::create_dir_all(&cache).expect("create cache dir");

    fs::write(pdf_dir.join("alpha_debug.pdf"), b"alpha beta GAMMA delta").expect("write alpha");
    fs::write(pdf_dir.join("broken_debug.pdf"), b"extraction will fail").expect("write broken");
    fs::write(pdf_dir.join("zzz_notes.pdf"), b"nothing relevant").expect("write zzz");
    // The pre-existing cache entry is named `<stem>.<dir-token>.<md5>.txt`,
    // matching the `PdfCache` content addressing, and holds what the
    // extraction would produce; see `list_trace32_docs`'s cache test. The hit
    // must serve the cached text (no `pdftotext` call) yet still match the
    // query.
    let alpha_cache = cache_name(&pdf_dir.join("alpha_debug.pdf"), b"alpha beta GAMMA delta");
    fs::write(cache.join(&alpha_cache), "alpha beta GAMMA delta").expect("write cache txt");

    let stub = fake_pdftotext(
        temp.path(),
        "case \"$2\" in *broken*) exit 3;; esac\ncat \"$2\"",
    );
    let session = Session::new(&t32, &cache, Some(stub)).await;

    let value = json_output(
        call(
            "search_trace32_docs",
            &session.context,
            json!({"query": "gamma"}),
        )
        .await
        .expect("search must succeed"),
    );

    let expected = json!({
        "query": "gamma",
        "results": [{
            "category": "alpha",
            "name": "alpha_debug.pdf",
            "pdf_path": path_text(&pdf_dir.join("alpha_debug.pdf")),
            "size_kb": 0,
            "snippets": ["alpha beta GAMMA delta"],
            "txt_path": path_text(&cache.join(&alpha_cache)),
        }],
        "total": 1
    });
    assert_eq!(value, expected);
    assert_eq!(session.finish().await, 0, "search must not use the wire");
}

#[cfg(unix)]
#[tokio::test]
async fn search_caps_at_five_snippets_and_joins_newlines() {
    let temp = TempDir::new("snippets");
    let t32 = temp.path().join("t32");
    let pdf_dir = t32.join("pdf");
    fs::create_dir_all(&pdf_dir).expect("create pdf dir");
    let cache = temp.path().join("cache");

    fs::write(
        pdf_dir.join("hits_debug.pdf"),
        b"Hit hit HIT hIt hiT hit hit",
    )
    .expect("write hits");
    fs::write(
        pdf_dir.join("lines_debug.pdf"),
        b"\nfirst line\nDEBUGGER hit\r\nlast\r\n",
    )
    .expect("write lines");

    let stub = fake_pdftotext(temp.path(), "cat \"$2\"");
    let session = Session::new(&t32, &cache, Some(stub)).await;

    let value = json_output(
        call(
            "search_trace32_docs",
            &session.context,
            json!({"query": "hit"}),
        )
        .await
        .expect("search must succeed"),
    );

    assert_eq!(value["query"], json!("hit"));
    assert_eq!(value["total"], json!(2));
    let results = value["results"]
        .as_array()
        .expect("results must be an array");
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["name"], json!("hits_debug.pdf"));
    let capped = vec!["Hit hit HIT hIt hiT hit hit"; 5];
    assert_eq!(
        results[0]["snippets"],
        json!(capped),
        "only the first five non-overlapping matches are kept"
    );
    assert_eq!(results[1]["name"], json!("lines_debug.pdf"));
    assert_eq!(
        results[1]["snippets"],
        json!(["first line | DEBUGGER hit | last"]),
        "CRLF and LF become ' | ' and the window is trimmed"
    );
    assert_eq!(session.finish().await, 0);
}

#[cfg(unix)]
#[tokio::test]
async fn search_windows_are_eighty_characters_on_utf8_boundaries() {
    let temp = TempDir::new("windows");
    let t32 = temp.path().join("t32");
    let pdf_dir = t32.join("pdf");
    fs::create_dir_all(&pdf_dir).expect("create pdf dir");
    let cache = temp.path().join("cache");

    let utf8_text = format!("{}needle{}", "é".repeat(100), "x".repeat(100));
    let window_text = format!("{}NEEDLE{}", "a".repeat(100), "b".repeat(100));
    fs::write(pdf_dir.join("utf8_debug.pdf"), &utf8_text).expect("write utf8");
    fs::write(pdf_dir.join("window_debug.pdf"), &window_text).expect("write window");

    let stub = fake_pdftotext(temp.path(), "cat \"$2\"");
    let session = Session::new(&t32, &cache, Some(stub)).await;

    let value = json_output(
        call(
            "search_trace32_docs",
            &session.context,
            json!({"query": "needle"}),
        )
        .await
        .expect("search must succeed"),
    );

    assert_eq!(value["total"], json!(2));
    let results = value["results"]
        .as_array()
        .expect("results must be an array");
    assert_eq!(results[0]["name"], json!("utf8_debug.pdf"));
    assert_eq!(
        results[0]["snippets"],
        json!([format!("{}needle{}", "é".repeat(80), "x".repeat(80))])
    );
    assert_eq!(results[1]["name"], json!("window_debug.pdf"));
    let window_snippet = format!("{}NEEDLE{}", "a".repeat(80), "b".repeat(80));
    assert_eq!(results[1]["snippets"], json!([window_snippet]));
    assert_eq!(session.finish().await, 0);
}

#[cfg(unix)]
#[tokio::test]
async fn empty_query_includes_every_extractable_document_without_snippets() {
    let temp = TempDir::new("empty-query");
    let t32 = temp.path().join("t32");
    let pdf_dir = t32.join("pdf");
    fs::create_dir_all(&pdf_dir).expect("create pdf dir");
    let cache = temp.path().join("cache");

    fs::write(pdf_dir.join("one_debug.pdf"), b"one").expect("write one");
    fs::write(pdf_dir.join("two_debug.pdf"), b"two").expect("write two");

    let stub = fake_pdftotext(temp.path(), "cat \"$2\"");
    let session = Session::new(&t32, &cache, Some(stub)).await;

    let value = json_output(
        call(
            "search_trace32_docs",
            &session.context,
            json!({"query": ""}),
        )
        .await
        .expect("empty query must succeed"),
    );

    assert_eq!(value["query"], json!(""));
    assert_eq!(value["total"], json!(2));
    let results = value["results"]
        .as_array()
        .expect("results must be an array");
    assert_eq!(results.len(), 2);
    for result in results {
        assert!(
            result.get("snippets").is_none(),
            "an empty query must omit the snippets field: {result}"
        );
    }

    // A `../` inside the query is plain search text, never a path.
    let escaped = json_output(
        call(
            "search_trace32_docs",
            &session.context,
            json!({"query": "../../etc/passwd"}),
        )
        .await
        .expect("path-like queries must be treated as text"),
    );
    assert_eq!(
        escaped,
        json!({"query": "../../etc/passwd", "results": [], "total": 0})
    );

    assert_eq!(session.finish().await, 0);
}

#[cfg(unix)]
#[tokio::test]
async fn a_t32_dir_with_parent_components_lists_and_searches_normally() {
    // A configured T32SYS may contain `..` (e.g. `/opt/t32/../t32`). The
    // scan normalizes the path lexically, so the PDF cache's traversal guard
    // no longer rejects every document and reported paths carry no `..`.
    let temp = TempDir::new("dotdot");
    let t32 = temp.path().join("t32");
    let pdf_dir = t32.join("pdf");
    fs::create_dir_all(&pdf_dir).expect("create pdf dir");
    fs::write(pdf_dir.join("alpha_debug.pdf"), b"alpha beta GAMMA delta").expect("write alpha");
    let cache = temp.path().join("cache");
    fs::create_dir_all(&cache).expect("create cache dir");

    let configured = temp.path().join("t32").join("..").join("t32");
    let stub = fake_pdftotext(temp.path(), "cat \"$2\"");
    let session = Session::new(&configured, &cache, Some(stub)).await;

    let listing = json_output(
        call("list_trace32_docs", &session.context, json!({}))
            .await
            .expect("listing must succeed"),
    );
    assert_eq!(listing["total"], json!(1));
    let reported = listing["docs"][0]["pdf_path"]
        .as_str()
        .expect("pdf_path is a string");
    assert!(
        !reported.contains(".."),
        "reported paths are normalized: {reported}"
    );
    assert_eq!(reported, path_text(&pdf_dir.join("alpha_debug.pdf")));

    let search = json_output(
        call(
            "search_trace32_docs",
            &session.context,
            json!({"query": "gamma"}),
        )
        .await
        .expect("search must succeed"),
    );
    assert_eq!(search["total"], json!(1));
    assert_eq!(search["results"][0]["name"], json!("alpha_debug.pdf"));

    assert_eq!(
        session.finish().await,
        0,
        "docs tools must not use the wire"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_relative_t32_dir_starting_with_parent_components_lists_and_searches() {
    // A relative T32SYS such as `../t32` used to keep the leading `..` after
    // lexical normalization, listing files whose paths the PDF cache then
    // rejected. Anchoring a leading-`..` relative path at the current
    // directory resolves it to an absolute path with no `..` components.
    let temp = TempDir::new("leading-dotdot");
    let t32 = temp.path().join("t32");
    let pdf_dir = t32.join("pdf");
    fs::create_dir_all(&pdf_dir).expect("create pdf dir");
    fs::write(pdf_dir.join("alpha_debug.pdf"), b"alpha beta GAMMA delta").expect("write alpha");
    let cache = temp.path().join("cache");
    fs::create_dir_all(&cache).expect("create cache dir");

    let cwd = std::env::current_dir().expect("current dir");
    let cwd_components: Vec<_> = cwd.components().collect();
    let target_components: Vec<_> = t32.components().collect();
    let common = cwd_components
        .iter()
        .zip(&target_components)
        .take_while(|(left, right)| left == right)
        .count();
    let mut relative = PathBuf::new();
    for _ in common..cwd_components.len() {
        relative.push("..");
    }
    for component in &target_components[common..] {
        relative.push(component.as_os_str());
    }
    assert!(
        relative.components().next() == Some(std::path::Component::ParentDir),
        "test path must start with '..': {}",
        relative.display()
    );

    let stub = fake_pdftotext(temp.path(), "cat \"$2\"");
    let session = Session::new(&relative, &cache, Some(stub)).await;

    let listing = json_output(
        call("list_trace32_docs", &session.context, json!({}))
            .await
            .expect("listing must succeed"),
    );
    assert_eq!(listing["total"], json!(1));
    let reported = listing["docs"][0]["pdf_path"]
        .as_str()
        .expect("pdf_path is a string");
    assert!(
        !reported.contains(".."),
        "reported paths are normalized: {reported}"
    );

    let search = json_output(
        call(
            "search_trace32_docs",
            &session.context,
            json!({"query": "gamma"}),
        )
        .await
        .expect("search must succeed"),
    );
    assert_eq!(search["total"], json!(1));
    assert_eq!(search["results"][0]["name"], json!("alpha_debug.pdf"));

    assert_eq!(
        session.finish().await,
        0,
        "docs tools must not use the wire"
    );
}

#[tokio::test]
async fn search_requires_a_string_query() {
    let temp = TempDir::new("query-required");
    let t32 = temp.path().join("t32");
    let cache = temp.path().join("cache");
    let session = Session::new(&t32, &cache, None).await;

    for arguments in [json!({}), json!({"query": null}), json!({"query": [1]})] {
        match call("search_trace32_docs", &session.context, arguments).await {
            Err(Error::InvalidArgument(message)) => assert_eq!(
                message,
                "tool 'search_trace32_docs' requires a string argument 'query'"
            ),
            Err(other) => panic!("expected InvalidArgument, got {other:?}"),
            Ok(_) => panic!("expected InvalidArgument, got success"),
        }
    }
    assert_eq!(session.finish().await, 0);
}

#[tokio::test]
async fn documentation_tools_report_not_connected_before_arguments() {
    let temp = TempDir::new("not-connected");
    let t32 = temp.path().join("t32");
    let cache = temp.path().join("cache");
    let context = context_without_client(&t32, &cache);

    for (name, arguments) in [
        ("list_trace32_docs", json!({"category": 1})),
        ("search_trace32_docs", json!({})),
    ] {
        match call(name, &context, arguments).await {
            Err(error) => {
                assert!(
                    matches!(error, Error::NotConnected),
                    "{name} returned {error:?}"
                );
                assert_eq!(error.category(), "RuntimeError", "{name}");
                assert_eq!(error.to_string(), NOT_CONNECTED, "{name}");
            }
            Ok(_) => panic!("{name} must fail without a connection"),
        }
    }
}

#[cfg(not(unix))]
#[test]
fn search_tests_skip_without_unix_fake_executables() {
    eprintln!("skipping document search tests: fake shell executables require Unix permissions");
}
