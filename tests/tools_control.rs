// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the control tools `reset_cpu`, `stop_practice_script`
//! and `get_practice_state`.
//!
//! A scripted mock RCL server drives the handlers in-process. The tests pin
//! the frozen result shapes, the zero-length request payloads, the running
//! flag decoding, the short-response error, and the not-connected contract.

use std::sync::Arc;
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

/// Read one frame, returning `None` once the peer closes the connection.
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

/// Raw decoded client request, enough to assert the fixed request layouts.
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

/// Serve requests until the client disconnects, delegating each response.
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
// reset_cpu
// ---------------------------------------------------------------------------

#[tokio::test]
async fn reset_cpu_returns_ok_object() {
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        assert_eq!((request.command, request.option), (0x74, 0x11));
        assert_eq!(request.body, vec![2, 0x74, 0x11, request.id]);
        Some((0, Vec::new()))
    })
    .await;

    let context = connected_context(port).await;
    let output = call("reset_cpu", &context, json!({})).await.unwrap();
    assert_eq!(json_output(output), json!({"ok": true}));

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

// ---------------------------------------------------------------------------
// stop_practice_script
// ---------------------------------------------------------------------------

#[tokio::test]
async fn stop_practice_script_returns_ok_object() {
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        assert_eq!((request.command, request.option), (0x72, 0x00));
        assert_eq!(request.body, vec![2, 0x72, 0x00, request.id]);
        Some((0, Vec::new()))
    })
    .await;

    let context = connected_context(port).await;
    let output = call("stop_practice_script", &context, json!({}))
        .await
        .unwrap();
    assert_eq!(json_output(output), json!({"ok": true}));

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn stop_practice_script_accepts_status_one_as_success() {
    // The official `T32_Stop` returns "0 or 1 for ok"; status 1 must not
    // surface as an API error.
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        assert_eq!((request.command, request.option), (0x72, 0x00));
        Some((1, Vec::new()))
    })
    .await;

    let context = connected_context(port).await;
    let output = call("stop_practice_script", &context, json!({}))
        .await
        .expect("status 1 must be treated as success");
    assert_eq!(json_output(output), json!({"ok": true}));

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

// ---------------------------------------------------------------------------
// get_practice_state
// ---------------------------------------------------------------------------

#[tokio::test]
async fn get_practice_state_reports_running_true() {
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        assert_eq!((request.command, request.option), (0x72, 0x03));
        Some((0, vec![1]))
    })
    .await;

    let context = connected_context(port).await;
    let output = call("get_practice_state", &context, json!({}))
        .await
        .unwrap();
    assert_eq!(json_output(output), json!({"running": true}));

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn get_practice_state_reports_not_running() {
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |request| {
        assert_eq!((request.command, request.option), (0x72, 0x03));
        Some((0, vec![0]))
    })
    .await;

    let context = connected_context(port).await;
    let output = call("get_practice_state", &context, json!({}))
        .await
        .unwrap();
    assert_eq!(json_output(output), json!({"running": false}));

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn get_practice_state_short_response_errors() {
    let (listener, port) = bind_tcp().await;
    let server = run_server(listener, |_| Some((0, Vec::new()))).await;

    let context = connected_context(port).await;
    let result = call("get_practice_state", &context, json!({})).await;
    match result {
        Err(Error::Api { .. }) => {}
        Ok(_) => panic!("empty payload must error"),
        Err(other) => panic!("expected Error::Api, got {other:?}"),
    }

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

// ---------------------------------------------------------------------------
// connection contract
// ---------------------------------------------------------------------------

#[tokio::test]
async fn control_tools_report_not_connected_without_a_session() {
    for name in ["reset_cpu", "stop_practice_script", "get_practice_state"] {
        let result = call(name, &context_without_client(), json!({})).await;
        match result {
            Err(error) => {
                assert!(
                    matches!(error, Error::NotConnected),
                    "{name} returned {error:?}"
                );
                assert_eq!(error.category(), "RuntimeError", "{name}");
                assert_eq!(
                    error.to_string(),
                    "Not connected to a TRACE32 debugger. Call the 'connect' tool first.",
                    "{name}"
                );
            }
            Ok(_) => panic!("{name} must fail without a connection"),
        }
    }
}
