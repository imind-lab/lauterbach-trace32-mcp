// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the peripheral (PER) tools.
//!
//! `list_per_files`, `load_per_file`, and `per_read_register` all require an
//! active session even though listing only touches the local filesystem. The
//! listing tests therefore use a loopback client whose mock server only
//! completes the handshake and records any RCL traffic (there must be none);
//! the loading and register tests script the exact request frames and
//! responses.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use lauterbach_trace32_mcp::config::{Config, Protocol};
use lauterbach_trace32_mcp::error::Error;
use lauterbach_trace32_mcp::rcl::RclClient;
use lauterbach_trace32_mcp::tools::instance::ClientSlot;
use lauterbach_trace32_mcp::tools::peripheral::resolve_per_path;
use lauterbach_trace32_mcp::tools::{self, ToolContext, ToolOutput};
use lauterbach_trace32_mcp::util::normalize_path;
use lauterbach_trace32_mcp::wire::{Frame, FrameBody};

const NOT_CONNECTED: &str = "Not connected to a TRACE32 debugger. Call the 'connect' tool first.";

// ---------------------------------------------------------------------------
// Temporary directory
// ---------------------------------------------------------------------------

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let unique = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "lauterbach-trace32-mcp-per-{label}-{}-{unique}",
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

// ---------------------------------------------------------------------------
// Loopback RCL harness
// ---------------------------------------------------------------------------

const CLIENT_TCP_VERSION: u32 = 0x0100_0000;
const CLIENT_RCL_VERSION: u32 = 0x0100_0000;
const INTF_RCL: u16 = 0x0001;

fn frame(body: FrameBody, data: Vec<u8>) -> Vec<u8> {
    Frame { body, data }.encode().unwrap()
}

fn response_frame(id: u8, status: u8, payload: &[u8]) -> Vec<u8> {
    let mut data = vec![status, id];
    data.extend_from_slice(payload);
    frame(FrameBody::Response, data)
}

fn server_info_frame() -> Vec<u8> {
    let mut data = Vec::with_capacity(12);
    data.extend_from_slice(&CLIENT_TCP_VERSION.to_le_bytes());
    data.extend_from_slice(&INTF_RCL.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&CLIENT_RCL_VERSION.to_le_bytes());
    frame(FrameBody::Other(0x0002), data)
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
        .write_all(&response_frame(0x01, 0, &[]))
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

/// Hand-written compact PRACTICE command request for `0x72/0x04`:
/// `[len][72][04][id][BufferSize:u32 = 2048][text][NUL][pad]`.
fn text_request_body(id: u8, text: &str) -> Vec<u8> {
    let payload_len = 4 + text.len() + 1;
    let length = u8::try_from(payload_len + 2).unwrap();
    let mut body = vec![length, 0x72, 0x04, id];
    body.extend_from_slice(&2048u32.to_le_bytes());
    body.extend_from_slice(text.as_bytes());
    body.push(0);
    if body.len() % 2 == 1 {
        body.push(0);
    }
    body
}

/// Hand-written `0x74/0x30` memory read request.
fn memory_request_body(id: u8, address: u32, access: u8, size: u16) -> Vec<u8> {
    let mut body = Vec::with_capacity(12);
    body.extend_from_slice(&[0x0a, 0x74, 0x30, id]);
    body.extend_from_slice(&address.to_le_bytes());
    body.push(access);
    body.push(0x00);
    body.extend_from_slice(&size.to_le_bytes());
    body
}

/// `0x72/0x04` response payload: `[result_type:u32][text length:u32][text]`.
fn function_payload(text: &str) -> Vec<u8> {
    let mut payload = Vec::with_capacity(8 + text.len());
    payload.extend_from_slice(&0u32.to_le_bytes());
    payload.extend_from_slice(&(text.len() as u32).to_le_bytes());
    payload.extend_from_slice(text.as_bytes());
    payload
}

/// Mock server that completes the handshake and counts every byte the client
/// sends afterwards.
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

fn test_config(t32_dir: &Path) -> Config {
    Config {
        host: "127.0.0.1".to_owned(),
        port: 1,
        protocol: Protocol::Tcp,
        timeout: Duration::from_millis(500),
        execution_policy: lauterbach_trace32_mcp::tools::policy::ExecutionPolicy::Unrestricted,
        t32_dir: t32_dir.to_path_buf(),
        hints: None,
        cache_dir: t32_dir.join("cache"),
        skills: Vec::new(),
        bind: None,
        token: None,
        allow_origins: Vec::new(),
        instances: Vec::new(),
        verbose: 0,
    }
}

struct Session {
    context: ToolContext,
    server: tokio::task::JoinHandle<usize>,
}

impl Session {
    async fn idle(t32_dir: &Path) -> Self {
        let (port, server) = idle_server().await;
        let client = connect_client(port).await;
        Self {
            context: ToolContext {
                client: ClientSlot::with_client(port, Some(client)),
                config: Arc::new(test_config(t32_dir)),
                pdf_program: None,
            },
            server,
        }
    }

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

fn context_without_client(t32_dir: &Path) -> ToolContext {
    ToolContext {
        client: ClientSlot::standalone(1),
        config: Arc::new(test_config(t32_dir)),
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

// ---------------------------------------------------------------------------
// list_per_files
// ---------------------------------------------------------------------------

#[tokio::test]
async fn lists_per_files_recursively_sorted_by_name_and_path() {
    let temp = TempDir::new("list");
    let t32 = temp.path().join("t32");
    fs::create_dir_all(t32.join("deep/a")).expect("create deep/a");
    fs::create_dir_all(t32.join("sub")).expect("create sub");
    fs::create_dir_all(t32.join("dir.per")).expect("create directory named dir.per");

    fs::write(t32.join("deep/a/b.per"), vec![b'a'; 3]).expect("write deep b.per");
    fs::write(t32.join("sub/b.per"), vec![b'b'; 5]).expect("write sub b.per");
    fs::write(t32.join("sub/nested.per"), vec![b'c'; 1500]).expect("write nested.per");
    fs::write(t32.join("root.per"), vec![b'd'; 2048]).expect("write root.per");
    // Noise: a wrong extension and a directory. (`UPPER.PER` is NOT noise:
    // the extension comparison is case-insensitive, matching the pdf
    // handling of the documentation tools.)
    fs::write(t32.join("sub/notes.txt"), b"ignored").expect("write notes.txt");
    fs::write(t32.join("UPPER.PER"), vec![b'e'; 7]).expect("write UPPER.PER");
    fs::write(t32.join("dir.per/inside.per"), b"nested dir").expect("write dir.per/inside.per");

    let session = Session::idle(&t32).await;
    let value = json_output(
        call("list_per_files", &session.context, json!({}))
            .await
            .expect("list_per_files must succeed"),
    );

    let expected = json!({
        "files": [
            {
                "name": "UPPER.PER",
                "path": path_text(&normalize_path(&t32.join("UPPER.PER"))),
                "size_kb": 0,
                "title": "",
            },
            {
                "name": "b.per",
                "path": path_text(&normalize_path(&t32.join("deep/a/b.per"))),
                "size_kb": 0,
                "title": "",
            },
            {
                "name": "b.per",
                "path": path_text(&normalize_path(&t32.join("sub/b.per"))),
                "size_kb": 0,
                "title": "",
            },
            {
                "name": "inside.per",
                "path": path_text(&normalize_path(&t32.join("dir.per/inside.per"))),
                "size_kb": 0,
                "title": "",
            },
            {
                "name": "nested.per",
                "path": path_text(&normalize_path(&t32.join("sub/nested.per"))),
                "size_kb": 1,
                "title": "",
            },
            {
                "name": "root.per",
                "path": path_text(&normalize_path(&t32.join("root.per"))),
                "size_kb": 2,
                "title": "",
            }
        ],
        "total": 6
    });
    assert_eq!(value, expected);

    // The optional filter is a case-insensitive file-name substring.
    let filtered = json_output(
        call(
            "list_per_files",
            &session.context,
            json!({"filter": "NEST"}),
        )
        .await
        .expect("filtered listing must succeed"),
    );
    assert_eq!(filtered["total"], json!(1));
    assert_eq!(filtered["files"][0]["name"], json!("nested.per"));

    let no_match = json_output(
        call("list_per_files", &session.context, json!({"filter": "zzz"}))
            .await
            .expect("empty filtered listing must succeed"),
    );
    assert_eq!(no_match, json!({"files": [], "total": 0}));

    assert_eq!(session.finish().await, 0, "listing must not use the wire");
}

#[tokio::test]
async fn missing_t32_directory_is_an_empty_listing_not_an_error() {
    let temp = TempDir::new("missing");
    let t32 = temp.path().join("missing-t32");

    let session = Session::idle(&t32).await;
    let value = json_output(
        call("list_per_files", &session.context, json!({}))
            .await
            .expect("a missing installation directory must not fail"),
    );
    assert_eq!(value, json!({"files": [], "total": 0}));
    assert_eq!(session.finish().await, 0);
}

// ---------------------------------------------------------------------------
// load_per_file path resolution
// ---------------------------------------------------------------------------

#[test]
fn resolve_per_path_expands_tilde_and_joins_relative_paths_without_canonicalizing() {
    let t32 = Path::new("/opt/t32");

    assert_eq!(
        resolve_per_path(t32, "demo/sample.per"),
        PathBuf::from("/opt/t32/demo/sample.per")
    );
    assert_eq!(
        resolve_per_path(t32, "/absolute/sample.per"),
        PathBuf::from("/absolute/sample.per")
    );
    assert_eq!(
        resolve_per_path(t32, "demo/../sample.per"),
        PathBuf::from("/opt/t32/demo/../sample.per"),
        "path components must not be canonicalized"
    );
    if let Some(home) = std::env::var_os("HOME") {
        assert_eq!(
            resolve_per_path(t32, "~/sample.per"),
            PathBuf::from(home).join("sample.per")
        );
    }
}

#[tokio::test]
async fn load_per_file_sends_per_program_for_relative_and_absolute_paths() {
    let temp = TempDir::new("load");
    let t32 = temp.path().join("t32");
    fs::create_dir_all(t32.join("demo/per")).expect("create demo/per");
    let relative = normalize_path(&t32.join("demo/per/sample.per"));
    fs::write(&relative, b"per file").expect("write relative per");

    let absolute = temp.path().join("absolute.per");
    fs::write(&absolute, b"per file").expect("write absolute per");

    let relative_command = format!("PER.Program \"{}\"", relative.display());
    let absolute_command = format!("PER.Program \"{}\"", absolute.display());

    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(1, &relative_command));
        stream.write_all(&response_frame(1, 0, &[])).await.unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(2, &absolute_command));
        stream.write_all(&response_frame(2, 0, &[])).await.unwrap();
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config(&t32)),
        pdf_program: None,
    };

    let first = json_output(
        call(
            "load_per_file",
            &context,
            json!({"file_path": "demo/per/sample.per"}),
        )
        .await
        .expect("relative path must load"),
    );
    assert_eq!(first, json!({"file": path_text(&relative), "loaded": true}));

    let second = json_output(
        call(
            "load_per_file",
            &context,
            json!({"file_path": path_text(&absolute)}),
        )
        .await
        .expect("absolute path must load"),
    );
    assert_eq!(
        second,
        json!({"file": path_text(&absolute), "loaded": true})
    );

    {
        let mut slot = context.client.lock().await;
        slot.take().expect("client").disconnect().await.unwrap();
    }
    server.await.expect("mock server task must finish");
}

#[tokio::test]
async fn per_read_register_rejects_a_truncated_read() {
    // A short reply must be an error, not a value: the missing high bytes
    // would fold in as zeros and the tool would report a plausible but wrong
    // register.
    let temp = TempDir::new("register-short");
    let t32 = temp.path().join("t32");
    fs::create_dir_all(&t32).expect("create t32");

    const ADDRESS: u32 = 0x4002_1000;
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, memory_request_body(1, ADDRESS, 0, 4));
        // Only 2 of the requested 4 bytes arrive.
        stream
            .write_all(&response_frame(1, 0, &[0x78, 0x56]))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config(&t32)),
        pdf_program: None,
    };

    match call(
        "per_read_register",
        &context,
        json!({"access_width": "long", "address": "0x40021000"}),
    )
    .await
    {
        Err(Error::MemoryRead(message)) => assert_eq!(
            message,
            "PER register read at 0x40021000 returned 2 of 4 bytes"
        ),
        Err(other) => panic!("expected MemoryRead, got {other:?}"),
        Ok(_) => panic!("expected MemoryRead, got success"),
    }

    {
        let mut slot = context.client.lock().await;
        slot.take().expect("client").disconnect().await.unwrap();
    }
    server.await.expect("mock server task must finish");
}

#[tokio::test]
async fn load_per_file_missing_file_is_a_success_result_and_sends_nothing() {
    let temp = TempDir::new("load-missing");
    let t32 = temp.path().join("t32");
    fs::create_dir_all(&t32).expect("create t32");

    let session = Session::idle(&t32).await;
    let value = json_output(
        call(
            "load_per_file",
            &session.context,
            json!({"file_path": "missing.per"}),
        )
        .await
        .expect("a missing PER file must not be a tool error"),
    );

    assert_eq!(
        value,
        json!({
            "error": format!("File not found: {}", t32.join("missing.per").display()),
            "loaded": false,
        })
    );
    assert_eq!(session.finish().await, 0, "no PER command may be sent");
}

#[tokio::test]
async fn load_per_file_rejects_control_characters_before_any_request() {
    let temp = TempDir::new("load-control");
    let t32 = temp.path().join("t32");
    fs::create_dir_all(&t32).expect("create t32");
    let session = Session::idle(&t32).await;

    for file_path in ["bad\nname.per", "/tmp/bad\tname.per"] {
        match call(
            "load_per_file",
            &session.context,
            json!({"file_path": file_path}),
        )
        .await
        {
            Err(Error::InvalidArgument(message)) => assert_eq!(
                message,
                "load_per_file path must not contain control characters"
            ),
            Err(other) => panic!("expected InvalidArgument, got {other:?}"),
            Ok(_) => panic!("a control-character path must be rejected"),
        }
    }
    assert_eq!(session.finish().await, 0, "no PER command may be sent");
}

#[tokio::test]
async fn load_per_file_executes_per_program_with_status_errors_as_command_errors() {
    let temp = TempDir::new("load-failure");
    let t32 = temp.path().join("t32");
    fs::create_dir_all(&t32).expect("create t32");
    let per = t32.join("bad.per");
    fs::write(&per, b"broken").expect("write bad per");

    let command = format!("PER.Program \"{}\"", per.display());
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(1, &command));
        stream
            .write_all(&response_frame(1, 90, &function_payload("per failed")))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config(&t32)),
        pdf_program: None,
    };

    match call("load_per_file", &context, json!({"file_path": "bad.per"})).await {
        Err(error) => {
            assert_eq!(error.category(), "CommandError");
            assert_eq!(error.to_string(), "per failed");
        }
        Ok(ToolOutput::Json(value)) => panic!("expected a CommandError, got {value}"),
        Ok(ToolOutput::Text(text)) => panic!("expected a CommandError, got {text}"),
    }

    {
        let mut slot = context.client.lock().await;
        slot.take().expect("client").disconnect().await.unwrap();
    }
    server.await.expect("mock server task must finish");
}

#[tokio::test]
async fn load_per_file_requires_a_string_file_path() {
    let temp = TempDir::new("load-required");
    let t32 = temp.path().join("t32");
    let session = Session::idle(&t32).await;

    for arguments in [json!({}), json!({"file_path": null})] {
        match call("load_per_file", &session.context, arguments).await {
            Err(Error::InvalidArgument(message)) => assert_eq!(
                message,
                "tool 'load_per_file' requires a string argument 'file_path'"
            ),
            Err(other) => panic!("expected InvalidArgument, got {other:?}"),
            Ok(_) => panic!("expected InvalidArgument, got success"),
        }
    }
    assert_eq!(session.finish().await, 0);
}

// ---------------------------------------------------------------------------
// per_read_register
// ---------------------------------------------------------------------------

#[tokio::test]
async fn per_read_register_uses_width_mapping_and_little_endian_accumulation() {
    let temp = TempDir::new("register");
    let t32 = temp.path().join("t32");
    fs::create_dir_all(&t32).expect("create t32");

    const ADDRESS: u32 = 0x4002_1000;
    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        for (id, size, payload) in [
            (1u8, 1u16, vec![0x12]),
            (2, 2, vec![0x34, 0x12]),
            (3, 4, vec![0x78, 0x56, 0x34, 0x12]),
        ] {
            let (_, body) = read_tcp_frame(&mut stream).await;
            assert_eq!(body, memory_request_body(id, ADDRESS, 0, size));
            stream
                .write_all(&response_frame(id, 0, &payload))
                .await
                .unwrap();
        }
        stream.shutdown().await.ok();
    });

    let context = ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config(&t32)),
        pdf_program: None,
    };

    let byte = json_output(
        call(
            "per_read_register",
            &context,
            json!({"access_width": "byte", "address": "0x40021000"}),
        )
        .await
        .expect("byte read must succeed"),
    );
    assert_eq!(
        byte,
        json!({
            "access_width": "byte",
            "address": "0x40021000",
            "hex": "0x12",
            "value": 18,
        })
    );

    let word = json_output(
        call(
            "per_read_register",
            &context,
            json!({"access_width": "word", "address": "0x40021000"}),
        )
        .await
        .expect("word read must succeed"),
    );
    assert_eq!(
        word,
        json!({
            "access_width": "word",
            "address": "0x40021000",
            "hex": "0x1234",
            "value": 4660,
        })
    );

    // Missing access_width defaults to "long" and reads four bytes.
    let default_long = json_output(
        call(
            "per_read_register",
            &context,
            json!({"address": "0x40021000"}),
        )
        .await
        .expect("default read must succeed"),
    );
    assert_eq!(
        default_long,
        json!({
            "access_width": "long",
            "address": "0x40021000",
            "hex": "0x12345678",
            "value": 305_419_896u64,
        })
    );

    // Any spelling outside byte/word/long is a ValueError, not a silent
    // 4-byte long; nothing reaches the wire for those calls.
    for bad_width in ["half", "octa"] {
        match call(
            "per_read_register",
            &context,
            json!({"access_width": bad_width, "address": "D:0x40021000"}),
        )
        .await
        {
            Err(Error::InvalidArgument(message)) => assert_eq!(
                message, "per_read_register 'access_width' must be one of byte, word, long",
                "width {bad_width}"
            ),
            Err(other) => panic!("expected InvalidArgument for {bad_width}, got {other:?}"),
            Ok(_) => panic!("expected InvalidArgument for {bad_width}, got success"),
        }
    }

    {
        let mut slot = context.client.lock().await;
        slot.take().expect("client").disconnect().await.unwrap();
    }
    server.await.expect("mock server task must finish");
}

#[tokio::test]
async fn per_read_register_rejects_bad_or_missing_addresses_before_reading() {
    let temp = TempDir::new("register-errors");
    let t32 = temp.path().join("t32");
    fs::create_dir_all(&t32).expect("create t32");
    let session = Session::idle(&t32).await;

    match call(
        "per_read_register",
        &session.context,
        json!({"address": "D:0x1000:0x0"}),
    )
    .await
    {
        Err(Error::InvalidArgument(message)) => assert_eq!(
            message,
            "cannot parse address 'D:0x1000:0x0': expected e.g. '0x20000000' or 'D:0x1000'"
        ),
        Err(other) => panic!("expected InvalidArgument, got {other:?}"),
        Ok(_) => panic!("expected InvalidArgument, got success"),
    }

    match call("per_read_register", &session.context, json!({})).await {
        Err(Error::InvalidArgument(message)) => assert_eq!(
            message,
            "tool 'per_read_register' requires a string argument 'address'"
        ),
        Err(other) => panic!("expected InvalidArgument, got {other:?}"),
        Ok(_) => panic!("expected InvalidArgument, got success"),
    }

    assert_eq!(
        session.finish().await,
        0,
        "invalid input must not read memory"
    );
}

#[tokio::test]
async fn peripheral_tools_report_not_connected_before_arguments() {
    let temp = TempDir::new("not-connected");
    let t32 = temp.path().join("t32");
    let context = context_without_client(&t32);

    for (name, arguments) in [
        ("list_per_files", json!({"filter": 1})),
        ("load_per_file", json!({})),
        ("per_read_register", json!({})),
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
