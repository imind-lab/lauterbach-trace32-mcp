// SPDX-License-Identifier: Apache-2.0

//! Tool registry seam shared by the MCP server and the tool handlers.
//!
//! The server only knows how to look a name up; each handler owns its argument
//! parsing, its access to the shared RCL client, and its result shape. The
//! registry is derived from the single ordered tool catalog
//! ([`crate::catalog`]).

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::{future::Future, pin::Pin};

use crate::config::Config;
use crate::error::Error;
use crate::util::hex_value;

pub mod args;
pub mod breakpoint;
pub mod composite;
pub mod connection;
pub mod control;
pub mod disasm;
pub mod docs;
pub mod execution;
pub mod instance;
pub mod lua;
pub mod manage;
pub mod memory;
pub mod peripheral;
pub mod policy;
pub mod practice;
pub mod register;
pub mod skills;
pub mod snoop;
pub mod symbol;
pub mod trace;
pub mod translate;
pub mod variable;
pub mod window;

use instance::ClientSlot;

/// State handed to every tool handler invocation.
///
/// The client lives behind its own mutex so a handler that performs several
/// RCL operations can keep them together, while the server never holds the
/// lock while awaiting a handler. The slot belongs to the instance selected
/// for this call (see [`crate::tools::instance`]).
pub struct ToolContext {
    pub client: ClientSlot,
    pub config: Arc<Config>,
    /// Optional `pdftotext` executable override used by the documentation
    /// tools. `None` invokes the program found on `PATH`; tests inject a stub
    /// here instead of mutating the process environment.
    pub pdf_program: Option<PathBuf>,
}

/// A locked connection slot with a verified session.
///
/// Holds the per-instance mutex guard for as long as the handler needs the
/// client, exactly like a direct lock plus `Option::as_mut`; dropping the
/// value releases the instance slot.
pub struct ConnectedClient<'a> {
    slot: tokio::sync::MutexGuard<'a, Option<crate::rcl::RclClient>>,
}

impl ConnectedClient<'_> {
    /// Return the connected client behind the held slot lock.
    pub fn client(&mut self) -> &mut crate::rcl::RclClient {
        self.slot
            .as_mut()
            .expect("connected_client verified a session")
    }
}

impl ToolContext {
    /// Lock this call's instance slot and fail with [`Error::NotConnected`]
    /// when no session is present.
    pub async fn connected(&self) -> crate::error::Result<ConnectedClient<'_>> {
        let slot = self.client.lock().await;
        if slot.is_none() {
            return Err(crate::error::Error::NotConnected);
        }
        Ok(ConnectedClient { slot })
    }
}

/// What a successful handler produced.
///
/// `Text` is emitted verbatim; `Json` is serialized compactly (no spaces or
/// newlines) into a single text content block.
pub enum ToolOutput {
    Text(String),
    Json(serde_json::Value),
}

/// Boxed handler future; handlers are plain function pointers so the registry
/// stays a `'static` table.
pub type ToolFuture = Pin<Box<dyn Future<Output = Result<ToolOutput, Error>> + Send>>;

/// A tool handler: takes the call context and parsed arguments, returning the
/// boxed future.
pub type ToolHandler = fn(ToolContext, serde_json::Value) -> ToolFuture;

/// One registry entry: the dispatch name plus its handler.
pub struct ToolDef {
    pub name: &'static str,
    pub handler: ToolHandler,
}

/// Every handler, assembled once on first lookup from the ordered catalog.
static REGISTRY: OnceLock<Vec<ToolDef>> = OnceLock::new();

pub fn registry() -> &'static [ToolDef] {
    REGISTRY
        .get_or_init(|| {
            crate::catalog::all()
                .iter()
                .map(|spec| ToolDef {
                    name: spec.name,
                    handler: spec.handler,
                })
                .collect()
        })
        .as_slice()
}

/// Render an integer JSON value as `0x` plus minimal lowercase hex.
///
/// Negative numbers use their 64-bit two's-complement rendering (`-1` →
/// `0xffffffffffffffff`). Fractional numbers, strings, booleans, and every
/// other JSON type return `None`.
pub fn json_to_hex(value: &serde_json::Value) -> Option<String> {
    let serde_json::Value::Number(number) = value else {
        return None;
    };
    if let Some(signed) = number.as_i64() {
        return Some(hex_value(signed as u64));
    }
    number.as_u64().map(hex_value)
}

/// Whether a `Go.Return` rejection means TRACE32 cannot determine a return
/// point, so the tool should fall back to `Go.Up`.
///
/// The comparison is ASCII-case-insensitive and substring based; all three
/// phrases are frozen by `docs/tool-spec.md`.
pub fn go_return_blocked_message(message: &str) -> bool {
    let lower = message.to_lowercase();
    [
        "no return points",
        "too many return points",
        "not in function",
    ]
    .iter()
    .any(|phrase| lower.contains(phrase))
}

/// Whether a TRACE32 error says the target is already running.
pub fn target_running_message(message: &str) -> bool {
    let lower = message.to_lowercase();
    lower.contains("target running") || lower.contains("err_std_running")
}
