// SPDX-License-Identifier: Apache-2.0

//! AArch64 register aliases and system-register (SPR) address lookup.
//!
//! TRACE32's register window only exposes CPU/FPU/VPU registers, so
//! `read_register` falls back to the SPR access class for the system
//! registers listed in `docs/tool-spec.md` §AArch64 SPR 表. Each SPR address
//! is the architectural MRS encoding:
//!
//! ```text
//! op0<<16 | op1<<12 | CRn<<8 | CRm<<4 | op2
//! ```
//!
//! Names are looked up case-insensitively and with surrounding whitespace
//! ignored. The table is copied verbatim from the tool specification: names
//! outside it are *not* guessed (`ELR_EL1` and `SPSR_EL1`, for example, are
//! only mentioned in guidance text and have no table row), and `CurrentEL` is
//! deliberately unreadable on both the register window and the SPR access
//! class.
//!
//! `FP` is the AArch64 ABI alias of `X29`: [`normalize_register_name`] maps
//! that one spelling to `X29` and reports every other name, including `X29`
//! itself, as not-an-alias.

/// The system registers exposed by the AArch64 SPR fallback.
///
/// Each row is `(name, MRS encoding, byte width)`, copied row for row from
/// `docs/tool-spec.md` §AArch64 SPR 表; the order is the table's (EL1, EL2,
/// EL3, EL0 counters). The width selects `d.l` (4 bytes) or `d.q` (8 bytes).
pub const SPR_NAMES: &[(&str, u32, usize)] = &[
    // EL1 system registers.
    ("ESR_EL1", 0x30520, 4),
    ("FAR_EL1", 0x30600, 8),
    ("SCTLR_EL1", 0x30100, 4),
    ("AFSR0_EL1", 0x30510, 8),
    ("AFSR1_EL1", 0x30511, 8),
    ("VBAR_EL1", 0x30C00, 8),
    ("TTBR0_EL1", 0x30200, 8),
    ("TTBR1_EL1", 0x30201, 8),
    ("TCR_EL1", 0x30202, 8),
    ("MAIR_EL1", 0x30A20, 8),
    ("PAR_EL1", 0x30740, 8),
    ("CONTEXTIDR_EL1", 0x30D01, 8),
    ("MIDR_EL1", 0x30000, 4),
    ("MPIDR_EL1", 0x30005, 8),
    ("CPACR_EL1", 0x30102, 4),
    ("CNTKCTL_EL1", 0x30E10, 4),
    // EL2 system registers.
    ("ESR_EL2", 0x34520, 4),
    ("FAR_EL2", 0x34600, 8),
    ("SCTLR_EL2", 0x34100, 4),
    ("VBAR_EL2", 0x34C00, 8),
    ("TTBR0_EL2", 0x34200, 8),
    ("TTBR1_EL2", 0x34201, 8),
    ("TCR_EL2", 0x34202, 8),
    ("MAIR_EL2", 0x34A20, 8),
    // EL3 system registers.
    ("ESR_EL3", 0x36520, 4),
    ("FAR_EL3", 0x36600, 8),
    ("SCTLR_EL3", 0x36100, 4),
    ("VBAR_EL3", 0x36C00, 8),
    ("TTBR0_EL3", 0x36200, 8),
    ("TTBR1_EL3", 0x36201, 8),
    ("TCR_EL3", 0x36202, 8),
    ("MAIR_EL3", 0x36A20, 8),
    // EL0 counter registers.
    ("CNTPCT_EL0", 0x33E01, 8),
    ("CNTVCT_EL0", 0x33E02, 8),
    ("CNTFRQ_EL0", 0x33E00, 8),
    ("CNTP_CTL_EL0", 0x33E21, 4),
    ("CNTV_CTL_EL0", 0x33E22, 4),
    ("CNTP_TVAL_EL0", 0x33E20, 4),
    ("CNTV_TVAL_EL0", 0x33E23, 4),
];

/// Normalize the AArch64 register alias.
///
/// Returns `Some("X29")` for `FP` (case-insensitive, surrounding whitespace
/// ignored) and `None` for every other name. `X29` itself is the real
/// register name, not an alias, so it also returns `None`.
pub fn normalize_register_name(name: &str) -> Option<String> {
    let name = name.trim();
    if name.eq_ignore_ascii_case("FP") {
        Some("X29".to_owned())
    } else {
        None
    }
}

/// Look up an AArch64 system-register address and byte width.
///
/// The name is trimmed and compared case-insensitively against [`SPR_NAMES`].
/// Names outside the table, including `CurrentEL`, return `None`.
pub fn spr_entry(name: &str) -> Option<(u32, usize)> {
    let name = name.trim();
    SPR_NAMES
        .iter()
        .find(|(candidate, _, _)| candidate.eq_ignore_ascii_case(name))
        .map(|(_, address, bytes)| (*address, *bytes))
}

/// Look up an AArch64 system-register address.
///
/// This is [`spr_entry`] with the byte width discarded; it remains for
/// callers that only need the MRS encoding.
pub fn spr_address(name: &str) -> Option<u32> {
    spr_entry(name).map(|(address, _)| address)
}
