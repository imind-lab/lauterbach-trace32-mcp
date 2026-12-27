// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the typed error model and the suggestion engine.
//!
//! These assertions pin the externally visible error JSON shape
//! (`{error, message, suggestion}`), the stable category names, the
//! TRACE32 status-code mapping, and the actionable suggestions produced for
//! well-known TRACE32 failure messages.

use lauterbach_trace32_mcp::error::{ApiFamily, Error, ToolErrorPayload};

/// Serialize an error exactly the way the MCP layer does.
fn payload(err: &Error) -> serde_json::Value {
    serde_json::to_value(ToolErrorPayload::from_error(err)).expect("payload must serialize")
}

/// The stable category name of the payload.
fn category(err: &Error) -> String {
    payload(err)["error"]
        .as_str()
        .expect("error must be a string")
        .to_owned()
}

/// The human-readable message of the payload.
fn message(err: &Error) -> String {
    payload(err)["message"]
        .as_str()
        .expect("message must be a string")
        .to_owned()
}

/// The suggestion of the payload, if present.
fn suggestion_opt(err: &Error) -> Option<String> {
    payload(err)["suggestion"].as_str().map(str::to_owned)
}

/// The suggestion of the payload (required for most variants).
fn suggestion(err: &Error) -> String {
    suggestion_opt(err).expect("suggestion must be a string")
}

/// Build a command failure carrying `detail` and return its suggestion.
fn suggestion_for(detail: &str) -> String {
    suggestion(&Error::Command(detail.to_owned()))
}

/// The frozen `strict` policy denial for a skill script header gate
/// (`Error::ScriptPolicy` carries this text verbatim as its message).
const STRICT_DENIAL: &str = "script 'demo/nohdr' is disabled by the 'strict' execution policy: \
                             declare \"strict\": true in its header";

#[test]
fn not_connected_is_runtime_error_with_frozen_message() {
    let err = Error::NotConnected;
    let body = payload(&err);

    assert_eq!(body["error"], "RuntimeError");
    assert_eq!(
        body["message"],
        "Not connected to a TRACE32 debugger. Call the 'connect' tool first."
    );
    assert_eq!(body["suggestion"], "Call the 'connect' tool first.");
}

#[test]
fn connection_failure_is_api_connection_error() {
    let err = Error::Connection("peer reset the TCP stream".to_owned());
    assert_eq!(category(&err), "ApiConnectionError");
    assert!(message(&err).contains("peer reset the TCP stream"));
    assert!(suggestion(&err).contains("connect"));
}

#[test]
fn invalid_argument_is_value_error() {
    let err = Error::InvalidArgument("`length` must be greater than zero".to_owned());
    assert_eq!(category(&err), "ValueError");
    assert!(message(&err).contains("length"));
    assert_eq!(suggestion(&err), "Check the tool's input schema and retry.");
}

#[test]
fn unknown_status_code_is_api_error() {
    let err = Error::from_status(ApiFamily::Command, 200, Some("unexpected reply".to_owned()));
    assert_eq!(category(&err), "ApiError");

    let body = message(&err);
    assert!(body.contains("200"), "message must name the status: {body}");
    assert!(
        body.contains("unexpected reply"),
        "message must preserve the detail: {body}"
    );
}

#[test]
fn access_timeout_status_resolves_through_the_family() {
    // Status 6 (T32_ERR_STD_TIMEOUT, "access timeout") can strike any
    // operation, not just memory reads; the error category follows the
    // family that received it instead of always becoming a memory-read
    // error. Families without a dedicated variant keep the numeric code.
    assert_eq!(
        category(&Error::from_status(ApiFamily::MemoryRead, 6, None)),
        "MemoryReadAccessError"
    );
    assert_eq!(
        category(&Error::from_status(ApiFamily::MemoryWrite, 6, None)),
        "MemoryWriteAccessError"
    );
    assert_eq!(
        category(&Error::from_status(ApiFamily::Register, 6, None)),
        "RegisterError"
    );
    assert_eq!(
        category(&Error::from_status(ApiFamily::BreakpointWrite, 6, None)),
        "BreakpointError"
    );
    assert_eq!(
        category(&Error::from_status(ApiFamily::Symbol, 6, None)),
        "SymbolError"
    );
    assert_eq!(
        category(&Error::from_status(ApiFamily::Variable, 6, None)),
        "VariableError"
    );
    assert_eq!(
        category(&Error::from_status(ApiFamily::Command, 6, None)),
        "CommandError"
    );
    assert_eq!(
        category(&Error::from_status(ApiFamily::Practice, 6, None)),
        "PracticeError"
    );
    assert_eq!(
        category(&Error::from_status(ApiFamily::Function, 6, None)),
        "FunctionError"
    );
    let err = Error::from_status(ApiFamily::MemoryWrite, 6, None);
    assert!(
        message(&err).contains("access timeout"),
        "message should describe the access timeout: {}",
        message(&err)
    );
    assert_eq!(
        category(&Error::from_status(ApiFamily::GetMessage, 6, None)),
        "ApiError"
    );
}

#[test]
fn fn_status_maps_to_the_family_category() {
    // Register: FN1 parameter, FN2/FN4 register, FN3 not-found.
    assert_eq!(
        category(&Error::from_status(ApiFamily::Register, 90, None)),
        "RegisterError"
    );
    assert_eq!(
        category(&Error::from_status(ApiFamily::Register, 91, None)),
        "RegisterError"
    );
    assert_eq!(
        category(&Error::from_status(ApiFamily::Register, 92, None)),
        "RegisterError"
    );
    assert_eq!(
        category(&Error::from_status(ApiFamily::Register, 93, None)),
        "RegisterError"
    );

    // Breakpoints: all four markers are breakpoint errors, except the
    // read family's FN4 which has no dedicated mapping.
    for status in 90..=93u8 {
        assert_eq!(
            category(&Error::from_status(
                ApiFamily::BreakpointWrite,
                status,
                None
            )),
            "BreakpointError",
            "status {status}"
        );
    }
    for status in 90..=92u8 {
        assert_eq!(
            category(&Error::from_status(ApiFamily::BreakpointRead, status, None)),
            "BreakpointError",
            "status {status}"
        );
    }
    assert_eq!(
        category(&Error::from_status(ApiFamily::BreakpointRead, 93, None)),
        "ApiError"
    );

    // Symbols: only FN1 keeps the symbol category; FN2 is reported as a
    // variable error, FN3/FN4 are generic API errors.
    assert_eq!(
        category(&Error::from_status(ApiFamily::Symbol, 90, None)),
        "SymbolError"
    );
    assert_eq!(
        category(&Error::from_status(ApiFamily::Symbol, 91, None)),
        "VariableError"
    );
    assert_eq!(
        category(&Error::from_status(ApiFamily::Symbol, 92, None)),
        "ApiError"
    );

    // Variables: FN1/FN2 are variable errors; later markers are generic.
    for status in 90..=91u8 {
        assert_eq!(
            category(&Error::from_status(ApiFamily::Variable, status, None)),
            "VariableError",
            "status {status}"
        );
    }
    assert_eq!(
        category(&Error::from_status(ApiFamily::Variable, 92, None)),
        "ApiError"
    );

    // Command/function/memory families use only their FN1 marker.
    assert_eq!(
        category(&Error::from_status(ApiFamily::Command, 90, None)),
        "CommandError"
    );
    assert_eq!(
        category(&Error::from_status(ApiFamily::Command, 91, None)),
        "ApiError"
    );
    assert_eq!(
        category(&Error::from_status(ApiFamily::Function, 90, None)),
        "FunctionError"
    );
    assert_eq!(
        category(&Error::from_status(ApiFamily::MemoryRead, 90, None)),
        "MemoryReadAccessError"
    );
    assert_eq!(
        category(&Error::from_status(ApiFamily::MemoryWrite, 90, None)),
        "MemoryWriteAccessError"
    );

    // Families without a dedicated error type fall back to `ApiError`.
    assert_eq!(
        category(&Error::from_status(ApiFamily::Ping, 93, None)),
        "ApiError"
    );
}

#[test]
fn standard_status_codes_map_to_sensible_categories() {
    let running = Error::from_status(ApiFamily::Function, 2, Some("target running".to_owned()));
    assert_eq!(category(&running), "FunctionError");
    assert!(message(&running).contains("target running"));

    let failed = Error::from_status(ApiFamily::Function, 113, None);
    assert_eq!(category(&failed), "FunctionError");

    let not_running = Error::from_status(ApiFamily::Command, 3, None);
    assert_eq!(category(&not_running), "FunctionError");

    let access_timeout = Error::from_status(ApiFamily::MemoryRead, 6, None);
    assert_eq!(category(&access_timeout), "MemoryReadAccessError");

    let fatal = Error::from_status(ApiFamily::Ping, 255, None);
    assert_eq!(category(&fatal), "FunctionError");
}

#[test]
fn every_variant_carries_the_frozen_category_name() {
    let cases: &[(Error, &str)] = &[
        (Error::NotConnected, "RuntimeError"),
        (Error::Connection(String::new()), "ApiConnectionError"),
        (Error::Command(String::new()), "CommandError"),
        (Error::Function(String::new()), "FunctionError"),
        (Error::MemoryRead(String::new()), "MemoryReadAccessError"),
        (Error::MemoryWrite(String::new()), "MemoryWriteAccessError"),
        (Error::Register(String::new()), "RegisterError"),
        (Error::RegisterNotFound(String::new()), "RegisterError"),
        (Error::RegisterParameter(String::new()), "RegisterError"),
        (Error::Breakpoint(String::new()), "BreakpointError"),
        (Error::BreakpointAddress(String::new()), "BreakpointError"),
        (Error::Symbol(String::new()), "SymbolError"),
        (Error::Variable(String::new()), "VariableError"),
        (Error::Practice(String::new()), "PracticeError"),
        (
            Error::Api {
                code: 10,
                detail: None,
            },
            "ApiError",
        ),
        (Error::Timeout(String::new()), "TimeoutError"),
        (Error::InvalidArgument(String::new()), "ValueError"),
        // Policy/ScriptPolicy gates: the category contract also covers the
        // two server-side policy variants (their suggestions are pinned
        // below and in tools_policy.rs / tools_skills.rs).
        (
            Error::Policy("read_register".into(), "strict".into()),
            "PolicyError",
        ),
        (
            Error::ScriptPolicy("skill/scripts/x.cmm".into()),
            "PolicyError",
        ),
        (Error::Unsupported(String::new()), "NotImplementedError"),
    ];

    // The table must stay in sync with the `Error` enum: a variant that is
    // added without a category/suggestion row here would silently drop out of
    // this contract. The unreachable arms below therefore make the match
    // non-exhaustive, so every future variant is a compile error until it is
    // covered.
    for (err, expected) in cases {
        assert_eq!(&category(err), expected);
        if matches!(err, Error::Unsupported(_)) {
            assert!(
                suggestion_opt(err).is_none(),
                "Unsupported omits suggestion"
            );
        } else {
            assert!(
                !suggestion(err).is_empty(),
                "{expected} must carry a non-empty suggestion"
            );
        }
        match err {
            Error::NotConnected
            | Error::Connection(_)
            | Error::Command(_)
            | Error::Function(_)
            | Error::MemoryRead(_)
            | Error::MemoryWrite(_)
            | Error::Register(_)
            | Error::RegisterNotFound(_)
            | Error::RegisterParameter(_)
            | Error::Breakpoint(_)
            | Error::BreakpointAddress(_)
            | Error::Symbol(_)
            | Error::Variable(_)
            | Error::Practice(_)
            | Error::Api { .. }
            | Error::Timeout(_)
            | Error::InvalidArgument(_)
            | Error::Policy(..)
            | Error::ScriptPolicy(_)
            | Error::Unsupported(_) => {}
        }
    }
}

#[test]
fn every_variant_carries_the_frozen_message_template() {
    let cases: &[(Error, &str)] = &[
        (
            Error::Connection("socket closed".into()),
            "TRACE32 connection error: socket closed",
        ),
        (
            Error::Command("unknown command: foo".into()),
            "unknown command: foo",
        ),
        (
            Error::Function("division by zero".into()),
            "TRACE32 function evaluation failed: division by zero",
        ),
        (
            Error::MemoryRead("bus error".into()),
            "TRACE32 memory read failed: bus error",
        ),
        (
            Error::MemoryWrite("protected".into()),
            "TRACE32 memory write failed: protected",
        ),
        (
            Error::Register("bad value".into()),
            "TRACE32 register access failed: bad value",
        ),
        (
            Error::RegisterNotFound("ESR_EL1".into()),
            "Register not found: ESR_EL1",
        ),
        (
            Error::RegisterParameter("wrong width".into()),
            "Register parameter error: wrong width",
        ),
        (
            Error::Breakpoint("no slot".into()),
            "TRACE32 breakpoint operation failed: no slot",
        ),
        (
            Error::BreakpointAddress("0x1001".into()),
            "Breakpoint address error: 0x1001",
        ),
        (
            Error::Symbol("not found".into()),
            "TRACE32 symbol query failed: not found",
        ),
        (
            Error::Variable("read failed".into()),
            "TRACE32 variable access failed: read failed",
        ),
        (
            Error::Practice("script error".into()),
            "TRACE32 PRACTICE error: script error",
        ),
        (
            Error::Api {
                code: 200,
                detail: Some("unexpected reply".into()),
            },
            "TRACE32 API error 200: unexpected reply",
        ),
        (
            Error::Api {
                code: 200,
                detail: None,
            },
            "TRACE32 API error 200: ",
        ),
        (
            Error::Timeout("run_until".into()),
            "TRACE32 operation timed out: run_until",
        ),
        (
            Error::InvalidArgument("length is missing".into()),
            "Invalid arguments: length is missing",
        ),
        (
            Error::Policy("read_register".into(), "strict".into()),
            "tool 'read_register' is disabled by the 'strict' execution policy",
        ),
        // The frozen strict-skill denial text (see tools_skills.rs).
        (Error::ScriptPolicy(STRICT_DENIAL.to_owned()), STRICT_DENIAL),
        (Error::Unsupported("not available".into()), "not available"),
    ];

    for (err, expected) in cases {
        assert_eq!(&message(err), expected);
    }
}

#[test]
fn base_suggestions_match_the_frozen_texts() {
    let cases: &[(Error, &str)] = &[
        (Error::NotConnected, "Call the 'connect' tool first."),
        (
            Error::Connection("x".into()),
            "Connection lost. Try calling 'connect' again.",
        ),
        (
            Error::Command("x".into()),
            "Check command syntax. Use 'run_command' help for examples.",
        ),
        (
            Error::Function("x".into()),
            "Function may not exist or target not halted. Halt with 'break_' first.",
        ),
        (
            Error::MemoryRead("x".into()),
            "Cannot read memory. Halt target with 'break_' and check address/access class.",
        ),
        (
            Error::MemoryWrite("x".into()),
            "Cannot write memory. Region may be read-only or protected.",
        ),
        (
            Error::Register("x".into()),
            "Register access failed. Halt target with 'break_' and check register name.",
        ),
        (
            Error::RegisterParameter("x".into()),
            "Register access failed. Halt target with 'break_' and check register name.",
        ),
        (
            Error::Breakpoint("x".into()),
            "Breakpoint operation failed. Check address and breakpoint type.",
        ),
        (
            Error::BreakpointAddress("x".into()),
            "Breakpoint operation failed. Check address and breakpoint type.",
        ),
        (
            Error::Symbol("x".into()),
            "Symbol not found. Ensure debug symbols are loaded.",
        ),
        (
            Error::Variable("x".into()),
            "Variable access failed. Ensure debug symbols are loaded and target is halted.",
        ),
        (
            Error::Practice("x".into()),
            "Check script path and PRACTICE syntax.",
        ),
        (
            Error::Api {
                code: 200,
                detail: None,
            },
            "Connection state may be stale. Try calling 'ping' or reconnecting.",
        ),
        (
            Error::Timeout("x".into()),
            "The operation did not finish in time; check whether the target is halted.",
        ),
        (
            Error::InvalidArgument("x".into()),
            "Check the tool's input schema and retry.",
        ),
        (
            Error::Policy("read_register".into(), "strict".into()),
            "The server runs with the 'strict' execution policy. This tool is not in the \
             policy's allowed set; start the server with --execution-policy unrestricted (or \
             another policy that includes it) to enable it.",
        ),
        (
            Error::ScriptPolicy(STRICT_DENIAL.to_owned()),
            "The 'strict' execution policy only runs skill scripts whose header declares \
             \"strict\": true. Start the server with --execution-policy unrestricted or add \
             the declaration to the script header.",
        ),
    ];

    for (err, expected) in cases {
        assert_eq!(&suggestion(err), expected);
    }
}

#[test]
fn no_such_stack_frame_and_std_fatal_match_the_frozen_suggestions() {
    // Live-observed 2026-12-15/16 (report §22.7/§23): Go.Up / Go.Return fail
    // with "no such stack frame" when the halt point sits outside any
    // unwindable frame (reset entry / coredump loop); the generic
    // "check command syntax" default was actively misleading.
    assert_eq!(
        &suggestion_for("no such stack frame"),
        "The halt point is not inside a call stack frame TRACE32 can unwind \
         (e.g., the reset entry or an idle/dump routine after a crash), so \
         Go.Up / Go.Return cannot find the caller — this is not a command \
         syntax problem. Halt at a location with a valid frame first \
         (set_breakpoint_at_symbol or set_breakpoint on a regular function, \
         then go) and call go_up/go_return from there."
    );
    // Live-observed on the R.2023.02 install without Lua (report §11/§23):
    // run_lua_script answers with T32_ERR_STD_FATAL (255).
    assert_eq!(
        &suggestion(&Error::Function("T32_ERR_STD_FATAL (255)".to_owned())),
        "T32 answered with a fatal error (T32_ERR_STD_FATAL). On a TRACE32 \
         build without Lua integrated this is how run_lua_script always fails \
         (live-observed on R.2023.02); script through run_practice_script or \
         run_skill_script instead. If the error came from another tool, check \
         the TRACE32 message log with get_message before retrying."
    );
}

#[test]
fn connect_failures_get_endpoint_specific_suggestions() {
    // Live-observed 2026-12-16 (agent-feedback round): connecting to a
    // port hosting another protocol (an HTTP server) fails the Remote API
    // handshake, and a refused or unreachable endpoint fails TCP setup;
    // the generic "connection lost" advice is circular for a connect
    // attempt that itself failed.
    assert_eq!(
        &suggestion_for(
            "TCP handshake with localhost:20001 failed — the endpoint is not \
             answering the TRACE32 Remote API protocol: invalid TCP frame"
        ),
        "The port accepted the TCP connection but did not answer the TRACE32 \
         Remote API handshake — host/port probably do not point at a TRACE32 \
         Remote API endpoint. Check the endpoint and the TRACE32 config \
         (RCL=NETASSIST/NETTCP and PORT in config.t32), then call 'connect' \
         again with the corrected host/port."
    );
    assert_eq!(
        &suggestion(&Error::Connection(
            "TCP connection to localhost:20001 failed: refused".to_owned()
        )),
        "The TCP connection to the endpoint could not be established. Check that \
         the host and port are correct and reachable — the port must be a TRACE32 \
         Remote API endpoint (RCL=NETASSIST/NETTCP and PORT in config.t32) — then \
         call 'connect' again."
    );
    // The timeout variant shares the endpoint-check advice.
    assert_eq!(
        &suggestion(&Error::Connection(
            "TCP connection to 10.0.0.9:20000 timed out".to_owned()
        )),
        "The TCP connection to the endpoint could not be established. Check that \
         the host and port are correct and reachable — the port must be a TRACE32 \
         Remote API endpoint (RCL=NETASSIST/NETTCP and PORT in config.t32) — then \
         call 'connect' again."
    );
}

#[test]
fn symbol_not_found_takes_precedence_over_other_patterns() {
    let hint = suggestion_for("symbol not found: bus error at address SPR:0x1000");
    assert!(hint.starts_with("Symbol not found."), "hint: {hint}");
    assert!(hint.contains("Data.LOAD.ELF"), "hint: {hint}");
}

#[test]
fn payload_omits_suggestion_when_none() {
    let body = ToolErrorPayload {
        error: "ApiError".to_owned(),
        message: "boom".to_owned(),
        suggestion: None,
    };
    let json = serde_json::to_string(&body).expect("serializes");
    assert!(
        !json.contains("suggestion"),
        "None suggestion must be omitted: {json}"
    );

    let value = serde_json::to_value(&body).expect("serializes");
    assert!(
        value
            .as_object()
            .expect("object")
            .get("suggestion")
            .is_none()
    );
}

#[test]
fn symbol_not_found_suggestion_is_actionable() {
    for detail in ["symbol not found", "SYMBOL NOT FOUND: foo"] {
        let hint = suggestion_for(detail).to_ascii_lowercase();
        assert!(hint.contains("symbol"), "hint: {hint}");
        assert!(
            hint.contains("data.load.elf") || hint.contains("load"),
            "hint should explain how to load symbols: {hint}"
        );
    }
}

#[test]
fn spr_bus_error_takes_priority_over_generic_bus_error() {
    let spr_hint = suggestion_for("bus error at address SPR:0x5f00").to_ascii_lowercase();
    assert!(
        spr_hint.contains("spr") || spr_hint.contains("system register"),
        "SPR-specific advice expected: {spr_hint}"
    );

    let generic_hint = suggestion_for("bus error at address 0x1000").to_ascii_lowercase();
    assert!(
        generic_hint.contains("mapped") || generic_hint.contains("access class"),
        "generic bus advice expected: {generic_hint}"
    );
    assert!(
        !generic_hint.contains("system register"),
        "generic bus error must not get SPR advice: {generic_hint}"
    );
}

#[test]
fn wrong_parameter_type_with_address_suggests_access_classes() {
    let hint =
        suggestion_for("wrong parameter type: ADDRESS argument expected").to_ascii_lowercase();
    assert!(hint.contains("p:0x"), "hint: {hint}");
    assert!(hint.contains("d:0x"), "hint: {hint}");
    assert!(hint.contains("symbol"), "hint: {hint}");
    assert!(
        hint.contains("query_symbol_by_address"),
        "hint should point at reverse lookup: {hint}"
    );
}

#[test]
fn unknown_register_name_suggestion_mentions_spr_and_alias() {
    let hint = suggestion_for("unknown register name: ESR_EL1").to_ascii_lowercase();
    assert!(hint.contains("register"), "hint: {hint}");
    assert!(
        hint.contains("spr") || hint.contains("system register"),
        "hint: {hint}"
    );
    assert!(hint.contains("fp") || hint.contains("x29"), "hint: {hint}");
}

#[test]
fn register_not_found_suggestion_mentions_spr_fallback() {
    let hint = suggestion_for("Register not found: CurrentEL").to_ascii_lowercase();
    assert!(hint.contains("register"), "hint: {hint}");
    assert!(
        hint.contains("spr") || hint.contains("system register"),
        "hint: {hint}"
    );
}

#[test]
fn unknown_command_suggestion_explains_name_error() {
    let hint = suggestion_for("unknown command: Data.Set").to_ascii_lowercase();
    assert!(hint.contains("command"), "hint: {hint}");
    assert!(
        hint.contains("spelling") || hint.contains("does not exist") || hint.contains("name"),
        "hint should say the command name is wrong: {hint}"
    );
    // The suggestion must be actionable inside the MCP toolset itself: an
    // agent that hit an unknown command (live-verified example: List.VIEW on
    // R.2023.02, which does not exist in that T32 version) can look the
    // command up through the bundled documentation tools.
    assert!(
        hint.contains("search_trace32_docs"),
        "hint should point at search_trace32_docs: {hint}"
    );
}

#[test]
fn target_running_suggestion_points_at_break_() {
    let hint = suggestion_for("target running, command rejected").to_ascii_lowercase();
    assert!(hint.contains("break_"), "hint: {hint}");
}

#[test]
fn target_not_running_suggestion_points_at_state_without_recommending_break() {
    let err = Error::from_status(ApiFamily::Function, 3, None);
    assert_eq!(category(&err), "FunctionError");
    assert!(message(&err).contains("target not running (T32_ERR_STD_NOTRUNNING)"));
    assert_eq!(
        suggestion(&err),
        "The target is not running (T32_ERR_STD_NOTRUNNING) — it is already stopped or the \
         system is down. Check get_state; if the system is down, bring it up with \
         run_command(\"SYStem.Up\") or your board bring-up script instead of calling 'break_'."
    );
    // A custom detail still matches the NOTRUNNING pattern through its STD name.
    let hint = suggestion_for("TRACE32 function evaluation failed: T32_ERR_STD_NOTRUNNING")
        .to_ascii_lowercase();
    assert!(hint.contains("get_state"), "hint: {hint}");
    assert!(hint.contains("system.up"), "hint: {hint}");
}

#[test]
fn target_system_down_suggestion_points_at_bringup() {
    // Live-verified on R.2023.02: evaluate_function reports "target system
    // down" when the debug connection to the core is gone (state 0).
    let hint = suggestion_for("TRACE32 function evaluation failed: target system down")
        .to_ascii_lowercase();
    assert!(hint.contains("system.up"), "hint: {hint}");
    assert!(hint.contains("get_state"), "hint: {hint}");
}

#[test]
fn api_error_4_suggestion_explains_the_reset() {
    // Live-verified on R.2023.02: while the system is down, register-object
    // reads answer with status 4 and an empty detail, so only the code can
    // drive the advice. Official t32.h: 4 = T32_ERR_STD_RESET ("target is
    // in reset"); 123 is T32_ERR_STD_LOCKED.
    let hint = suggestion(&Error::Api {
        code: 4,
        detail: None,
    })
    .to_ascii_lowercase();
    assert!(
        hint.contains("reset") && hint.contains("get_state"),
        "hint should explain the reset and point at get_state: {hint}"
    );
    // Generic API codes keep the frozen default.
    let generic = suggestion(&Error::Api {
        code: 200,
        detail: None,
    })
    .to_ascii_lowercase();
    assert!(
        generic.contains("stale") && !generic.contains("reset"),
        "generic API codes keep the stale-connection default: {generic}"
    );
}

#[test]
fn api_error_16_suggestion_explains_the_bus_error() {
    // Live-verified on R.2023.02: reading an address the target does not map
    // (beyond the mapped window) answers with status 16 and an empty detail
    // while the connection itself is healthy. Official t32.h:
    // 16 = T32_ERR_STD_BUSERROR. The stale-connection default advice was
    // actively misleading in that situation (bug #10).
    let hint = suggestion(&Error::Api {
        code: 16,
        detail: None,
    })
    .to_ascii_lowercase();
    assert!(
        hint.contains("bus error") && hint.contains("unmapped"),
        "hint should explain the bus error and unmapped regions: {hint}"
    );
    assert!(
        !hint.contains("ping") && !hint.contains("stale"),
        "hint must not claim a stale connection: {hint}"
    );
}

#[test]
fn api_error_140_suggestion_explains_the_debug_port_failure() {
    // Live-observed 2026-12-17 in the trace32-agent session log: a
    // read_memory_typed call at 0x30040000 answered TRACE32 API error 140
    // with no detail. Official t32.h: 140 = T32_ERR_STD_DEBUGPORTFAIL.
    // The generic "connection state may be stale, try ping or reconnect"
    // advice sent the agent toward the healthy connection instead of the
    // target-side debug link (and trace32-agent's prompt says not to loop
    // bring-up on this failure).
    let hint = suggestion(&Error::Api {
        code: 140,
        detail: None,
    })
    .to_ascii_lowercase();
    assert!(
        hint.contains("debug port"),
        "hint must name the debug port: {hint}"
    );
    assert!(
        hint.contains("hardware") || hint.contains("debug link") || hint.contains("debug-link"),
        "hint must identify the hardware/debug-link cause: {hint}"
    );
    assert!(
        hint.contains("do not") && (hint.contains("loop") || hint.contains("retry")),
        "hint must discourage repeated bring-up: {hint}"
    );
    assert!(
        !hint.contains("connection state may be stale"),
        "hint must not fall through to the stale-connection default: {hint}"
    );
}

#[test]
fn register_fn2_maps_to_a_core_range_parameter_error() {
    // Official t32.h: FN2 on the register object is *_REGOBJ_MAXCORE
    // (0x1031 read / 0x1041 write) — the requested core id exceeds the
    // number of cores. Live-verified on a dual-core Cortex-A53: asking for
    // core 2 makes every register width answer status 91 (bug #9).
    let err = Error::from_status(ApiFamily::Register, 91, None);
    assert_eq!(category(&err), "RegisterError");
    match &err {
        Error::RegisterParameter(text) => {
            assert!(
                text.contains("exceeds the number of cores"),
                "default detail must name the core-range cause: {text}"
            );
            assert!(
                text.contains("FN2"),
                "default detail must keep the FN2 marker: {text}"
            );
        }
        other => panic!("expected RegisterParameter, got {other:?}"),
    }
    // The suggestion points at the core range instead of hinting at a halt.
    let hint = suggestion(&err).to_ascii_lowercase();
    assert!(
        hint.contains("core") && hint.contains("0"),
        "hint should explain the core id range: {hint}"
    );
    assert!(
        !hint.contains("break_"),
        "hint must not suggest halting for an out-of-range core: {hint}"
    );
    // A wire-provided detail still wins over the default text.
    let detailed = Error::from_status(ApiFamily::Register, 91, Some("wire detail".into()));
    match detailed {
        Error::RegisterParameter(text) => assert_eq!(text, "wire detail"),
        other => panic!("expected RegisterParameter, got {other:?}"),
    }
}

#[test]
fn missing_breakpoint_suggestion_points_at_listing() {
    let hint = suggestion_for("no breakpoint exists at 0x1000").to_ascii_lowercase();
    assert!(hint.contains("list_breakpoints"), "hint: {hint}");
}

#[test]
fn breakpoint_still_listed_suggestion_asks_for_recheck() {
    let hint = suggestion_for("breakpoint still listed after delete").to_ascii_lowercase();
    assert!(hint.contains("delete_breakpoint"), "hint: {hint}");
    assert!(
        hint.contains("retry") || hint.contains("again"),
        "hint should ask for a retry: {hint}"
    );
    // A message without the word `breakpoint` must not match this rule.
    let generic = suggestion_for("the file is still listed").to_ascii_lowercase();
    assert!(!generic.contains("delete_breakpoint"), "hint: {generic}");
}

#[test]
fn suggestions_never_panic_on_arbitrary_input() {
    let long = "a".repeat(10_000);
    let inputs = [
        "",
        " ",
        "\0",
        "bus error at address SPR:",
        "bus error at address",
        "wrong parameter type address symbol not found unknown command",
        "寄存器不存在 🚀 emoji",
        long.as_str(),
        "symbol not found\u{0}still listed",
    ];
    for input in inputs {
        let body = payload(&Error::Command(input.to_owned()));
        assert!(body["error"].is_string());
        assert!(body["message"].is_string());
        assert!(body["suggestion"].is_string());
    }
}

#[test]
fn fn1_on_state_family_is_a_generic_api_error() {
    // trace_state / reset_cpu / get_practice_state / address_translate all
    // use the State family, which has no FN1 entry in the mapping table, so
    // a status 90 surfaces as ApiError rather than a family error
    // (docs/protocol-spec.md §2.6).
    let err = Error::from_status(ApiFamily::State, 90, None);
    assert_eq!(category(&err), "ApiError");
    let body = message(&err);
    assert!(body.contains("FN1"), "message must name the marker: {body}");
    assert_eq!(
        suggestion(&err),
        "Connection state may be stale. Try calling 'ping' or reconnecting."
    );
}

#[test]
fn mmu_translation_failure_is_an_api_error() {
    // FN1 status 0x5A carries the official T32_ERR_MMUTRANSLATION_FAIL
    // semantics; the 0x10b0 constant does not fit Error::Api's u8 code.
    let err = Error::Api {
        code: 0x5A,
        detail: Some("MMU translation failed".to_owned()),
    };
    assert_eq!(category(&err), "ApiError");
    assert!(
        message(&err).contains("MMU translation failed"),
        "message must preserve the detail"
    );
    assert!(
        suggestion(&err).contains("ping"),
        "suggestion should point at a liveness check"
    );
}

#[test]
fn halt_rejection_suggestion_does_not_recommend_break_() {
    // Bug #11: a break_ whose Break command was rejected with "target
    // running" is rewritten into the halt-specific message; its suggestion
    // must describe recovery, never "call break_ first" (the failing action).
    let suggestion = suggestion_for(
        "halt was rejected while the target is running: target running (T32_ERR_STD_RUNNING)",
    );
    assert!(
        suggestion.contains("power-cycle") && suggestion.contains("SYStem.Up"),
        "suggestion must point at board recovery: {suggestion}"
    );
    assert!(
        suggestion.contains("snoop_pc"),
        "suggestion must offer the SNOOPer diagnosis path: {suggestion}"
    );
    assert!(
        !suggestion.contains("break_' first"),
        "a failing halt must not recommend calling break_: {suggestion}"
    );
    assert!(
        !suggestion.contains("ping"),
        "the connection is healthy in this failure mode; no reconnect hint: {suggestion}"
    );
}
