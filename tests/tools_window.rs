// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the `get_window_content` tool.
//!
//! A scripted mock RCL server drives the handler in-process. The tests pin
//! the frozen result shape, the truncation flag, the request layout (length
//! byte = 15 + strlen, requested/offset/print_code as u32), the command
//! length and print-code validation, and the not-connected contract.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use lauterbach_trace32_mcp::config::{Config, Protocol};
use lauterbach_trace32_mcp::error::Error;
use lauterbach_trace32_mcp::rcl::RclClient;
use lauterbach_trace32_mcp::tools::instance::ClientSlot;
use lauterbach_trace32_mcp::tools::{self, ToolContext, ToolOutput};
use lauterbach_trace32_mcp::wire::{Frame, FrameBody};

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

async fn try_read_tcp_frame(stream: &mut TcpStream) -> Option<(u32, Vec<u8>)> {
    let mut header = [0u8; 8];
    if stream.read_exact(&mut header).await.is_err() {
        return None;
    }
    let length = u32::from_le_bytes(header[0..4].try_into().unwrap()) as usize;
    let message_type = u32::from_le_bytes(header[4..8].try_into().unwrap());

    let mut data = vec![0u8; length];
    if stream.read_exact(&mut data).await.is_err() {
        return None;
    }
    let padded = (8 + length + 7) & !7;
    let padding = padded - 8 - length;
    if padding > 0 {
        let mut pad = vec![0u8; padding];
        if stream.read_exact(&mut pad).await.is_err() {
            return None;
        }
    }
    Some((message_type, data))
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

fn test_config() -> Config {
    Config {
        host: "localhost".to_owned(),
        port: 20000,
        protocol: Protocol::Tcp,
        timeout: Duration::from_secs(60),
        execution_policy: lauterbach_trace32_mcp::tools::policy::ExecutionPolicy::Unrestricted,
        t32_dir: "~/t32".into(),
        hints: None,
        cache_dir: "~/.cache/lauterbach-trace32-mcp".into(),
        skills: Vec::new(),
        bind: None,
        token: None,
        allow_origins: Vec::new(),
        instances: Vec::new(),
        verbose: 0,
    }
}

fn context_without_client() -> ToolContext {
    ToolContext {
        client: ClientSlot::standalone(20000),
        config: Arc::new(test_config()),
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
        pdf_program: None,
    };
    (definition.handler)(fresh, arguments).await
}

fn json_output(output: ToolOutput) -> Value {
    match output {
        ToolOutput::Json(value) => value,
        ToolOutput::Text(text) => panic!("expected a JSON result, got text {text:?}"),
    }
}

#[derive(Debug, Clone)]
struct Request {
    id: u8,
    command: u8,
    option: u8,
    body: Vec<u8>,
}

fn parse_request(body: &[u8]) -> Request {
    assert!(body.len() >= 4, "RCL request is too short: {body:?}");
    Request {
        id: body[3],
        command: body[1],
        option: body[2],
        body: body.to_vec(),
    }
}

async fn run_server(
    listener: TcpListener,
    mut respond: impl FnMut(&Request) -> Option<(u8, Vec<u8>)> + Send + 'static,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        while let Some((_, body)) = try_read_tcp_frame(&mut stream).await {
            let request = parse_request(&body);
            match respond(&request) {
                Some((status, payload)) => {
                    stream
                        .write_all(&response_frame(request.id, status, &payload))
                        .await
                        .unwrap();
                }
                None => break,
            }
        }
    })
}

async fn disconnect(context: &ToolContext) -> RclClient {
    context
        .client
        .lock()
        .await
        .take()
        .expect("client must still be connected")
}

async fn connected_context(port: u16) -> ToolContext {
    ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
        config: Arc::new(test_config()),
        pdf_program: None,
    }
}

// ---------------------------------------------------------------------------
// get_window_content
// ---------------------------------------------------------------------------

#[tokio::test]
async fn get_window_content_returns_text_and_truncation() {
    // Short reply: no truncation.
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        assert_eq!((request.command, request.option), (0x74, 0x70));
        assert_eq!(request.body[0], 15 + 4, "length byte = 15 + strlen");
        assert_eq!(&request.body[4..8], &4096u32.to_le_bytes(), "requested");
        assert_eq!(&request.body[8..12], &0u32.to_le_bytes(), "offset");
        assert_eq!(&request.body[12..16], &0x41u32.to_le_bytes(), "ascii");
        assert_eq!(&request.body[16..21], b"List\0", "command");
        let mut payload = (13u32).to_le_bytes().to_vec();
        payload.extend_from_slice(b"Hello, World!");
        Some((0, payload))
    })
    .await;

    let context = connected_context(port).await;
    let output = call("get_window_content", &context, json!({"command": "List"}))
        .await
        .unwrap();
    assert_eq!(
        json_output(output),
        json!({
            "command": "List",
            "offset": 0,
            "print_code": "ascii",
            "text": "Hello, World!",
            "bytes_read": 13,
            "truncated": false,
        })
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();

    // Full 4095-byte reply: truncated.
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |_| {
        let mut payload = (4095u32).to_le_bytes().to_vec();
        payload.extend_from_slice(&vec![0x61; 4095]);
        Some((0, payload))
    })
    .await;

    let context = connected_context(port).await;
    let output = call(
        "get_window_content",
        &context,
        json!({"command": "List", "requested": 4096}),
    )
    .await
    .unwrap();
    let value = json_output(output);
    assert_eq!(value["bytes_read"], json!(4095));
    assert_eq!(value["truncated"], json!(true));
    assert_eq!(value["text"].as_str().unwrap().len(), 4095);

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn get_window_content_reports_the_server_byte_count_not_the_lossy_length() {
    // A non-UTF-8 window byte decodes to a 3-byte U+FFFD; `bytes_read` must
    // stay the server's actual byte count so offset paging does not skip raw
    // bytes, and `truncated` must not flip because the decoded text grew.
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |_| {
        let mut payload = (2u32).to_le_bytes().to_vec();
        payload.extend_from_slice(&[0xB0, b'A']);
        Some((0, payload))
    })
    .await;

    let context = connected_context(port).await;
    let output = call(
        "get_window_content",
        &context,
        json!({"command": "List", "requested": 4}),
    )
    .await
    .expect("a window read with non-UTF-8 bytes must succeed");
    let value = json_output(output);
    assert_eq!(value["bytes_read"], json!(2));
    assert_eq!(value["truncated"], json!(false));
    assert_eq!(value["text"], json!("\u{FFFD}A"));

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn get_window_content_clamps_a_reply_count_at_requested_minus_one() {
    // The official client clamps the server's reported count at
    // `requested - 1` when it is `>= requested`; mirror that defense so an
    // oversized reply cannot overflow the reported bytes_read.
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |_| {
        // Server reports 4096 bytes (== requested) but supplies all of them.
        let mut payload = (4096u32).to_le_bytes().to_vec();
        payload.extend_from_slice(&vec![0x61; 4096]);
        Some((0, payload))
    })
    .await;

    let context = connected_context(port).await;
    let output = call(
        "get_window_content",
        &context,
        json!({"command": "List", "requested": 4096}),
    )
    .await
    .expect("clamped window read must succeed");
    let value = json_output(output);
    assert_eq!(value["bytes_read"], json!(4095), "clamped to requested - 1");
    assert_eq!(value["truncated"], json!(true));
    assert_eq!(value["text"].as_str().unwrap().len(), 4095);

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn get_window_content_empty_reply_is_not_truncated() {
    // requested=1 must not report truncation for a genuinely empty window:
    // the truncation flag requires at least one byte read.
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |_| {
        // Empty window: length prefix 0 and no text bytes.
        Some((0, 0u32.to_le_bytes().to_vec()))
    })
    .await;

    let context = connected_context(port).await;
    let output = call(
        "get_window_content",
        &context,
        json!({"command": "List", "requested": 1}),
    )
    .await
    .expect("empty window read must succeed");
    let value = json_output(output);
    assert_eq!(value["bytes_read"], json!(0));
    assert_eq!(value["truncated"], json!(false));
    assert_eq!(value["text"], json!(""));

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn get_window_content_rejects_long_command_without_a_request() {
    let (listener, port) = bind_tcp().await;
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&requests);
    let server = run_server(listener, move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        None
    })
    .await;

    let context = connected_context(port).await;
    let command = "x".repeat(241);
    let result = call("get_window_content", &context, json!({"command": command})).await;
    match result {
        Err(Error::InvalidArgument(message)) => {
            assert_eq!(
                message,
                "get_window_content requires 'command' no longer than 240 bytes"
            );
        }
        Ok(_) => panic!("expected InvalidArgument, got a result"),
        Err(other) => panic!("expected InvalidArgument, got {other:?}"),
    }
    assert_eq!(requests.load(Ordering::SeqCst), 0);

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn get_window_content_rejects_bad_print_code() {
    let (listener, port) = bind_tcp().await;
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&requests);
    let server = run_server(listener, move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        None
    })
    .await;

    let context = connected_context(port).await;
    let result = call(
        "get_window_content",
        &context,
        json!({"command": "List", "print_code": "yaml"}),
    )
    .await;
    assert!(matches!(result, Err(Error::InvalidArgument(_))));
    assert_eq!(requests.load(Ordering::SeqCst), 0);

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn get_window_content_clamps_the_snooper_list_read_to_the_safe_cap() {
    // `SNOOPer.List` is the window whose large read crashed T32 R.2023.02
    // (docs/live-verification-report.md §22.4: `requested=16000` over this
    // very tool took t32marm.exe down with exception 0xc0000409 and left the
    // PODBUS session locked). The accepted range and the frozen error message
    // are unchanged; only the value sent on the wire is capped.
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        assert_eq!((request.command, request.option), (0x74, 0x70));
        assert_eq!(
            request.body[0] as usize,
            15 + "SNOOPer.List".len(),
            "length byte"
        );
        // The clamped send value, not the requested 16000.
        assert_eq!(
            &request.body[4..8],
            &4096u32.to_le_bytes(),
            "SNOOPer.List requested clamped to 4096"
        );
        assert_eq!(&request.body[8..12], &0u32.to_le_bytes(), "offset");
        assert_eq!(&request.body[16..29], b"SNOOPer.List\0", "command");
        // A reply that fills the clamped read: paging must be reported so the
        // caller keeps asking with a larger `offset`.
        let mut payload = (4095u32).to_le_bytes().to_vec();
        payload.extend_from_slice(&vec![0x61; 4095]);
        Some((0, payload))
    })
    .await;

    let context = connected_context(port).await;
    let output = call(
        "get_window_content",
        &context,
        json!({"command": "SNOOPer.List", "requested": 16000}),
    )
    .await
    .expect("get_window_content must accept requested=16000");
    let value = json_output(output);
    assert_eq!(value["command"], json!("SNOOPer.List"));
    assert_eq!(value["bytes_read"], json!(4095));
    assert_eq!(
        value["truncated"],
        json!(true),
        "truncated is computed against the clamped send value"
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn get_window_content_clamps_device_qualified_and_padded_snooper_list() {
    // The 4096 cap must survive the spellings a caller can naturally produce:
    // the window's own text echoes `B::SNOOPer.List` (the device-qualified
    // form, see `parse_snoop_list`), and trailing whitespace/case variants of
    // the bare name are trivial to type. All of them read the same window, so
    // all of them must hit the same crash-safe cap (§22.4).
    for command in ["B::SNOOPer.List", "  snooper.list\t", "SNOOPER.LIST"] {
        let (listener, port) = bind_tcp().await;
        let server = run_server(listener, move |request| {
            assert_eq!((request.command, request.option), (0x74, 0x70));
            assert_eq!(
                &request.body[4..8],
                &4096u32.to_le_bytes(),
                "{command:?} must be clamped to 4096"
            );
            let mut payload = (5u32).to_le_bytes().to_vec();
            payload.extend_from_slice(b"hello");
            Some((0, payload))
        })
        .await;

        let context = connected_context(port).await;
        call(
            "get_window_content",
            &context,
            json!({"command": command, "requested": 16000}),
        )
        .await
        .expect("a device-qualified SNOOPer.List read must succeed");

        let mut client = disconnect(&context).await;
        client.disconnect().await.unwrap();
        server.await.unwrap();
    }
}

#[tokio::test]
async fn get_window_content_leaves_other_window_commands_at_the_frame_cap() {
    // Guard against over-clamping: the 4096 cap belongs to `SNOOPer.List`
    // only. Any other window command keeps the single-frame 16000 clamp.
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        assert_eq!((request.command, request.option), (0x74, 0x70));
        assert_eq!(
            &request.body[4..8],
            &16000u32.to_le_bytes(),
            "a non-SNOOPer.List command is not clamped to 4096"
        );
        assert_eq!(&request.body[16..21], b"List\0", "command");
        let mut payload = (5u32).to_le_bytes().to_vec();
        payload.extend_from_slice(b"hello");
        Some((0, payload))
    })
    .await;

    let context = connected_context(port).await;
    let output = call(
        "get_window_content",
        &context,
        json!({"command": "List", "requested": 65535}),
    )
    .await
    .expect("a 65535-byte window read of a plain window must succeed");
    let value = json_output(output);
    assert_eq!(value["bytes_read"], json!(5));
    assert_eq!(value["truncated"], json!(false));

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn get_window_content_reports_not_connected_without_a_session() {
    let result = call(
        "get_window_content",
        &context_without_client(),
        json!({"command": "List"}),
    )
    .await;
    match result {
        Err(error) => {
            assert!(matches!(error, Error::NotConnected), "{error:?}");
            assert_eq!(error.category(), "RuntimeError");
        }
        Ok(_) => panic!("must fail without a connection"),
    }
}
#[tokio::test]
async fn get_window_content_rejects_offsets_above_u32_max() {
    let (listener, port) = bind_tcp().await;
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&requests);
    let server = run_server(listener, move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        None
    })
    .await;

    let context = connected_context(port).await;
    let result = call(
        "get_window_content",
        &context,
        json!({"command": "List", "offset": 4_294_967_296i64}),
    )
    .await;
    match result {
        Err(Error::InvalidArgument(message)) => {
            assert!(
                message.contains("'offset' must be between 0 and 4294967295"),
                "unexpected message: {message}"
            );
        }
        Ok(_) => panic!("out-of-range offset must be rejected"),
        Err(other) => panic!("expected InvalidArgument, got {other:?}"),
    }
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "no RCL request may be sent"
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}
