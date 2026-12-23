// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the register object codec and the AArch64 fallback
//! lookup.
//!
//! `Register::encode_read` writes the parameter block of a read-by-name
//! request (`docs/protocol-spec.md` §5.2): a `u16` width type, an `NM` name
//! tag, and the `XX` terminator. `Register::decode` parses the response tag
//! stream (`44 49` id, `4e 4d` name, `43 4f` core, `4c 41` value, `58 58`
//! end) and keeps the value bytes in wire order.
//!
//! `normalize_register_name` only knows the AArch64 ABI alias `FP` → `X29`;
//! `spr_address` looks names up in the frozen table of `docs/tool-spec.md`
//! (§AArch64 SPR 表) after trimming and case folding.

use lauterbach_trace32_mcp::error::Error;
use lauterbach_trace32_mcp::model::{
    Register, RegisterWidth, SPR_NAMES, normalize_register_name, spr_address, spr_entry,
};
use lauterbach_trace32_mcp::wire::{Reader, Writer};

fn encode_read(name: &str, width: RegisterWidth, core: Option<u16>) -> Vec<u8> {
    let mut writer = Writer::new();
    Register::encode_read(name, width, core, &mut writer).expect("register block must encode");
    writer.into_inner()
}

fn decode(data: &[u8]) -> Result<Register, Error> {
    Register::decode(&mut Reader::new(data))
}

fn decode_ok(data: &[u8]) -> Register {
    decode(data).unwrap_or_else(|err| panic!("expected {data:02x?} to decode, got {err:?}"))
}

fn assert_decode_error(data: &[u8]) {
    match decode(data) {
        Err(Error::InvalidArgument(_)) => {}
        other => panic!("expected InvalidArgument for {data:02x?}, got {other:?}"),
    }
}

#[test]
fn widths_have_wire_types_byte_lengths_and_display() {
    assert_eq!(RegisterWidth::R32.wire_type(), 2);
    assert_eq!(RegisterWidth::R64.wire_type(), 3);
    assert_eq!(RegisterWidth::R128.wire_type(), 4);
    assert_eq!(RegisterWidth::R256.wire_type(), 5);
    assert_eq!(RegisterWidth::R512.wire_type(), 6);

    assert_eq!(RegisterWidth::R32.byte_len(), 4);
    assert_eq!(RegisterWidth::R64.byte_len(), 8);
    assert_eq!(RegisterWidth::R128.byte_len(), 16);
    assert_eq!(RegisterWidth::R256.byte_len(), 32);
    assert_eq!(RegisterWidth::R512.byte_len(), 64);

    assert_eq!(RegisterWidth::R32.to_string(), "R32");
    assert_eq!(RegisterWidth::R64.to_string(), "R64");
    assert_eq!(RegisterWidth::R128.to_string(), "R128");
    assert_eq!(RegisterWidth::R256.to_string(), "R256");
    assert_eq!(RegisterWidth::R512.to_string(), "R512");
}

#[test]
fn encodes_read_request_for_pc_as_r32() {
    // 02 00             width type R32
    // 4e 4d 04 00       "NM" + padded length 4 ("PC" + NUL = 3, one pad)
    // 50 43 00 00       "PC" + NUL + pad
    // 58 58             "XX"
    assert_eq!(
        encode_read("PC", RegisterWidth::R32, None),
        vec![
            0x02, 0x00, 0x4e, 0x4d, 0x04, 0x00, 0x50, 0x43, 0x00, 0x00, 0x58, 0x58,
        ]
    );
}

#[test]
fn encodes_the_optional_core_tag_before_the_end_marker() {
    assert_eq!(
        encode_read("PC", RegisterWidth::R32, Some(3)),
        vec![
            0x02, 0x00, 0x4e, 0x4d, 0x04, 0x00, 0x50, 0x43, 0x00, 0x00, 0x43, 0x4f, 0x03, 0x00,
            0x58, 0x58,
        ]
    );
}

#[test]
fn encodes_read_request_for_x0_as_r64() {
    assert_eq!(
        encode_read("X0", RegisterWidth::R64, None),
        vec![
            0x03, 0x00, 0x4e, 0x4d, 0x04, 0x00, 0x58, 0x30, 0x00, 0x00, 0x58, 0x58,
        ]
    );
}

#[test]
fn encodes_even_length_name_without_padding() {
    // "A" + NUL is two bytes, so neither the length field nor the payload is
    // padded.
    assert_eq!(
        encode_read("A", RegisterWidth::R32, None),
        vec![0x02, 0x00, 0x4e, 0x4d, 0x02, 0x00, 0x41, 0x00, 0x58, 0x58]
    );
}

#[test]
fn decodes_a_full_response_tag_stream() {
    let data = [
        0x02, 0x00, // width type R32
        0x44, 0x49, 0x07, 0x00, 0x00, 0x00, // "ID" + u32 register id 7
        0x4e, 0x4d, 0x04, 0x00, 0x50, 0x43, 0x00, 0x00, // "NM" + "PC" + NUL + pad
        0x43, 0x4f, 0x01, 0x00, // "CO" + core 1
        0x4c, 0x41, 0x88, 0x77, 0x66, 0x55, // value tag + 4 value bytes
        0x58, 0x58, // "XX"
    ];

    let register = decode_ok(&data);
    assert_eq!(register.name.as_deref(), Some("PC"));
    assert_eq!(register.width, RegisterWidth::R32);
    assert_eq!(register.bytes, vec![0x88, 0x77, 0x66, 0x55]);
    assert_eq!(register.core, Some(1));
}

#[test]
fn omits_the_name_when_the_name_tag_is_absent() {
    // A response without an `NM` tag still carries a complete value; the
    // decoded name is `None` rather than an empty string. The read tool
    // layer falls back to the requested name (e2e test
    // read_register_echoes_the_requested_name_when_the_target_returns_none);
    // the pure helper still omits the field when handed `None`.
    let data = [
        0x02, 0x00, // width type R32
        0x4c, 0x41, 0x01, 0x02, 0x03, 0x04, // value only
        0x58, 0x58, // "XX"
    ];

    let register = decode_ok(&data);
    assert_eq!(register.name, None);
    assert_eq!(register.bytes, vec![0x01, 0x02, 0x03, 0x04]);
}

#[test]
fn preserves_value_bytes_in_wire_order() {
    // The value is two little-endian u64 chunks; the codec must copy them
    // verbatim rather than reinterpreting or reordering them.
    let value = [
        0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02,
        0x01,
    ];
    let mut data = vec![
        0x04, 0x00, // width type R128
        0x4e, 0x4d, 0x04, 0x00, 0x58, 0x30, 0x00, 0x00, // "NM" + "X0" + NUL + pad
        0x4c, 0x41, // value tag
    ];
    data.extend_from_slice(&value);
    data.extend_from_slice(&[0x58, 0x58]);

    let register = decode_ok(&data);
    assert_eq!(register.width, RegisterWidth::R128);
    assert_eq!(register.bytes, value);
}

#[test]
fn round_trips_an_encoded_request_with_a_value_tag() {
    // A read request has no value block, so splice one in before "XX" to
    // model the response shape.
    let mut data = encode_read("PC", RegisterWidth::R32, None);
    let value_tag = [0x4c, 0x41, 0x78, 0x56, 0x34, 0x12];
    data.splice(data.len() - 2..data.len() - 2, value_tag);

    let register = decode_ok(&data);
    assert_eq!(register.name.as_deref(), Some("PC"));
    assert_eq!(register.width, RegisterWidth::R32);
    assert_eq!(register.bytes, vec![0x78, 0x56, 0x34, 0x12]);
    assert_eq!(register.core, None);
}

#[test]
fn round_trips_the_core_tag_through_the_request_and_response_shapes() {
    let mut data = encode_read("PC", RegisterWidth::R32, Some(7));
    let value_tag = [0x4c, 0x41, 0x78, 0x56, 0x34, 0x12];
    data.splice(data.len() - 2..data.len() - 2, value_tag);

    let register = decode_ok(&data);
    assert_eq!(register.name.as_deref(), Some("PC"));
    assert_eq!(register.bytes, vec![0x78, 0x56, 0x34, 0x12]);
    assert_eq!(register.core, Some(7));
}

#[test]
fn tolerates_missing_end_marker_at_end_of_buffer() {
    // Older TRACE32 versions omit "XX"; everything else is present.
    let data = [
        0x03, 0x00, // width type R64
        0x4e, 0x4d, 0x04, 0x00, 0x58, 0x30, 0x00, 0x00, // "NM" + "X0" + NUL + pad
        0x4c, 0x41, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, // value
    ];

    let register = decode_ok(&data);
    assert_eq!(register.name.as_deref(), Some("X0"));
    assert_eq!(register.width, RegisterWidth::R64);
    assert_eq!(
        register.bytes,
        vec![0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11]
    );
}

#[test]
fn decodes_name_padded_to_even_length() {
    // "AB" + NUL is three bytes and is padded to four on the wire.
    let data = [
        0x02, 0x00, // width type R32
        0x4e, 0x4d, 0x04, 0x00, 0x41, 0x42, 0x00, 0x00, // "NM" + "AB" + NUL + pad
        0x4c, 0x41, 0x01, 0x02, 0x03, 0x04, // value
        0x58, 0x58, // "XX"
    ];

    assert_eq!(decode_ok(&data).name.as_deref(), Some("AB"));
}

#[test]
fn rejects_unknown_width_type() {
    // COMMON (1) and NONE (0) are parameter-block types, not value widths.
    assert_decode_error(&[0x00, 0x00, 0x58, 0x58]);
    assert_decode_error(&[0x01, 0x00, 0x58, 0x58]);
    assert_decode_error(&[0x07, 0x00, 0x58, 0x58]);
}

#[test]
fn rejects_unknown_tag() {
    let data = [
        0x02, 0x00, // width type R32
        0x5a, 0x5a, // unknown tag
        0x4c, 0x41, 0x01, 0x02, 0x03, 0x04, 0x58, 0x58,
    ];
    assert_decode_error(&data);
}

#[test]
fn rejects_response_without_a_value_tag() {
    let data = [
        0x02, 0x00, // width type R32
        0x4e, 0x4d, 0x04, 0x00, 0x50, 0x43, 0x00, 0x00, // name only
        0x58, 0x58, // "XX"
    ];
    assert_decode_error(&data);
}

#[test]
fn rejects_truncated_input() {
    // No tag bytes at all.
    assert_decode_error(&[0x02, 0x00]);
    // "NM" length claims four bytes but only two remain.
    assert_decode_error(&[0x02, 0x00, 0x4e, 0x4d, 0x04, 0x00, 0x50, 0x43]);
    // Only one byte of the halfword tag.
    assert_decode_error(&[0x02, 0x00, 0x4e]);
    // The R32 value needs four bytes, only two remain.
    assert_decode_error(&[0x02, 0x00, 0x4c, 0x41, 0x01, 0x02]);
}

#[test]
fn rejects_name_without_nul_terminator() {
    let data = [
        0x02, 0x00, // width type R32
        0x4e, 0x4d, 0x02, 0x00, 0x41, 0x42, // "AB" without a NUL
    ];
    assert_decode_error(&data);
}

#[test]
fn rejects_non_utf8_name() {
    let data = [
        0x02, 0x00, // width type R32
        0x4e, 0x4d, 0x02, 0x00, 0xff, 0x00, // invalid UTF-8 before the NUL
    ];
    assert_decode_error(&data);
}

#[test]
fn normalizes_only_the_fp_alias_with_case_and_whitespace() {
    for input in ["FP", "fp", " Fp ", "\tfp\n"] {
        assert_eq!(
            normalize_register_name(input).as_deref(),
            Some("X29"),
            "input {input:?}"
        );
    }
    // X29 is the real register name, not an alias; the handler reads it as-is.
    for input in [
        "X29", "x29", " X29 ", "PC", "SP", "X30", "ESR_EL1", "", "  ",
    ] {
        assert_eq!(normalize_register_name(input), None, "input {input:?}");
    }
}

#[test]
fn looks_up_spr_addresses_case_insensitively() {
    assert_eq!(spr_address("ESR_EL1"), Some(0x30520));
    assert_eq!(spr_address("esr_el1"), Some(0x30520));
    assert_eq!(spr_address("  Esr_El1\t"), Some(0x30520));
    assert_eq!(spr_address("FAR_EL1"), Some(0x30600));
    assert_eq!(spr_address("SCTLR_EL1"), Some(0x30100));
    assert_eq!(spr_address("VBAR_EL1"), Some(0x30C00));
    assert_eq!(spr_address("TTBR0_EL1"), Some(0x30200));
    assert_eq!(spr_address("TTBR1_EL1"), Some(0x30201));
    assert_eq!(spr_address("TCR_EL1"), Some(0x30202));
    assert_eq!(spr_address("MAIR_EL1"), Some(0x30A20));
    assert_eq!(spr_address("CNTVCT_EL0"), Some(0x33E02));
}

#[test]
fn looks_up_spr_byte_widths_case_insensitively() {
    assert_eq!(spr_entry("ESR_EL1"), Some((0x30520, 4)));
    assert_eq!(spr_entry("esr_el1"), Some((0x30520, 4)));
    assert_eq!(spr_entry("  Far_El1\t"), Some((0x30600, 8)));
    assert_eq!(spr_entry("SCTLR_EL1"), Some((0x30100, 4)));
    assert_eq!(spr_entry("CNTKCTL_EL1"), Some((0x30E10, 4)));
    assert_eq!(spr_entry("CNTPCT_EL0"), Some((0x33E01, 8)));
    assert_eq!(spr_entry("CNTP_CTL_EL0"), Some((0x33E21, 4)));
    assert_eq!(spr_entry("ELR_EL1"), None);
}

#[test]
fn spr_addresses_match_the_mrs_encoding() {
    // Every table row is derived from its architectural (op0, op1, CRn,
    // CRm, op2) tuple (ARM DDI 0487), so a mistyped encoding cannot hide
    // behind an untested row: CNTV_CTL_EL0 at the CNTP_CVAL_EL0 encoding
    // (0x33E22) or CPACR_EL1 at ACTLR_EL1's (0x30101) or S3_0_C1_C1_2
    // (0x30112) would read the wrong physical register with no error.
    fn mrs(op0: u32, op1: u32, crn: u32, crm: u32, op2: u32) -> u32 {
        (op0 << 16) | (op1 << 12) | (crn << 8) | (crm << 4) | op2
    }

    let documented = [
        // EL1 (op0=3, op1=0).
        ("MIDR_EL1", mrs(3, 0, 0, 0, 0)),
        ("MPIDR_EL1", mrs(3, 0, 0, 0, 5)),
        ("SCTLR_EL1", mrs(3, 0, 1, 0, 0)),
        ("CPACR_EL1", mrs(3, 0, 1, 0, 2)),
        ("TTBR0_EL1", mrs(3, 0, 2, 0, 0)),
        ("TTBR1_EL1", mrs(3, 0, 2, 0, 1)),
        ("TCR_EL1", mrs(3, 0, 2, 0, 2)),
        ("AFSR0_EL1", mrs(3, 0, 5, 1, 0)),
        ("AFSR1_EL1", mrs(3, 0, 5, 1, 1)),
        ("ESR_EL1", mrs(3, 0, 5, 2, 0)),
        ("FAR_EL1", mrs(3, 0, 6, 0, 0)),
        ("PAR_EL1", mrs(3, 0, 7, 4, 0)),
        ("MAIR_EL1", mrs(3, 0, 10, 2, 0)),
        ("VBAR_EL1", mrs(3, 0, 12, 0, 0)),
        ("CONTEXTIDR_EL1", mrs(3, 0, 13, 0, 1)),
        ("CNTKCTL_EL1", mrs(3, 0, 14, 1, 0)),
        // EL2 (op0=3, op1=4).
        ("SCTLR_EL2", mrs(3, 4, 1, 0, 0)),
        ("TTBR0_EL2", mrs(3, 4, 2, 0, 0)),
        ("TTBR1_EL2", mrs(3, 4, 2, 0, 1)),
        ("TCR_EL2", mrs(3, 4, 2, 0, 2)),
        ("ESR_EL2", mrs(3, 4, 5, 2, 0)),
        ("FAR_EL2", mrs(3, 4, 6, 0, 0)),
        ("MAIR_EL2", mrs(3, 4, 10, 2, 0)),
        ("VBAR_EL2", mrs(3, 4, 12, 0, 0)),
        // EL3 (op0=3, op1=6).
        ("SCTLR_EL3", mrs(3, 6, 1, 0, 0)),
        ("TTBR0_EL3", mrs(3, 6, 2, 0, 0)),
        ("TCR_EL3", mrs(3, 6, 2, 0, 2)),
        ("ESR_EL3", mrs(3, 6, 5, 2, 0)),
        ("FAR_EL3", mrs(3, 6, 6, 0, 0)),
        ("MAIR_EL3", mrs(3, 6, 10, 2, 0)),
        ("VBAR_EL3", mrs(3, 6, 12, 0, 0)),
        // EL0 counters (op0=3, op1=3, CRn=14).
        ("CNTFRQ_EL0", mrs(3, 3, 14, 0, 0)),
        ("CNTPCT_EL0", mrs(3, 3, 14, 0, 1)),
        ("CNTVCT_EL0", mrs(3, 3, 14, 0, 2)),
        ("CNTP_TVAL_EL0", mrs(3, 3, 14, 2, 0)),
        ("CNTP_CTL_EL0", mrs(3, 3, 14, 2, 1)),
        ("CNTV_TVAL_EL0", mrs(3, 3, 14, 3, 0)),
        ("CNTV_CTL_EL0", mrs(3, 3, 14, 3, 1)),
    ];

    assert_eq!(
        documented.len(),
        SPR_NAMES.len(),
        "test must cover every row"
    );

    for (name, encoding) in documented {
        assert_eq!(spr_address(name), Some(encoding), "name {name}");
    }
}

#[test]
fn unknown_spr_names_are_not_guessed() {
    // `ELR_EL1` and `SPSR_EL1` are named in guidance text but are not table
    // rows, so they must not be assigned guessed addresses (tool-spec
    // §AArch64 SPR 表: "do not guess SPR addresses"). `CurrentEL` is
    // deliberately unreadable.
    for name in [
        "ELR_EL1",
        "SPSR_EL1",
        "TTBR1_EL3",
        "CurrentEL",
        "X0",
        "BOGUS",
        "",
    ] {
        assert_eq!(spr_address(name), None, "name {name}");
    }
}

#[test]
fn spr_table_has_every_documented_row_exactly_once() {
    // 16 EL1 rows + 8 EL2 rows + 7 EL3 rows + 7 EL0 counter rows.
    assert_eq!(SPR_NAMES.len(), 38);

    for (name, address, _) in SPR_NAMES {
        assert_eq!(spr_address(name), Some(*address), "name {name}");
        assert_eq!(
            *name,
            name.to_ascii_uppercase(),
            "name {name} is not uppercase"
        );
    }

    let mut names: Vec<&str> = SPR_NAMES.iter().map(|(name, _, _)| *name).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), SPR_NAMES.len(), "duplicate SPR name in table");
}

#[test]
fn spr_table_rows_carry_the_documented_byte_widths() {
    for (name, address, bytes) in SPR_NAMES {
        assert_eq!(spr_entry(name), Some((*address, *bytes)), "name {name}");
        assert!(
            *bytes == 4 || *bytes == 8,
            "name {name} has unexpected width {bytes}"
        );
    }

    // Spot checks against the tool-spec table's 32-bit (l) and 64-bit (q)
    // rows.
    assert_eq!(spr_entry("ESR_EL1"), Some((0x30520, 4)));
    assert_eq!(spr_entry("FAR_EL1"), Some((0x30600, 8)));
    assert_eq!(spr_entry("AFSR0_EL1"), Some((0x30510, 8)));
    assert_eq!(spr_entry("CPACR_EL1"), Some((0x30102, 4)));
    assert_eq!(spr_entry("CNTV_TVAL_EL0"), Some((0x33E30, 4)));
}

#[test]
fn encode_read_rejects_names_too_long_for_the_u16_length() {
    let mut writer = Writer::new();
    let error = Register::encode_read(&"r".repeat(70_000), RegisterWidth::R32, None, &mut writer)
        .expect_err("an oversized name must be rejected, not wrapped");
    assert!(
        error.to_string().contains("not supported"),
        "unexpected error: {error}"
    );
}
