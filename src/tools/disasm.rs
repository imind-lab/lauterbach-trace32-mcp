// SPDX-License-Identifier: Apache-2.0

//! AArch64 instruction decoding for `disassemble`.
//!
//! TRACE32 PRACTICE exposes no disassembly-text function, so the tool returns
//! raw instruction bytes. For AArch64 targets this module decodes each block
//! with capstone and attaches the mnemonic text, saving the caller from
//! hand-decoding the A64 encoding.

use capstone::Capstone;
use capstone::arch::BuildsCapstone;

/// Substrings (lowercase, non-alphanumeric stripped from the input) that
/// identify an AArch64 (ARMv8-A 64-bit) cpu name. Same table as the
/// trace32-agent client's `_AARCH64_TAGS`. Decoding a 32-bit ARM or other
/// architecture as A64 would produce an entire wrong instruction stream, so
/// the list deliberately excludes 32-bit ARMv7 tags such as `a8`/`a9`/`a15`.
/// A32 is excluded although it is an ARMv8-A name: Cortex-A32/A320 are
/// AArch32-only cores, and decoding them as A64 would produce an entirely
/// wrong instruction stream.
const AARCH64_TAGS: &[&str] = &[
    "a34", "a35", "a53", "a55", "a57", "a65", "a72", "a75", "a76", "a78", "a510", "a520", "a710",
    "a720", "arm64", "aarch64",
];

/// Whether a `CPU()` result names an AArch64 (A64) core.
pub fn is_aarch64_cpu(cpu: &str) -> bool {
    let normalized: String = cpu
        .to_lowercase()
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .collect();
    AARCH64_TAGS.iter().any(|tag| normalized.contains(tag))
}

/// Decode one 4-byte A64 block as `mnemonic op_str`.
///
/// Returns `None` when capstone cannot decode the bytes (fewer than four
/// bytes, invalid encoding) or the builder fails; the caller then leaves the
/// `text` field out instead of failing the tool call.
pub fn decode_block(code: &[u8], address: u64) -> Option<String> {
    if code.len() < 4 {
        return None;
    }
    let cs = Capstone::new()
        .arm64()
        .mode(capstone::arch::arm64::ArchMode::Arm)
        .build()
        .ok()?;
    let instructions = cs.disasm_all(code, address).ok()?;
    let first = instructions.first()?;
    let text = format!(
        "{} {}",
        first.mnemonic().unwrap_or(""),
        first.op_str().unwrap_or("")
    );
    if text.trim().is_empty() {
        None
    } else {
        Some(text.trim_end().to_owned())
    }
}
