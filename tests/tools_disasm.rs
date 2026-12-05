// SPDX-License-Identifier: Apache-2.0

//! Pure tests for the AArch64 decode helpers used by `disassemble`.
//!
//! Fixed byte vectors pinned by the ARMv8-A encoding: `0xd503201f` = `nop`,
//! `0xd65f03c0` = `ret`. No hardware or RCL connection is involved.

use lauterbach_trace32_mcp::tools::disasm::{decode_block, is_aarch64_cpu};

#[test]
fn is_aarch64_cpu_matches_aarch64_family_names() {
    for name in [
        "Cortex-A53",
        "cortex-a55",
        "CORTEX-A57",
        "Cortex-A76",
        "ARM64",
        "aarch64",
    ] {
        assert!(is_aarch64_cpu(name), "{name} must match");
    }
}

#[test]
fn is_aarch64_cpu_rejects_other_families_and_junk() {
    for name in [
        "Cortex-M4",
        "ARM7TDMI",
        "Cortex-R5",
        "",
        "x86",
        "PowerPC",
        "Cortex-A8", // 32-bit ARMv7-A: decoding it as A64 would be wrong
        "Cortex-A32",
        "Cortex-A320", // ARMv8-A but AArch32-only, not A64
    ] {
        assert!(!is_aarch64_cpu(name), "{name} must not match");
    }
    assert!(
        !is_aarch64_cpu("cortex-r53"),
        "Cortex-R53 is ARMv8-R, not A64"
    );
}

#[test]
fn decode_block_decodes_known_encodings() {
    // nop = 0xd503201f, little-endian bytes 1f 20 03 d5
    assert_eq!(
        Some("nop".to_owned()),
        decode_block(&[0x1f, 0x20, 0x03, 0xd5], 0x1000)
    );
    // ret = 0xd65f03c0 -> c0 03 5f d6
    assert_eq!(
        Some("ret".to_owned()),
        decode_block(&[0xc0, 0x03, 0x5f, 0xd6], 0x1004)
    );
}

#[test]
fn decode_block_returns_none_for_partial_or_invalid_input() {
    assert_eq!(None, decode_block(&[], 0x1000), "empty input");
    assert_eq!(
        None,
        decode_block(&[0x1f], 0x1000),
        "one byte is not an A64 word"
    );
    assert_eq!(None, decode_block(&[0x00, 0x00], 0x1000), "two bytes");
    // capstone A64 decodes the word 0x00000000 as `udf #0`, so accept either
    // that or None — the only hard requirement is that it never panics.
    let decoded = decode_block(&[0x00; 4], 0x1000);
    assert!(
        decoded.as_deref() == Some("udf #0") || decoded.is_none(),
        "garbage word must not panic: {decoded:?}"
    );
}
