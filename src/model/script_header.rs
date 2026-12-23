// SPDX-License-Identifier: Apache-2.0

//! PRACTICE script header parsing, argument validation, and argument-line
//! rendering.
//!
//! The header contract — a JSON object in the script's leading comment block
//! declaring `interface`, `strict`, and an `arguments` map whose entries
//! carry exactly one of `type`/`pattern`/`enum` plus an optional `optional`
//! flag — is borrowed as a *behavior basis* from the official t32mcp
//! repository (see `docs/official-t32mcp-review.md` P0-2/P0-3); the
//! implementation is original. Every error string below is frozen in
//! `docs/tool-spec.md` §稳定文本.
//!
//! The parser is a pure function over the script bytes (no filesystem
//! access); `run_practice_script` decides when a header applies and passes
//! the `script_args` object in.

use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Map, Value};

/// The script interface version this server implements. `parse_header`
/// accepts exactly this value (see `docs/tool-spec.md` §脚本头部声明式校验).
pub const SCRIPT_INTERFACE_VERSION: u64 = 1;

/// A parsed script header.
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptHeader {
    /// The declared `interface` value (always equal to
    /// [`SCRIPT_INTERFACE_VERSION`] when present; absent means "unspecified").
    pub interface: Option<f64>,
    /// The `strict` flag. Enforced by the shared `run_script_file` gate:
    /// `run_skill_script` under the `strict` execution policy refuses a
    /// script whose header does not declare `"strict": true`.
    pub strict: bool,
    /// The declared `arguments` map, in declaration order. `None` means the
    /// header declares no arguments (only an empty object is accepted).
    pub arguments: Option<Vec<ScriptArgument>>,
}

/// One declared script argument.
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptArgument {
    pub name: String,
    /// Whether the caller may omit this argument.
    pub optional: bool,
    /// The declared value constraint.
    pub kind: ArgumentKind,
}

/// The value constraint of a declared argument: exactly one of the three
/// forms must be present (frozen by `docs/tool-spec.md`).
#[derive(Debug, Clone, PartialEq)]
pub enum ArgumentKind {
    /// One of the five predefined types.
    Type(ArgumentType),
    /// A user-supplied regular expression, matched against the full value.
    Pattern(PatternConstraint),
    /// A closed list of allowed values.
    Enum(Vec<String>),
}

/// A declared `pattern` constraint: the author's source plus the anchored
/// form compiled once at header-parse time, so validating a call never
/// recompiles the regex.
#[derive(Debug, Clone)]
pub struct PatternConstraint {
    source: String,
    regex: Regex,
}

impl PatternConstraint {
    /// Compile the anchored form of a pattern.
    fn new(source: &str) -> Result<Self, regex::Error> {
        Ok(Self {
            source: source.to_owned(),
            regex: Regex::new(&anchored_pattern(source))?,
        })
    }

    /// The pattern source exactly as the header declared it.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Whether the full value matches the declared pattern.
    fn is_match(&self, value: &str) -> bool {
        self.regex.is_match(value)
    }
}

impl PartialEq for PatternConstraint {
    fn eq(&self, other: &Self) -> bool {
        // The same source is the same constraint, regardless of the
        // compiled program.
        self.source == other.source
    }
}

/// The five predefined argument types with their frozen character classes
/// (`docs/tool-spec.md` §脚本头部声明式校验).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgumentType {
    Address,
    Symbol,
    Wildcard,
    String,
    Number,
}

impl ArgumentType {
    /// The frozen type name used in headers and error messages.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Address => "address",
            Self::Symbol => "symbol",
            Self::Wildcard => "wildcard",
            Self::String => "string",
            Self::Number => "number",
        }
    }

    /// Parse a declared type name; names are exact (case-sensitive) and
    /// unknown names yield `None` (reported as "declares an unknown type").
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "address" => Some(Self::Address),
            "symbol" => Some(Self::Symbol),
            "wildcard" => Some(Self::Wildcard),
            "string" => Some(Self::String),
            "number" => Some(Self::Number),
            _ => None,
        }
    }

    /// Whether `value` matches the type's frozen character class (anchored
    /// full match).
    pub fn matches(&self, value: &str) -> bool {
        type_regex()[self.index()].is_match(value)
    }

    fn index(&self) -> usize {
        match self {
            Self::Address => 0,
            Self::Symbol => 1,
            Self::Wildcard => 2,
            Self::String => 3,
            Self::Number => 4,
        }
    }
}

/// Anchored regular expressions for the five predefined types. The classes
/// are frozen by `docs/tool-spec.md`; `$` anchoring matches the whole value
/// (the regex anchors are equivalent to `\A`/`\z` for these classes, none of
/// which can match an embedded newline via `.`).
static TYPE_REGEX: OnceLock<[Regex; 5]> = OnceLock::new();

fn type_regex() -> &'static [Regex; 5] {
    TYPE_REGEX.get_or_init(|| {
        let classes = [
            r"^[A-Za-z0-9_:.+\-\[\]]+$", // address
            r"^[A-Za-z0-9_]+$",          // symbol
            r"^[A-Za-z0-9_:.*?\[\]]+$",  // wildcard
            r#"^[^"&\x00-\x1f]+$"#,      // string
            r"^[0-9]+\.?$",              // number (PRACTICE decimals carry a trailing dot)
        ];
        classes.map(|class| Regex::new(class).expect("frozen type classes must compile"))
    })
}

/// Parse the script header out of a script's leading comment block, if any.
///
/// The leading comment block is the run of lines at the start of the file
/// that are blank or start with `;` or `//` (after leading whitespace). The
/// first complete JSON object inside it is the header:
///
/// * no complete object in the block → `Ok(None)` (no header; callers skip
///   validation and argument passing). Prose may contain brackets
///   ("see [README] for usage") or brace placeholders ("{name}") without
///   being mistaken for a header;
/// * object-looking JSON (`{` followed by optional whitespace and `"` or
///   `}`) that never parses into an object → `Err` with the frozen message;
/// * a complete object with a non-object JSON value elsewhere in the block
///   (`[1, 2]`, `"text"`) → `Err` "expected a JSON object".
///
/// Text after a complete object in the same comment block (an explanatory
/// line, a trailing note) is ignored, and a prose prefix before the first
/// `{` is tolerated ("meta: {...}"), so scripts may decorate their header
/// block with human-readable lines.
pub fn parse_header(bytes: &[u8]) -> Result<Option<ScriptHeader>, String> {
    // A UTF-8 BOM (PowerShell's `Set-Content -Encoding UTF8` default) is
    // not whitespace, so it would otherwise stop the comment-block scan on
    // the first line and silently discard the header.
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);

    // Decode only the leading comment block; the script body is opaque and
    // may use a local legacy encoding (for example GBK comments) that is not
    // valid UTF-8. Bytes in the leading comment block itself must be UTF-8.
    let mut block = String::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let (line, tail) = match rest.iter().position(|byte| *byte == b'\n') {
            Some(index) => (&rest[..index], &rest[index + 1..]),
            None => (rest, &[][..]),
        };
        rest = tail;
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        // Blank/non-comment lines end the leading comment block before any
        // decoding: this is what keeps an undecodable body from failing the
        // header scan.
        let ascii_trimmed = line.trim_ascii_start();
        let is_blank = ascii_trimmed.is_empty();
        let comment_prefix = if ascii_trimmed.starts_with(b";") {
            Some(1)
        } else if ascii_trimmed.starts_with(b"//") {
            Some(2)
        } else {
            None
        };
        if is_blank {
            block.push('\n');
            continue;
        }
        let Some(prefix_len) = comment_prefix else {
            break;
        };
        let line = std::str::from_utf8(line)
            .map_err(|error| format!("script header is not valid JSON: {error}"))?;
        // Re-trim with Unicode whitespace semantics now that the line is
        // valid UTF-8, matching the previous parser's `trim_start`.
        let trimmed = line.trim_start();
        let rest_text = if prefix_len == 1 {
            trimmed.strip_prefix(';').unwrap_or(trimmed)
        } else {
            trimmed.strip_prefix("//").unwrap_or(trimmed)
        };
        block.push_str(rest_text);
        block.push('\n');
    }

    // Try every `{` in the block, left to right; the first one that parses
    // into a complete JSON object is the header. Only object-looking braces
    // (`{` then optional whitespace then `"` or `}`) count as header
    // attempts, so a prose placeholder such as `{name}` is skipped instead
    // of failing the whole script. A `{` in the same block before the header
    // that looks like JSON but does not parse keeps the frozen malformed
    // message when no later candidate succeeds.
    let mut saw_json_attempt = false;
    let mut first_error: Option<String> = None;
    for (start, _) in block.match_indices('{') {
        let candidate = &block[start..];
        if !looks_like_json_object(candidate) {
            continue;
        }
        saw_json_attempt = true;
        let mut values = serde_json::Deserializer::from_str(candidate).into_iter::<Value>();
        match values.next() {
            Some(Ok(value)) if value.is_object() => {
                return Ok(Some(header_from_value(value)?));
            }
            Some(Ok(_)) => {}
            Some(Err(error)) => {
                first_error.get_or_insert_with(|| error.to_string());
            }
            None => {}
        }
    }
    if let Some(error) = first_error {
        return Err(format!("script header is not valid JSON: {error}"));
    }
    debug_assert!(!saw_json_attempt, "a parsed object returns above");

    // A block without any object-looking brace may still be a non-object
    // JSON header (`[1, 2]`, `"text"`); a block that does not parse as one
    // single JSON value is plain prose and means "no header".
    if trimmed_nonempty(&block).is_some() {
        return Err("script header is not valid JSON: expected a JSON object".to_owned());
    }
    Ok(None)
}

/// Whether text starting with `{` looks like the beginning of a JSON object
/// (`{`, optional whitespace, then `"` for a member or `}` for an empty
/// object). Used to tell a malformed intended header from a prose brace.
fn looks_like_json_object(text: &str) -> bool {
    let mut characters = text.chars();
    if characters.next() != Some('{') {
        return false;
    }
    matches!(
        characters.find(|character| !character.is_whitespace()),
        Some('"') | Some('}')
    )
}

/// Trim a comment block and keep it only when it is in fact a single JSON
/// value, so a pure-JSON block without braces still gets validated.
fn trimmed_nonempty(block: &str) -> Option<&str> {
    let trimmed = block.trim();
    if trimmed.is_empty() {
        return None;
    }
    serde_json::from_str::<Value>(trimmed).ok().map(|_| trimmed)
}

/// Convert a validated `Value::Object` into the typed header.
fn header_from_value(value: Value) -> Result<ScriptHeader, String> {
    let mut header = ScriptHeader {
        interface: None,
        strict: false,
        arguments: None,
    };
    for (key, value) in value.as_object().expect("caller checked is_object") {
        match key.as_str() {
            "interface" => {
                let Some(number) = value.as_f64() else {
                    return Err("script header interface must be a number".to_owned());
                };
                if number != SCRIPT_INTERFACE_VERSION as f64 {
                    return if number > SCRIPT_INTERFACE_VERSION as f64 {
                        Err(format!(
                            "script header interface {number} exceeds the supported interface \
                             v{SCRIPT_INTERFACE_VERSION}; upgrade the server or remove script_args"
                        ))
                    } else {
                        Err(format!(
                            "script header interface {number} is not supported; expected \
                             {SCRIPT_INTERFACE_VERSION} (SCRIPT_INTERFACE_VERSION)"
                        ))
                    };
                }
                header.interface = Some(number);
            }
            "strict" => match value {
                Value::Bool(flag) => header.strict = *flag,
                _ => return Err("script header strict must be a boolean".to_owned()),
            },
            "arguments" => {
                let Value::Object(arguments) = value else {
                    return Err("script header arguments must be an object".to_owned());
                };
                header.arguments = Some(arguments_from_map(arguments)?);
            }
            other => return Err(format!("unknown script header key: {other}")),
        }
    }
    Ok(header)
}

/// Convert the header's `arguments` object into ordered declarations.
fn arguments_from_map(arguments: &Map<String, Value>) -> Result<Vec<ScriptArgument>, String> {
    let mut out = Vec::with_capacity(arguments.len());
    for (name, spec) in arguments {
        // The name becomes the key of a rendered `name=value` pair on a DO
        // command line, so it carries the same metacharacter exclusion as
        // the values (docs/tool-spec.md: keys and values alike). Reject it
        // at parse time, before any call can pass a value for it.
        if name
            .chars()
            .any(|c| matches!(c, '&' | ';' | '"') || c.is_control())
        {
            return Err(format!(
                "script header argument name {name:?} must not contain '&', ';', quotes, or control characters (PRACTICE command metacharacters)"
            ));
        }
        let Value::Object(spec) = spec else {
            return Err(format!("script header argument {name} must be an object"));
        };

        let mut declared_kinds = 0;
        for key in spec.keys() {
            match key.as_str() {
                "type" | "pattern" | "enum" => declared_kinds += 1,
                "optional" => {}
                _ => {
                    return Err(format!(
                        "script header argument {name} must declare exactly one of type, \
                         pattern, or enum"
                    ));
                }
            }
        }
        if declared_kinds != 1 {
            return Err(format!(
                "script header argument {name} must declare exactly one of type, pattern, or enum"
            ));
        }

        let kind = if let Some(type_name) = spec.get("type") {
            let Value::String(type_name) = type_name else {
                return Err(format!(
                    "script header argument {name} declares a non-string type"
                ));
            };
            let Some(argument_type) = ArgumentType::parse(type_name) else {
                return Err(format!(
                    "script header argument {name} declares an unknown type {type_name}"
                ));
            };
            ArgumentKind::Type(argument_type)
        } else if let Some(pattern) = spec.get("pattern") {
            let Value::String(pattern) = pattern else {
                return Err(format!(
                    "script header argument {name} declares a pattern that is not a string"
                ));
            };
            // Validate the regex eagerly so a malformed header fails at
            // parse time ("invalid pattern") rather than at call time. The
            // anchored form is compiled once right here: `check_kind` matches
            // with it on every validated call, and a verbose-mode pattern
            // ending in a `# comment` is valid bare while the closing `)\z`
            // is swallowed by the comment.
            if let Err(error) = Regex::new(pattern) {
                return Err(format!(
                    "script header argument {name} declares an invalid pattern: {error}"
                ));
            }
            let constraint = PatternConstraint::new(pattern).map_err(|error| {
                format!("script header argument {name} declares an invalid pattern: {error}")
            })?;
            ArgumentKind::Pattern(constraint)
        } else if let Some(enum_values) = spec.get("enum") {
            let Value::Array(enum_values) = enum_values else {
                return Err(format!(
                    "script header argument {name} declares an enum that is not a string array"
                ));
            };
            let mut values = Vec::with_capacity(enum_values.len());
            for value in enum_values {
                let Value::String(value) = value else {
                    return Err(format!(
                        "script header argument {name} declares an enum that is not a string array"
                    ));
                };
                values.push(value.clone());
            }
            ArgumentKind::Enum(values)
        } else {
            unreachable!("exactly one kind was enforced above")
        };

        let optional = match spec.get("optional") {
            None => false,
            Some(Value::Bool(flag)) => *flag,
            Some(_) => {
                return Err(format!(
                    "script header argument {name} optional must be a boolean"
                ));
            }
        };

        out.push(ScriptArgument {
            name: name.clone(),
            optional,
            kind,
        });
    }
    Ok(out)
}

/// Validate one `script_args` object against the parsed header and return
/// the argument pairs in the header's declaration order.
///
/// * no header → validation and argument passing are skipped (an empty pair
///   list), matching the "script_args absent" behavior;
/// * header without `arguments` → only an empty object is accepted;
/// * unknown, missing-required, wrong-typed, whitespace-containing, or
///   kind-mismatched arguments are rejected with the frozen messages.
pub fn validate_call(
    header: Option<&ScriptHeader>,
    args: &Map<String, Value>,
) -> Result<Vec<(String, String)>, String> {
    let Some(header) = header else {
        return Ok(Vec::new());
    };
    let Some(declared) = &header.arguments else {
        for key in args.keys() {
            if contains_whitespace(key) {
                return Err(WHITESPACE_MESSAGE.to_owned());
            }
        }
        if let Some(key) = args.keys().next() {
            return Err(format!("unknown script argument: {key}"));
        }
        return Ok(Vec::new());
    };

    // Whitespace in a key wins over the unknown-argument check: the call
    // would be ambiguous on the space-separated DO line either way.
    for key in args.keys() {
        if contains_whitespace(key) {
            return Err(WHITESPACE_MESSAGE.to_owned());
        }
    }
    for key in args.keys() {
        if !declared.iter().any(|argument| &argument.name == key) {
            return Err(format!("unknown script argument: {key}"));
        }
    }

    let mut pairs = Vec::with_capacity(declared.len());
    for argument in declared {
        match args.get(&argument.name) {
            None => {
                if !argument.optional {
                    return Err(format!(
                        "missing required script argument: {}",
                        argument.name
                    ));
                }
            }
            Some(Value::String(value)) => {
                // Whitespace wins over the kind check: values are passed on
                // a space-separated line, so a kind-valid value with a space
                // would silently split into two arguments.
                if contains_whitespace(&argument.name) || contains_whitespace(value) {
                    return Err(WHITESPACE_MESSAGE.to_owned());
                }
                // Every kind gets the same metacharacter exclusion the
                // frozen `string` class carries: the rendered `key=value`
                // pairs are appended to a `DO` command line, so `&`
                // (command separator), `;` (comment), `"`, and control
                // characters must never reach it through a permissive
                // pattern or enum declaration either.
                if value
                    .chars()
                    .any(|c| matches!(c, '&' | ';' | '"') || c.is_control())
                {
                    return Err(METACHARACTERS_MESSAGE.to_owned());
                }
                check_kind(&argument.kind, value, &argument.name)?;
                pairs.push((argument.name.clone(), value.clone()));
            }
            Some(other) => {
                return Err(format!(
                    "script argument {} has type {} but the value is not a string",
                    argument.name,
                    json_type_name(other)
                ));
            }
        }
    }
    Ok(pairs)
}

/// The full-value anchor wrapper applied to a declared pattern.
///
/// The non-capturing group with hard anchors makes the match independent of
/// whether the author anchored the pattern.
fn anchored_pattern(pattern: &str) -> String {
    format!(r"\A(?:{pattern})\z")
}

/// Check a string value against its declared kind.
fn check_kind(kind: &ArgumentKind, value: &str, name: &str) -> Result<(), String> {
    match kind {
        ArgumentKind::Type(argument_type) => {
            if !argument_type.matches(value) {
                return Err(format!(
                    "script argument {name} does not match its declared type {}",
                    argument_type.name()
                ));
            }
        }
        ArgumentKind::Pattern(pattern) => {
            // The anchored form was compiled when the header was parsed.
            if !pattern.is_match(value) {
                return Err(format!(
                    "script argument {name} does not match its declared pattern"
                ));
            }
        }
        ArgumentKind::Enum(values) => {
            if !values.iter().any(|allowed| allowed == value) {
                return Err(format!(
                    "script argument {name} is not one of the declared enum values"
                ));
            }
        }
    }
    Ok(())
}

/// Render the validated pairs as one DO argument line (`key=value ...`,
/// space-separated, declaration order). An empty list renders as `""`.
pub fn render_args_line(pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether a value contains any whitespace character; the DO argument line
/// splits on whitespace, so no key or value may carry any.
fn contains_whitespace(text: &str) -> bool {
    text.chars().any(char::is_whitespace)
}

/// JSON type name reported for non-string argument values ("has type {..} but
/// the value is not a string").
fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

const WHITESPACE_MESSAGE: &str = "script argument key or value contains whitespace: pass arguments without spaces or use \
     set_practice_macro instead";

const METACHARACTERS_MESSAGE: &str = "script argument values must not contain '&', ';', quotes, or control \
     characters (PRACTICE command metacharacters): declare the script differently or use \
     set_practice_macro";
