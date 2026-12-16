// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the register tools' pure helpers.
//!
//! The handlers themselves need a live RCL connection; everything that can be
//! checked without a debugger is exposed as a pure function: the AArch64
//! alias/SPR lookup, the unit-classification table, the value decoders, and
//! the frozen note/message builders. The empty-client path and the registry
//! are covered by `tests/tools_symbol_variable.rs` for all eleven Task 17
//! handlers.

use serde_json::{Value, json};

use lauterbach_trace32_mcp::error::Error;
use lauterbach_trace32_mcp::model::{
    RegisterWidth, normalize_register_name, spr_address, spr_entry,
};
use lauterbach_trace32_mcp::tools::register::{
    CURRENT_EL_MESSAGE, RegisterUnit, core_echo, decode_integer_value, decode_register_value,
    encode_register_value, fp_note, next_register_name, register_list_expression, register_object,
    resolve_core, send_core, spr_note, spr_read_expression, unit_from_probes,
};

#[test]
fn fp_is_the_only_aarch64_alias_and_normalizes_to_x29() {
    for input in ["FP", "fp", " Fp ", "\tfp\n"] {
        assert_eq!(
            normalize_register_name(input).as_deref(),
            Some("X29"),
            "input {input:?}"
        );
    }
    // X29 itself is not an alias: it is the real register name.
    for input in [
        "X29", "x29", " X29 ", "PC", "SP", "X30", "ESR_EL1", "", "  ",
    ] {
        assert_eq!(normalize_register_name(input), None, "input {input:?}");
    }
}

#[test]
fn spr_lookup_reports_the_documented_address_and_byte_width() {
    assert_eq!(spr_entry("ESR_EL1"), Some((0x30520, 4)));
    assert_eq!(spr_entry("  far_el1\t"), Some((0x30600, 8)));
    assert_eq!(spr_entry("SCTLR_EL1"), Some((0x30100, 4)));
    assert_eq!(spr_entry("AFSR0_EL1"), Some((0x30510, 8)));
    assert_eq!(spr_entry("VBAR_EL1"), Some((0x30C00, 8)));
    assert_eq!(spr_entry("MIDR_EL1"), Some((0x30000, 4)));
    assert_eq!(spr_entry("CNTPCT_EL0"), Some((0x33E01, 8)));
    assert_eq!(spr_entry("CNTP_CTL_EL0"), Some((0x33E21, 4)));
    assert_eq!(spr_entry("CurrentEL"), None);
    assert_eq!(spr_entry("ELR_EL1"), None);
    // The compatibility helper keeps the same address-only view.
    assert_eq!(spr_address("ESR_EL1"), Some(0x30520));
    assert_eq!(spr_address("CurrentEL"), None);
}

#[test]
fn spr_read_expressions_choose_l_or_q_and_pad_to_five_uppercase_digits() {
    assert_eq!(spr_read_expression(0x30520, 4), "d.l(spr:0x30520)");
    assert_eq!(spr_read_expression(0x30600, 8), "d.q(spr:0x30600)");
    assert_eq!(spr_read_expression(0x123, 4), "d.l(spr:0x00123)");
    assert_eq!(spr_read_expression(0x30C00, 8), "d.q(spr:0x30C00)");
}

#[test]
fn spr_note_embeds_the_expression_verbatim() {
    // Without an explicit core the read follows the focus and the note
    // invites the caller to pass `core`.
    assert_eq!(
        spr_note("d.l(spr:0x30520)", None),
        "AArch64 system registers are not in the T32 register window (CPU/FPU/VPU only); \
         read via the SPR access class: d.l(spr:0x30520) (SPR address = MRS encoding \
         op0<<16|op1<<12|CRn<<8|CRm<<4|op2). The SPR read follows PowerView's current core \
         focus; pass `core` to read a specific core."
    );
    // An explicit core is honored by a temporary focus switch, so the note
    // must say so instead of claiming `core` is echoed only.
    assert_eq!(
        spr_note("d.l(spr:0x30520)", Some(1)),
        "AArch64 system registers are not in the T32 register window (CPU/FPU/VPU only); \
         read via the SPR access class: d.l(spr:0x30520) (SPR address = MRS encoding \
         op0<<16|op1<<12|CRn<<8|CRm<<4|op2). The SPR read follows PowerView's core focus, \
         so the explicit `core` is honored by temporarily switching the focus and \
         restoring it afterwards."
    );
}

#[test]
fn spr_write_note_matches_the_read_note_variants() {
    use lauterbach_trace32_mcp::tools::register::spr_write_note;
    assert_eq!(
        spr_write_note("d.l(spr:0x30520):0x2A", None),
        "AArch64 system registers are not in the T32 register window (CPU/FPU/VPU only); \
         written via the SPR access class: d.l(spr:0x30520):0x2A (SPR address = MRS \
         encoding op0<<16|op1<<12|CRn<<8|CRm<<4|op2). The SPR write follows PowerView's \
         current core focus; pass `core` to write a specific core."
    );
    assert_eq!(
        spr_write_note("d.l(spr:0x30520):0x2A", Some(1)),
        "AArch64 system registers are not in the T32 register window (CPU/FPU/VPU only); \
         written via the SPR access class: d.l(spr:0x30520):0x2A (SPR address = MRS \
         encoding op0<<16|op1<<12|CRn<<8|CRm<<4|op2). The SPR write follows PowerView's \
         core focus, so the explicit `core` is honored by temporarily switching the focus \
         and restoring it afterwards."
    );
}

#[test]
fn focus_values_decode_from_numbers_and_dotted_text() {
    // The wire result of CORE() is a decimal with one trailing dot; the
    // practice decoder turns "0." into the number 0, but the raw string
    // spelling must decode as well.
    use lauterbach_trace32_mcp::tools::register::focus_from_value;
    assert_eq!(focus_from_value(&json!(0)), Some(0));
    assert_eq!(focus_from_value(&json!(1)), Some(1));
    assert_eq!(focus_from_value(&json!("0.")), Some(0));
    assert_eq!(focus_from_value(&json!("12.")), Some(12));
    // Cores above i16::MAX, non-numeric text, and other JSON types are not
    // a usable focus and must not silently become 0.
    assert_eq!(focus_from_value(&json!(40000)), None);
    assert_eq!(focus_from_value(&json!("-1")), None);
    assert_eq!(focus_from_value(&json!("current")), None);
    assert_eq!(focus_from_value(&json!("")), None);
    assert_eq!(focus_from_value(&json!(true)), None);
    assert_eq!(focus_from_value(&json!(null)), None);
    assert_eq!(focus_from_value(&json!({"core": 0})), None);
}

#[test]
fn fp_note_names_the_requested_spelling_and_the_real_register() {
    assert_eq!(
        fp_note("FP"),
        "FP is the AArch64 alias of X29 (frame pointer) — the same physical register; \
         the T32 register window only lists X29."
    );
    assert_eq!(
        fp_note("fp"),
        "fp is the AArch64 alias of X29 (frame pointer) — the same physical register; \
         the T32 register window only lists X29."
    );
}

#[test]
fn current_el_message_is_the_frozen_conclusion() {
    assert_eq!(
        CURRENT_EL_MESSAGE,
        "CurrentEL is not exposed by this TRACE32/per through either the register window \
         or the SPR access class (architecture MRS encoding S3_0_C4_C2_2 = 0x30422). Read \
         ESR_EL1 / FAR_EL1 / ELR_EL1 / SPSR_EL1, or the CPSR.M field, to determine the \
         exception level."
    );
}

#[test]
fn unit_classification_tries_fpu_first_then_vpu_then_cpu() {
    assert_eq!(unit_from_probes(false, false), RegisterUnit::Cpu);
    assert_eq!(unit_from_probes(true, false), RegisterUnit::Fpu);
    assert_eq!(unit_from_probes(true, true), RegisterUnit::Fpu);
    assert_eq!(unit_from_probes(false, true), RegisterUnit::Vpu);

    assert_eq!(RegisterUnit::Cpu.as_str(), "CPU");
    assert_eq!(RegisterUnit::Fpu.as_str(), "FPU");
    assert_eq!(RegisterUnit::Vpu.as_str(), "VPU");
    assert_eq!(RegisterUnit::Spr.as_str(), "SPR");
}

#[test]
fn integer_values_decode_little_endian_with_a_low_64_bit_fallback() {
    assert_eq!(
        decode_integer_value(RegisterWidth::R32, &[0x78, 0x56, 0x34, 0x12]),
        0x1234_5678
    );
    assert_eq!(
        decode_integer_value(
            RegisterWidth::R64,
            &[0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11]
        ),
        0x1122_3344_5566_7788
    );
    // Wider registers contribute only their low 64 bits.
    let wide = [
        0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01, 0xff, 0xfe, 0xfd, 0xfc, 0xfb, 0xfa, 0xf9,
        0xf8,
    ];
    assert_eq!(
        decode_integer_value(RegisterWidth::R128, &wide),
        0x0102_0304_0506_0708
    );
}

#[test]
fn cpu_and_vpu_values_are_unsigned_integers() {
    assert_eq!(
        decode_register_value(RegisterUnit::Cpu, RegisterWidth::R32, &[0xff; 4]),
        json!(u32::MAX)
    );
    assert_eq!(
        decode_register_value(RegisterUnit::Vpu, RegisterWidth::R64, &[0xff; 8]),
        json!(u64::MAX)
    );
    // A short buffer is zero-padded on the right rather than panicking.
    assert_eq!(
        decode_register_value(RegisterUnit::Cpu, RegisterWidth::R64, &[0x34, 0x12]),
        json!(0x1234)
    );
}

#[test]
fn fpu_values_use_f32_for_r32_and_f64_for_r64() {
    let f32_bytes = 1.5f32.to_le_bytes();
    assert_eq!(
        decode_register_value(RegisterUnit::Fpu, RegisterWidth::R32, &f32_bytes),
        json!(1.5)
    );

    let f64_bytes = (-2.25f64).to_le_bytes();
    assert_eq!(
        decode_register_value(RegisterUnit::Fpu, RegisterWidth::R64, &f64_bytes),
        json!(-2.25)
    );
}

#[test]
fn non_finite_fpu_values_become_null() {
    assert_eq!(
        decode_register_value(
            RegisterUnit::Fpu,
            RegisterWidth::R32,
            &f32::NAN.to_le_bytes()
        ),
        Value::Null
    );
    assert_eq!(
        decode_register_value(
            RegisterUnit::Fpu,
            RegisterWidth::R64,
            &f64::INFINITY.to_le_bytes()
        ),
        Value::Null
    );
    assert_eq!(
        decode_register_value(
            RegisterUnit::Fpu,
            RegisterWidth::R64,
            &f64::NEG_INFINITY.to_le_bytes()
        ),
        Value::Null
    );
}

#[test]
fn other_fpu_widths_fall_back_to_the_integer_value() {
    let mut bytes = vec![1, 0, 0, 0, 0, 0, 0, 0];
    bytes.resize(RegisterWidth::R128.byte_len(), 0);
    assert_eq!(
        decode_register_value(RegisterUnit::Fpu, RegisterWidth::R128, &bytes),
        json!(1)
    );
}

#[test]
fn register_objects_use_value_for_integer_units_and_fvalue_for_fpu() {
    assert_eq!(
        register_object(Some("PC"), RegisterUnit::Cpu, Some(0), json!(389504)),
        json!({"core": 0, "name": "PC", "unit": "CPU", "value": 389504})
    );
    assert_eq!(
        register_object(Some("F0"), RegisterUnit::Fpu, None, json!(1.5)),
        json!({"fvalue": 1.5, "name": "F0", "unit": "FPU"})
    );
    assert_eq!(
        register_object(Some("VR0"), RegisterUnit::Vpu, Some(-1), json!(7)),
        json!({"core": -1, "name": "VR0", "unit": "VPU", "value": 7})
    );
}

#[test]
fn register_objects_omit_the_name_when_the_target_did_not_return_one() {
    // The wire object carried no `NM` tag, so the name is unknown to the
    // decoder. The read handler layer falls back to the requested name
    // (live-observed 2026-12-16: R.2023.02 register objects never carry
    // `NM`); the pure helper still omits the field when handed `None`. The
    // unit is derived from the PRACTICE probes (the wire has no unit tag),
    // so it stays in the result.
    assert_eq!(
        register_object(None, RegisterUnit::Cpu, Some(0), json!(389504)),
        json!({"core": 0, "unit": "CPU", "value": 389504})
    );
    assert_eq!(
        register_object(None, RegisterUnit::Fpu, None, json!(1.5)),
        json!({"fvalue": 1.5, "unit": "FPU"})
    );
}

#[test]
fn register_list_expressions_quote_the_previous_name() {
    assert_eq!(register_list_expression(""), "Register.LIST(\"\")");
    assert_eq!(register_list_expression("R0"), "Register.LIST(\"R0\")");
    assert_eq!(register_list_expression("PC"), "Register.LIST(\"PC\")");
}

#[test]
fn register_list_names_must_be_non_empty_text() {
    assert_eq!(next_register_name(&json!("R0")), Some("R0".to_owned()));
    assert_eq!(next_register_name(&json!("  R0  ")), Some("R0".to_owned()));
    assert_eq!(next_register_name(&json!(5)), Some("5".to_owned()));
    assert_eq!(next_register_name(&json!("")), None);
    assert_eq!(next_register_name(&json!("   ")), None);
    assert_eq!(next_register_name(&json!(null)), None);
    assert_eq!(next_register_name(&json!(true)), None);
    assert_eq!(next_register_name(&json!({"name": "R0"})), None);
}

#[test]
fn core_selection_sends_only_non_negative_values_but_always_echoes_the_argument() {
    assert_eq!(send_core(None), None);
    assert_eq!(send_core(Some(-1)), None);
    assert_eq!(send_core(Some(0)), Some(0));
    assert_eq!(send_core(Some(32767)), Some(32767));

    // An explicit argument wins over the core decoded from the register.
    assert_eq!(core_echo(Some(-1), Some(3)), Some(-1));
    assert_eq!(core_echo(Some(2), Some(3)), Some(2));
    assert_eq!(core_echo(None, Some(3)), Some(3));
    assert_eq!(core_echo(None, None), None);
}

#[test]
fn core_resolution_treats_negatives_as_absent_and_rejects_values_above_i16_max() {
    // Absent and negative values mean "no explicit core" (never sent).
    assert_eq!(resolve_core(None).expect("absent core must resolve"), None);
    assert_eq!(
        resolve_core(Some(-1)).expect("negative core must resolve"),
        None
    );
    assert_eq!(
        resolve_core(Some(-70000)).expect("negative core must resolve"),
        None
    );

    // The valid wire range is 0..=32767, with no silent truncation.
    assert_eq!(
        resolve_core(Some(0)).expect("zero core must resolve"),
        Some(0)
    );
    assert_eq!(
        resolve_core(Some(32767)).expect("i16::MAX core must resolve"),
        Some(32767)
    );
    for value in [32768, 65536, 70000, i64::MAX] {
        match resolve_core(Some(value)) {
            Err(Error::InvalidArgument(message)) => {
                assert_eq!(
                    message, "register tools require 'core' between 0 and 32767",
                    "value {value}"
                )
            }
            other => panic!("expected InvalidArgument for {value}, got {other:?}"),
        }
    }
}

#[test]
fn write_encoding_for_cpu_uses_twos_complement_little_endian_integers() {
    let (bytes, written) = encode_register_value(RegisterUnit::Cpu, RegisterWidth::R32, &json!(-1))
        .expect("negative CPU value must encode");
    assert_eq!(bytes, vec![0xff, 0xff, 0xff, 0xff]);
    assert_eq!(written, json!(u32::MAX));

    let (bytes, written) = encode_register_value(
        RegisterUnit::Cpu,
        RegisterWidth::R64,
        &json!(0x1122_3344_5566_7788u64),
    )
    .expect("R64 value must encode");
    assert_eq!(bytes, 0x1122_3344_5566_7788u64.to_le_bytes().to_vec());
    assert_eq!(written, json!(0x1122_3344_5566_7788u64));

    // The two's-complement range of a 32-bit register is -2^31..=2^32-1;
    // values outside it are rejected instead of silently wrapping.
    let (bytes, written) =
        encode_register_value(RegisterUnit::Cpu, RegisterWidth::R32, &json!(u32::MAX))
            .expect("u32::MAX must encode into R32");
    assert_eq!(bytes, vec![0xff, 0xff, 0xff, 0xff]);
    assert_eq!(written, json!(u32::MAX));

    // u64::MAX fits a 64-bit register.
    let (bytes, _) = encode_register_value(RegisterUnit::Cpu, RegisterWidth::R64, &json!(u64::MAX))
        .expect("u64::MAX must encode into R64");
    assert_eq!(bytes, u64::MAX.to_le_bytes().to_vec());

    for (value, width) in [
        (json!(4_294_967_296i64), RegisterWidth::R32),
        (json!(-2_147_483_649i64), RegisterWidth::R32),
        (json!(u64::MAX), RegisterWidth::R32),
        (json!(i64::MIN), RegisterWidth::R32),
    ] {
        match encode_register_value(RegisterUnit::Cpu, width, &value) {
            Err(Error::InvalidArgument(message)) => {
                assert!(
                    message.starts_with("value ") && message.contains("out of range"),
                    "unexpected message for {value}: {message}"
                );
            }
            other => panic!("expected out-of-range error for {value}, got {other:?}"),
        }
    }

    // CPU/VPU accept integer JSON values only: integral floats, fractional
    // floats, strings, booleans, and null all produce the frozen message.
    for value in [
        json!(5.0),
        json!(5.5),
        json!(-0.0),
        json!("5"),
        json!(true),
        json!(null),
    ] {
        match encode_register_value(RegisterUnit::Cpu, RegisterWidth::R32, &value) {
            Err(Error::InvalidArgument(message)) => {
                assert_eq!(message, "expected an integer", "value {value}")
            }
            other => panic!("expected InvalidArgument for {value}, got {other:?}"),
        }
        match encode_register_value(RegisterUnit::Vpu, RegisterWidth::R64, &value) {
            Err(Error::InvalidArgument(message)) => {
                assert_eq!(message, "expected an integer", "value {value}")
            }
            other => panic!("expected InvalidArgument for {value}, got {other:?}"),
        }
    }
}

#[test]
fn write_encoding_for_fpu_uses_f32_or_f64_and_range_checks() {
    let (bytes, written) =
        encode_register_value(RegisterUnit::Fpu, RegisterWidth::R32, &json!(1.5))
            .expect("f32 value must encode");
    assert_eq!(bytes, 1.5f32.to_le_bytes().to_vec());
    assert_eq!(written, json!(1.5));

    let (bytes, written) =
        encode_register_value(RegisterUnit::Fpu, RegisterWidth::R64, &json!(-2.25))
            .expect("f64 value must encode");
    assert_eq!(bytes, (-2.25f64).to_le_bytes().to_vec());
    assert_eq!(written, json!(-2.25));

    match encode_register_value(RegisterUnit::Fpu, RegisterWidth::R32, &json!(1e300)) {
        Err(Error::InvalidArgument(message)) => {
            assert_eq!(message, "value out of range for 'float' (±3.4028235e38)")
        }
        other => panic!("expected the frozen float range error, got {other:?}"),
    }

    for value in [json!("1.5"), json!(true)] {
        match encode_register_value(RegisterUnit::Fpu, RegisterWidth::R32, &value) {
            Err(Error::InvalidArgument(message)) => {
                assert_eq!(message, "expected a float", "value {value}")
            }
            other => panic!("expected InvalidArgument for {value}, got {other:?}"),
        }
    }
}

#[test]
fn write_encoding_rejects_widths_above_64_bits_as_a_register_error() {
    for width in [
        RegisterWidth::R128,
        RegisterWidth::R256,
        RegisterWidth::R512,
    ] {
        match encode_register_value(RegisterUnit::Cpu, width, &json!(1)) {
            Err(Error::Register(message)) => {
                assert!(
                    message.contains("only 32-bit and 64-bit registers"),
                    "unexpected message: {message}"
                );
            }
            other => panic!("expected RegisterError for {width}, got {other:?}"),
        }
    }
}
