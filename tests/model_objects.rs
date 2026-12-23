// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the breakpoint, symbol, variable, and macro models.
//!
//! The wire layouts come from `docs/protocol-spec.md` §5.3–§5.6 and the
//! official Remote API encoder/parser pair (`streamBreakpointParams`,
//! `extractBreakpointParams`, `streamSymbolParams`, `extractSymbolParams`).
//! The breakpoint display text is frozen by `docs/tool-spec.md`; the variable
//! and macro primitives are the object-codec building blocks used by the tool
//! layer (the tool paths themselves use other PRACTICE mechanisms).

use lauterbach_trace32_mcp::error::Error;
use lauterbach_trace32_mcp::model::{
    Address, Breakpoint, BreakpointImpl, BreakpointKind, Symbol, macro_decode, macro_request,
    symbol_by_address_request, symbol_name_from_response, symbol_name_request, variable_decode,
    variable_request,
};
use lauterbach_trace32_mcp::wire::{Reader, Writer};
use serde_json::json;

// ---------------------------------------------------------------------------
// Breakpoints
// ---------------------------------------------------------------------------

fn address(value: u64) -> Address {
    Address {
        access: None,
        machine: None,
        space: None,
        value,
    }
}

fn breakpoint(kind: BreakpointKind, imp: BreakpointImpl, size: Option<u64>) -> Breakpoint {
    Breakpoint {
        address: address(0x0800_0100),
        kind,
        imp,
        size,
        action: 1,
        enabled: true,
        core: None,
    }
}

fn encode(bp: &Breakpoint) -> Vec<u8> {
    let mut writer = Writer::new();
    bp.encode(&mut writer).unwrap();
    writer.into_inner()
}

fn assert_decode_error(bytes: &[u8]) {
    match Breakpoint::decode(&mut Reader::new(bytes)) {
        Err(Error::InvalidArgument(_)) => {}
        other => panic!("expected InvalidArgument for {bytes:02x?}, got {other:?}"),
    }
}

#[test]
fn breakpoint_encodes_the_full_block_from_the_spec_example() {
    // A64 address 0x1000, size 4, PROGRAM/SOFT, action STOP, enabled. The
    // address block is A64 in this encoder (type 3), so the `hh` offset is
    // the block length including the final `XX` (official
    // `streamBreakpointParams` writes `index - startindex` after `XX`).
    let bp = Breakpoint {
        address: address(0x1000),
        kind: BreakpointKind::Program,
        imp: BreakpointImpl::Soft,
        size: Some(4),
        action: 1,
        enabled: true,
        core: None,
    };
    assert_eq!(
        encode(&bp),
        vec![
            0x68, 0x68, 0x34, 0x00, // "hh" + block length including "XX" (52)
            0x41, 0x44, // "AD"
            0x03, 0x00, // A64
            0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // 0x1000
            0x58, 0x58, // address block "XX"
            0x53, 0x5a, // "SZ"
            0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // 4
            0x54, 0x59, // "TY"
            0x01, 0x00, 0x00, 0x00, // PROGRAM
            0x49, 0x4d, // "IM"
            0x01, 0x00, 0x00, 0x00, // SOFT
            0x43, 0x41, // "CA"
            0x01, 0x00, 0x00, 0x00, // action 1
            0x45, 0x4e, // "EN"
            0x01, 0x00, // enabled
            0x58, 0x58, // "XX"
        ]
    );
}

#[test]
fn breakpoint_encodes_every_kind_and_implementation() {
    // Without an access class and with a fixed A64 address block, the tag
    // positions are stable: TY value at 30..34, IM value at 36..40.
    let kinds = [
        (BreakpointKind::Program, 1u32),
        (BreakpointKind::Read, 2),
        (BreakpointKind::Write, 4),
        (BreakpointKind::ReadWrite, 6),
    ];
    let impls = [
        (BreakpointImpl::Auto, 0u32),
        (BreakpointImpl::Soft, 1),
        (BreakpointImpl::OnChip, 2),
        (BreakpointImpl::Hard, 4),
        (BreakpointImpl::Mark, 8),
    ];

    for (kind, kind_code) in kinds {
        for (imp, imp_code) in impls {
            let bytes = encode(&breakpoint(kind, imp, None));
            assert_eq!(&bytes[28..30], b"TY", "TY tag for {kind:?}/{imp:?}");
            assert_eq!(
                &bytes[30..34],
                &kind_code.to_le_bytes(),
                "kind code for {kind:?}/{imp:?}"
            );
            assert_eq!(&bytes[34..36], b"IM", "IM tag for {kind:?}/{imp:?}");
            assert_eq!(
                &bytes[36..40],
                &imp_code.to_le_bytes(),
                "impl code for {kind:?}/{imp:?}"
            );
        }
    }
}

#[test]
fn breakpoint_encodes_absent_size_as_zero_and_optional_core() {
    let mut bp = breakpoint(BreakpointKind::Read, BreakpointImpl::OnChip, None);
    bp.address = Address {
        access: Some("D".to_owned()),
        machine: None,
        space: None,
        value: 0x2000,
    };
    bp.core = Some(2);
    bp.enabled = false;

    let bytes = encode(&bp);
    assert_eq!(&bytes[24..26], b"SZ");
    assert_eq!(&bytes[26..34], &0u64.to_le_bytes());

    // The access-class A64 block is 18 bytes long, so the positions shift by
    // six bytes relative to the bare-address case. `CO` carries a `u32`, as
    // in the official `streamBreakpointParams` encoder (§5.3).
    assert_eq!(&bytes[52..54], b"EN");
    assert_eq!(&bytes[54..56], &0u16.to_le_bytes());
    assert_eq!(&bytes[56..58], b"CO");
    assert_eq!(&bytes[58..62], &2u32.to_le_bytes());
    assert_eq!(&bytes[62..64], b"XX");
    // "XX" begins at 62 and closes the block: the `hh` offset is the block
    // length including "XX" (62 + 2).
    assert_eq!(&bytes[2..4], &64u16.to_le_bytes());
}

#[test]
fn breakpoint_encode_offset_is_relative_to_the_block_start() {
    let bp = breakpoint(BreakpointKind::Program, BreakpointImpl::Auto, Some(1));
    let mut writer = Writer::new();
    writer.bytes(&[0xde, 0xad]); // pretend a message prefix precedes the block
    bp.encode(&mut writer).unwrap();
    let bytes = writer.into_inner();

    let block = &bytes[2..];
    assert_eq!(&block[0..2], b"hh");
    assert_eq!(&block[2..4], &52u16.to_le_bytes());
    assert_eq!(&block[50..52], b"XX");
}

#[test]
fn breakpoint_decode_reads_an_a32_block_and_tolerates_a_missing_xx() {
    // The protocol-spec §5.3 example block (without the RCL prefix) as T32
    // may return it: an A32 address plus every field.
    let mut block = vec![
        0x68, 0x68, 0x2c, 0x00, // "hh" + offset (unused by the sequential decoder)
        0x41, 0x44, // "AD"
        0x02, 0x00, 0x00, 0x10, 0x00, 0x00, // A32 0x1000
        0x58, 0x58, // address block "XX"
        0x53, 0x5a, // "SZ"
        0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // 4
        0x54, 0x59, // "TY"
        0x01, 0x00, 0x00, 0x00, // PROGRAM
        0x49, 0x4d, // "IM"
        0x01, 0x00, 0x00, 0x00, // SOFT
        0x43, 0x41, // "CA"
        0x01, 0x00, 0x00, 0x00, // action
        0x45, 0x4e, // "EN"
        0x01, 0x00, // enabled
    ];
    // No final "XX": older TRACE32 responses are accepted.
    let decoded = Breakpoint::decode(&mut Reader::new(&block)).expect("missing XX is tolerated");
    assert_eq!(decoded.address, address(0x1000));
    assert_eq!(decoded.kind, BreakpointKind::Program);
    assert_eq!(decoded.imp, BreakpointImpl::Soft);
    assert_eq!(decoded.size, Some(4));
    assert_eq!(decoded.action, 1);
    assert!(decoded.enabled);
    assert_eq!(decoded.core, None);

    // Appending the terminator plus trailing bytes still stops at "XX".
    block.extend_from_slice(b"XXjunk");
    let decoded = Breakpoint::decode(&mut Reader::new(&block)).expect("XX ends the block");
    assert_eq!(decoded.address, address(0x1000));
}

#[test]
fn breakpoint_encode_decode_round_trip() {
    let bp = Breakpoint {
        address: Address {
            access: Some("D".to_owned()),
            machine: None,
            space: None,
            value: 0x2000,
        },
        kind: BreakpointKind::ReadWrite,
        imp: BreakpointImpl::Hard,
        size: None,
        action: 0,
        enabled: false,
        core: Some(1),
    };
    let bytes = encode(&bp);
    let decoded = Breakpoint::decode(&mut Reader::new(&bytes)).expect("round trip decodes");
    // The access class survives; machine/space are not encoded by the address
    // block (see `Address::encode`).
    assert_eq!(decoded.address.access.as_deref(), Some("D"));
    assert_eq!(decoded.address.value, 0x2000);
    assert_eq!(decoded.kind, BreakpointKind::ReadWrite);
    assert_eq!(decoded.imp, BreakpointImpl::Hard);
    // The wire always carries "SZ"; absent sizes encode as zero and decode
    // back as `Some(0)`.
    assert_eq!(decoded.size, Some(0));
    assert_eq!(decoded.action, 0);
    assert!(!decoded.enabled);
    assert_eq!(decoded.core, Some(1));
}

#[test]
fn breakpoint_decode_rejects_unknown_or_missing_fields() {
    // An unknown tag desynchronises the stream, so it is an error.
    let mut block = vec![0x68, 0x68, 0x00, 0x00];
    block.extend_from_slice(b"ZZ");
    block.extend_from_slice(b"XX");
    assert_decode_error(&block);

    // Unknown type and implementation codes are not guessed.
    for (tag, value) in [(b"TY", 3u32), (b"TY", 0), (b"IM", 3), (b"IM", 16)] {
        let mut block = vec![0x68, 0x68, 0x00, 0x00, 0x41, 0x44];
        block.extend_from_slice(&[0x03, 0x00]);
        block.extend_from_slice(&0x1000u64.to_le_bytes());
        block.extend_from_slice(b"XX");
        block.extend_from_slice(tag);
        block.extend_from_slice(&value.to_le_bytes());
        block.extend_from_slice(b"XX");
        assert_decode_error(&block);
    }

    // A block without the mandatory address, type, or implementation tag is
    // rejected rather than defaulted.
    assert_decode_error(&[0x58, 0x58]);
    let mut address_only = vec![0x41, 0x44, 0x03, 0x00];
    address_only.extend_from_slice(&0x1000u64.to_le_bytes());
    address_only.extend_from_slice(b"XX");
    assert_decode_error(&address_only);
}

#[test]
fn breakpoint_decode_reports_truncation_without_panicking() {
    for length in 0..4 {
        let block = [0x68, 0x68, 0x2e, 0x00];
        assert_decode_error(&block[..length]);
    }

    // A complete prefix whose address block is cut short.
    assert_decode_error(&[0x68, 0x68, 0x00, 0x00, 0x41, 0x44, 0x03, 0x00]);
    // A partial tag.
    assert_decode_error(&[0x68, 0x68, 0x00, 0x00, 0x41]);
    // A type tag without its u32 value.
    let mut block = vec![0x41, 0x44, 0x03, 0x00];
    block.extend_from_slice(&0x1000u64.to_le_bytes());
    block.extend_from_slice(b"XX");
    block.extend_from_slice(b"TY\x01");
    assert_decode_error(&block);
}

#[test]
fn breakpoint_display_matches_the_frozen_text() {
    // Exact text from `docs/tool-spec.md` (`set_breakpoint` result).
    let bp = breakpoint(BreakpointKind::Program, BreakpointImpl::Auto, None);
    assert_eq!(
        bp.display(),
        "address: 0x08000100, size: None, type_: PROGRAM, impl: AUTO, action: NONE, core: None, enabled: True"
    );

    // Every kind and implementation rendering.
    let expected = [
        (BreakpointKind::Program, "PROGRAM"),
        (BreakpointKind::Read, "READ"),
        (BreakpointKind::Write, "WRITE"),
        (BreakpointKind::ReadWrite, "RW"),
    ];
    for (kind, text) in expected {
        let bp = breakpoint(kind, BreakpointImpl::Auto, Some(1));
        assert_eq!(
            bp.display(),
            format!(
                "address: 0x08000100, size: 1, type_: {text}, impl: AUTO, action: NONE, core: None, enabled: True"
            )
        );
    }

    let expected = [
        (BreakpointImpl::Auto, "AUTO"),
        (BreakpointImpl::Soft, "SOFT"),
        (BreakpointImpl::OnChip, "ONCHIP"),
        (BreakpointImpl::Hard, "HARD"),
        (BreakpointImpl::Mark, "MARK"),
    ];
    for (imp, text) in expected {
        let bp = breakpoint(BreakpointKind::Program, imp, None);
        assert_eq!(
            bp.display(),
            format!(
                "address: 0x08000100, size: None, type_: PROGRAM, impl: {text}, action: NONE, core: None, enabled: True"
            )
        );
    }

    // `action` is frozen to NONE regardless of the decoded value; core and
    // enabled use Rust's Debug-style True/False.
    let mut bp = breakpoint(BreakpointKind::Write, BreakpointImpl::OnChip, Some(8));
    bp.action = 7;
    bp.core = Some(3);
    bp.enabled = false;
    assert_eq!(
        bp.display(),
        "address: 0x08000100, size: 8, type_: WRITE, impl: ONCHIP, action: NONE, core: 3, enabled: False"
    );
}

// ---------------------------------------------------------------------------
// Symbols
// ---------------------------------------------------------------------------

fn encode_symbol_name(name: &str) -> Vec<u8> {
    encode_symbol_name_bytes(b"NM", name.as_bytes())
}

fn encode_symbol_name_bytes(tag: &[u8; 2], bytes: &[u8]) -> Vec<u8> {
    let mut writer = Writer::new();
    writer.bytes(tag);
    let unpadded = bytes.len() + 1;
    let padded = unpadded + (unpadded % 2);
    writer.u16_le(padded as u16);
    writer.bytes(bytes);
    writer.u8(0);
    if padded > unpadded {
        writer.u8(0);
    }
    writer.into_inner()
}

#[test]
fn symbol_name_request_writes_the_padded_nm_block() {
    assert_eq!(
        symbol_name_request("main").unwrap(),
        vec![
            0x4e, 0x4d, 0x06, 0x00, // "NM", length "main" + NUL + pad
            0x6d, 0x61, 0x69, 0x6e, 0x00, 0x00, // "main\0\0"
            0x58, 0x58, // "XX"
        ]
    );
    // An odd-length name needs no padding after its NUL.
    assert_eq!(
        symbol_name_request("f").unwrap(),
        vec![0x4e, 0x4d, 0x02, 0x00, 0x66, 0x00, 0x58, 0x58]
    );
    // A seven-byte name plus NUL is already even.
    assert_eq!(
        symbol_name_request("counter").unwrap(),
        vec![
            0x4e, 0x4d, 0x08, 0x00, 0x63, 0x6f, 0x75, 0x6e, 0x74, 0x65, 0x72, 0x00, 0x58, 0x58,
        ]
    );
    // An empty name still carries its NUL and alignment pad.
    assert_eq!(
        symbol_name_request("").unwrap(),
        vec![0x4e, 0x4d, 0x02, 0x00, 0x00, 0x00, 0x58, 0x58]
    );
}

#[test]
fn symbol_name_request_splits_names_longer_than_64_bytes() {
    // The official `streamSymbolParams` caps `NM` at 64 bytes and carries
    // the remainder in `NE`; mirror that for long queries.
    let name = "x".repeat(65);
    let block = symbol_name_request(&name).unwrap();
    assert_eq!(&block[0..4], b"NM\x42\x00", "NM holds 64 + NUL + pad");
    assert_eq!(&block[4..68], &name.as_bytes()[..64]);
    assert_eq!(&block[68..70], &[0, 0], "NUL and alignment pad");
    assert_eq!(&block[70..72], b"NE", "remainder goes to NE");
    assert_eq!(
        &block[72..74],
        &[2u16.to_le_bytes()[0], 2u16.to_le_bytes()[1]],
        "NE length 1 + NUL = 2 (already even)"
    );
    assert_eq!(&block[74..76], b"x\x00", "the 65th byte plus NUL");
    assert_eq!(&block[76..78], b"XX", "block ends with XX");
}

#[test]
fn symbol_name_request_keeps_a_64_byte_name_in_one_nm_block() {
    let name = "y".repeat(64);
    let block = symbol_name_request(&name).unwrap();
    assert_eq!(&block[0..2], b"NM");
    assert!(!block.windows(2).any(|pair| pair == b"NE"));
    assert_eq!(block.len(), 2 + 2 + 64 + 1 + 1 + 2, "NM block then XX");
}

#[test]
fn symbol_by_address_request_is_eight_bytes() {
    assert_eq!(
        symbol_by_address_request(0x1000, 256),
        vec![0x00, 0x10, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00]
    );
    assert_eq!(
        symbol_by_address_request(0xdead_beef, 0),
        vec![0xef, 0xbe, 0xad, 0xde, 0x00, 0x00, 0x00, 0x00]
    );
}

#[test]
fn symbol_name_from_response_stops_at_the_first_nul() {
    assert_eq!(symbol_name_from_response(b"main\0garbage"), "main");
    // No terminator: the whole payload is the name.
    assert_eq!(symbol_name_from_response(b"main"), "main");
    assert_eq!(symbol_name_from_response(b""), "");
    // Invalid UTF-8 is replaced rather than failing.
    assert_eq!(
        symbol_name_from_response(&[0xff, 0xfe, 0x00, 0x41]),
        "\u{fffd}\u{fffd}"
    );
}

#[test]
fn symbol_decode_reads_all_tags() {
    let mut block = Vec::new();
    block.extend_from_slice(b"AD");
    block.extend_from_slice(&[0x02, 0x00, 0x00, 0x10, 0x00, 0x00]); // A32 0x1000
    block.extend_from_slice(b"XX");
    block.extend_from_slice(&encode_symbol_name("main"));
    block.extend_from_slice(b"SZ");
    block.extend_from_slice(&64u64.to_le_bytes());
    block.extend_from_slice(b"PR");
    block.extend_from_slice(&encode_symbol_name("main.c")[2..]); // length + path
    block.extend_from_slice(b"XX");

    let symbol = Symbol::decode(&mut Reader::new(&block)).expect("symbol decodes");
    assert_eq!(
        symbol,
        Symbol {
            name: "main".to_owned(),
            address: Some(address(0x1000)),
            size: Some(64),
            path: Some("main.c".to_owned()),
        }
    );
}

#[test]
fn symbol_decode_concatenates_name_extension_and_accepts_legacy_pt() {
    let mut block = Vec::new();
    block.extend_from_slice(&encode_symbol_name("main"));
    block.extend_from_slice(b"NE");
    block.extend_from_slice(&encode_symbol_name("_part")[2..]);
    // The legacy `PT` tag also supplies the path.
    block.extend_from_slice(b"PT");
    block.extend_from_slice(&encode_symbol_name("a.c")[2..]);
    // Old responses may omit the final "XX".
    let symbol = Symbol::decode(&mut Reader::new(&block)).expect("symbol decodes without XX");
    assert_eq!(symbol.name, "main_part");
    assert_eq!(symbol.address, None);
    assert_eq!(symbol.size, None);
    assert_eq!(symbol.path.as_deref(), Some("a.c"));
}

#[test]
fn symbol_decode_rejects_unknown_tags_and_truncation() {
    for bytes in [
        &b"ZZXX"[..],
        &b"NM"[..],
        &b"NM\x04\x00ab"[..], // name without a NUL in its padded field
        &b"AD\x03\x00"[..],
        &b"XXjunk"[..], // trailing bytes after the terminator are ignored
    ] {
        let result = Symbol::decode(&mut Reader::new(bytes));
        if bytes.starts_with(b"XX") {
            assert!(result.is_ok(), "XX ends the block");
        } else {
            match result {
                Err(Error::InvalidArgument(_)) => {}
                other => panic!("expected InvalidArgument for {bytes:02x?}, got {other:?}"),
            }
        }
    }
}

#[test]
fn symbol_decode_concatenates_ne_before_nm_and_splits_utf8_across_fields() {
    // NE may arrive before NM; both are raw byte segments concatenated in
    // order with the name before a single UTF-8 decode.
    let mut block = Vec::new();
    block.extend_from_slice(&encode_symbol_name_bytes(b"NE", b"_tail"));
    block.extend_from_slice(&encode_symbol_name_bytes(b"NM", b"main"));
    block.extend_from_slice(b"XX");
    let symbol = Symbol::decode(&mut Reader::new(&block)).expect("out-of-order NE decodes");
    assert_eq!(symbol.name, "main_tail");

    // A two-byte UTF-8 sequence split across the NM/NE boundary must be
    // decoded as one character rather than two replacement characters.
    let mut split = Vec::new();
    split.extend_from_slice(&encode_symbol_name_bytes(b"NM", &[b'f', 0xc3]));
    split.extend_from_slice(&encode_symbol_name_bytes(b"NE", &[0xa9]));
    split.extend_from_slice(b"XX");
    let symbol = Symbol::decode(&mut Reader::new(&split)).expect("split UTF-8 decodes");
    assert_eq!(symbol.name, "f\u{e9}");
}

#[test]
fn symbol_decode_handles_missing_name_and_invalid_utf8() {
    let symbol = Symbol::decode(&mut Reader::new(b"SZ\x04\x00\x00\x00\x00\x00\x00\x00XX"))
        .expect("a size-only symbol decodes");
    assert_eq!(symbol.name, "");
    assert_eq!(symbol.size, Some(4));

    let mut block = Vec::new();
    block.extend_from_slice(b"NM\x02\x00\xff\x00XX");
    let symbol = Symbol::decode(&mut Reader::new(&block)).expect("invalid UTF-8 is lossy");
    assert_eq!(symbol.name, "\u{fffd}");
}

// ---------------------------------------------------------------------------
// Variables
// ---------------------------------------------------------------------------

#[test]
fn variable_request_appends_one_nul() {
    assert_eq!(variable_request("counter"), b"counter\0".to_vec());
    assert_eq!(variable_request(""), vec![0x00]);
    // The name is passed verbatim, including module-path separators.
    assert_eq!(variable_request("mod::x"), b"mod::x\0".to_vec());
}

#[test]
fn variable_decode_combines_low_and_high_words() {
    assert_eq!(
        variable_decode(&[42, 0, 0, 0, 0, 0, 0, 0]).unwrap(),
        json!(42)
    );
    assert_eq!(
        variable_decode(&[2, 0, 0, 0, 1, 0, 0, 0]).unwrap(),
        json!(0x1_0000_0002u64)
    );
    assert_eq!(
        variable_decode(&[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]).unwrap(),
        json!(u64::MAX)
    );
    // Bytes beyond the eight-byte scalar are ignored.
    assert_eq!(
        variable_decode(&[7, 0, 0, 0, 0, 0, 0, 0, 0xaa]).unwrap(),
        json!(7)
    );
}

#[test]
fn variable_decode_rejects_short_payloads() {
    for length in 0..8 {
        let payload = vec![0u8; length];
        match variable_decode(&payload) {
            Err(Error::Variable(message)) => {
                assert_eq!(message, "truncated variable response");
            }
            other => panic!("expected Variable error for {length} bytes, got {other:?}"),
        }
    }
}

// ---------------------------------------------------------------------------
// PRACTICE macros (frozen model codec)
// ---------------------------------------------------------------------------

#[test]
fn macro_request_encodes_set_flag_name_length_and_value() {
    assert_eq!(
        macro_request("myMacro", true, Some("hello")).unwrap(),
        vec![
            0x01, 0x00, // set = 1
            0x07, 0x00, // name length 7
            b'm', b'y', b'M', b'a', b'c', b'r', b'o', // name
            0x05, 0x00, // value length 5
            b'h', b'e', b'l', b'l', b'o', // value
        ]
    );
}

#[test]
fn macro_request_omits_the_value_field_when_absent() {
    assert_eq!(
        macro_request("m", false, None).unwrap(),
        vec![0x00, 0x00, 0x01, 0x00, b'm']
    );
    // An empty value is present and therefore carries a zero length.
    assert_eq!(
        macro_request("m", true, Some("")).unwrap(),
        vec![0x01, 0x00, 0x01, 0x00, b'm', 0x00, 0x00]
    );
    // No NUL terminators are written, even for an empty name.
    assert_eq!(
        macro_request("", true, None).unwrap(),
        vec![0x01, 0x00, 0x00, 0x00]
    );
}

#[test]
fn macro_request_rejects_oversized_names_and_values() {
    // A name longer than 65535 bytes must be an error, not a silent
    // truncation of its length field.
    let huge = "x".repeat(65536);
    match macro_request(&huge, true, None) {
        Err(Error::InvalidArgument(text)) => assert!(text.contains("65535"), "{text}"),
        other => panic!("expected InvalidArgument, got {other:?}"),
    }
    // A value longer than 65535 bytes is rejected the same way.
    match macro_request("m", true, Some(&huge)) {
        Err(Error::InvalidArgument(text)) => assert!(text.contains("65535"), "{text}"),
        other => panic!("expected InvalidArgument, got {other:?}"),
    }
    // The boundary itself still encodes.
    assert_eq!(
        macro_request("m", true, Some(&"y".repeat(u16::MAX as usize)))
            .unwrap()
            .len(),
        2 + 2 + 1 + 2 + u16::MAX as usize
    );
    assert_eq!(
        macro_request(&"n".repeat(u16::MAX as usize), false, None)
            .unwrap()
            .len(),
        2 + 2 + u16::MAX as usize
    );
}

#[test]
fn macro_decode_drops_the_two_type_marker_bytes() {
    assert_eq!(macro_decode(b"\x01\x00hello"), "hello");
    // Zero, one, or two bytes carry no text: the markers are dropped.
    assert_eq!(macro_decode(b""), "");
    assert_eq!(macro_decode(b"\x01"), "");
    assert_eq!(macro_decode(b"\x01\x00"), "");
    // Invalid UTF-8 is replaced rather than failing.
    assert_eq!(macro_decode(&[0x00, 0x00, 0xff, 0xfe]), "\u{fffd}\u{fffd}");
}

#[test]
fn symbol_name_request_rejects_names_too_long_for_the_u16_length() {
    // The NE remainder length must fit its u16 field; an oversized name used
    // to wrap the length on the wire.
    let name = format!("{}x", "n".repeat(66_000));
    let error = symbol_name_request(&name).unwrap_err();
    assert!(
        error.to_string().contains("not supported"),
        "unexpected error: {error}"
    );
}
