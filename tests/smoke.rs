// SPDX-License-Identifier: Apache-2.0

//! Binary smoke tests: help, clean EOF exit, logging on stderr only.

use std::io::Write;
use std::process::{Command, Stdio};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_lauterbach-trace32-mcp")
}

#[test]
fn help_exits_zero_and_lists_host_flag() {
    let out = Command::new(bin()).arg("--help").output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("--host"), "help was: {stdout}");
}

#[test]
fn eof_terminates_cleanly_and_logs_to_stderr() {
    let mut child = Command::new(bin())
        .env_remove("T32SYS")
        .env_remove("T32_HOST")
        .env_remove("T32_PORT")
        .env_remove("T32_PROTOCOL")
        .env_remove("T32_TIMEOUT")
        .env_remove("T32_HINTS")
        .env_remove("T32_CACHE_DIR")
        .arg("-v")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stdout.is_empty(),
        "stdout must stay clean: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("serving MCP"), "stderr was: {stderr}");
}
