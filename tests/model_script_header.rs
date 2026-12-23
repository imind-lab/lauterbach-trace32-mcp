// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the PRACTICE script header parser and call validator.
//!
//! The header contract (interface version, `strict` flag, and the
//! `arguments` declarations) is borrowed as a behavior basis from the
//! official t32mcp repository (see `docs/official-t32mcp-review.md` P0-2);
//! the implementation is original. Every error message below is frozen in
//! `docs/tool-spec.md` §稳定文本.

use serde_json::{Value, json};

use lauterbach_trace32_mcp::model::script_header::{
    ArgumentKind, ArgumentType, SCRIPT_INTERFACE_VERSION, parse_header, render_args_line,
    validate_call,
};

/// A valid header script used by the happy-path tests.
const HEADER_SCRIPT: &str = "\
; lauterbach-trace32-mcp script header
; {
;   \"interface\": 1,
;   \"strict\": true,
;   \"arguments\": {
;     \"addr\":   { \"type\": \"address\" },
;     \"sym\":    { \"type\": \"symbol\", \"optional\": true },
;     \"level\":  { \"enum\": [\"info\", \"warn\"], \"optional\": true },
;     \"p\":      { \"pattern\": \"^[a-z]{2,4}$\", \"optional\": true },
;     \"n\":      { \"type\": \"number\", \"optional\": true }
;   }
; }
PRINT \"code follows\"
ENDDO
";

fn args_object(pairs: &[(&str, &str)]) -> serde_json::Map<String, Value> {
    serde_json::Map::from_iter(
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), json!(value))),
    )
}

/// Type alias indirection to keep the test body shorter.
type ScriptHeader = lauterbach_trace32_mcp::model::script_header::ScriptHeader;

fn expect_header(script: &str) -> ScriptHeader {
    parse_header(script.as_bytes())
        .expect("header must parse")
        .expect("header must be present")
}

#[test]
fn interface_version_is_one() {
    assert_eq!(SCRIPT_INTERFACE_VERSION, 1);
}

#[test]
fn missing_or_empty_comment_block_means_no_header() {
    // Plain script with no leading comments.
    assert!(
        parse_header(b"PRINT \"x\"\r\nENDDO\r\n")
            .expect("parse")
            .is_none()
    );
    // Empty file.
    assert!(parse_header(b"").expect("parse").is_none());
    // Leading blank lines followed by code.
    assert!(
        parse_header(b"\r\n\r\nPRINT \"x\"\r\n")
            .expect("parse")
            .is_none()
    );
    // Comment block without any JSON object.
    assert!(
        parse_header(b"; just prose\r\n; about the script\r\nPRINT \"x\"\r\n")
            .expect("parse")
            .is_none()
    );
    // Header JSON is detected even when prose precedes the first `{`.
    let header = parse_header(b"; meta: {\"interface\": 1}\r\nPRINT \"x\"\r\n")
        .expect("parse")
        .expect("header must be present");
    assert_eq!(header.interface, Some(1.0));
}

#[test]
fn prose_brackets_and_brace_placeholders_are_not_headers() {
    // The header is the first complete JSON *object*; prose may contain
    // square brackets or a non-JSON brace placeholder without making the
    // header malformed.
    assert!(
        parse_header(b"; see [README] for usage\r\nPRINT \"x\"\r\n")
            .expect("brackets are prose")
            .is_none()
    );
    assert!(
        parse_header(b"; usage: {name} [optional]\r\nPRINT \"x\"\r\n")
            .expect("a brace placeholder is prose")
            .is_none()
    );
}

#[test]
fn text_after_a_complete_header_object_is_ignored() {
    // A trailing explanatory comment line after the object must not turn the
    // header into "trailing characters".
    let script = "\
; {\"interface\": 1}
; the header above is followed by one more note
PRINT \"x\"
";
    let header = expect_header(script);
    assert_eq!(header.interface, Some(1.0));

    let trailing_on_same_line = "; {\"interface\": 1} see the manual\nPRINT \"x\"\n";
    let header = expect_header(trailing_on_same_line);
    assert_eq!(header.interface, Some(1.0));
}

#[test]
fn parses_a_full_header_with_all_argument_kinds() {
    let header = expect_header(HEADER_SCRIPT);
    assert_eq!(header.interface, Some(1.0));
    assert!(header.strict);

    let arguments = header.arguments.expect("arguments must be declared");
    assert_eq!(arguments.len(), 5);

    let addr = &arguments[0];
    assert_eq!(addr.name, "addr");
    assert!(!addr.optional);
    assert!(matches!(
        addr.kind,
        ArgumentKind::Type(ArgumentType::Address)
    ));

    let sym = &arguments[1];
    assert_eq!(sym.name, "sym");
    assert!(sym.optional);
    assert!(matches!(sym.kind, ArgumentKind::Type(ArgumentType::Symbol)));

    let level = &arguments[2];
    assert!(matches!(
        &level.kind,
        ArgumentKind::Enum(values) if values == &["info".to_owned(), "warn".to_owned()]
    ));

    let p = &arguments[3];
    assert!(matches!(&p.kind, ArgumentKind::Pattern(text) if text.source() == "^[a-z]{2,4}$"));

    let n = &arguments[4];
    assert!(matches!(n.kind, ArgumentKind::Type(ArgumentType::Number)));
}

#[test]
fn slash_slash_comments_and_indented_markers_parse() {
    let script = "\
// {
//   \"interface\": 1,
//   \"arguments\": { \"n\": { \"type\": \"number\", \"optional\": true } }
// }
PRINT \"x\"
";
    let header = expect_header(script);
    assert_eq!(header.interface, Some(1.0));
    assert_eq!(header.arguments.unwrap().len(), 1);

    let indented = "\
  ; {
  ;   \"interface\": 1
  ; }
PRINT \"x\"
";
    assert_eq!(expect_header(indented).interface, Some(1.0));
}

#[test]
fn crlf_line_endings_parse() {
    let script = "; {\r\n;   \"interface\": 1\r\n; }\r\nPRINT \"x\"\r\n";
    let header = expect_header(script);
    assert_eq!(header.interface, Some(1.0));
}

#[test]
fn interface_without_arguments_is_accepted() {
    let script = "; {\"interface\": 1}\nPRINT \"x\"\n";
    let header = expect_header(script);
    assert!(header.arguments.is_none());
}

#[test]
fn malformed_json_is_rejected_with_the_frozen_message() {
    let script = "; {\"interface\": 1,\nPRINT \"x\"\n";
    let error = parse_header(script.as_bytes()).expect_err("header must be rejected");
    assert!(
        error.starts_with("script header is not valid JSON: "),
        "unexpected error: {error}"
    );
}

#[test]
fn non_object_header_is_rejected() {
    let script = "; [1, 2]\nPRINT \"x\"\n";
    assert!(parse_header(script.as_bytes()).is_err());
    // The message names the expectation as a JSON failure.
    let script = "; \"just a string\"\nPRINT \"x\"\n";
    assert!(parse_header(script.as_bytes()).is_err());
}

#[test]
fn unsupported_interface_versions_are_rejected() {
    let script = "; {\"interface\": 2}\nPRINT \"x\"\n";
    assert_eq!(
        parse_header(script.as_bytes()).expect_err("interface 2"),
        "script header interface 2 exceeds the supported interface v1; upgrade the server or remove script_args"
    );

    let script = "; {\"interface\": 0}\nPRINT \"x\"\n";
    assert_eq!(
        parse_header(script.as_bytes()).expect_err("interface 0"),
        "script header interface 0 is not supported; expected 1 (SCRIPT_INTERFACE_VERSION)"
    );

    let script = "; {\"interface\": 1.5}\nPRINT \"x\"\n";
    let error = parse_header(script.as_bytes()).expect_err("interface 1.5");
    assert!(error.starts_with("script header interface "), "{error}");
}

#[test]
fn malformed_interface_and_strict_declarations_are_rejected() {
    let script = "; {\"interface\": \"1\"}\nPRINT \"x\"\n";
    assert_eq!(
        parse_header(script.as_bytes()).expect_err("non-numeric interface"),
        "script header interface must be a number"
    );

    let script = "; {\"interface\": 1, \"strict\": \"yes\"}\nPRINT \"x\"\n";
    assert_eq!(
        parse_header(script.as_bytes()).expect_err("strict must be boolean"),
        "script header strict must be a boolean"
    );
}

#[test]
fn unknown_top_level_keys_are_rejected() {
    let script = "; {\"interface\": 1, \"magic\": true}\nPRINT \"x\"\n";
    assert_eq!(
        parse_header(script.as_bytes()).expect_err("unknown key"),
        "unknown script header key: magic"
    );
}

#[test]
fn malformed_arguments_declarations_are_rejected() {
    let script = "; {\"arguments\": [1]}\nPRINT \"x\"\n";
    assert_eq!(
        parse_header(script.as_bytes()).expect_err("arguments not an object"),
        "script header arguments must be an object"
    );

    let script = "; {\"arguments\": {\"a\": 5}}\nPRINT \"x\"\n";
    assert_eq!(
        parse_header(script.as_bytes()).expect_err("argument spec not an object"),
        "script header argument a must be an object"
    );

    let script =
        "; {\"arguments\": {\"a\": {\"type\": \"address\", \"pattern\": \"x\"}}}\nPRINT \"x\"\n";
    assert_eq!(
        parse_header(script.as_bytes()).expect_err("two kinds"),
        "script header argument a must declare exactly one of type, pattern, or enum"
    );

    let script = "; {\"arguments\": {\"a\": {\"bogus\": 1}}}\nPRINT \"x\"\n";
    assert_eq!(
        parse_header(script.as_bytes()).expect_err("unknown argument key"),
        "script header argument a must declare exactly one of type, pattern, or enum"
    );

    let script = "; {\"arguments\": {\"a\": {\"type\": \"uuid\"}}}\nPRINT \"x\"\n";
    assert_eq!(
        parse_header(script.as_bytes()).expect_err("unknown type"),
        "script header argument a declares an unknown type uuid"
    );

    let script = "; {\"arguments\": {\"a\": {\"pattern\": 42}}}\nPRINT \"x\"\n";
    assert_eq!(
        parse_header(script.as_bytes()).expect_err("pattern not a string"),
        "script header argument a declares a pattern that is not a string"
    );

    let script = "; {\"arguments\": {\"a\": {\"pattern\": \"(\"}}}\nPRINT \"x\"\n";
    assert!(
        parse_header(script.as_bytes())
            .expect_err("invalid regex")
            .starts_with("script header argument a declares an invalid pattern: ")
    );

    let script = "; {\"arguments\": {\"a\": {\"enum\": \"info\"}}}\nPRINT \"x\"\n";
    assert_eq!(
        parse_header(script.as_bytes()).expect_err("enum not an array"),
        "script header argument a declares an enum that is not a string array"
    );

    let script = "; {\"arguments\": {\"a\": {\"enum\": [1]}}}\nPRINT \"x\"\n";
    assert_eq!(
        parse_header(script.as_bytes()).expect_err("enum not strings"),
        "script header argument a declares an enum that is not a string array"
    );

    let script =
        "; {\"arguments\": {\"a\": {\"type\": \"symbol\", \"optional\": \"yes\"}}}\nPRINT \"x\"\n";
    assert_eq!(
        parse_header(script.as_bytes()).expect_err("optional not boolean"),
        "script header argument a optional must be a boolean"
    );
}

#[test]
fn patterns_are_validated_in_their_anchored_form() {
    // `(?x)` verbose mode turns `# ...` into a comment running to the end of
    // the pattern. Bare, `(?x)abc # comment` compiles; the `\A(?: ... )\z`
    // wrapper used for full-value matching lets the comment swallow the
    // closing `)\z`, so the anchored form cannot compile. Parse time must
    // reject it rather than failing (or panicking) during a call.
    let script = "; {\"arguments\": {\"a\": {\"pattern\": \"(?x)abc # comment\"}}}\nPRINT \"x\"\n";
    assert!(
        parse_header(script.as_bytes())
            .expect_err("the anchored pattern must fail to compile")
            .starts_with("script header argument a declares an invalid pattern: ")
    );

    // A verbose pattern without a trailing comment anchors fine and keeps
    // matching only the whole value.
    let script = "; {\"arguments\": {\"a\": {\"pattern\": \"(?x) abc\"}}}\nPRINT \"x\"\n";
    let header = parse_header(script.as_bytes())
        .expect("the anchored pattern must compile")
        .expect("header must be present");
    validate_call(Some(&header), &args_object(&[("a", "abc")])).expect("a full match");
    assert!(
        validate_call(Some(&header), &args_object(&[("a", "abcd")])).is_err(),
        "the anchored pattern must reject a partial match"
    );
}

#[test]
fn metacharacters_are_rejected_for_every_argument_kind() {
    // The rendered `key=value` pairs are appended to a `DO` command line,
    // so `&` (command separator), `;` (comment), quotes, and control
    // characters must be rejected even when a permissive pattern or enum
    // declaration would accept the value: only the frozen `string` class
    // carried this exclusion before.
    let pattern = "; {\"arguments\": {\"a\": {\"pattern\": \".*\"}}}\nPRINT \"x\"\n";
    let header = parse_header(pattern.as_bytes())
        .expect("pattern compiles")
        .expect("header must be present");
    // (A newline or tab is whitespace and keeps the frozen whitespace
    // message, which wins by design.)
    for value in ["a&b", "a;b", "a\"b", "a\u{1}b"] {
        let error = validate_call(Some(&header), &args_object(&[("a", value)]))
            .expect_err("the metacharacter value must be rejected");
        assert_eq!(
            error,
            "script argument values must not contain '&', ';', quotes, or control characters \
             (PRACTICE command metacharacters): declare the script differently or use \
             set_practice_macro",
            "value {value:?}"
        );
    }

    let enumeration = "; {\"arguments\": {\"a\": {\"enum\": [\"ok\", \"a&b\"]}}}\nPRINT \"x\"\n";
    let header = parse_header(enumeration.as_bytes())
        .expect("enum header parses")
        .expect("header must be present");
    let error = validate_call(Some(&header), &args_object(&[("a", "a&b")]))
        .expect_err("the enum metacharacter value must be rejected");
    assert!(
        error.contains("must not contain '&'"),
        "enum rejection carries the metacharacter message: {error}"
    );
}

#[test]
fn argument_names_with_metacharacters_are_rejected_at_parse_time() {
    // The rendered 'name=value' pair is appended to a DO command line, so
    // the name is as much of the injection surface as the value (frozen
    // rule: keys and values must not carry PRACTICE metacharacters). A
    // header declaring such a name is rejected when the header is parsed,
    // before any call can pass a value for it.
    // The names are embedded as JSON via `json!` so the quote and the
    // control character are properly escaped in the script source (a raw
    // quote would break the outer JSON object instead).
    for name in ["x&bad", "x;bad", "x\"bad", "x\u{1}bad"] {
        let script = format!(
            "; {}\nPRINT \"x\"\n",
            serde_json::json!({"arguments": {name: {"type": "string"}}})
        );
        let error =
            parse_header(script.as_bytes()).expect_err("a metacharacter name must be rejected");
        assert!(
            error.contains("must not contain '&', ';', quotes, or control characters"),
            "name {name:?}: {error}"
        );
    }
}

#[test]
fn a_leading_utf8_bom_does_not_discard_the_header() {
    // PowerShell's 'Set-Content -Encoding UTF8' writes a BOM, which is
    // not whitespace: without stripping it the first line stops the
    // comment-block scan and the header (a strict policy declaration, the
    // argument contract) silently disappears — strict scripts would be
    // rejected as undeclared and script_args silently dropped.
    let script = "\u{feff}; {\"strict\": true, \"arguments\": {\"a\": {\"type\": \"symbol\"}}}\nPRINT \"x\"\n";
    let header = parse_header(script.as_bytes())
        .expect("the header must parse")
        .expect("the header must be present");
    assert!(header.strict);
    validate_call(Some(&header), &args_object(&[("a", "sym")]))
        .expect("a declared argument passes validation");
    assert!(
        validate_call(Some(&header), &args_object(&[("a", "a-b")])).is_err(),
        "kind validation still applies behind a BOM"
    );
}

#[test]
fn non_utf8_script_body_after_the_comment_block_is_ignored() {
    // The body is opaque and may use a local legacy encoding; only the
    // leading comment block must be valid UTF-8. A GBK-style body byte after
    // the first non-comment line must not hide a valid header.
    let mut bytes = b"; {\"strict\": true}\r\nPRINT \"x\"\r\n".to_vec();
    bytes.extend_from_slice(&[0xff, 0xfe, b'\r', b'\n']);
    let header = parse_header(&bytes)
        .expect("non-UTF-8 body must not fail the header parse")
        .expect("header must be present");
    assert!(header.strict);
}

#[test]
fn invalid_utf8_inside_the_header_comment_is_rejected() {
    let bytes = b"; {\"strict\": true} \xff\nPRINT \"x\"\n";
    let error = parse_header(bytes).expect_err("header comment must be valid UTF-8");
    assert!(
        error.starts_with("script header is not valid JSON: "),
        "unexpected error: {error}"
    );
}

#[test]
fn the_header_block_ends_at_the_first_non_comment_line() {
    // A later comment block in the script body must not contribute header
    // fields (for example, silently enabling strict mode).
    let bytes = b"; {\"interface\": 1}\nPRINT \"x\"\n; {\"strict\": true}\n";
    let header = parse_header(bytes)
        .expect("header parses")
        .expect("header present");
    assert!(!header.strict);
}

#[test]
fn predefined_types_match_their_frozen_character_classes() {
    assert!(ArgumentType::Address.matches("D:0x20000000"));
    assert!(ArgumentType::Address.matches("0x1000"));
    assert!(ArgumentType::Address.matches("P:0x8000"));
    assert!(ArgumentType::Address.matches("mem:0x10"));
    assert!(!ArgumentType::Address.matches(""));
    assert!(!ArgumentType::Address.matches("0x1 000"));
    assert!(!ArgumentType::Address.matches("a\tb"));

    assert!(ArgumentType::Symbol.matches("g_cnt"));
    assert!(ArgumentType::Symbol.matches("_private"));
    assert!(!ArgumentType::Symbol.matches("a-b"));
    assert!(!ArgumentType::Symbol.matches("a.b"));
    assert!(!ArgumentType::Symbol.matches("a b"));

    assert!(ArgumentType::Wildcard.matches("D:0x*"));
    assert!(ArgumentType::Wildcard.matches("app_*"));
    assert!(ArgumentType::Wildcard.matches("a?b"));
    assert!(ArgumentType::Wildcard.matches("[abc]"));
    assert!(ArgumentType::Wildcard.matches("sym:*"));
    assert!(!ArgumentType::Wildcard.matches("a b"));
    assert!(!ArgumentType::Wildcard.matches(""));

    assert!(ArgumentType::Number.matches("123"));
    // PRACTICE decimal literals carry a trailing dot.
    assert!(ArgumentType::Number.matches("123."));
    assert!(!ArgumentType::Number.matches("12.3"));
    assert!(!ArgumentType::Number.matches("-1"));
    assert!(!ArgumentType::Number.matches("0x12"));
    assert!(!ArgumentType::Number.matches("'a'"));

    // The string class rejects quotes, ampersand, and control characters;
    // whitespace passes the class check but is rejected by the caller.
    assert!(ArgumentType::String.matches("hello world"));
    assert!(!ArgumentType::String.matches("a\"b"));
    assert!(!ArgumentType::String.matches("a&b"));
    assert!(!ArgumentType::String.matches("a\nb"));
    assert!(!ArgumentType::String.matches(""));
    assert!(!ArgumentType::String.matches("a\x1fb"));
}

#[test]
fn type_names_and_unknown_types() {
    assert_eq!(ArgumentType::Address.name(), "address");
    assert_eq!(ArgumentType::Symbol.name(), "symbol");
    assert_eq!(ArgumentType::Wildcard.name(), "wildcard");
    assert_eq!(ArgumentType::String.name(), "string");
    assert_eq!(ArgumentType::Number.name(), "number");
    assert!(matches!(
        ArgumentType::parse("address"),
        Some(ArgumentType::Address)
    ));
    assert!(matches!(
        ArgumentType::parse("symbol"),
        Some(ArgumentType::Symbol)
    ));
    assert!(matches!(
        ArgumentType::parse("wildcard"),
        Some(ArgumentType::Wildcard)
    ));
    assert!(matches!(
        ArgumentType::parse("string"),
        Some(ArgumentType::String)
    ));
    assert!(matches!(
        ArgumentType::parse("number"),
        Some(ArgumentType::Number)
    ));
    assert!(ArgumentType::parse("uuid").is_none());
    assert!(ArgumentType::parse("ADDRESS").is_none());
}

// ---------------------------------------------------------------------------
// Call validation
// ---------------------------------------------------------------------------

#[test]
fn no_header_skips_validation_and_argument_passing() {
    assert_eq!(
        validate_call(None, &args_object(&[])).unwrap(),
        Vec::<(String, String)>::new()
    );
    // Even a non-empty argument object is silently ignored: the contract is
    // "no header, no validation, no passing".
    let pairs = validate_call(None, &args_object(&[("a", "1")])).unwrap();
    assert!(pairs.is_empty());
}

#[test]
fn header_without_arguments_accepts_only_an_empty_object() {
    let header = parse_header(b"; {\"interface\": 1}\r\nPRINT \"x\"\r\n")
        .expect("parse")
        .expect("header");
    assert_eq!(
        validate_call(Some(&header), &args_object(&[])).unwrap(),
        Vec::<(String, String)>::new()
    );
    let error =
        validate_call(Some(&header), &args_object(&[("a", "1")])).expect_err("unexpected arg");
    assert_eq!(error, "unknown script argument: a");
}

#[test]
fn full_passing_run_is_ordered_and_literal() {
    // Values are validated against their kinds, then emitted in the header's
    // declaration order — not the argument object's key order.
    let header = expect_header(HEADER_SCRIPT);
    let pairs = validate_call(
        Some(&header),
        &args_object(&[
            ("n", "42."),
            ("p", "ab"),
            ("level", "warn"),
            ("addr", "D:0x20000000"),
            ("sym", "g_var"),
        ]),
    )
    .expect("call must validate");
    assert_eq!(
        pairs,
        vec![
            ("addr".to_owned(), "D:0x20000000".to_owned()),
            ("sym".to_owned(), "g_var".to_owned()),
            ("level".to_owned(), "warn".to_owned()),
            ("p".to_owned(), "ab".to_owned()),
            ("n".to_owned(), "42.".to_owned()),
        ]
    );
    assert_eq!(
        render_args_line(&pairs),
        "addr=D:0x20000000 sym=g_var level=warn p=ab n=42."
    );
    assert_eq!(render_args_line(&[]), "");
}

#[test]
fn missing_required_and_unknown_arguments_are_rejected() {
    let header = expect_header(HEADER_SCRIPT);

    let error = validate_call(Some(&header), &args_object(&[])).expect_err("all missing");
    assert_eq!(error, "missing required script argument: addr");

    let error = validate_call(
        Some(&header),
        &args_object(&[("addr", "D:0x10"), ("bogus", "x")]),
    )
    .expect_err("unknown argument");
    assert_eq!(error, "unknown script argument: bogus");
}

#[test]
fn optional_missing_args_are_skipped() {
    let header = expect_header(HEADER_SCRIPT);
    let pairs = validate_call(
        Some(&header),
        &args_object(&[("addr", "D:0x10"), ("level", "info"), ("n", "1")]),
    )
    .expect("optional may be omitted");
    assert_eq!(pairs.len(), 3);
}

#[test]
fn non_string_values_are_rejected_with_their_json_type() {
    let header = expect_header(HEADER_SCRIPT);
    let mut args = args_object(&[("addr", "D:0x10")]);
    args.insert("n".to_owned(), json!(42));
    let error = validate_call(Some(&header), &args).expect_err("number value");
    assert_eq!(
        error,
        "script argument n has type number but the value is not a string"
    );

    let mut args = args_object(&[("addr", "D:0x10")]);
    args.insert("level".to_owned(), json!(["info"]));
    let error = validate_call(Some(&header), &args).expect_err("array value");
    assert_eq!(
        error,
        "script argument level has type array but the value is not a string"
    );
}

#[test]
fn kind_mismatches_are_rejected_with_frozen_messages() {
    let header = expect_header(HEADER_SCRIPT);

    let error = validate_call(
        Some(&header),
        // No whitespace in the value: a value with whitespace is rejected
        // by the whitespace rule before the kind check (see the test above).
        &args_object(&[("addr", "not_an_address!"), ("p", "ab"), ("n", "1")]),
    )
    .expect_err("address mismatch");
    assert_eq!(
        error,
        "script argument addr does not match its declared type address"
    );

    let error = validate_call(
        Some(&header),
        &args_object(&[("addr", "D:0x10"), ("p", "abcde"), ("n", "1")]),
    )
    .expect_err("pattern mismatch");
    assert_eq!(
        error,
        "script argument p does not match its declared pattern"
    );

    let error = validate_call(
        Some(&header),
        &args_object(&[("addr", "D:0x10"), ("p", "ab"), ("level", "debug")]),
    )
    .expect_err("enum mismatch");
    assert_eq!(
        error,
        "script argument level is not one of the declared enum values"
    );
}

#[test]
fn whitespace_in_keys_or_values_is_rejected() {
    // A `string`-typed value passes the class check but cannot be passed on
    // the space-separated DO argument line.
    let script =
        "; {\"interface\": 1, \"arguments\": {\"msg\": {\"type\": \"string\"}}}\nPRINT \"x\"\n";
    let header = expect_header(script);
    let error =
        validate_call(Some(&header), &args_object(&[("msg", "hello world")])).expect_err("space");
    assert_eq!(
        error,
        "script argument key or value contains whitespace: pass arguments without spaces or use set_practice_macro instead"
    );

    // Whitespace wins over the kind check for other types.
    let error = validate_call(Some(&header), &args_object(&[("msg", "a\nb")]))
        .expect_err("control whitespace");
    assert_eq!(
        error,
        "script argument key or value contains whitespace: pass arguments without spaces or use set_practice_macro instead"
    );

    // A whitespace-containing key cannot reach the declared set either.
    let mut args = args_object(&[]);
    args.insert("ms g".to_owned(), json!("x"));
    let error = validate_call(Some(&header), &args).expect_err("whitespace key");
    assert_eq!(
        error,
        "script argument key or value contains whitespace: pass arguments without spaces or use set_practice_macro instead"
    );
}

#[test]
fn headers_using_forward_slash_comment_json_work_end_to_end() {
    let script = "\
// {
//   \"interface\": 1,
//   \"arguments\": { \"sym\": { \"type\": \"symbol\" } }
// }
PRINT \"x\"
";
    let header = expect_header(script);
    let pairs = validate_call(Some(&header), &args_object(&[("sym", "myVar")])).expect("validate");
    assert_eq!(pairs, vec![("sym".to_owned(), "myVar".to_owned())]);
    assert_eq!(render_args_line(&pairs), "sym=myVar");
}

#[test]
fn invalid_pattern_regex_only_fails_with_a_pattern_argument() {
    // A malformed regex in the header is a header error, not a call error.
    let script =
        "; {\"interface\": 1, \"arguments\": {\"p\": {\"pattern\": \"[\"}}}\nPRINT \"x\"\n";
    assert!(parse_header(script.as_bytes()).is_err());
}
