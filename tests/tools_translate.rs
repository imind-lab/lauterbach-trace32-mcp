// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the `address_translate` tool.
//!
//! A scripted mock RCL server drives the handler in-process. The tests pin
//! the frozen result shape, the three translation codes on the wire, the
//! address/translation validation, and the not-connected and MMU-failure
//! contracts.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use lauterbach_trace32_mcp::config::{Config, Protocol};
use lauterbach_trace32_mcp::error::Error;
use lauterbach_trace32_mcp::model::Address;
use lauterbach_trace32_mcp::rcl::RclClient;
use lauterbach_trace32_mcp::tools::instance::ClientSlot;
use lauterbach_trace32_mcp::tools::{self, ToolContext, ToolOutput};
use lauterbach_trace32_mcp::wire::{Frame, FrameBody, Writer};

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

async fn connected_context(port: u16) -> ToolContext {
    ToolContext {
        client: ClientSlot::with_client(port, Some(connect_client(port).await)),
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

/// The A64 address block the mock returns for "D:0x08004000".
fn translated_block() -> Vec<u8> {
    let mut writer = Writer::new();
    Address {
        access: Some("D".to_owned()),
        machine: None,
        space: None,
        value: 0x0800_4000,
    }
    .encode(0, &mut writer)
    .unwrap();
    writer.into_inner()
}

// ---------------------------------------------------------------------------
// address_translate
// ---------------------------------------------------------------------------

#[tokio::test]
async fn address_translate_returns_translated_address() {
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        assert_eq!((request.command, request.option), (0x74, 0x37));
        assert_eq!(request.body[0], 0x02, "CompactLen(2)");
        assert_eq!(&request.body[4..6], &0u16.to_le_bytes(), "query id");
        assert_eq!(&request.body[8..10], &0x0001u16.to_le_bytes(), "physical");
        Some((0, translated_block()))
    })
    .await;

    let context = connected_context(port).await;
    let output = call(
        "address_translate",
        &context,
        json!({"address": "D:0x08004000", "translation": "physical"}),
    )
    .await
    .unwrap();
    assert_eq!(
        json_output(output),
        json!({
            "input": "D:0x08004000",
            "translation": "physical",
            "output": {
                "address": "D:0x08004000",
                "access_class": "D",
            },
        })
    );

    let mut client = context
        .client
        .lock()
        .await
        .take()
        .expect("client must still be connected");
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn address_translate_omits_an_empty_access_class() {
    // An `AC` tag carrying only the official C-API colon decodes to an empty
    // access class. The display drops it, and the result must omit the
    // access_class key instead of emitting "".
    let mut writer = Writer::new();
    Address {
        access: Some(":".to_owned()),
        machine: None,
        space: None,
        value: 0x0800_4000,
    }
    .encode(0, &mut writer)
    .unwrap();
    let block = writer.into_inner();
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, move |_| Some((0, block.clone()))).await;
    let context = connected_context(port).await;

    let output = call(
        "address_translate",
        &context,
        json!({"address": "0x08004000", "translation": "physical"}),
    )
    .await
    .unwrap();
    assert_eq!(
        json_output(output),
        json!({
            "input": "0x08004000",
            "translation": "physical",
            "output": {"address": "0x08004000"},
        })
    );

    let mut client = context
        .client
        .lock()
        .await
        .take()
        .expect("client must still be connected");
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn address_translate_physical_logical_linear() {
    let calls = Arc::new(AtomicUsize::new(0));
    let (listener, port) = bind_tcp().await;
    let server_calls = Arc::clone(&calls);
    let server = run_server(listener, move |request| {
        let index = server_calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!((request.command, request.option), (0x74, 0x37));
        let expected = [0x0001u16, 0x0002, 0x0003][index];
        assert_eq!(
            &request.body[8..10],
            &expected.to_le_bytes(),
            "translation code for call {index}"
        );
        Some((0, translated_block()))
    })
    .await;

    let context = connected_context(port).await;
    for translation in ["physical", "logical", "linear"] {
        let output = call(
            "address_translate",
            &context,
            json!({"address": "D:0x08004000", "translation": translation}),
        )
        .await
        .unwrap();
        let value = json_output(output);
        assert_eq!(value["input"], json!("D:0x08004000"));
        assert_eq!(value["translation"], json!(translation));
    }

    assert_eq!(calls.load(Ordering::SeqCst), 3);
    let mut client = context
        .client
        .lock()
        .await
        .take()
        .expect("client must still be connected");
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn address_translate_rejects_bad_translation() {
    let (listener, port) = bind_tcp().await;
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&requests);
    let server = run_server(listener, move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        None
    })
    .await;

    let context = connected_context(port).await;
    let error = match call(
        "address_translate",
        &context,
        json!({"address": "D:0x08004000", "translation": "virtual"}),
    )
    .await
    {
        Err(error) => error,
        Ok(_) => panic!("expected an error"),
    };
    assert!(
        matches!(error, Error::InvalidArgument(_)),
        "bad translation must be InvalidArgument, got {error:?}"
    );
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "no RCL request may be sent"
    );

    let mut client = context
        .client
        .lock()
        .await
        .take()
        .expect("client must still be connected");
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn address_translate_rejects_bad_address() {
    let (listener, port) = bind_tcp().await;
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&requests);
    let server = run_server(listener, move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        None
    })
    .await;

    let context = connected_context(port).await;
    let error = match call(
        "address_translate",
        &context,
        json!({"address": "notanaddr", "translation": "physical"}),
    )
    .await
    {
        Err(error) => error,
        Ok(_) => panic!("expected an error"),
    };
    match error {
        Error::InvalidArgument(message) => {
            assert!(
                message.contains("cannot parse address 'notanaddr'"),
                "unexpected message: {message}"
            );
        }
        other => panic!("expected InvalidArgument, got {other:?}"),
    }
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "no RCL request may be sent"
    );

    let mut client = context
        .client
        .lock()
        .await
        .take()
        .expect("client must still be connected");
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn address_translate_not_connected() {
    let context = context_without_client();
    let error = match call(
        "address_translate",
        &context,
        json!({"address": "D:0x08004000", "translation": "physical"}),
    )
    .await
    {
        Err(error) => error,
        Ok(_) => panic!("expected an error"),
    };
    assert!(matches!(error, Error::NotConnected), "{error:?}");
}

#[tokio::test]
async fn address_translate_failure_is_api_error() {
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |_| Some((0x5a, vec![]))).await;

    let context = connected_context(port).await;
    let error = match call(
        "address_translate",
        &context,
        json!({"address": "D:0x08004000", "translation": "physical"}),
    )
    .await
    {
        Err(error) => error,
        Ok(_) => panic!("expected an error"),
    };
    assert!(matches!(error, Error::Api { .. }), "{error:?}");
    assert_eq!(error.category(), "ApiError");

    let mut client = context
        .client
        .lock()
        .await
        .take()
        .expect("client must still be connected");
    client.disconnect().await.unwrap();
    server.await.unwrap();
}
