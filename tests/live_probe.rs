// SPDX-License-Identifier: Apache-2.0

//! OPT-IN live diagnostic probe against a real TRACE32 (RCL=NETTCP).
//!
//! Drains keepalive frames (`status == 0xfe`) exactly like the official
//! client's `LINE_Receive`: after a request, keep reading until a real
//! response (status != 0xfe) arrives or the window expires, logging every
//! frame with timing. Run with `cargo test --test live_probe -- --nocapture`.

use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

const CLIENT_TCP_VERSION: u32 = 0x0100_0000;
const CLIENT_RCL_VERSION: u32 = 0x0100_0000;
const INTF_RCL: u16 = 0x0001;
const CLIENT_INFO_LEN: usize = 32;

fn frame(message_type: u32, data: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(8 + data.len());
    f.extend_from_slice(&(data.len() as u32).to_le_bytes());
    f.extend_from_slice(&message_type.to_le_bytes());
    f.extend_from_slice(data);
    while f.len() % 8 != 0 {
        f.push(0);
    }
    f
}

async fn read_frame(stream: &mut TcpStream, secs: u64) -> Result<(u32, Vec<u8>), String> {
    timeout(Duration::from_secs(secs), async {
        let mut header = [0u8; 8];
        stream
            .read_exact(&mut header)
            .await
            .map_err(|e| e.to_string())?;
        let length = u32::from_le_bytes(header[0..4].try_into().unwrap()) as usize;
        let message_type = u32::from_le_bytes(header[4..8].try_into().unwrap());
        let mut data = vec![0u8; length];
        stream
            .read_exact(&mut data)
            .await
            .map_err(|e| e.to_string())?;
        let padded = (8 + length + 7) & !7;
        let padding = padded - 8 - length;
        if padding > 0 {
            let mut pad = vec![0u8; padding];
            stream
                .read_exact(&mut pad)
                .await
                .map_err(|e| e.to_string())?;
        }
        Ok((message_type, data))
    })
    .await
    .map_err(|_| "TIMEOUT".to_string())?
}

/// Read frames until a non-keepalive response or the total window elapses.
async fn drain(stream: &mut TcpStream, label: &str, window_secs: u64) {
    let start = Instant::now();
    let mut keepalives = 0usize;
    loop {
        let elapsed = start.elapsed().as_secs_f64();
        let (mtype, data) = match read_frame(stream, 2).await {
            Ok(v) => v,
            Err(_) => {
                println!(
                    "<- {label}[{elapsed:6.2}s] no frame for 2s (total keepalives={keepalives}); giving up"
                );
                return;
            }
        };
        // RCL response payload: [status][id][...].
        let is_keepalive = mtype == 0x0011 && data.first() == Some(&0xfe);
        if is_keepalive {
            keepalives += 1;
            print!(
                "\r<- {label}[{elapsed:6.2}s] keepalive#{} type={mtype:#x} body={data:02x?}",
                keepalives,
            );
            std::io::Write::flush(&mut std::io::stdout()).ok();
            if elapsed >= window_secs as f64 {
                println!("\n<- {label}: window ({window_secs}s) elapsed, still keepalive-only");
                return;
            }
            continue;
        }
        println!(
            "<- {label}[{elapsed:6.2}s] type={mtype:#x} body={data:02x?} (final, keepalives seen: {keepalives})"
        );
        return;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a live TRACE32 session; run explicitly with --ignored"]
async fn live_keepalive_drain_probe() {
    if std::env::var("T32_INTEGRATION").as_deref() != Ok("1") {
        eprintln!("skipped: set T32_INTEGRATION=1 and pass --ignored to run");
        return;
    }
    let host = std::env::var("T32_HOST").unwrap_or_else(|_| "localhost".to_owned());
    let port: u16 = std::env::var("T32_PORT")
        .unwrap_or_else(|_| "20000".to_owned())
        .parse()
        .unwrap();

    let mut stream = TcpStream::connect((host.as_str(), port))
        .await
        .expect("connect");
    println!("connected");

    let mut body = Vec::with_capacity(CLIENT_INFO_LEN);
    body.extend_from_slice(&CLIENT_TCP_VERSION.to_le_bytes());
    body.extend_from_slice(&INTF_RCL.to_le_bytes());
    body.extend_from_slice(&0u16.to_le_bytes());
    body.extend_from_slice(&CLIENT_RCL_VERSION.to_le_bytes());
    body.resize(CLIENT_INFO_LEN, 0);
    stream.write_all(&frame(0x0001, &body)).await.unwrap();
    let (mtype, data) = read_frame(&mut stream, 5).await.expect("server-info");
    println!("<- server-info type={mtype:#x} len={}", data.len());

    // 1) Ping: no keepalives expected.
    let ping = vec![0x02u8, 0x73, 0x00, 0x01];
    stream.write_all(&frame(0x0010, &ping)).await.unwrap();
    println!("-> ping {ping:02x?}");
    drain(&mut stream, "ping", 5).await;

    // 2) ExecuteCommand "PRINT" on a FRESH session (before any get_state).
    //    CompactLen? No: base compact [strlen+3][72][02][id][text\0] per spec.
    let text: Vec<u8> = b"PRINT 1".to_vec();
    let mut cmd = vec![(text.len() + 3) as u8, 0x72, 0x04, 0x02];
    cmd.extend_from_slice(&text);
    cmd.push(0);
    let w = frame(0x0010, &cmd);
    stream.write_all(&w).await.unwrap();
    println!("-> execute {cmd:02x?}");
    drain(&mut stream, "execute", 15).await;

    // 3) GetState after the execute: drains keepalives for the window.
    let state = vec![0x02u8, 0x74, 0x10, 0x03];
    stream.write_all(&frame(0x0010, &state)).await.unwrap();
    println!("-> get_state {state:02x?}");
    drain(&mut stream, "get_state", 30).await;

    println!("dropping connection cleanly");
}

/// Step-by-step target bring-up probe: runs the yunduh_asic board script's
/// commands ONE AT A TIME through the project's own `RclClient`, printing
/// each command's result and draining the TRACE32 message area, to pinpoint
/// exactly which step fails when `DO <board>.cmm` does not bring the target
/// up. 0x74-family device commands (get_state/read_memory) are only issued
/// after `SYStem.Up` reports success, because they wedge a down-target RCL
/// session.
///
/// Requires `T32_INTEGRATION=1` and a live TRACE32 with `RCL=NETTCP`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a live TRACE32 session; run with T32_INTEGRATION=1 --ignored"]
async fn live_bringup_probe() {
    use lauterbach_trace32_mcp::config::Protocol;
    use lauterbach_trace32_mcp::model::Address;
    use lauterbach_trace32_mcp::rcl::RclClient;

    if std::env::var("T32_INTEGRATION").as_deref() != Ok("1") {
        eprintln!("skipped: set T32_INTEGRATION=1 and pass --ignored to run");
        return;
    }
    let host = std::env::var("T32_HOST").unwrap_or_else(|_| "localhost".to_owned());
    let port: u16 = std::env::var("T32_PORT")
        .unwrap_or_else(|_| "20000".to_owned())
        .parse()
        .unwrap();

    let mut client = RclClient::connect(&host, port, Protocol::Tcp, Duration::from_secs(30))
        .await
        .expect("connect");
    client.ping().await.expect("ping");
    println!("connected + ping OK");

    async fn step(client: &mut RclClient, no: usize, cmd: &str, secs: u64) -> bool {
        println!("[{no:2}] {cmd}");
        match client
            .execute_with_timeout(cmd, Some(Duration::from_secs(secs)))
            .await
        {
            Ok(text) => println!("      -> Ok {text:?}"),
            Err(error) => println!("      -> Err {error}"),
        }
        // Drain the message area so script/command errors become visible.
        for _ in 0..5 {
            match client.last_message().await {
                Ok(line) if !line.is_empty() => println!("      msg: {line}"),
                _ => break,
            }
        }
        true
    }

    // The board sequence from D:\yundu_fw_load.cmm, one command at a time.
    step(&mut client, 1, "SYStem.CPU CortexA53", 10).await;
    step(&mut client, 2, "SYStem.JtagClock 5MHz", 10).await;
    step(&mut client, 3, "SYStem.Option EnReset Off", 10).await;
    step(&mut client, 4, "SYStem.Option WaitReset On", 10).await;
    step(&mut client, 5, "SYStem.Config.CoreNumber 2.", 10).await;
    step(&mut client, 6, "Core.Assign 1. 2.", 10).await;
    step(
        &mut client,
        7,
        "SYStem.CONFIG.COREDEBUG.Base DAP:0x80410000 DAP:0x80510000",
        10,
    )
    .await;
    step(
        &mut client,
        8,
        "SYStem.CONFIG.CTI.Base DAP:0x80420000 DAP:0x80520000",
        10,
    )
    .await;
    step(&mut client, 9, "SYStem.Config DEBUGACCESSPORT 0.", 10).await;
    step(&mut client, 10, "SYStem.Config APBACCESSPORT 0.", 10).await;
    step(&mut client, 11, "SYStem.Config AXIACCESSPORT 1.", 10).await;

    println!("[12] CPU() before SYStem.Up");
    match client.evaluate("CPU()").await {
        Ok(value) => println!("      -> {value:?}"),
        Err(error) => println!("      -> Err {error}"),
    }

    println!("[13] SYStem.Up (the critical step, up to 120s)");
    let up = client
        .execute_with_timeout("SYStem.Up", Some(Duration::from_secs(120)))
        .await;
    match &up {
        Ok(text) => println!("      -> Ok {text:?}"),
        Err(error) => println!("      -> Err {error}"),
    }
    for _ in 0..8 {
        match client.last_message().await {
            Ok(line) if !line.is_empty() => println!("      msg: {line}"),
            _ => break,
        }
    }

    println!("[14] CPU() after SYStem.Up");
    match client.evaluate("CPU()").await {
        Ok(value) => println!("      -> {value:?}"),
        Err(error) => println!("      -> Err {error}"),
    }

    if up.is_err() {
        println!("SYStem.Up failed; skipping device commands (they wedge a down target)");
        return;
    }

    // Target is up: now the 0x74-family commands are safe. Probe each kind
    // that the full harness exercises.
    println!("[15] get_state");
    match client.target_state().await {
        Ok(state) => println!("      -> {state:?}"),
        Err(error) => println!("      -> Err {error}"),
    }
    println!("[16] read_memory D:0x0 (16 bytes)");
    match Address::parse("D:0x0") {
        Ok(address) => match client.read_memory(&address, 16).await {
            Ok(bytes) => println!("      -> {} bytes: {bytes:02x?}", bytes.len()),
            Err(error) => println!("      -> Err {error}"),
        },
        Err(error) => println!("      -> address parse Err {error}"),
    }
    println!("[17] read_register PC");
    match client.read_register("PC").await {
        Ok(value) => println!("      -> {value:?}"),
        Err(error) => println!("      -> Err {error}"),
    }

    // Load the ELF the same way the board script does.
    println!("[18] Data.LOAD.Elf D:\\yunduh_asic.elf (up to 300s)");
    match client
        .execute_with_timeout(
            "Data.LOAD.Elf \"D:\\yunduh_asic.elf\"",
            Some(Duration::from_secs(300)),
        )
        .await
    {
        Ok(text) => println!("      -> Ok {text:?}"),
        Err(error) => println!("      -> Err {error}"),
    }
    for _ in 0..8 {
        match client.last_message().await {
            Ok(line) if !line.is_empty() => println!("      msg: {line}"),
            _ => break,
        }
    }

    // Typed message drain: what type does the "Warning: file not found" line
    // from the ELF load carry? (2/16 = error-typed; would make warnings
    // indistinguishable from script aborts by type alone).
    println!("[18b] typed message drain after ELF load");
    let mut seen: Vec<(u16, String)> = Vec::new();
    for _ in 0..100 {
        let Ok(message) = client.message().await else {
            break;
        };
        if message.text.is_empty() {
            continue;
        }
        if !seen
            .iter()
            .any(|(kind, text)| *kind == message.kind && *text == message.text)
        {
            seen.push((message.kind, message.text.clone()));
            println!("      type={}: {}", message.kind, message.text);
        }
    }

    println!("[19] read_memory D:0x0 again after ELF load");
    if let Ok(address) = Address::parse("D:0x0") {
        match client.read_memory(&address, 16).await {
            Ok(bytes) => println!("      -> {} bytes: {bytes:02x?}", bytes.len()),
            Err(error) => println!("      -> Err {error}"),
        }
    }

    // Multi-address read check: if the next read hangs, the session wedges
    // and the last printed line identifies the culprit address.
    println!("[19b] read_memory D:0x40000000 (OCM bss, ph1)");
    if let Ok(address) = Address::parse("D:0x40000000") {
        match client.read_memory(&address, 16).await {
            Ok(bytes) => println!("      -> {} bytes: {bytes:02x?}", bytes.len()),
            Err(error) => println!("      -> Err {error}"),
        }
    }
    println!("[19c] read_register PC");
    match client.read_register("PC").await {
        Ok(value) => println!("      -> {value:?}"),
        Err(error) => println!("      -> Err {error}"),
    }

    // Reproduce the harness wedge sequence: Go, wait, Break, then read.
    println!("[19d] Go");
    match client
        .execute_with_timeout("Go", Some(Duration::from_secs(10)))
        .await
    {
        Ok(text) => println!("      -> Ok {text:?}"),
        Err(error) => println!("      -> Err {error}"),
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    println!("[19e] Break");
    match client
        .execute_with_timeout("Break", Some(Duration::from_secs(10)))
        .await
    {
        Ok(text) => println!("      -> Ok {text:?}"),
        Err(error) => println!("      -> Err {error}"),
    }
    println!("[19f] REGISTER(PC) after break");
    match client.evaluate("REGISTER(PC)").await {
        Ok(value) => println!("      -> {value:?}"),
        Err(error) => println!("      -> Err {error}"),
    }
    println!("[19g] read_memory D:0x0 after break (the harness wedge point)");
    if let Ok(address) = Address::parse("D:0x0") {
        match client.read_memory(&address, 16).await {
            Ok(bytes) => println!("      -> {} bytes: {bytes:02x?}", bytes.len()),
            Err(error) => println!("      -> Err {error}"),
        }
    }

    // Tool-behavior check: does a failing DO script surface as an error to
    // `run_practice_script`? (T32 answer: script aborts; what does the RCL
    // exchange return?)
    let bad = std::env::temp_dir().join("t32-mcp-bad.cmm");
    std::fs::write(&bad, "FOOBAR.BOARD.SYNTAX.ERROR\n").expect("write bad cmm");
    let do_cmd = format!("DO {}", bad.display());
    println!("[20] {do_cmd} (expecting a script error)");
    match client
        .execute_practice_with_timeout(&do_cmd, Some(Duration::from_secs(30)))
        .await
    {
        Ok(text) => println!("      -> Ok {text:?} (script error NOT surfaced!)"),
        Err(error) => println!("      -> Err {error}"),
    }
    for _ in 0..8 {
        match client.last_message().await {
            Ok(line) if !line.is_empty() => println!("      msg: {line}"),
            _ => break,
        }
    }

    let _ = client.disconnect().await;
    println!("bring-up probe done");
}

/// Debug-port recovery probe: after a `SYStem.Up` "debug port fail", try the
/// standard recovery ladder (SYStem.Down between attempts, lower JTAG
/// clocks, JTAG chain detection, attach instead of up) and print exactly
/// what each attempt reports. No 0x74-family commands, so a failing target
/// cannot wedge the RCL session.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a live TRACE32 session; run with T32_INTEGRATION=1 --ignored"]
async fn live_debugport_probe() {
    use lauterbach_trace32_mcp::config::Protocol;
    use lauterbach_trace32_mcp::rcl::RclClient;

    if std::env::var("T32_INTEGRATION").as_deref() != Ok("1") {
        eprintln!("skipped: set T32_INTEGRATION=1 and pass --ignored to run");
        return;
    }
    let host = std::env::var("T32_HOST").unwrap_or_else(|_| "localhost".to_owned());
    let port: u16 = std::env::var("T32_PORT")
        .unwrap_or_else(|_| "20000".to_owned())
        .parse()
        .unwrap();

    let mut client = RclClient::connect(&host, port, Protocol::Tcp, Duration::from_secs(30))
        .await
        .expect("connect");
    client.ping().await.expect("ping");
    println!("connected + ping OK");

    async fn attempt(client: &mut RclClient, label: &str, cmd: &str, secs: u64) {
        println!("{label}: {cmd}");
        match client
            .execute_with_timeout(cmd, Some(Duration::from_secs(secs)))
            .await
        {
            Ok(text) => println!("      -> Ok {text:?}"),
            Err(error) => println!("      -> Err {error}"),
        }
        for _ in 0..4 {
            match client.last_message().await {
                Ok(line) if !line.is_empty() => println!("      msg: {line}"),
                _ => break,
            }
        }
    }

    attempt(&mut client, "[1]", "SYStem.CPU CortexA53", 10).await;
    attempt(&mut client, "[2]", "SYStem.Config.CoreNumber 2.", 10).await;
    attempt(
        &mut client,
        "[3]",
        "SYStem.CONFIG.COREDEBUG.Base DAP:0x80410000 DAP:0x80510000",
        10,
    )
    .await;
    attempt(
        &mut client,
        "[4]",
        "SYStem.CONFIG.CTI.Base DAP:0x80420000 DAP:0x80520000",
        10,
    )
    .await;
    attempt(&mut client, "[5]", "SYStem.Config AXIACCESSPORT 1.", 10).await;

    // Retry ladder: SYStem.Down between attempts, dropping the JTAG clock.
    for clock in ["5MHz", "1MHz", "100kHz"] {
        attempt(&mut client, "down", "SYStem.Down", 10).await;
        attempt(
            &mut client,
            "clk ",
            &format!("SYStem.JtagClock {clock}"),
            10,
        )
        .await;
        attempt(&mut client, "up  ", "SYStem.Up", 60).await;
    }

    // JTAG chain detection (if this T32 version supports it).
    attempt(&mut client, "det ", "SYStem.Detect", 30).await;
    attempt(&mut client, "down", "SYStem.Down", 10).await;

    // Attach (no reset) as the last resort.
    attempt(&mut client, "clk ", "SYStem.JtagClock 1MHz", 10).await;
    attempt(&mut client, "atch", "SYStem.Mode Attach", 60).await;

    println!("[end] CPU()");
    match client.evaluate("CPU()").await {
        Ok(value) => println!("      -> {value:?}"),
        Err(error) => println!("      -> Err {error}"),
    }

    let _ = client.disconnect().await;
    println!("debug-port probe done");
}

/// One-shot watchdog: configure the board and try a single `SYStem.Up`.
/// Prints exactly one line — `UP-CHECK: OK` or `UP-CHECK: FAIL <error>` —
/// so a shell loop can wait for the target board to come back. Uses only
/// 0x72-family commands, so it cannot wedge the RCL session while the
/// board is absent.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a live TRACE32 session; run with T32_INTEGRATION=1 --ignored"]
async fn live_up_check() {
    use lauterbach_trace32_mcp::config::Protocol;
    use lauterbach_trace32_mcp::rcl::RclClient;

    if std::env::var("T32_INTEGRATION").as_deref() != Ok("1") {
        eprintln!("skipped: set T32_INTEGRATION=1 and pass --ignored to run");
        return;
    }
    let host = std::env::var("T32_HOST").unwrap_or_else(|_| "localhost".to_owned());
    let port: u16 = std::env::var("T32_PORT")
        .unwrap_or_else(|_| "20000".to_owned())
        .parse()
        .unwrap();

    let mut client =
        match RclClient::connect(&host, port, Protocol::Tcp, Duration::from_secs(15)).await {
            Ok(client) => client,
            Err(error) => {
                println!("UP-CHECK: FAIL connect: {error}");
                return;
            }
        };
    if let Err(error) = client.ping().await {
        println!("UP-CHECK: FAIL ping: {error}");
        return;
    }

    let _ = client.execute("SYStem.Down").await;
    for cmd in [
        "SYStem.CPU CortexA53",
        "SYStem.JtagClock 5MHz",
        "SYStem.Option EnReset Off",
        "SYStem.Option WaitReset On",
        "SYStem.Config.CoreNumber 2.",
        "Core.Assign 1. 2.",
        "SYStem.CONFIG.COREDEBUG.Base DAP:0x80410000 DAP:0x80510000",
        "SYStem.CONFIG.CTI.Base DAP:0x80420000 DAP:0x80520000",
        "SYStem.Config DEBUGACCESSPORT 0.",
        "SYStem.Config APBACCESSPORT 0.",
        "SYStem.Config AXIACCESSPORT 1.",
    ] {
        if let Err(error) = client.execute(cmd).await {
            println!("UP-CHECK: FAIL config '{cmd}': {error}");
            return;
        }
    }
    match client
        .execute_with_timeout("SYStem.Up", Some(Duration::from_secs(45)))
        .await
    {
        Ok(_) => println!("UP-CHECK: OK"),
        Err(error) => println!("UP-CHECK: FAIL up: {error}"),
    }
    let _ = client.execute("SYStem.Down").await;
    let _ = client.disconnect().await;
}

/// Does a failing PRACTICE script surface as an error from `DO`?
/// Runs three controlled cases and prints each RCL outcome:
/// 1. one bad command directly (expected: error),
/// 2. `DO` of a script whose first command fails (observed: Ok?),
/// 3. `DO` of a valid script (expected: Ok).
/// Only 0x72-family commands, so it cannot wedge the session.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a live TRACE32 session; run with T32_INTEGRATION=1 --ignored"]
async fn live_do_error_check() {
    use lauterbach_trace32_mcp::config::Protocol;
    use lauterbach_trace32_mcp::rcl::RclClient;

    if std::env::var("T32_INTEGRATION").as_deref() != Ok("1") {
        eprintln!("skipped: set T32_INTEGRATION=1 and pass --ignored to run");
        return;
    }
    let host = std::env::var("T32_HOST").unwrap_or_else(|_| "localhost".to_owned());
    let port: u16 = std::env::var("T32_PORT")
        .unwrap_or_else(|_| "20000".to_owned())
        .parse()
        .unwrap();
    let mut client = RclClient::connect(&host, port, Protocol::Tcp, Duration::from_secs(20))
        .await
        .expect("connect");
    client.ping().await.expect("ping");

    async fn drain_msgs(client: &mut RclClient, label: &str) {
        for _ in 0..10 {
            match client.message().await {
                Ok(msg) if !msg.text.is_empty() => {
                    println!("   msg[{label}] type={}: {}", msg.kind, msg.text)
                }
                _ => break,
            }
        }
    }

    println!("[1] direct bad command 'FOOBAR.BOGUS.SYNTAX'");
    match client.execute("FOOBAR.BOGUS.SYNTAX").await {
        Ok(text) => println!("    -> Ok {text:?}"),
        Err(error) => println!("    -> Err {error}"),
    }
    drain_msgs(&mut client, "1").await;

    let bad = std::env::temp_dir().join("t32-mcp-bad.cmm");
    std::fs::write(&bad, "FOOBAR.BOGUS.SYNTAX\n").expect("write bad cmm");
    let do_bad = format!("DO {}", bad.display());
    println!("[2] {do_bad} (script whose first command fails)");
    match client
        .execute_practice_with_timeout(&do_bad, Some(Duration::from_secs(30)))
        .await
    {
        Ok(text) => println!("    -> Ok {text:?}"),
        Err(error) => println!("    -> Err {error}"),
    }
    drain_msgs(&mut client, "2").await;

    let good = std::env::temp_dir().join("t32-mcp-good.cmm");
    std::fs::write(&good, "PRINT \"script-ok\"\n").expect("write good cmm");
    let do_good = format!("DO {}", good.display());
    println!("[3] {do_good} (valid script)");
    match client
        .execute_practice_with_timeout(&do_good, Some(Duration::from_secs(30)))
        .await
    {
        Ok(text) => println!("    -> Ok {text:?}"),
        Err(error) => println!("    -> Err {error}"),
    }
    drain_msgs(&mut client, "3").await;

    // A failing command in the MIDDLE of a script (after one success):
    let mixed = std::env::temp_dir().join("t32-mcp-mixed.cmm");
    std::fs::write(
        &mixed,
        "PRINT \"first-ok\"\nFOOBAR.BOGUS.SYNTAX\nPRINT \"never-reached\"\n",
    )
    .expect("write mixed cmm");
    let do_mixed = format!("DO {}", mixed.display());
    println!("[4] {do_mixed} (fails mid-script)");
    match client
        .execute_practice_with_timeout(&do_mixed, Some(Duration::from_secs(30)))
        .await
    {
        Ok(text) => println!("    -> Ok {text:?}"),
        Err(error) => println!("    -> Err {error}"),
    }
    drain_msgs(&mut client, "4").await;

    let _ = client.disconnect().await;
    println!("do-error check done");
}

/// Determine the `T32_GetMessage` consumption semantics: does repeated
/// reading drain a FIFO (each read consumes one line) or always return the
/// most recent line? Prints a labeled transcript so the tool-level fix for
/// script-error detection can rely on the observed behavior.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a live TRACE32 session; run with T32_INTEGRATION=1 --ignored"]
async fn live_message_semantics() {
    use lauterbach_trace32_mcp::config::Protocol;
    use lauterbach_trace32_mcp::rcl::RclClient;

    if std::env::var("T32_INTEGRATION").as_deref() != Ok("1") {
        eprintln!("skipped: set T32_INTEGRATION=1 and pass --ignored to run");
        return;
    }
    let host = std::env::var("T32_HOST").unwrap_or_else(|_| "localhost".to_owned());
    let port: u16 = std::env::var("T32_PORT")
        .unwrap_or_else(|_| "20000".to_owned())
        .parse()
        .unwrap();
    let mut client = RclClient::connect(&host, port, Protocol::Tcp, Duration::from_secs(20))
        .await
        .expect("connect");
    client.ping().await.expect("ping");

    async fn drain(client: &mut RclClient, label: &str, cap: usize) {
        let mut seen = 0usize;
        for _ in 0..cap {
            match client.message().await {
                Ok(msg) if !msg.text.is_empty() => {
                    println!("   {label}: type={} '{}'", msg.kind, msg.text);
                    seen += 1;
                }
                _ => break,
            }
        }
        println!("   {label}: drained {seen} lines (cap {cap})");
    }

    println!("[1] drain whatever is pending (baseline noise)");
    drain(&mut client, "base", 15).await;

    println!("[2] PRINT sentinel A, then drain");
    client
        .execute("PRINT \"MCP-AAA-111\"")
        .await
        .expect("print A");
    drain(&mut client, "afterA", 15).await;

    println!("[3] PRINT sentinel B, then drain");
    client
        .execute("PRINT \"MCP-BBB-222\"")
        .await
        .expect("print B");
    drain(&mut client, "afterB", 15).await;

    println!("[4] one failing command, then drain 25");
    let _ = client.execute("FOOBAR.BOGUS.SYNTAX").await;
    drain(&mut client, "afterErr", 25).await;

    println!("[5] drain again immediately (does it stay empty?)");
    drain(&mut client, "recheck", 25).await;

    println!("[6] PRINT \"MCP-TEMP-333\", then drain (expect type 64 temporary information)");
    match client.execute("PRINT \"MCP-TEMP-333\"").await {
        Ok(text) => println!("    -> Ok {text:?}"),
        Err(error) => println!("    -> Err {error}"),
    }
    drain(&mut client, "temp", 15).await;

    println!("[7] bare PRINT clears the line, then read three times");
    match client.execute("PRINT").await {
        Ok(text) => println!("    -> Ok {text:?}"),
        Err(error) => println!("    -> Err {error}"),
    }
    for i in 1..=3 {
        match client.message().await {
            Ok(msg) => println!("   clear{i}: type={} text={:?}", msg.kind, msg.text),
            Err(error) => println!("   clear{i}: Err {error}"),
        }
    }

    // A CRLF script whose only command is invalid. The guard removes the
    // unique temp file on every exit path, including an early panic.
    println!("[8] DO a CRLF script containing an illegal command, then drain");
    struct TempScript(std::path::PathBuf);
    impl Drop for TempScript {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let bad_crlf = std::env::temp_dir().join(format!(
        "t32-mcp-probe-c3-{}-{unique}.cmm",
        std::process::id()
    ));
    let _guard = TempScript(bad_crlf.clone());
    std::fs::write(&bad_crlf, "FOOBAR.BOGUS.SYNTAX\r\n").expect("write crlf cmm");
    let do_bad_crlf = format!("DO \"{}\"", bad_crlf.display());
    match client
        .execute_practice_with_timeout(&do_bad_crlf, Some(Duration::from_secs(30)))
        .await
    {
        Ok(text) => println!("    -> Ok {text:?}"),
        Err(error) => println!("    -> Err {error}"),
    }
    drain(&mut client, "afterCrlfErr", 25).await;
    // Live-verified: the aborted DO above leaves its PRACTICE stack frame
    // open, which poisons later commands in the same session. A best-effort
    // top-level ENDDO closes it (diagnostics only; do not assert).
    let _ = client.execute_practice("ENDDO").await;

    println!("[9] read the same line three times in a row (current-line semantics)");
    for i in 1..=3 {
        match client.message().await {
            Ok(msg) => println!("   repeat{i}: type={} text={:?}", msg.kind, msg.text),
            Err(error) => println!("   repeat{i}: Err {error}"),
        }
    }

    let _ = client.disconnect().await;
    println!("message semantics probe done");
}

/// Live verification of the `run_practice_script` abort-detection fix.
///
/// The real TRACE32 answers a `DO` whose script aborts with an RCL success
/// and only writes error-typed lines (type 2) into the message area; the tool
/// must surface them as a `PracticeError`. The message FIFO also carries
/// stale error lines from earlier activity (e.g. failed `SYStem.Up` attempts),
/// which the sentinel logic must ignore.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a live TRACE32 session; run with T32_INTEGRATION=1 --ignored"]
async fn live_script_abort_tool_check() {
    use lauterbach_trace32_mcp::config::Protocol;
    use lauterbach_trace32_mcp::rcl::RclClient;
    use serde_json::json;
    use std::sync::Arc;

    if std::env::var("T32_INTEGRATION").as_deref() != Ok("1") {
        eprintln!("skipped: set T32_INTEGRATION=1 and pass --ignored to run");
        return;
    }
    let host = std::env::var("T32_HOST").unwrap_or_else(|_| "localhost".to_owned());
    let port: u16 = std::env::var("T32_PORT")
        .unwrap_or_else(|_| "20000".to_owned())
        .parse()
        .unwrap();
    let client = RclClient::connect(&host, port, Protocol::Tcp, Duration::from_secs(20))
        .await
        .expect("connect");

    let config = Arc::new(lauterbach_trace32_mcp::config::Config {
        host: host.clone(),
        port,
        protocol: Protocol::Tcp,
        timeout: Duration::from_secs(60),
        execution_policy: lauterbach_trace32_mcp::tools::policy::ExecutionPolicy::Unrestricted,
        t32_dir: "C:\\T32".into(),
        hints: None,
        cache_dir: "~/.cache/lauterbach-trace32-mcp".into(),
        skills: Vec::new(),
        bind: None,
        token: None,
        allow_origins: Vec::new(),
        instances: Vec::new(),
        verbose: 0,
    });
    let context = lauterbach_trace32_mcp::tools::ToolContext {
        client: Arc::new(tokio::sync::Mutex::new(Some(client))),
        config,
        pdf_program: None,
    };

    // A failing script must now surface as a PracticeError...
    let bad = std::env::temp_dir().join("t32-mcp-bad.cmm");
    std::fs::write(&bad, "FOOBAR.BOGUS.SYNTAX\n").expect("write bad cmm");
    match lauterbach_trace32_mcp::tools::practice::run_practice_script(
        context_with(&context),
        json!({"script_path": bad.to_string_lossy(), "timeout": 30}),
    )
    .await
    {
        Ok(_) => println!("ABORT-CHECK: FAIL - a bad script reported success"),
        Err(error) => println!("ABORT-CHECK: bad script -> {error}"),
    }

    // ...while a valid script still reports completion.
    let good = std::env::temp_dir().join("t32-mcp-good.cmm");
    std::fs::write(&good, "PRINT \"script-ok\"\n").expect("write good cmm");
    match lauterbach_trace32_mcp::tools::practice::run_practice_script(
        context_with(&context),
        json!({"script_path": good.to_string_lossy(), "timeout": 30}),
    )
    .await
    {
        Ok(output) => match output {
            lauterbach_trace32_mcp::tools::ToolOutput::Text(text) => {
                println!("ABORT-CHECK: good script -> {text}")
            }
            lauterbach_trace32_mcp::tools::ToolOutput::Json(value) => {
                println!("ABORT-CHECK: good script (json) -> {value}")
            }
        },
        Err(error) => println!("ABORT-CHECK: FAIL - a good script errored: {error}"),
    }

    let mut client = context.client.lock().await.take().unwrap();
    let _ = client.disconnect().await;
    println!("script abort tool check done");
}

/// Re-clone the shared pieces for a second handler call: the handler takes
/// the context by value.
fn context_with(
    context: &lauterbach_trace32_mcp::tools::ToolContext,
) -> lauterbach_trace32_mcp::tools::ToolContext {
    lauterbach_trace32_mcp::tools::ToolContext {
        client: std::sync::Arc::clone(&context.client),
        config: std::sync::Arc::clone(&context.config),
        pdf_program: None,
    }
}

/// Invoke one registered tool through its handler and render the result for
/// an observational probe (never fails: errors render as `Err`).
async fn probe_tool(
    context: &lauterbach_trace32_mcp::tools::ToolContext,
    name: &str,
    args: serde_json::Value,
) -> String {
    use lauterbach_trace32_mcp::tools::{ToolOutput, registry};

    let definition = registry()
        .iter()
        .find(|definition| definition.name == name)
        .expect("tool must be registered");
    match (definition.handler)(context_with(context), args).await {
        Ok(ToolOutput::Text(text)) => format!("Ok(text) {text:?}"),
        Ok(ToolOutput::Json(value)) => format!("Ok(json) {value}"),
        Err(error) => format!("Err {error}"),
    }
}

/// Deep-drain the message area after a failed `SYStem.Up`/`SYStem.Detect`
/// to collect every distinct diagnostic line T32 prints (types included).
/// Only 0x72/0x76 traffic, so it cannot wedge the session.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a live TRACE32 session; run with T32_INTEGRATION=1 --ignored"]
async fn live_error_drain_check() {
    use lauterbach_trace32_mcp::config::Protocol;
    use lauterbach_trace32_mcp::rcl::RclClient;

    if std::env::var("T32_INTEGRATION").as_deref() != Ok("1") {
        eprintln!("skipped: set T32_INTEGRATION=1 and pass --ignored to run");
        return;
    }
    let host = std::env::var("T32_HOST").unwrap_or_else(|_| "localhost".to_owned());
    let port: u16 = std::env::var("T32_PORT")
        .unwrap_or_else(|_| "20000".to_owned())
        .parse()
        .unwrap();
    let mut client = RclClient::connect(&host, port, Protocol::Tcp, Duration::from_secs(20))
        .await
        .expect("connect");
    client.ping().await.expect("ping");

    for command in ["SYStem.Detect", "SYStem.Up"] {
        println!("--- {command} ---");
        match client
            .execute_with_timeout(command, Some(Duration::from_secs(30)))
            .await
        {
            Ok(text) => println!("  -> Ok {text:?}"),
            Err(error) => println!("  -> Err {error}"),
        }
    }

    println!("--- message drain (distinct lines, in order) ---");
    let mut seen: Vec<(u16, String)> = Vec::new();
    for _ in 0..200 {
        let Ok(message) = client.message().await else {
            break;
        };
        if message.text.is_empty() {
            continue;
        }
        if !seen
            .iter()
            .any(|(kind, text)| *kind == message.kind && *text == message.text)
        {
            seen.push((message.kind, message.text.clone()));
            println!("  type={}: {}", message.kind, message.text);
        }
    }
    println!("--- drained {} distinct lines ---", seen.len());

    let _ = client.disconnect().await;
    println!("error drain check done");
}

/// PRACTICE macro semantics probe: whether `GLOBAL &name` + `&name=value`
/// sent as single-line commands define a readable macro, whether a DO script
/// can, and whether `PMACRO.RESet` recovers a polluted PRACTICE stack
/// (leftover frames from aborted scripts). Drives the project's own
/// `RclClient`, whose `message()` pops the message FIFO.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a live TRACE32 session; run with T32_INTEGRATION=1 --ignored"]
async fn live_macro_probe() {
    use lauterbach_trace32_mcp::config::Protocol;
    use lauterbach_trace32_mcp::rcl::RclClient;

    if std::env::var("T32_INTEGRATION").as_deref() != Ok("1") {
        eprintln!("skipped: set T32_INTEGRATION=1 and pass --ignored to run");
        return;
    }
    let host = std::env::var("T32_HOST").unwrap_or_else(|_| "localhost".to_owned());
    let port: u16 = std::env::var("T32_PORT")
        .unwrap_or_else(|_| "20000".to_owned())
        .parse()
        .unwrap();

    let mut client = RclClient::connect(&host, port, Protocol::Tcp, Duration::from_secs(30))
        .await
        .expect("connect");
    client.ping().await.expect("ping");
    println!("connected + ping OK");

    async fn drain(client: &mut RclClient, label: &str) {
        for _ in 0..10 {
            match client.message().await {
                Ok(m) if !m.text.is_empty() => {
                    println!("      [{label}] type={} {:?}", m.kind, m.text)
                }
                _ => break,
            }
        }
    }

    async fn sd(client: &mut RclClient, label: &str) {
        match client.evaluate("PRACTICE.SD()").await {
            Ok(value) => println!("  SD ({label}) = {value:?}"),
            Err(error) => println!("  SD ({label}) Err {error}"),
        }
    }

    sd(&mut client, "initial").await;
    drain(&mut client, "initial").await;

    // 1. Can the stack be reset if a previous script left frames open?
    println!("[1] PMACRO.RESet (recovery attempt)");
    match client
        .execute_with_timeout("PMACRO.RESet", Some(Duration::from_secs(10)))
        .await
    {
        Ok(text) => println!("      -> Ok {text:?}"),
        Err(error) => println!("      -> Err {error}"),
    }
    drain(&mut client, "reset").await;
    sd(&mut client, "after reset").await;

    // 2. Sanity: our popping message read sees a PRINT line once.
    println!("[2] PRINT \"M1\" (message-pop sanity)");
    let _ = client
        .execute_with_timeout("PRINT \"M1\"", Some(Duration::from_secs(10)))
        .await;
    drain(&mut client, "M1").await;

    // 3. Single-line macro definition, exactly what set_practice_macro does.
    println!("[3] GLOBAL &gx (single-line declaration)");
    let _ = client
        .execute_with_timeout("GLOBAL &gx", Some(Duration::from_secs(10)))
        .await;
    drain(&mut client, "decl").await;
    println!("[4] &gx=4711 (single-line assignment)");
    let _ = client
        .execute_with_timeout("&gx=4711", Some(Duration::from_secs(10)))
        .await;
    drain(&mut client, "assign").await;

    // 4. The read path get_practice_macro relies on.
    println!("[5] PRINT &gx (the read path)");
    let _ = client
        .execute_with_timeout("PRINT &gx", Some(Duration::from_secs(10)))
        .await;
    drain(&mut client, "read").await;

    // 5. Message-pop still healthy afterwards?
    println!("[6] PRINT \"M2\" (post-macro sanity)");
    let _ = client
        .execute_with_timeout("PRINT \"M2\"", Some(Duration::from_secs(10)))
        .await;
    drain(&mut client, "M2").await;

    // 6. Script-based definition: CRLF temp script via DO.
    let script_path = std::env::temp_dir().join("macro-rs.cmm");
    let body = "PRINT \"S1\"\r\nGLOBAL &gy\r\n&gy=42\r\nPRINT \"S2\"\r\nENDDO\r\n";
    std::fs::write(&script_path, body).expect("write script");
    println!("[7] DO {} (script definition)", script_path.display());
    match client
        .execute_with_timeout(
            &format!("DO {}", script_path.display()),
            Some(Duration::from_secs(30)),
        )
        .await
    {
        Ok(text) => println!("      -> Ok {text:?}"),
        Err(error) => println!("      -> Err {error}"),
    }
    drain(&mut client, "script").await;
    sd(&mut client, "after script").await;

    // 7. Is the script-defined macro visible to single-line commands?
    println!("[8] PRINT &gy (cross-context read)");
    let _ = client
        .execute_with_timeout("PRINT &gy", Some(Duration::from_secs(10)))
        .await;
    drain(&mut client, "cross").await;

    // 8. Quoted substitution — the documented canonical form
    //    (`PRINT "text &macro text"`, practice_ref.pdf PRINT examples).
    println!("[9] PRINT \"&gy\" (quoted substitution, script-defined)");
    let _ = client
        .execute_with_timeout("PRINT \"&gy\"", Some(Duration::from_secs(10)))
        .await;
    drain(&mut client, "quoted-gy").await;
    println!("[10] PRINT \"&gx\" (quoted substitution, cmd-line-defined)");
    let _ = client
        .execute_with_timeout("PRINT \"&gx\"", Some(Duration::from_secs(10)))
        .await;
    drain(&mut client, "quoted-gx").await;

    // 9. Can a leftover open script frame be closed from the command line?
    println!("[11] ENDDO (close leftover frame attempt)");
    match client
        .execute_with_timeout("ENDDO", Some(Duration::from_secs(10)))
        .await
    {
        Ok(text) => println!("      -> Ok {text:?}"),
        Err(error) => println!("      -> Err {error}"),
    }
    drain(&mut client, "enddo").await;
    sd(&mut client, "after ENDDO").await;

    // 10. If the frame closed, do macros work now?
    println!("[12] PRINT \"&gy\" (quoted substitution, retried)");
    let _ = client
        .execute_with_timeout("PRINT \"&gy\"", Some(Duration::from_secs(10)))
        .await;
    drain(&mut client, "quoted-gy-2").await;
    println!("[13] PRINT &gy (unquoted, retried)");
    let _ = client
        .execute_with_timeout("PRINT &gy", Some(Duration::from_secs(10)))
        .await;
    drain(&mut client, "cross-2").await;

    // 11. Fully clean stack (SD == 0): define a macro fresh and read it in
    //     both forms immediately — the decisive substitution test.
    println!("[14] GLOBAL &gz + &gz=4711 on clean stack");
    let _ = client
        .execute_with_timeout("GLOBAL &gz", Some(Duration::from_secs(10)))
        .await;
    let _ = client
        .execute_with_timeout("&gz=4711", Some(Duration::from_secs(10)))
        .await;
    println!("[15] PRINT \"val=&gz\" (quoted, clean stack)");
    let _ = client
        .execute_with_timeout("PRINT \"val=&gz\"", Some(Duration::from_secs(10)))
        .await;
    drain(&mut client, "quoted-gz").await;
    println!("[16] PRINT &gz (unquoted, clean stack)");
    let _ = client
        .execute_with_timeout("PRINT &gz", Some(Duration::from_secs(10)))
        .await;
    drain(&mut client, "unquoted-gz").await;
    println!("[17] ECHO \"val=&gz\" (echo quoted, clean stack)");
    let _ = client
        .execute_with_timeout("ECHO \"val=&gz\"", Some(Duration::from_secs(10)))
        .await;
    drain(&mut client, "echo-gz").await;
    // 12. Does substitution work INSIDE a DO script on this build?
    let script_path = std::env::temp_dir().join("macro-rs2.cmm");
    let body =
        "GLOBAL &gz2\r\n&gz2=1234\r\nPRINT \"in-script val=&gz2\"\r\nPRINT &gz2\r\nENDDO\r\n";
    std::fs::write(&script_path, body).expect("write script 2");
    println!("[18] DO macro-rs2.cmm (in-script substitution)");
    match client
        .execute_with_timeout(
            &format!("DO {}", script_path.display()),
            Some(Duration::from_secs(30)),
        )
        .await
    {
        Ok(text) => println!("      -> Ok {text:?}"),
        Err(error) => println!("      -> Err {error}"),
    }
    drain(&mut client, "script2").await;
    sd(&mut client, "after script2").await;

    // 13. Did the single-line `GLOBAL &gz` + `&gz=4711` ([14]) actually
    //     define a macro a script can see?
    let script_path = std::env::temp_dir().join("macro-rs3.cmm");
    let body = "PRINT \"sl-defined=&gz\"\r\nGLOBAL &ss\r\n&ss=\"str value\"\r\nPRINT \"ss=&ss\"\r\nENDDO\r\n";
    std::fs::write(&script_path, body).expect("write script 3");
    println!("[19] DO macro-rs3.cmm (single-line-defined visible? string macro)");
    match client
        .execute_with_timeout(
            &format!("DO {}", script_path.display()),
            Some(Duration::from_secs(30)),
        )
        .await
    {
        Ok(text) => println!("      -> Ok {text:?}"),
        Err(error) => println!("      -> Err {error}"),
    }
    drain(&mut client, "script3").await;
    sd(&mut client, "after script3").await;

    // 14. Decisive message-area semantics test: after one PRINT, read the
    //     area 30 times. FIFO-with-window-copies => the line repeats a fixed
    //     number of times then reads turn empty; "current line" => the line
    //     repeats forever (never empty while no new message is produced).
    println!("[20] PRINT \"ZZ\" then 30 reads (semantics discriminator)");
    let _ = client
        .execute_with_timeout("PRINT \"ZZ\"", Some(Duration::from_secs(10)))
        .await;
    for i in 0..30 {
        match client.message().await {
            Ok(m) => println!("      read {i:2}: type={} {:?}", m.kind, m.text),
            Err(e) => {
                println!("      read {i:2}: Err {e}");
                break;
            }
        }
    }

    let _ = client.disconnect().await;
    println!("macro probe done");
}

/// Live check of the fixed `set_practice_macro` / `get_practice_macro`
/// tools against real TRACE32: single-line definitions must reach the macro
/// table, and the generated reader script (quoted `DO`, CRLF, message-line
/// poll) must read the value back.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a live TRACE32 session; run with T32_INTEGRATION=1 --ignored"]
async fn live_macro_tool_check() {
    use lauterbach_trace32_mcp::config::{Config, Protocol};
    use lauterbach_trace32_mcp::rcl::RclClient;
    use lauterbach_trace32_mcp::tools::ToolContext;

    if std::env::var("T32_INTEGRATION").as_deref() != Ok("1") {
        eprintln!("skipped: set T32_INTEGRATION=1 and pass --ignored to run");
        return;
    }
    let host = std::env::var("T32_HOST").unwrap_or_else(|_| "localhost".to_owned());
    let port: u16 = std::env::var("T32_PORT")
        .unwrap_or_else(|_| "20000".to_owned())
        .parse()
        .unwrap();

    let client = RclClient::connect(&host, port, Protocol::Tcp, Duration::from_secs(30))
        .await
        .expect("connect");
    let context = ToolContext {
        client: std::sync::Arc::new(tokio::sync::Mutex::new(Some(client))),
        config: std::sync::Arc::new(Config {
            host: host.clone(),
            port,
            protocol: Protocol::Tcp,
            timeout: Duration::from_secs(60),
            execution_policy: lauterbach_trace32_mcp::tools::policy::ExecutionPolicy::Unrestricted,
            t32_dir: std::path::PathBuf::from("C:\\T32"),
            hints: None,
            cache_dir: std::path::PathBuf::from(".t32-cache"),
            skills: Vec::new(),
            bind: None,
            token: None,
            allow_origins: Vec::new(),
            instances: Vec::new(),
            verbose: 0,
        }),
        pdf_program: None,
    };

    async fn call(context: &ToolContext, name: &str, args: serde_json::Value) -> String {
        use lauterbach_trace32_mcp::tools::{ToolOutput, registry};
        let definition = registry()
            .iter()
            .find(|def| def.name == name)
            .expect("tool registered");
        let fresh = ToolContext {
            client: std::sync::Arc::clone(&context.client),
            config: std::sync::Arc::clone(&context.config),
            pdf_program: None,
        };
        match (definition.handler)(fresh, args).await {
            Ok(ToolOutput::Text(text)) => format!("Ok(text) {text:?}"),
            Ok(ToolOutput::Json(value)) => format!("Ok(json) {value}"),
            Err(error) => format!("Err {error}"),
        }
    }

    println!("[1] set_practice_macro mcp_verify=round trip");
    println!(
        "  -> {}",
        call(
            &context,
            "set_practice_macro",
            serde_json::json!({"name": "mcp_verify", "value": "round trip"})
        )
        .await
    );
    println!("[2] get_practice_macro mcp_verify");
    println!(
        "  -> {}",
        call(
            &context,
            "get_practice_macro",
            serde_json::json!({"name": "mcp_verify"})
        )
        .await
    );
    println!("[3] get_practice_macro mcp_missing (error path)");
    println!(
        "  -> {}",
        call(
            &context,
            "get_practice_macro",
            serde_json::json!({"name": "mcp_missing"})
        )
        .await
    );

    let mut slot = context.client.lock().await;
    if let Some(client) = slot.as_mut() {
        let _ = client.disconnect().await;
    }
    println!("macro tool check done");
}

/// Pin down where the board script really aborts and whether symbol-only
/// ELF loading (`Data.LOAD.Elf /NoCODE`) gives the variable tools a success
/// path: bring the target up, try a plain `Data.LOAD.Elf` (expect the real
/// error), then `/NoCODE`, then exercise read/write variable, symbol query,
/// and a memory write through the actual tools.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a live TRACE32 session; run with T32_INTEGRATION=1 --ignored"]
async fn live_symbol_load_probe() {
    use lauterbach_trace32_mcp::config::{Config, Protocol};
    use lauterbach_trace32_mcp::rcl::RclClient;
    use lauterbach_trace32_mcp::tools::{ToolContext, ToolOutput, registry};
    use serde_json::json;

    if std::env::var("T32_INTEGRATION").as_deref() != Ok("1") {
        eprintln!("skipped: set T32_INTEGRATION=1 and pass --ignored to run");
        return;
    }
    let host = std::env::var("T32_HOST").unwrap_or_else(|_| "localhost".to_owned());
    let port: u16 = std::env::var("T32_PORT")
        .unwrap_or_else(|_| "20000".to_owned())
        .parse()
        .unwrap();

    let client = RclClient::connect(&host, port, Protocol::Tcp, Duration::from_secs(60))
        .await
        .expect("connect");
    let context = ToolContext {
        client: std::sync::Arc::new(tokio::sync::Mutex::new(Some(client))),
        config: std::sync::Arc::new(Config {
            host: host.clone(),
            port,
            protocol: Protocol::Tcp,
            timeout: Duration::from_secs(60),
            execution_policy: lauterbach_trace32_mcp::tools::policy::ExecutionPolicy::Unrestricted,
            t32_dir: std::path::PathBuf::from("C:\\T32"),
            hints: None,
            cache_dir: std::path::PathBuf::from(".t32-cache"),
            skills: Vec::new(),
            bind: None,
            token: None,
            allow_origins: Vec::new(),
            instances: Vec::new(),
            verbose: 0,
        }),
        pdf_program: None,
    };

    async fn call(context: &ToolContext, name: &str, args: serde_json::Value) -> String {
        let definition = registry()
            .iter()
            .find(|def| def.name == name)
            .expect("tool registered");
        let fresh = ToolContext {
            client: std::sync::Arc::clone(&context.client),
            config: std::sync::Arc::clone(&context.config),
            pdf_program: None,
        };
        match (definition.handler)(fresh, args).await {
            Ok(ToolOutput::Text(text)) => format!("Ok(text) {text:?}"),
            Ok(ToolOutput::Json(value)) => format!("Ok(json) {value}"),
            Err(error) => format!("Err {error}"),
        }
    }

    // Board bring-up: the config block of D:\yundu_fw_load.cmm, one command
    // at a time, ending with SYStem.Up.
    for cmd in [
        "SYStem.JtagClock 5MHz",
        "SYStem.CPU CortexA53",
        "SYStem.Option EnReset Off",
        "SYStem.Option WaitReset On",
        "SYStem.Config.CoreNumber 2.",
        "Core.Assign 1. 2.",
        "SYStem.CONFIG.COREDEBUG.Base DAP:0x80410000 DAP:0x80510000",
        "SYStem.CONFIG.CTI.Base DAP:0x80420000 DAP:0x80520000",
        "SYStem.Config DEBUGACCESSPORT 0.",
        "SYStem.Config APBACCESSPORT 0.",
        "SYStem.Config AXIACCESSPORT 1.",
        "SYStem.Down",
    ] {
        println!("[cfg ] {cmd}");
        println!(
            "  -> {}",
            call(&context, "run_command", json!({"command": cmd})).await
        );
    }
    println!("[up  ] SYStem.Up");
    println!(
        "  -> {}",
        call(&context, "run_command", json!({"command": "SYStem.Up"})).await
    );

    // 1. The plain ELF load the board script performs at line 28.
    println!("[elf ] Data.LOAD.Elf D:\\yunduh_asic.elf (plain)");
    println!(
        "  -> {}",
        call(
            &context,
            "run_command",
            json!({"command": "Data.LOAD.Elf D:\\yunduh_asic.elf"})
        )
        .await
    );
    println!(
        "  -> get_message: {}",
        call(&context, "get_message", json!({})).await
    );

    // 2. Symbol-only load.
    println!("[elf ] Data.LOAD.Elf /NoCODE");
    println!(
        "  -> {}",
        call(
            &context,
            "run_command",
            json!({"command": "Data.LOAD.Elf D:\\yunduh_asic.elf /NoCODE"})
        )
        .await
    );
    println!(
        "  -> get_message: {}",
        call(&context, "get_message", json!({})).await
    );

    // 3. Symbol-dependent tools.
    println!("[sym ] query_symbol_by_name main");
    println!(
        "  -> {}",
        call(&context, "query_symbol_by_name", json!({"name": "main"})).await
    );
    println!("[var ] read_variable g_mode");
    println!(
        "  -> {}",
        call(&context, "read_variable", json!({"name": "g_mode"})).await
    );
    println!("[var ] write_variable g_mode 0");
    println!(
        "  -> {}",
        call(
            &context,
            "write_variable",
            json!({"name": "g_mode", "value": 0})
        )
        .await
    );

    // 4. The write family that failed with API error 4 in the harness.
    println!("[mem ] write_memory D:0x41F000 deadbeef");
    println!(
        "  -> {}",
        call(
            &context,
            "write_memory",
            json!({"address": "D:0x41F000", "hex": "deadbeef"})
        )
        .await
    );
    println!("[reg ] write_register X0 42");
    println!(
        "  -> {}",
        call(
            &context,
            "write_register",
            json!({"name": "X0", "value": 42})
        )
        .await
    );
    println!("[st  ] get_state");
    println!("  -> {}", call(&context, "get_state", json!({})).await);

    let mut slot = context.client.lock().await;
    if let Some(client) = slot.as_mut() {
        let _ = client.disconnect().await;
    }
    println!("symbol load probe done");
}

/// Verify that the LF-only board script `D:\yundu_fw_load.cmm` (which never
/// loaded symbols in harness runs) works once CRLF-converted: the DO should
/// reach the threadx awareness abort, but with the ELF loaded (main
/// resolvable, variables readable). Also checks the abort-time ENDDO
/// cleanup and that the write family still works afterwards.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a live TRACE32 session; run with T32_INTEGRATION=1 --ignored"]
async fn live_crlf_board_script_probe() {
    use lauterbach_trace32_mcp::config::{Config, Protocol};
    use lauterbach_trace32_mcp::rcl::RclClient;
    use lauterbach_trace32_mcp::tools::{ToolContext, ToolOutput, registry};
    use serde_json::json;

    if std::env::var("T32_INTEGRATION").as_deref() != Ok("1") {
        eprintln!("skipped: set T32_INTEGRATION=1 and pass --ignored to run");
        return;
    }
    let host = std::env::var("T32_HOST").unwrap_or_else(|_| "localhost".to_owned());
    let port: u16 = std::env::var("T32_PORT")
        .unwrap_or_else(|_| "20000".to_owned())
        .parse()
        .unwrap();

    let client = RclClient::connect(&host, port, Protocol::Tcp, Duration::from_secs(60))
        .await
        .expect("connect");
    let context = ToolContext {
        client: std::sync::Arc::new(tokio::sync::Mutex::new(Some(client))),
        config: std::sync::Arc::new(Config {
            host: host.clone(),
            port,
            protocol: Protocol::Tcp,
            timeout: Duration::from_secs(60),
            execution_policy: lauterbach_trace32_mcp::tools::policy::ExecutionPolicy::Unrestricted,
            t32_dir: std::path::PathBuf::from("C:\\T32"),
            hints: None,
            cache_dir: std::path::PathBuf::from(".t32-cache"),
            skills: Vec::new(),
            bind: None,
            token: None,
            allow_origins: Vec::new(),
            instances: Vec::new(),
            verbose: 0,
        }),
        pdf_program: None,
    };

    async fn call(context: &ToolContext, name: &str, args: serde_json::Value) -> String {
        let definition = registry()
            .iter()
            .find(|def| def.name == name)
            .expect("tool registered");
        let fresh = ToolContext {
            client: std::sync::Arc::clone(&context.client),
            config: std::sync::Arc::clone(&context.config),
            pdf_program: None,
        };
        match (definition.handler)(fresh, args).await {
            Ok(ToolOutput::Text(text)) => format!("Ok(text) {text:?}"),
            Ok(ToolOutput::Json(value)) => format!("Ok(json) {value}"),
            Err(error) => format!("Err {error}"),
        }
    }

    let script = r"C:\Users\daniel\AppData\Local\Temp\yundu_fw_load_crlf.cmm";

    println!("[down] SYStem.Down");
    println!(
        "  -> {}",
        call(&context, "run_command", json!({"command": "SYStem.Down"})).await
    );

    println!("[do  ] run_practice_script {script} (CRLF copy; awareness abort expected)");
    println!(
        "  -> {}",
        call(
            &context,
            "run_practice_script",
            json!({"script_path": script, "timeout": 420})
        )
        .await
    );

    println!("[msg ] get_message");
    println!("  -> {}", call(&context, "get_message", json!({})).await);

    println!("[sym ] query_symbol_by_name main (loaded?)");
    println!(
        "  -> {}",
        call(&context, "query_symbol_by_name", json!({"name": "main"})).await
    );
    println!("[var ] read_variable g_mode");
    println!(
        "  -> {}",
        call(&context, "read_variable", json!({"name": "g_mode"})).await
    );

    println!("[st  ] get_state");
    println!("  -> {}", call(&context, "get_state", json!({})).await);
    println!("[reg ] write_register X0 42 (STD_LOCKED reproduction check)");
    println!(
        "  -> {}",
        call(
            &context,
            "write_register",
            json!({"name": "X0", "value": 42})
        )
        .await
    );

    let mut slot = context.client.lock().await;
    if let Some(client) = slot.as_mut() {
        let _ = client.disconnect().await;
    }
    println!("crlf board script probe done");
}

/// Two questions from harness rounds 6/7: (1) does `Break.Del /ALL` really
/// clear a breakpoint left by a previous session (go kept failing with
/// `bus error at address NX:0x78DD0` after it), and (2) does a second
/// SYStem.Down/Up cycle flip the board state so `Data.LOAD.Elf` succeeds
/// again (it passes in some sessions, bus-errors at NSX:0x0--0xFF in
/// others)?
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a live TRACE32 session; run with T32_INTEGRATION=1 --ignored"]
async fn live_breakpoint_and_reload_probe() {
    use lauterbach_trace32_mcp::config::{Config, Protocol};
    use lauterbach_trace32_mcp::rcl::RclClient;
    use lauterbach_trace32_mcp::tools::{ToolContext, ToolOutput, registry};
    use serde_json::json;

    if std::env::var("T32_INTEGRATION").as_deref() != Ok("1") {
        eprintln!("skipped: set T32_INTEGRATION=1 and pass --ignored to run");
        return;
    }
    let host = std::env::var("T32_HOST").unwrap_or_else(|_| "localhost".to_owned());
    let port: u16 = std::env::var("T32_PORT")
        .unwrap_or_else(|_| "20000".to_owned())
        .parse()
        .unwrap();

    let client = RclClient::connect(&host, port, Protocol::Tcp, Duration::from_secs(60))
        .await
        .expect("connect");
    let context = ToolContext {
        client: std::sync::Arc::new(tokio::sync::Mutex::new(Some(client))),
        config: std::sync::Arc::new(Config {
            host: host.clone(),
            port,
            protocol: Protocol::Tcp,
            timeout: Duration::from_secs(60),
            execution_policy: lauterbach_trace32_mcp::tools::policy::ExecutionPolicy::Unrestricted,
            t32_dir: std::path::PathBuf::from("C:\\T32"),
            hints: None,
            cache_dir: std::path::PathBuf::from(".t32-cache"),
            skills: Vec::new(),
            bind: None,
            token: None,
            allow_origins: Vec::new(),
            instances: Vec::new(),
            verbose: 0,
        }),
        pdf_program: None,
    };

    async fn call(context: &ToolContext, name: &str, args: serde_json::Value) -> String {
        let definition = registry()
            .iter()
            .find(|def| def.name == name)
            .expect("tool registered");
        let fresh = ToolContext {
            client: std::sync::Arc::clone(&context.client),
            config: std::sync::Arc::clone(&context.config),
            pdf_program: None,
        };
        match (definition.handler)(fresh, args).await {
            Ok(ToolOutput::Text(text)) => format!("Ok(text) {text:?}"),
            Ok(ToolOutput::Json(value)) => format!("Ok(json) {value}"),
            Err(error) => format!("Err {error}"),
        }
    }

    // (1) breakpoint cleanup
    println!("[bp  ] list_breakpoints (before)");
    println!(
        "  -> {}",
        call(&context, "list_breakpoints", json!({})).await
    );
    for cmd in ["Break.Del /ALL", "Break.DELETE /ALL", "Break.Del"] {
        println!("[bp  ] run_command {cmd}");
        println!(
            "  -> {}",
            call(&context, "run_command", json!({"command": cmd})).await
        );
        println!(
            "  -> list: {}",
            call(&context, "list_breakpoints", json!({})).await
        );
    }

    // (2) reload after a second Down/Up cycle
    for cycle in 1..=2u32 {
        println!("[try{cycle}] SYStem.Down + config + SYStem.Up");
        for cmd in [
            "SYStem.JtagClock 5MHz",
            "SYStem.CPU CortexA53",
            "SYStem.Option EnReset Off",
            "SYStem.Option WaitReset On",
            "SYStem.Config.CoreNumber 2.",
            "Core.Assign 1. 2.",
            "SYStem.CONFIG.COREDEBUG.Base DAP:0x80410000 DAP:0x80510000",
            "SYStem.CONFIG.CTI.Base DAP:0x80420000 DAP:0x80520000",
            "SYStem.Config DEBUGACCESSPORT 0.",
            "SYStem.Config APBACCESSPORT 0.",
            "SYStem.Config AXIACCESSPORT 1.",
            "SYStem.Down",
            "SYStem.Up",
        ] {
            let _ = call(&context, "run_command", json!({"command": cmd})).await;
        }
        println!(
            "[try{cycle}] Data.LOAD.Elf -> {}",
            call(
                &context,
                "run_command",
                json!({"command": "Data.LOAD.Elf D:\\yunduh_asic.elf"})
            )
            .await
        );
        println!(
            "[try{cycle}] main -> {}",
            call(&context, "query_symbol_by_name", json!({"name": "main"})).await
        );
        if cycle == 2 {
            println!(
                "[try{cycle}] go -> {}",
                call(&context, "go", json!({})).await
            );
            println!(
                "[try{cycle}] break_ -> {}",
                call(&context, "break_", json!({})).await
            );
            println!(
                "[try{cycle}] step -> {}",
                call(&context, "step", json!({})).await
            );
        }
    }

    let mut slot = context.client.lock().await;
    if let Some(client) = slot.as_mut() {
        let _ = client.disconnect().await;
    }
    println!("breakpoint and reload probe done");
}

/// Reproduce the agent-reported `read_register("FP")` failure: the AArch64
/// fallback only triggers on "register not found" errors, but this target
/// reportedly answers with a different variant (something about "FN3",
/// status 92). Capture the exact error text and the raw evaluate results so
/// the trigger can be broadened precisely.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a live TRACE32 session; run with T32_INTEGRATION=1 --ignored"]
async fn live_fp_register_probe() {
    use lauterbach_trace32_mcp::config::{Config, Protocol};
    use lauterbach_trace32_mcp::rcl::RclClient;
    use lauterbach_trace32_mcp::tools::{ToolContext, ToolOutput, registry};
    use serde_json::json;

    if std::env::var("T32_INTEGRATION").as_deref() != Ok("1") {
        eprintln!("skipped: set T32_INTEGRATION=1 and pass --ignored to run");
        return;
    }
    let host = std::env::var("T32_HOST").unwrap_or_else(|_| "localhost".to_owned());
    let port: u16 = std::env::var("T32_PORT")
        .unwrap_or_else(|_| "20000".to_owned())
        .parse()
        .unwrap();

    let client = RclClient::connect(&host, port, Protocol::Tcp, Duration::from_secs(60))
        .await
        .expect("connect");
    let context = ToolContext {
        client: std::sync::Arc::new(tokio::sync::Mutex::new(Some(client))),
        config: std::sync::Arc::new(Config {
            host: host.clone(),
            port,
            protocol: Protocol::Tcp,
            timeout: Duration::from_secs(60),
            execution_policy: lauterbach_trace32_mcp::tools::policy::ExecutionPolicy::Unrestricted,
            t32_dir: std::path::PathBuf::from("C:\\T32"),
            hints: None,
            cache_dir: std::path::PathBuf::from(".t32-cache"),
            skills: Vec::new(),
            bind: None,
            token: None,
            allow_origins: Vec::new(),
            instances: Vec::new(),
            verbose: 0,
        }),
        pdf_program: None,
    };

    async fn call(context: &ToolContext, name: &str, args: serde_json::Value) -> String {
        let definition = registry()
            .iter()
            .find(|def| def.name == name)
            .expect("tool registered");
        let fresh = ToolContext {
            client: std::sync::Arc::clone(&context.client),
            config: std::sync::Arc::clone(&context.config),
            pdf_program: None,
        };
        match (definition.handler)(fresh, args).await {
            Ok(ToolOutput::Text(text)) => format!("Ok(text) {text:?}"),
            Ok(ToolOutput::Json(value)) => format!("Ok(json) {value}"),
            Err(error) => format!("Err {error}"),
        }
    }

    println!("[tool] read_register FP");
    println!(
        "  -> {}",
        call(&context, "read_register", json!({"name": "FP"})).await
    );
    println!("[tool] read_register X29");
    println!(
        "  -> {}",
        call(&context, "read_register", json!({"name": "X29"})).await
    );
    println!("[raw ] evaluate Register(CurrentEL)");
    println!(
        "  -> {}",
        call(
            &context,
            "evaluate_function",
            json!({"function": "Register(CurrentEL)"})
        )
        .await
    );
    println!("[raw ] evaluate Register(FP)");
    println!(
        "  -> {}",
        call(
            &context,
            "evaluate_function",
            json!({"function": "Register(FP)"})
        )
        .await
    );
    println!("[raw ] evaluate Register(X29)");
    println!(
        "  -> {}",
        call(
            &context,
            "evaluate_function",
            json!({"function": "Register(X29)"})
        )
        .await
    );
    println!("[tool] read_register LR (sanity)");
    println!(
        "  -> {}",
        call(&context, "read_register", json!({"name": "LR"})).await
    );

    async fn call_json(
        context: &ToolContext,
        name: &str,
        args: serde_json::Value,
    ) -> serde_json::Value {
        let definition = registry()
            .iter()
            .find(|def| def.name == name)
            .expect("tool registered");
        let fresh = ToolContext {
            client: std::sync::Arc::clone(&context.client),
            config: std::sync::Arc::clone(&context.config),
            pdf_program: None,
        };
        match (definition.handler)(fresh, args).await {
            Ok(ToolOutput::Json(value)) => value,
            Ok(ToolOutput::Text(text)) => serde_json::Value::String(text),
            Err(error) => serde_json::Value::String(format!("Err {error}")),
        }
    }

    let x29 = call_json(&context, "read_register", json!({"name": "X29"})).await;
    let x29_value = x29["value"].as_i64().expect("X29 value");
    println!("[tool] write_register FP -> {x29_value} (same value, safe)");
    println!(
        "  -> {}",
        call(
            &context,
            "write_register",
            json!({"name": "FP", "value": x29_value})
        )
        .await
    );

    let mut slot = context.client.lock().await;
    if let Some(client) = slot.as_mut() {
        let _ = client.disconnect().await;
    }
    println!("fp register probe done");
}

/// Reproduce the agent-reported `run_command("List.VIEW")` warning: the
/// client "repairs" the response because the server still reports
/// "unknown command". Capture the exact structured error the server returns
/// (is the frozen unknown-command suggestion attached?) and what T32 itself
/// says, so the retain/absorb decision is grounded in live behavior.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a live TRACE32 session; run with T32_INTEGRATION=1 --ignored"]
async fn live_list_view_probe() {
    use lauterbach_trace32_mcp::config::{Config, Protocol};
    use lauterbach_trace32_mcp::rcl::RclClient;
    use lauterbach_trace32_mcp::tools::{ToolContext, ToolOutput, registry};

    if std::env::var("T32_INTEGRATION").as_deref() != Ok("1") {
        eprintln!("skipped: set T32_INTEGRATION=1 and pass --ignored to run");
        return;
    }
    let host = std::env::var("T32_HOST").unwrap_or_else(|_| "localhost".to_owned());
    let port: u16 = std::env::var("T32_PORT")
        .unwrap_or_else(|_| "20000".to_owned())
        .parse()
        .unwrap();

    let client = RclClient::connect(&host, port, Protocol::Tcp, Duration::from_secs(60))
        .await
        .expect("connect");
    let context = ToolContext {
        client: std::sync::Arc::new(tokio::sync::Mutex::new(Some(client))),
        config: std::sync::Arc::new(Config {
            host: host.clone(),
            port,
            protocol: Protocol::Tcp,
            timeout: Duration::from_secs(60),
            execution_policy: lauterbach_trace32_mcp::tools::policy::ExecutionPolicy::Unrestricted,
            t32_dir: std::path::PathBuf::from("C:\\T32"),
            hints: None,
            cache_dir: std::path::PathBuf::from(".t32-cache"),
            skills: Vec::new(),
            bind: None,
            token: None,
            allow_origins: Vec::new(),
            instances: Vec::new(),
            verbose: 0,
        }),
        pdf_program: None,
    };

    async fn call_text(context: &ToolContext, name: &str, args: serde_json::Value) -> String {
        let definition = registry()
            .iter()
            .find(|def| def.name == name)
            .expect("tool registered");
        let fresh = ToolContext {
            client: std::sync::Arc::clone(&context.client),
            config: std::sync::Arc::clone(&context.config),
            pdf_program: None,
        };
        match (definition.handler)(fresh, args).await {
            Ok(ToolOutput::Text(text)) => format!("Ok(text) {text:?}"),
            Ok(ToolOutput::Json(value)) => format!("Ok(json) {value}"),
            Err(error) => format!("Err {error}"),
        }
    }

    for command in ["List.VIEW", "List.View", "List.Asm", "Data.View"] {
        println!("[tool] run_command {command}");
        println!(
            "  -> {}",
            call_text(
                &context,
                "run_command",
                serde_json::json!({"command": command})
            )
            .await
        );
        println!("[tool] get_message after {command}");
        println!(
            "  -> {}",
            call_text(&context, "get_message", serde_json::json!({})).await
        );
    }

    let mut slot = context.client.lock().await;
    if let Some(client) = slot.as_mut() {
        let _ = client.disconnect().await;
    }
    println!("list view probe done");
}

/// Observational probe: record how real TRACE32 answers `run_command` with
/// the `device_prompt` prefixes the whitelist allows. The prefix semantics
/// differ per device, so this probe never fails on acceptance — it only
/// prints the complete result of each call for the verification report.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a live TRACE32 session; run with T32_INTEGRATION=1 --ignored"]
async fn live_device_prompt_probe() {
    use lauterbach_trace32_mcp::config::{Config, Protocol};
    use lauterbach_trace32_mcp::rcl::RclClient;
    use lauterbach_trace32_mcp::tools::ToolContext;
    use serde_json::json;

    if std::env::var("T32_INTEGRATION").as_deref() != Ok("1") {
        eprintln!("skipped: set T32_INTEGRATION=1 and pass --ignored to run");
        return;
    }
    let host = std::env::var("T32_HOST").unwrap_or_else(|_| "localhost".to_owned());
    let port: u16 = std::env::var("T32_PORT")
        .unwrap_or_else(|_| "20000".to_owned())
        .parse()
        .unwrap();

    let client = RclClient::connect(&host, port, Protocol::Tcp, Duration::from_secs(60))
        .await
        .expect("connect");
    let context = ToolContext {
        client: std::sync::Arc::new(tokio::sync::Mutex::new(Some(client))),
        config: std::sync::Arc::new(Config {
            host: host.clone(),
            port,
            protocol: Protocol::Tcp,
            timeout: Duration::from_secs(60),
            execution_policy: lauterbach_trace32_mcp::tools::policy::ExecutionPolicy::Unrestricted,
            t32_dir: std::path::PathBuf::from("C:\\T32"),
            hints: None,
            cache_dir: std::path::PathBuf::from(".t32-cache"),
            skills: Vec::new(),
            bind: None,
            token: None,
            allow_origins: Vec::new(),
            instances: Vec::new(),
            verbose: 0,
        }),
        pdf_program: None,
    };

    for prompt in ["B::", "::"] {
        println!("[device_prompt {prompt:?}] run_command PRINT \"device-prompt-probe\"");
        println!(
            "  -> {}",
            probe_tool(
                &context,
                "run_command",
                json!({"command": "PRINT \"device-prompt-probe\"", "device_prompt": prompt})
            )
            .await
        );
    }

    let mut slot = context.client.lock().await;
    if let Some(client) = slot.as_mut() {
        let _ = client.disconnect().await;
    }
    println!("device prompt probe done");
}

/// Observational probe: record the structured `get_system_info` result with
/// and without the optional register snapshot. Null fields (for example on a
/// running target) are observations, not failures.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a live TRACE32 session; run with T32_INTEGRATION=1 --ignored"]
async fn live_system_status_probe() {
    use lauterbach_trace32_mcp::config::{Config, Protocol};
    use lauterbach_trace32_mcp::rcl::RclClient;
    use lauterbach_trace32_mcp::tools::ToolContext;
    use lauterbach_trace32_mcp::tools::policy::ExecutionPolicy;
    use serde_json::json;
    use std::sync::Arc;

    if std::env::var("T32_INTEGRATION").as_deref() != Ok("1") {
        eprintln!("skipped: set T32_INTEGRATION=1 and pass --ignored to run");
        return;
    }
    let host = std::env::var("T32_HOST").unwrap_or_else(|_| "localhost".to_owned());
    let port: u16 = std::env::var("T32_PORT")
        .unwrap_or_else(|_| "20000".to_owned())
        .parse()
        .unwrap();

    let client = RclClient::connect(&host, port, Protocol::Tcp, Duration::from_secs(60))
        .await
        .expect("connect");
    let context = ToolContext {
        client: Arc::new(tokio::sync::Mutex::new(Some(client))),
        config: Arc::new(Config {
            host: host.clone(),
            port,
            protocol: Protocol::Tcp,
            timeout: Duration::from_secs(60),
            execution_policy: ExecutionPolicy::Unrestricted,
            t32_dir: "C:\\T32".into(),
            hints: None,
            cache_dir: "~/.cache/lauterbach-trace32-mcp".into(),
            skills: Vec::new(),
            bind: None,
            token: None,
            allow_origins: Vec::new(),
            instances: Vec::new(),
            verbose: 0,
        }),
        pdf_program: None,
    };

    for args in [json!({}), json!({"include_registers": true})] {
        println!("[get_system_info {args}]");
        println!(
            "  -> {}",
            probe_tool(&context, "get_system_info", args).await
        );
    }

    let mut client = context.client.lock().await.take().unwrap();
    let _ = client.disconnect().await;
    println!("system status probe done");
}

/// Exercise the P2-8 skill script pipeline against a live TRACE32: a temporary
/// root provides `probe/SKILL.md` and `probe/scripts/ok.cmm` declaring
/// `"strict": true`. The probe prints the catalog manifest and the full result
/// of `run_skill_script` under the `strict` policy, then cleans up. It never
/// fails on the tool result; the printed Ok/Err line is the observation.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a live TRACE32 session; run with T32_INTEGRATION=1 --ignored"]
async fn live_skill_script_probe() {
    use lauterbach_trace32_mcp::config::{Config, Protocol};
    use lauterbach_trace32_mcp::rcl::RclClient;
    use lauterbach_trace32_mcp::skills::SkillCatalog;
    use lauterbach_trace32_mcp::tools::ToolContext;
    use lauterbach_trace32_mcp::tools::policy::ExecutionPolicy;
    use serde_json::json;
    use std::sync::Arc;

    if std::env::var("T32_INTEGRATION").as_deref() != Ok("1") {
        eprintln!("skipped: set T32_INTEGRATION=1 and pass --ignored to run");
        return;
    }
    let host = std::env::var("T32_HOST").unwrap_or_else(|_| "localhost".to_owned());
    let port: u16 = std::env::var("T32_PORT")
        .unwrap_or_else(|_| "20000".to_owned())
        .parse()
        .unwrap();

    let root = std::env::temp_dir().join(format!("t32-mcp-skill-probe-{}", std::process::id()));
    let skill = root.join("probe");
    std::fs::create_dir_all(skill.join("scripts")).expect("create skill directory");
    std::fs::write(skill.join("SKILL.md"), "# probe\n\nLive probe skill.\n")
        .expect("write SKILL.md");
    std::fs::write(
        skill.join("scripts").join("ok.cmm"),
        "; {\"interface\": 1, \"strict\": true}\r\nPRINT \"skill-script-ok\"\r\nENDDO\r\n",
    )
    .expect("write skill script");

    println!(
        "SKILL-PROBE manifest:\n{}",
        SkillCatalog::new(vec![root.clone()]).manifest()
    );

    let client = RclClient::connect(&host, port, Protocol::Tcp, Duration::from_secs(60))
        .await
        .expect("connect");
    let context = ToolContext {
        client: Arc::new(tokio::sync::Mutex::new(Some(client))),
        config: Arc::new(Config {
            host: host.clone(),
            port,
            protocol: Protocol::Tcp,
            timeout: Duration::from_secs(60),
            execution_policy: ExecutionPolicy::Strict,
            t32_dir: "C:\\T32".into(),
            hints: None,
            cache_dir: "~/.cache/lauterbach-trace32-mcp".into(),
            skills: vec![root.clone()],
            bind: None,
            token: None,
            allow_origins: Vec::new(),
            instances: Vec::new(),
            verbose: 0,
        }),
        pdf_program: None,
    };

    println!(
        "SKILL-PROBE run: {}",
        probe_tool(
            &context,
            "run_skill_script",
            json!({"skill_name": "probe", "script_name": "ok", "timeout": 30})
        )
        .await
    );

    let mut client = context.client.lock().await.take().unwrap();
    let _ = client.disconnect().await;
    let _ = std::fs::remove_dir_all(&root);
    println!("skill script probe done");
}
