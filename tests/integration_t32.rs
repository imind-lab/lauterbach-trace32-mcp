// SPDX-License-Identifier: Apache-2.0

//! Opt-in integration tests against a live TRACE32 Remote API endpoint.
//!
//! These tests are `#[ignore]` by default and additionally require
//! `T32_INTEGRATION=1`, so the normal `cargo test` suite never touches
//! hardware or a simulator:
//!
//! ```bash
//! T32_INTEGRATION=1 T32_HOST=localhost T32_PORT=20000 \
//!     cargo test --test integration_t32 -- --ignored --nocapture
//! ```
//!
//! The endpoint must have `RCL=NETASSIST`, `PACKLEN=1024`, and the configured
//! `PORT` enabled in `config.t32`. The assertions only cover behavior that
//! any valid target must exhibit (handshake, ping, and a documented state
//! code); target-specific checks belong to manual bring-up.

use std::time::Duration;

use lauterbach_trace32_mcp::config::Protocol;
use lauterbach_trace32_mcp::rcl::RclClient;

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_owned())
}

fn integration_enabled() -> bool {
    std::env::var("T32_INTEGRATION").as_deref() == Ok("1")
}

#[tokio::test]
#[ignore = "requires a live TRACE32 session; run with T32_INTEGRATION=1 --ignored"]
async fn connect_ping_and_read_state_from_a_live_debugger() {
    if !integration_enabled() {
        eprintln!("skipped: set T32_INTEGRATION=1 and pass --ignored to run");
        return;
    }

    let host = env_or("T32_HOST", "localhost");
    let port: u16 = env_or("T32_PORT", "20000")
        .parse()
        .expect("T32_PORT must be a u16");
    let timeout = Duration::from_secs(5);

    let mut client = RclClient::connect(&host, port, Protocol::Tcp, timeout)
        .await
        .unwrap_or_else(|error| panic!("connect to {host}:{port} failed: {error}"));

    client
        .ping()
        .await
        .unwrap_or_else(|error| panic!("T32 ping failed: {error}"));

    let state = client
        .target_state()
        .await
        .unwrap_or_else(|error| panic!("T32 get_state failed: {error}"));
    // The four documented states are 0=down, 1=bootstall (x86 only),
    // 2=stopped and 3=running; anything else is a valid raw code but
    // unexpected.
    assert!(
        state.0 <= 3,
        "unexpected target state code {} (docs: 0..=3)",
        state.0
    );

    client.disconnect().await.expect("disconnect must succeed");
}

#[tokio::test]
#[ignore = "requires a live TRACE32 session; run with T32_INTEGRATION=1 --ignored"]
async fn spr_encoding_and_width_probe() {
    // Read-only probe (no assertions): distinguishes the corrected AArch64
    // SPR encodings from their previously-confused neighbors, and reports
    // how many bytes `d.l`/`d.q` return for 32-bit SPRs — the observation
    // that decides whether the documented widths of AFSR0/AFSR1/CONTEXTIDR
    // (8) should shrink to 4.
    if !integration_enabled() {
        eprintln!("skipped: set T32_INTEGRATION=1 and pass --ignored to run");
        return;
    }

    let host = env_or("T32_HOST", "localhost");
    let port: u16 = env_or("T32_PORT", "20000")
        .parse()
        .expect("T32_PORT must be a u16");
    let mut client = RclClient::connect(&host, port, Protocol::Tcp, Duration::from_secs(5))
        .await
        .unwrap_or_else(|error| panic!("connect to {host}:{port} failed: {error}"));

    let expressions = [
        // CNTV_CTL_EL0 (corrected 0x33E31) vs CNTP_CVAL_EL0 (0x33E22): the
        // values must differ, proving the encodings are distinct registers.
        "d.l(spr:0x33E31)",
        "d.l(spr:0x33E22)",
        // CNTV_TVAL_EL0 (corrected 0x33E30).
        "d.l(spr:0x33E30)",
        // CPACR_EL1 (0x30102) vs S3_0_C1_C1_2 (0x30112) vs ACTLR_EL1 (0x30101).
        "d.l(spr:0x30102)",
        "d.l(spr:0x30112)",
        // AFSR0_EL0 (0x30510), a 32-bit register: the byte width of the
        // d.q answer decides the documented width (8 vs 4).
        "d.q(spr:0x30510)",
        "d.l(spr:0x30510)",
    ];
    for expression in expressions {
        match client.evaluate(expression).await {
            Ok(value) => println!("{expression} = {value}"),
            Err(error) => println!("{expression} -> {error:?}"),
        }
    }

    client.disconnect().await.expect("disconnect must succeed");
}
