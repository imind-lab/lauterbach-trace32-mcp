// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the `snoop_pc` tool.
//!
//! A scripted mock RCL server drives the handler in-process. The tests pin
//! the documented SNOOPer workflow on the wire (Mode PC, Arm, a sampling
//! window, OFF, then the `SNOOPer.List` window read), the lenient list
//! parsing (header columns, per-record fields plus raw text, empty-capture
//! note), the argument validation, and the not-connected contract.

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

/// `read_tcp_frame` for connection-lifecycle-sensitive scripts: a frame cut
/// short by the peer closing the socket (the teardown this suite performs)
/// is reported as `None` instead of panicking, so mocks can tell "the other
/// side hung up" from "an unexpected request arrived".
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

    // `RclClient::connect` sends T32_Attach(T32_DEV_ICE) right after the
    // handshake; accept it so the scripted traffic and 1-based request ids
    // stay unchanged.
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

/// Hand-written compact request for `0x72/0x04`:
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

fn window_payload(text: &str) -> Vec<u8> {
    let mut payload = (text.len() as u32).to_le_bytes().to_vec();
    payload.extend_from_slice(text.as_bytes());
    payload
}

const HEADER_LINE: &str = "     record*run*address                *cycle  *data            *symbol                         *ti.back";

fn list_window_text(rows: &[&str]) -> String {
    let mut text = String::from("B::SNOOPer.List\r\n");
    text.push_str(HEADER_LINE);
    text.push_str("\r\n-***********\r\n");
    for row in rows {
        text.push_str(row);
        text.push_str("\r\n");
    }
    text
}

// ---------------------------------------------------------------------------
// snoop_pc
// ---------------------------------------------------------------------------

#[tokio::test]
async fn snoop_pc_drives_the_documented_sequence_and_parses_records() {
    // Verbatim rows from the live debugger (Cortex-A53 pair, PC mode): only
    // `record` and `run` are `*`-separated; the rest aligns under the header.
    let rows = [
        "-0000007552* 0*              R:0007799C snoop",
        "-0000007550* 0*              R:0007799C snoop                                                     555.238us",
    ];
    let window = list_window_text(&rows);
    let expected = window.clone();

    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(1, "SNOOPer.Mode PC"));
        stream.write_all(&response_frame(1, 0, &[])).await.unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(2, "SNOOPer.Arm"));
        stream.write_all(&response_frame(2, 0, &[])).await.unwrap();

        // The sampling window happens between Arm and OFF; nothing arrives
        // on the wire during it.
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(3, "SNOOPer.OFF"));
        stream.write_all(&response_frame(3, 0, &[])).await.unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!((body[1], body[2]), (0x74, 0x70), "window request");
        assert_eq!(body[0] as usize, 15 + "SNOOPer.List".len(), "length byte");
        assert_eq!(&body[4..8], &4096u32.to_le_bytes(), "requested default");
        assert_eq!(&body[8..12], &0u32.to_le_bytes(), "offset");
        assert_eq!(&body[12..16], &0x41u32.to_le_bytes(), "ascii");
        assert_eq!(&body[16..29], b"SNOOPer.List\0", "command");
        stream
            .write_all(&response_frame(4, 0, &window_payload(&expected)))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let context = connected_context(port).await;
    let output = call("snoop_pc", &context, json!({"duration": 0.1}))
        .await
        .expect("snoop_pc must succeed");
    let value = json_output(output);
    assert_eq!(value["mode"], json!("PC"));
    assert_eq!(value["duration_ms"], json!(100));
    assert_eq!(
        value["columns"],
        json!([
            "record", "run", "address", "cycle", "data", "symbol", "ti.back"
        ])
    );
    let records = value["records"].as_array().unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(
        records[0]["fields"],
        json!({
            "record": "-0000007552",
            "run": "0",
            "address": "R:0007799C",
            "cycle": "snoop",
            "data": "",
            "symbol": "",
            "ti.back": "",
        })
    );
    assert_eq!(records[0]["raw"], json!(rows[0]));
    assert_eq!(records[1]["fields"]["ti.back"], json!("555.238us"));
    assert_eq!(value["truncated"], json!(false));
    assert!(
        value.get("note").is_none(),
        "a capture with records has no note"
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn snoop_pc_clamps_the_window_read_to_the_safe_cap() {
    // A large `requested` is accepted (range 1..=16000) but the value sent on
    // the wire is clamped to the observed-safe 4096, so a 16000-byte read that
    // crashed T32 can never be issued.
    let rows = ["-0000007552* 0*              R:0007799C snoop"];
    let window = list_window_text(&rows);

    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        for id in 1..=3 {
            let (_, body) = read_tcp_frame(&mut stream).await;
            assert_eq!(body[1], 0x72, "command request");
            stream.write_all(&response_frame(id, 0, &[])).await.unwrap();
        }
        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!((body[1], body[2]), (0x74, 0x70), "window request");
        // The clamped send value, not the requested 16000.
        assert_eq!(
            &body[4..8],
            &4096u32.to_le_bytes(),
            "requested clamped to 4096"
        );
        assert_eq!(&body[8..12], &0u32.to_le_bytes(), "offset");
        stream
            .write_all(&response_frame(4, 0, &window_payload(&window)))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let context = connected_context(port).await;
    let output = call(
        "snoop_pc",
        &context,
        json!({"duration": 0.1, "requested": 16000}),
    )
    .await
    .expect("snoop_pc must accept requested=16000");
    let value = json_output(output);
    // The window only held one record, well under the cap: not truncated.
    assert_eq!(value["truncated"], json!(false));

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn snoop_pc_reports_an_empty_capture_with_a_note() {
    // The live down-state window: header and separator, then empty rows.
    let rows = ["           *", "           *"];
    let window = list_window_text(&rows);
    let expected = window.clone();

    let (listener, port) = bind_tcp().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        for id in 1..=3 {
            let (_, body) = read_tcp_frame(&mut stream).await;
            assert_eq!(body[1], 0x72, "command request");
            stream.write_all(&response_frame(id, 0, &[])).await.unwrap();
        }
        let _ = read_tcp_frame(&mut stream).await;
        stream
            .write_all(&response_frame(4, 0, &window_payload(&expected)))
            .await
            .unwrap();
        stream.shutdown().await.ok();
    });

    let context = connected_context(port).await;
    let output = call("snoop_pc", &context, json!({"duration": 0.1}))
        .await
        .expect("snoop_pc must succeed");
    let value = json_output(output);
    assert_eq!(value["records"], json!([]));
    let note = value["note"].as_str().unwrap();
    assert!(
        note.contains("no SNOOPer records"),
        "the note must say no records were captured: {note}"
    );

    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn snoop_pc_rejects_out_of_range_duration_before_any_request() {
    for bad in [0.05_f64, 60.5, -1.0] {
        let (listener, port) = bind_tcp().await;
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            tcp_handshake(&mut stream).await;
            // The argument error must return before anything reaches the wire.
            stream.shutdown().await.ok();
        });

        let context = connected_context(port).await;
        let error = match call("snoop_pc", &context, json!({"duration": bad})).await {
            Err(error) => error,
            Ok(_) => panic!("out-of-range duration must be rejected"),
        };
        assert!(
            matches!(error, Error::InvalidArgument(_)),
            "expected InvalidArgument for {bad}, got {error:?}"
        );

        let mut client = disconnect(&context).await;
        client.disconnect().await.unwrap();
        server.await.unwrap();
    }
}

#[tokio::test]
async fn snoop_pc_disarms_when_cancelled_during_the_sampling_window() {
    let (listener, port) = bind_tcp().await;
    let (armed_tx, armed_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(1, "SNOOPer.Mode PC"));
        stream.write_all(&response_frame(1, 0, &[])).await.unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(2, "SNOOPer.Arm"));
        stream.write_all(&response_frame(2, 0, &[])).await.unwrap();
        armed_tx.send(()).unwrap();

        // Cancelling `snoop_pc` mid-window must still send SNOOPer.OFF on the
        // same connection once the slot lock is released.
        let (_, body) = tokio::time::timeout(Duration::from_secs(2), read_tcp_frame(&mut stream))
            .await
            .expect("cancel cleanup must send SNOOPer.OFF");
        assert_eq!(body, text_request_body(3, "SNOOPer.OFF"));
        stream.write_all(&response_frame(3, 0, &[])).await.unwrap();
        stream.shutdown().await.ok();
    });

    let context = connected_context(port).await;
    let task_context = ToolContext {
        client: context.client.clone(),
        config: Arc::clone(&context.config),
        pdf_program: None,
    };
    let task = tokio::spawn(async move {
        let _ = tools::snoop::snoop_pc(task_context, json!({"duration": 5.0})).await;
    });
    armed_rx.await.expect("Arm was sent");
    task.abort();
    let _ = task.await;

    server.await.expect("cleanup OFF must be observed");
    let mut client = disconnect(&context).await;
    client.disconnect().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn snoop_pc_cancellation_cleanup_skips_a_replaced_session() {
    // A cancellation cleanup must disarm only the session that armed. When
    // the slot is replaced around the cancellation (a dead-session redial or
    // an explicit reconnect), the detached cleanup task must NOT send
    // `SNOOPer.OFF` to the unrelated new session.
    //
    // Determinism comes from the slot lock plus tokio's FIFO park order
    // (tokio's Mutex/semaphore hands permits out in request order). The
    // handler holds the lock for its whole lifetime; `task.abort()` drops
    // its future, which releases the lock and spawns the Drop cleanup, and
    // that cleanup queues on the lock behind this test's already-parked
    // waiter. So the test re-acquires first, replaces the session, and only
    // then lets the cleanup run: its first observation is the replaced slot.
    // The identity fix sees a different session and sends nothing; the
    // identity-blind cleanup delivers the stray OFF to the replacement,
    // which the mock records and the assertion catches.
    let (armed_listener, armed_port) = bind_tcp().await;
    let (replacement_listener, replacement_port) = bind_tcp().await;

    let (armed_tx, armed_rx) = tokio::sync::oneshot::channel();
    let armed = tokio::spawn(async move {
        let (mut stream, _) = armed_listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(1, "SNOOPer.Mode PC"));
        stream.write_all(&response_frame(1, 0, &[])).await.unwrap();

        let (_, body) = read_tcp_frame(&mut stream).await;
        assert_eq!(body, text_request_body(2, "SNOOPer.Arm"));
        stream.write_all(&response_frame(2, 0, &[])).await.unwrap();
        armed_tx.send(()).unwrap();

        // The handler is cancelled mid-window. The armed session must never
        // see another frame: the test tears the socket down after the
        // cleanup settles, and the read ending on EOF (rather than a stray
        // request) proves nothing else was sent on this connection.
        let _ = try_read_tcp_frame(&mut stream).await;
        stream.shutdown().await.ok();
    });

    let (stray_tx, stray_rx) = tokio::sync::oneshot::channel();
    let replacement = tokio::spawn(async move {
        let (mut stream, _) = replacement_listener.accept().await.unwrap();
        tcp_handshake(&mut stream).await;
        // Record the first request this session ever sees: an identity-blind
        // cleanup's stray `SNOOPer.OFF` lands here (the misapplication), the
        // identity fix leaves the session untouched. Answer it with an error
        // status so a misapplied OFF completes instead of hanging.
        let frame = try_read_tcp_frame(&mut stream).await;
        let stray = match frame {
            Some((0x0010, body)) => {
                let _ = stream.write_all(&response_frame(body[3], 0xFF, &[])).await;
                Some(String::from_utf8_lossy(&body).into_owned())
            }
            Some((_message_type, _body)) => Some(String::new()),
            // The peer hung up: nothing arrived.
            None => None,
        };
        let _ = stray_tx.send(stray);
        stream.shutdown().await.ok();
    });

    let context = connected_context(armed_port).await;
    let task_context = ToolContext {
        client: context.client.clone(),
        config: Arc::clone(&context.config),
        pdf_program: None,
    };
    let task = tokio::spawn(async move {
        let _ = tools::snoop::snoop_pc(task_context, json!({"duration": 5.0})).await;
    });
    armed_rx.await.expect("Arm was sent");

    // Take the slot lock BEFORE cancelling: the test is then the earliest
    // waiter on the lock, so when the abort drops the handler's future (and
    // with it the slot guard and the Drop cleanup task) the cleanup queues
    // behind this test rather than ahead of it.
    let mut lock = context.client.lock().await;
    task.abort();
    let _ = task.await;

    // Replace the session the way a dead-session redial or an explicit
    // reconnect would: take the armed client out and install a brand-new
    // session on another port. The cleanup task cannot run past this point;
    // its first chance observes the replacement.
    let old_client = lock.take().expect("armed client must still be connected");
    let replacement_client = connect_client(replacement_port).await;
    *lock = Some(replacement_client);

    // Release the lock: the parked cleanup now runs against the replaced
    // slot. Then tear both sessions down — dropping the clients closes the
    // sockets, so the replacement mock's pending read ends and it reports
    // what (if anything) it saw.
    drop(lock);
    drop(old_client);
    drop(context.client.lock().await.take());
    let stray: Option<String> = tokio::time::timeout(Duration::from_secs(10), stray_rx)
        .await
        .expect("replacement mock must settle")
        .expect("replacement mock must report");
    assert!(
        stray.is_none(),
        "SNOOPer.OFF must not reach the replacement session, saw {}",
        stray.unwrap_or_default()
    );
    armed.await.expect("armed mock server");
    replacement.await.expect("replacement mock server");
}

#[tokio::test]
async fn snoop_pc_requires_a_connection() {
    let context = ToolContext {
        client: ClientSlot::standalone(20000),
        config: Arc::new(test_config()),
        pdf_program: None,
    };
    let error = match call("snoop_pc", &context, json!({})).await {
        Err(error) => error,
        Ok(_) => panic!("snoop_pc without a connection must fail"),
    };
    assert!(matches!(error, Error::NotConnected));
    let message = crate_not_connected_message(&error);
    assert!(
        message.contains("connect"),
        "suggestion must mention connect"
    );
}

fn crate_not_connected_message(error: &Error) -> String {
    error.to_string()
}
