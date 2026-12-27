// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the typed RCL client's pure helpers and status mapping.
//!
//! These tests never open a socket: request-id wrapping, chunk sizing, the
//! frozen target-state labels, and every `ApiFamily`/status combination are
//! pure functions.

use lauterbach_trace32_mcp::error::{ApiFamily, Error};
use lauterbach_trace32_mcp::rcl::op::{MAX_PACKET_SIZE, TRACE_READ_BLOCK, chunk_len, next_id};
use lauterbach_trace32_mcp::rcl::status::{TargetState, status_error};
use lauterbach_trace32_mcp::wire::Response;

fn response(status: u8, payload: &[u8]) -> Response {
    Response {
        status,
        id: 0x01,
        payload: payload.to_vec(),
    }
}

#[test]
fn request_ids_start_at_one_and_wrap_past_zero() {
    // `next_id(current)` returns the id for the next request; a client starts
    // with current = 0 so the first request uses 1.
    assert_eq!(next_id(0), 1);
    assert_eq!(next_id(1), 2);
    assert_eq!(next_id(2), 3);
    assert_eq!(next_id(254), 255);
    assert_eq!(next_id(255), 1, "255 wraps directly to 1, never 0");
    assert_eq!(next_id(0), 1, "0 is never returned for a request");
}

#[test]
fn chunk_length_is_bounded_by_the_official_maxpacketsize() {
    assert_eq!(MAX_PACKET_SIZE, 2048);
    assert_eq!(chunk_len(0), 0);
    assert_eq!(chunk_len(1), 1);
    assert_eq!(chunk_len(MAX_PACKET_SIZE - 1), 2047);
    assert_eq!(chunk_len(MAX_PACKET_SIZE), 2048);
    assert_eq!(chunk_len(MAX_PACKET_SIZE + 1), 2048);
    assert_eq!(chunk_len(u32::MAX), 2048);
}

#[test]
fn trace_read_block_is_the_official_line_sblock() {
    // Official T32_ReadTrace chunks record data at LINE_SBLOCK = 4096 bytes,
    // distinct from the 2048-byte MAX_PACKET_SIZE memory bound.
    assert_eq!(TRACE_READ_BLOCK, 4096);
}

#[test]
fn memory_read_total_is_bounded_at_16_mib() {
    assert_eq!(
        lauterbach_trace32_mcp::rcl::op::MAX_MEMORY_READ_TOTAL,
        16 * 1024 * 1024,
        "read_memory rejects lengths above 16 MiB before sending"
    );
}

#[test]
fn target_state_uses_the_official_labels_and_stop_test() {
    let cases = [
        (0, "down", false),
        (1, "bootstall", false),
        (2, "stopped", true),
        (3, "running", false),
        (4, "state_4", false),
        (u64::MAX, "state_18446744073709551615", false),
    ];
    for (value, label, stopped) in cases {
        let state = TargetState(value);
        assert_eq!(state.0, value);
        assert_eq!(state.as_str(), label, "state {value}");
        assert_eq!(state.is_stopped(), stopped, "state {value}");
    }
    assert!(TargetState(2).is_stopped());
    assert!(!TargetState(3).is_stopped());
}

#[test]
fn target_state_as_str_matches_state_name_for_every_value() {
    // Drift sentinel. `TargetState::as_str` is defined as a delegation to
    // `tools::connection::state_name` (the single label table), so this test
    // cannot fail while that delegation stands; it only fires if someone
    // re-inlines a divergent `match` inside `as_str` (or otherwise breaks the
    // one-source-of-truth direction). The delegation direction is deliberate:
    // the frozen labels live with the tools that emit them.
    let values = [0u64, 1, 2, 3, 4, 5, 255, u64::MAX];
    for value in values {
        assert_eq!(
            TargetState(value).as_str(),
            lauterbach_trace32_mcp::tools::connection::state_name(value),
            "state {value}"
        );
    }
}

#[test]
fn status_error_decodes_a_nul_terminated_trimmed_detail() {
    let error = status_error(ApiFamily::Command, &response(90, b"  boom  \0trailing"));
    match error {
        Error::Command(text) => assert_eq!(text, "boom"),
        other => panic!("expected Command, got {other:?}"),
    }

    // Only bytes before the first NUL are the message; invalid UTF-8 is
    // replaced lossily instead of failing.
    let error = status_error(ApiFamily::Symbol, &response(90, b"\xff\xfe\0"));
    match error {
        Error::Symbol(text) => {
            assert!(text.contains('\u{fffd}'), "text was {text:?}");
        }
        other => panic!("expected Symbol, got {other:?}"),
    }
}

#[test]
fn status_error_without_detail_uses_the_mapping_defaults() {
    let error = status_error(ApiFamily::State, &response(2, b""));
    match error {
        Error::Function(text) => {
            assert_eq!(text, "target running (T32_ERR_STD_RUNNING)");
        }
        other => panic!("expected Function, got {other:?}"),
    }

    // Whitespace before the first NUL trims to an empty detail and therefore
    // also selects the default text.
    let error = status_error(ApiFamily::Symbol, &response(91, b" \t \0"));
    match error {
        Error::Variable(text) => {
            assert_eq!(text, "TRACE32 function-specific error FN2 (status 91)");
        }
        other => panic!("expected Variable, got {other:?}"),
    }
}

#[test]
fn unknown_status_preserves_the_numeric_code_and_detail() {
    let error = status_error(ApiFamily::Ping, &response(1, b"generic\0"));
    match error {
        Error::Api { code, detail } => {
            assert_eq!(code, 1);
            assert_eq!(detail.as_deref(), Some("generic"));
        }
        other => panic!("expected Api, got {other:?}"),
    }
}

#[test]
fn status_zero_maps_to_the_generic_api_error_when_called_directly() {
    // `status_error` is only used for nonzero statuses; if it is called with
    // zero the mapping stays faithful and preserves code 0.
    let error = status_error(ApiFamily::Ping, &response(0, b""));
    match error {
        Error::Api { code, detail } => {
            assert_eq!(code, 0);
            assert_eq!(detail, None);
        }
        other => panic!("expected Api, got {other:?}"),
    }
}

/// The category the frozen `Error::from_status` table must produce.
fn expected_category(family: ApiFamily, status: u8) -> &'static str {
    match status {
        2 | 3 | 113 | 255 => "FunctionError",
        // The access-timeout code follows the operation family, like the
        // FN codes: any operation can time out, not just memory reads.
        6 => match family {
            ApiFamily::MemoryRead => "MemoryReadAccessError",
            ApiFamily::MemoryWrite => "MemoryWriteAccessError",
            ApiFamily::Register => "RegisterError",
            ApiFamily::BreakpointWrite | ApiFamily::BreakpointRead => "BreakpointError",
            ApiFamily::Symbol => "SymbolError",
            ApiFamily::Variable => "VariableError",
            ApiFamily::Command => "CommandError",
            ApiFamily::Practice => "PracticeError",
            ApiFamily::Function => "FunctionError",
            ApiFamily::Ping | ApiFamily::State | ApiFamily::Message | ApiFamily::GetMessage => {
                "ApiError"
            }
        },
        90 => match family {
            ApiFamily::Command => "CommandError",
            ApiFamily::Function => "FunctionError",
            ApiFamily::MemoryRead => "MemoryReadAccessError",
            ApiFamily::MemoryWrite => "MemoryWriteAccessError",
            ApiFamily::Register => "RegisterError",
            ApiFamily::BreakpointWrite | ApiFamily::BreakpointRead => "BreakpointError",
            ApiFamily::Symbol => "SymbolError",
            ApiFamily::Variable => "VariableError",
            ApiFamily::Practice => "PracticeError",
            ApiFamily::Ping | ApiFamily::State | ApiFamily::Message | ApiFamily::GetMessage => {
                "ApiError"
            }
        },
        91 => match family {
            ApiFamily::Register => "RegisterError",
            ApiFamily::BreakpointWrite | ApiFamily::BreakpointRead => "BreakpointError",
            ApiFamily::Symbol | ApiFamily::Variable => "VariableError",
            ApiFamily::Practice => "PracticeError",
            ApiFamily::Ping
            | ApiFamily::State
            | ApiFamily::Message
            | ApiFamily::Command
            | ApiFamily::Function
            | ApiFamily::MemoryRead
            | ApiFamily::MemoryWrite
            | ApiFamily::GetMessage => "ApiError",
        },
        92 => match family {
            ApiFamily::Register => "RegisterError",
            ApiFamily::BreakpointWrite | ApiFamily::BreakpointRead => "BreakpointError",
            ApiFamily::Practice => "PracticeError",
            ApiFamily::Ping
            | ApiFamily::State
            | ApiFamily::Message
            | ApiFamily::Command
            | ApiFamily::Function
            | ApiFamily::MemoryRead
            | ApiFamily::MemoryWrite
            | ApiFamily::Symbol
            | ApiFamily::Variable
            | ApiFamily::GetMessage => "ApiError",
        },
        93 => match family {
            ApiFamily::Register => "RegisterError",
            ApiFamily::BreakpointWrite => "BreakpointError",
            ApiFamily::Practice => "PracticeError",
            ApiFamily::Ping
            | ApiFamily::State
            | ApiFamily::Message
            | ApiFamily::Command
            | ApiFamily::Function
            | ApiFamily::MemoryRead
            | ApiFamily::MemoryWrite
            | ApiFamily::BreakpointRead
            | ApiFamily::Symbol
            | ApiFamily::Variable
            | ApiFamily::GetMessage => "ApiError",
        },
        _ => "ApiError",
    }
}

#[test]
fn every_status_maps_through_every_operation_family() {
    let families = [
        ApiFamily::Ping,
        ApiFamily::State,
        ApiFamily::Message,
        ApiFamily::Command,
        ApiFamily::Function,
        ApiFamily::MemoryRead,
        ApiFamily::MemoryWrite,
        ApiFamily::Register,
        ApiFamily::BreakpointWrite,
        ApiFamily::BreakpointRead,
        ApiFamily::Symbol,
        ApiFamily::Variable,
        ApiFamily::GetMessage,
        ApiFamily::Practice,
    ];
    let statuses = [0u8, 2, 3, 6, 90, 91, 92, 93, 113, 255];

    for family in families {
        for status in statuses {
            let error = status_error(family, &response(status, b"detail\0"));
            assert_eq!(
                error.category(),
                expected_category(family, status),
                "status {status} in family {family:?}: {error:?}"
            );
        }
    }
}

#[test]
fn function_specific_statuses_keep_their_typed_variants() {
    match status_error(ApiFamily::Register, &response(90, b"parameter\0")) {
        Error::RegisterParameter(text) => assert_eq!(text, "parameter"),
        other => panic!("status 90/Register: got {other:?}"),
    }
    match status_error(ApiFamily::Register, &response(92, b"missing\0")) {
        Error::RegisterNotFound(text) => assert_eq!(text, "missing"),
        other => panic!("status 92/Register: got {other:?}"),
    }
    match status_error(ApiFamily::BreakpointWrite, &response(92, b"bad address\0")) {
        Error::BreakpointAddress(text) => assert_eq!(text, "bad address"),
        other => panic!("status 92/BreakpointWrite: got {other:?}"),
    }
    match status_error(ApiFamily::MemoryRead, &response(6, b"timeout\0")) {
        Error::MemoryRead(text) => assert_eq!(text, "timeout"),
        other => panic!("status 6: got {other:?}"),
    }
    match status_error(ApiFamily::Ping, &response(255, b"fatal\0")) {
        Error::Function(text) => assert_eq!(text, "fatal"),
        other => panic!("status 255: got {other:?}"),
    }
}
