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
/// identify an AArch64 (ARMv8-A 64-bit) cpu name. Derived from ARM core
/// naming: the listed tags cover the Cortex-A families that implement the
/// A64 instruction set. A32 is excluded although it is an ARMv8-A name:
/// Cortex-A32/A320 are AArch32-only cores, and decoding them as A64 would
/// produce an entirely wrong instruction stream. ARMv7 tags (`a8`/`a9`/`a15`)
/// and R/M-profile names are likewise excluded: their instructions are not
/// A64.
const AARCH64_TAGS: &[&str] = &[
    "a34", "a35", "a53", "a55", "a57", "a65", "a72", "a73", "a75", "a76", "a77", "a78", "a510",
    "a520", "a710", "a715", "a720", "a725", "cortexx1", "cortexx2", "cortexx3", "cortexx4",
    "neoverse", "arm64", "aarch64",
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

/// Decode every 4-byte block of `data` with one shared capstone instance.
///
/// The result lines up one-to-one with `data.chunks(4)` (which is how
/// `instruction_blocks` lays out the instruction entries): trailing partial
/// blocks decode to `None`, exactly like [`decode_block`]. Building one
/// capstone decoder instead of one per instruction matters at scale — a
/// 16 MiB read is up to four million instructions, each of which used to
/// allocate its own decoder on the async worker.
pub fn decode_blocks(data: &[u8], base: u64) -> Vec<Option<String>> {
    let cs = match Capstone::new()
        .arm64()
        .mode(capstone::arch::arm64::ArchMode::Arm)
        .build()
    {
        Ok(cs) => cs,
        Err(_) => return vec![None; data.chunks(4).count()],
    };
    data.chunks(4)
        .enumerate()
        .map(|(index, chunk)| {
            if chunk.len() < 4 {
                return None;
            }
            let address = base.wrapping_add((index as u64) * 4);
            let instructions = cs.disasm_all(chunk, address).ok()?;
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
        })
        .collect()
}
