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
    // The four documented states are 0=stopped, 1=running, 2=halted and
    // 3=background_running; anything else is a valid raw code but unexpected.
    assert!(
        state.0 <= 3,
        "unexpected target state code {} (docs: 0..=3)",
        state.0
    );

    client.disconnect().await.expect("disconnect must succeed");
}
