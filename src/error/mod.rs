// SPDX-License-Identifier: Apache-2.0

//! Typed errors shared by the protocol, model, and tool layers.
//!
//! Every failed tool call is reported as one JSON object shaped
//! `{"error": "<category>", "message": "...", "suggestion": "..."}`. The
//! category names are part of the frozen external contract; message and
//! suggestion prose is written for this project. The `disconnect` result
//! text (`No active connection.`) is frozen separately and is not an error.
//!
//! Status handling follows the official TRACE32 Remote API definitions
//! (`t32.h`): `2`, `3`, and `6` describe target state rejections, `113` marks
//! a failed operation, `255` is fatal, and `90..=93` are the function-specific
//! `FN1..FN4` codes whose meaning is supplied by the calling operation family.

pub mod suggestion;

use serde::Serialize;

/// Result alias used throughout the crate.
pub type Result<T> = std::result::Result<T, Error>;

/// The operation family that produced a Remote API status code.
///
/// A function-specific status (`90..=93`, `FN1..FN4`) only becomes meaningful
/// in the context of the operation that returned it, so callers pass the
/// family and the resulting error keeps the matching category.
#[derive(Debug, Clone, Copy)]
pub enum ApiFamily {
    Ping,
    State,
    Message,
    Command,
    Function,
    MemoryRead,
    MemoryWrite,
    Register,
    BreakpointWrite,
    BreakpointRead,
    Symbol,
    Variable,
    GetMessage,
    /// PRACTICE macro and CMM-script operations.
    Practice,
}

/// A failure raised by this server.
#[derive(Debug, Clone, thiserror::Error)]
pub enum Error {
    /// No RCL session is available.
    #[error("Not connected to a TRACE32 debugger. Call the 'connect' tool first.")]
    NotConnected,

    /// Establishing or maintaining the RCL transport failed.
    #[error("TRACE32 connection error: {0}")]
    Connection(String),

    /// A PRACTICE command was rejected.
    #[error("{0}")]
    Command(String),

    /// A PRACTICE function evaluation was rejected.
    #[error("TRACE32 function evaluation failed: {0}")]
    Function(String),

    /// Reading target memory failed.
    #[error("TRACE32 memory read failed: {0}")]
    MemoryRead(String),

    /// Writing target memory failed.
    #[error("TRACE32 memory write failed: {0}")]
    MemoryWrite(String),

    /// Reading or writing a register failed.
    #[error("TRACE32 register access failed: {0}")]
    Register(String),

    /// The requested register name is not known to the target.
    #[error("Register not found: {0}")]
    RegisterNotFound(String),

    /// The register parameters (name, width, or value) were rejected.
    #[error("Register parameter error: {0}")]
    RegisterParameter(String),

    /// A breakpoint operation failed.
    #[error("TRACE32 breakpoint operation failed: {0}")]
    Breakpoint(String),

    /// The target rejected the breakpoint address.
    #[error("Breakpoint address error: {0}")]
    BreakpointAddress(String),

    /// A symbol lookup failed.
    #[error("TRACE32 symbol query failed: {0}")]
    Symbol(String),

    /// Accessing a variable failed.
    #[error("TRACE32 variable access failed: {0}")]
    Variable(String),

    /// A PRACTICE (CMM) script failed.
    #[error("TRACE32 PRACTICE error: {0}")]
    Practice(String),

    /// The Remote API returned a status code without a dedicated mapping.
    #[error("TRACE32 API error {code}: {msg}", msg = detail.as_deref().unwrap_or_default())]
    Api { code: u8, detail: Option<String> },

    /// The operation exceeded its deadline.
    #[error("TRACE32 operation timed out: {0}")]
    Timeout(String),

    /// A tool argument was missing, malformed, or out of range.
    #[error("Invalid arguments: {0}")]
    InvalidArgument(String),

    /// The execution policy forbids a tool by name, or one tool argument
    /// through the parameter-level gate (`get_system_info.include_registers`
    /// under `strict`); `0` is the tool/parameter name, `1` the policy name.
    #[error("tool '{0}' is disabled by the '{1}' execution policy")]
    Policy(String, String),

    /// A skill script was refused by the `strict` execution policy because
    /// its header does not declare `"strict": true`.
    #[error("{0}")]
    ScriptPolicy(String),

    /// A response did not match the outstanding request.
    #[error("TRACE32 messages out of sync, connection broken")]
    Desync,

    /// The operation is not implemented or not supported by the target.
    #[error("{0}")]
    Unsupported(String),
}

impl Error {
    /// Stable category name used in the `error` field of the tool payload.
    pub fn category(&self) -> &'static str {
        match self {
            Error::NotConnected => "RuntimeError",
            Error::Connection(_) => "ApiConnectionError",
            Error::Command(_) => "CommandError",
            Error::Function(_) => "FunctionError",
            Error::MemoryRead(_) => "MemoryReadAccessError",
            Error::MemoryWrite(_) => "MemoryWriteAccessError",
            Error::Register(_) | Error::RegisterNotFound(_) | Error::RegisterParameter(_) => {
                "RegisterError"
            }
            Error::Breakpoint(_) | Error::BreakpointAddress(_) => "BreakpointError",
            Error::Symbol(_) => "SymbolError",
            Error::Variable(_) => "VariableError",
            Error::Practice(_) => "PracticeError",
            Error::Api { .. } => "ApiError",
            Error::Timeout(_) => "TimeoutError",
            Error::InvalidArgument(_) => "ValueError",
            Error::Policy(..) => "PolicyError",
            // The skill-script gate is a policy decision too: the script is
            // refused because of its declaration, not its arguments.
            Error::ScriptPolicy(_) => "PolicyError",
            // A mismatched response is an API-level protocol fault; it shares
            // the generic API category rather than inventing a new one.
            Error::Desync => "ApiError",
            Error::Unsupported(_) => "NotImplementedError",
        }
    }

    /// Map a Remote API status code to a typed error.
    ///
    /// Function-specific codes (`90..=93`, the API's `FN1..FN4`) are resolved
    /// through `family`. The remaining special codes carry process-wide
    /// meanings: `2` target running, `3` target not running, `6` access
    /// timeout, `113` operation failed, and `255` fatal. The access-timeout
    /// code resolves through the operation family like the FN codes do (any
    /// operation can time out, not just memory reads); the others are
    /// reported as generic [`Error::Function`] (or [`Error::Api`] when the
    /// family has no mapping) with their numeric code preserved.
    pub fn from_status(family: ApiFamily, status: u8, detail: Option<String>) -> Error {
        match status {
            90..=93 => Self::from_function_status(family, status, detail),
            2 => Error::Function(
                detail.unwrap_or_else(|| "target running (T32_ERR_STD_RUNNING)".to_owned()),
            ),
            3 => Error::Function(
                detail.unwrap_or_else(|| "target not running (T32_ERR_STD_NOTRUNNING)".to_owned()),
            ),
            6 => Self::from_access_timeout(family, detail),
            113 => Error::Function(detail.unwrap_or_else(|| "T32_ERR_STD_FAILED (113)".to_owned())),
            255 => Error::Function(detail.unwrap_or_else(|| "T32_ERR_STD_FATAL (255)".to_owned())),
            code => Error::Api { code, detail },
        }
    }

    /// Resolve the process-wide access-timeout code (6) through the family.
    ///
    /// An access timeout ("target running", a stalled bus, a non-responding
    /// core) can strike any operation; the category names the operation that
    /// actually suffered it, mirroring how the FN codes are resolved.
    fn from_access_timeout(family: ApiFamily, detail: Option<String>) -> Error {
        let text = detail.unwrap_or_else(|| "access timeout, target running".to_owned());
        match family {
            ApiFamily::MemoryRead => Error::MemoryRead(text),
            ApiFamily::MemoryWrite => Error::MemoryWrite(text),
            ApiFamily::Register => Error::Register(text),
            ApiFamily::BreakpointWrite | ApiFamily::BreakpointRead => Error::Breakpoint(text),
            ApiFamily::Symbol => Error::Symbol(text),
            ApiFamily::Variable => Error::Variable(text),
            ApiFamily::Command => Error::Command(text),
            ApiFamily::Practice => Error::Practice(text),
            ApiFamily::Function => Error::Function(text),
            _ => Error::Api {
                code: 6,
                detail: Some(text),
            },
        }
    }

    /// Resolve a function-specific status through its operation family.
    ///
    /// The four generic markers only become a concrete category in the
    /// operation that received them; this table mirrors the externally
    /// observable category mapping of the frozen baseline.
    fn from_function_status(family: ApiFamily, status: u8, detail: Option<String>) -> Error {
        // `detail` is cloned here so the FN2 register arm below can still
        // consume the original for its core-range default.
        let text = detail.clone().unwrap_or_else(|| {
            format!(
                "TRACE32 function-specific error FN{} (status {status})",
                status - 89
            )
        });

        match (family, status) {
            (ApiFamily::Command, 90) => Error::Command(text),
            (ApiFamily::Function, 90) => Error::Function(text),
            (ApiFamily::MemoryRead, 90) => Error::MemoryRead(text),
            (ApiFamily::MemoryWrite, 90) => Error::MemoryWrite(text),
            (ApiFamily::Register, 90) => Error::RegisterParameter(text),
            // Official t32.h: FN2 on a register object is *_REGOBJ_MAXCORE
            // (0x1031 read / 0x1041 write) — the requested core id exceeds
            // the number of cores on the target. Live-verified on a
            // dual-core Cortex-A53 (R.2023.02): every register width
            // answers status 91 for a core id that does not exist, and the
            // generic "halt/check register name" advice was misleading.
            (ApiFamily::Register, 91) => Error::RegisterParameter(
                detail.unwrap_or_else(|| REGISTER_CORE_RANGE_MESSAGE.to_owned()),
            ),
            (ApiFamily::Register, 92) => Error::RegisterNotFound(text),
            (ApiFamily::Register, _) => Error::Register(text),
            (ApiFamily::BreakpointWrite, 92) => Error::BreakpointAddress(text),
            (ApiFamily::BreakpointWrite, _) => Error::Breakpoint(text),
            (ApiFamily::BreakpointRead, 90..=92) => Error::Breakpoint(text),
            (ApiFamily::Symbol, 90) => Error::Symbol(text),
            (ApiFamily::Symbol, 91) | (ApiFamily::Variable, 90 | 91) => Error::Variable(text),
            (ApiFamily::Practice, 90..=93) => Error::Practice(text),
            _ => Error::Api {
                code: status,
                detail: Some(text),
            },
        }
    }
}

/// Default detail for register FN2 (status 91): the official
/// `T32_ERR_READREGOBJ_MAXCORE`/`T32_ERR_WRITEREGOBJ_MAXCORE` meaning,
/// surfaced so the suggestion can point at the core range instead of
/// hinting at a halt.
const REGISTER_CORE_RANGE_MESSAGE: &str = "the requested core id exceeds the number of cores on this target (T32_ERR_READREGOBJ_MAXCORE/WRITEREGOBJ_MAXCORE, FN2 status 91)";

/// Error body attached to a failed tool call.
#[derive(Debug, Clone, Serialize)]
pub struct ToolErrorPayload {
    /// Stable error category name (for example `RuntimeError`).
    pub error: String,
    /// Human-readable description of the failure.
    pub message: String,
    /// Actionable next step; omitted from JSON when absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
}

impl ToolErrorPayload {
    /// Build the payload for a typed error.
    pub fn from_error(err: &Error) -> Self {
        let suggestion = match err {
            Error::Unsupported(_) => None,
            _ => Some(suggestion::for_error(err)),
        };
        Self {
            error: err.category().to_owned(),
            message: err.to_string(),
            suggestion,
        }
    }
}
