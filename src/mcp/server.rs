// SPDX-License-Identifier: Apache-2.0

//! [`ServerHandler`] implementation: initialization, tool dispatch, resources.
//!
//! The server holds the shared configuration, the per-port instance registry
//! (one RCL connection slot per TRACE32 instance), the expanded hints path,
//! and the pre-built instructions text. Tool handlers live in
//! [`crate::tools`]; this module only resolves a name to a handler and
//! converts its output into MCP content.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use rmcp::ServerHandler;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListResourcesResult, ListToolsResult, PaginatedRequestParams, ReadResourceRequestParams,
    ReadResourceResponse, ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData as McpError, RoleServer};
use serde_json::Value;
use tokio::sync::Mutex;

use crate::config::Config;
use crate::error::{Error, ToolErrorPayload};
use crate::mcp::instructions::instructions;
use crate::mcp::resources::{self, Hints};
use crate::rcl::RclClient;
use crate::tools::args::Args;
use crate::tools::instance::{ClientSlot, InstanceRegistry};
use crate::tools::policy::ExecutionPolicy;
use crate::tools::{self, ToolContext, ToolOutput};
use crate::util::expand_tilde;

/// Delay between background connection attempts.
const AUTOCONNECT_INTERVAL: Duration = Duration::from_secs(5);

/// MCP server state shared by every request.
#[derive(Clone)]
pub struct T32Server {
    config: Arc<Config>,
    /// One connection slot per TRACE32 instance, keyed by Remote API port.
    /// Handlers lock their selected slot themselves; the server never holds
    /// the registry guard across a slot lock or an RCL exchange.
    registry: Arc<Mutex<InstanceRegistry>>,
    /// Expanded hints path. The text is re-resolved on every hints read so
    /// mid-session edits are visible; the startup instructions use it once.
    hints_path: Option<PathBuf>,
    /// Optional `pdftotext` override used by tests.
    pdf_program: Option<PathBuf>,
    instructions: String,
}

impl T32Server {
    /// Build the server, expanding configured paths and resolving hints once
    /// for the startup instructions.
    ///
    /// `Config` intentionally keeps the literal `~/...` shorthand so the CLI
    /// contract stays stable; the server is the layer that expands it before
    /// any filesystem access. This never connects:
    /// [`Self::spawn_autoconnect`] performs that in the background, and the
    /// `connect` tool remains available for explicit connection management.
    pub fn new(mut config: Config) -> Self {
        config.t32_dir = expand_path(&config.t32_dir);
        config.cache_dir = expand_path(&config.cache_dir);
        config.hints = config.hints.as_deref().map(expand_path);
        config.skills = config.skills.iter().map(|path| expand_path(path)).collect();

        let hints_path = config.hints.clone();
        let startup_hints = Hints::load(hints_path.as_deref());
        let policy = config.execution_policy;
        let instructions = instructions(
            startup_hints.text(),
            policy,
            !config.skills.is_empty(),
            &config.instances,
        );

        let registry = Arc::new(Mutex::new(InstanceRegistry::new(&config)));

        Self {
            config: Arc::new(config),
            registry,
            hints_path,
            pdf_program: None,
            instructions,
        }
    }

    /// Override the `pdftotext` executable used to extract documentation text.
    ///
    /// Integration tests use this hook to inject a stub extractor; deployments
    /// keep the default `pdftotext` found on `PATH`.
    #[doc(hidden)]
    pub fn with_pdftotext(mut self, program: impl Into<PathBuf>) -> Self {
        self.pdf_program = Some(program.into());
        self
    }

    /// Try to establish the first RCL session without blocking startup.
    ///
    /// A detached task retries every [`AUTOCONNECT_INTERVAL`] until the
    /// connection succeeds, then installs the client only when no other task
    /// (for example the `connect` tool) has filled the slot in the meantime.
    pub fn spawn_autoconnect(&self) {
        let config = Arc::clone(&self.config);
        let registry = Arc::clone(&self.registry);

        tokio::spawn(async move {
            let cancelled = registry.lock().await.autoconnect_cancelled();
            loop {
                if cancelled.load(Ordering::SeqCst) {
                    return;
                }
                // The default instance's slot is created up front; the
                // registry guard is released before dialing and before taking
                // the slot guard.
                let slot = {
                    let mut registry = registry.lock().await;
                    registry.ensure_slot(config.port)
                };
                match RclClient::connect(&config.host, config.port, config.protocol, config.timeout)
                    .await
                {
                    Ok(mut connected) => {
                        let mut slot = slot.lock().await;
                        if cancelled.load(Ordering::SeqCst) {
                            // An explicit disconnect happened while dialing;
                            // do not install a session after the user removed
                            // it.
                            drop(slot);
                            let _ = connected.disconnect().await;
                            return;
                        }
                        if slot.as_ref().is_none_or(|client| client.is_closed()) {
                            // Fill an empty slot, or replace a dead closed
                            // session left by a connection-level failure.
                            let previous = slot.replace(connected);
                            if let Some(mut old) = previous {
                                let _ = old.disconnect().await;
                            }
                            tracing::info!(
                                "connected to TRACE32 at {}:{}",
                                config.host,
                                config.port
                            );
                        } else {
                            // An explicit connect (or another live session) won
                            // the race; release the duplicate session instead of
                            // replacing it.
                            drop(slot);
                            let _ = connected.disconnect().await;
                        }
                        return;
                    }
                    Err(error) => {
                        tracing::debug!(
                            "automatic TRACE32 connection to {}:{} failed: {error}; retrying in {}s",
                            config.host,
                            config.port,
                            AUTOCONNECT_INTERVAL.as_secs()
                        );
                        tokio::time::sleep(AUTOCONNECT_INTERVAL).await;
                    }
                }
            }
        });
    }
}

/// Expand a leading `~` using the same helper as the rest of the server.
///
/// Paths that are not valid UTF-8 cannot be expressed in the `~/...` shorthand
/// and are returned unchanged.
fn expand_path(path: &Path) -> PathBuf {
    match path.to_str() {
        Some(text) => expand_tilde(text),
        None => path.to_path_buf(),
    }
}

/// Resolve the instance port selected by a tool call.
///
/// The optional `instance` argument is the Remote API port of the target
/// instance; omitting it selects the configured default port. Anything that
/// is not an integer in `1..=65535` is rejected as a `ValueError` naming the
/// offending value before a handler (or a connection attempt) runs.
fn resolve_instance(arguments: &serde_json::Value, config: &Config) -> Result<u16, Error> {
    let raw = arguments.get("instance");
    let port = match raw {
        Some(value) => value
            .as_u64()
            .and_then(|v| u16::try_from(v).ok())
            .filter(|v| *v != 0)
            .ok_or_else(|| {
                Error::InvalidArgument(format!(
                    "invalid instance: {value} (expected a port number 1-65535)"
                ))
            })?,
        None => config.port,
    };
    Ok(port)
}

/// Tool names whose handlers manage the connection themselves.
///
/// They must never trigger the lazy-connect path: `connect` dials explicitly
/// (possibly to a different host), `disconnect` must report an empty slot
/// instead of opening a session, and `manage_instances` enumerates and
/// controls slots without side effects.
fn manages_own_connection(name: &str) -> bool {
    matches!(name, "connect" | "disconnect" | "manage_instances")
}

/// The `port` argument of `connect`, parsed with the same tolerance as
/// [`crate::tools::connection::resolve_connect_args`]: integral numbers and
/// numeric strings are accepted, anything else is ignored. Zero is returned
/// as-is; [`resolve_connect_instance`] rejects it before a slot is created.
fn connect_port(arguments: &serde_json::Value) -> Option<u16> {
    Args::new(arguments.clone())
        .u64("port")
        .and_then(|value| u16::try_from(value).ok())
}

/// Resolve the instance slot for a `connect` call.
///
/// `instance` is the explicit selector. The existing `port` argument doubles
/// as the selector when `instance` is absent: a session dialing port `P`
/// belongs in `P`'s slot. When both are given they must name the same port.
/// `port: 0` is rejected before any slot is created, so a failed or sentinel
/// dial cannot leave a phantom registry entry.
fn resolve_connect_instance(arguments: &serde_json::Value, config: &Config) -> Result<u16, Error> {
    let instance = match arguments.get("instance") {
        Some(_) => Some(resolve_instance(arguments, config)?),
        None => None,
    };
    let port = match connect_port(arguments) {
        Some(0) => {
            return Err(Error::InvalidArgument(
                "invalid port: 0 (expected a port number 1-65535)".to_owned(),
            ));
        }
        port => port,
    };
    match (instance, port) {
        (Some(instance), Some(port)) if instance != port => Err(Error::InvalidArgument(
            "connect instance and port must match when both are given".to_owned(),
        )),
        (Some(instance), _) => Ok(instance),
        (None, Some(port)) if port != config.port => Ok(port),
        (None, _) => Ok(config.port),
    }
}

/// Policy gates that must run before any lazy dial.
///
/// The handlers keep their own copies of these gates for direct calls; this
/// pre-dispatch check exists so a refused call never opens a session on a
/// non-default instance (`docs/tool-spec.md`: a policy denial sends no RCL
/// request). It only reports gates that certainly deny: argument and
/// resolution errors stay in the handlers, preserving their frozen error
/// precedence.
///
/// The default instance's *empty* slot never dials during dispatch, so such
/// a call skips the preflight and keeps the handlers' ordering
/// (`RuntimeError(not connected)` precedes every argument and policy check).
/// A default-slot *redial* (a dead session) repeats this preflight before
/// dialling, so a refused call opens no session there either.
///
/// `before_dial` marks a call that is about to open a session: only those
/// are gated on the default port (the empty-slot path passes `false` to
/// preserve its frozen precedence).
async fn preflight_policy(
    name: &str,
    arguments: &Value,
    config: Arc<Config>,
    port: u16,
    before_dial: bool,
) -> Result<Result<(), Error>, McpError> {
    if config.execution_policy != ExecutionPolicy::Strict || (port == config.port && !before_dial) {
        return Ok(Ok(()));
    }
    match name {
        "get_system_info" => {
            let include_registers = Args::new(arguments.clone())
                .b("include_registers")
                .unwrap_or(false);
            Ok(if include_registers {
                Err(Error::Policy(
                    "get_system_info.include_registers".to_owned(),
                    "strict".to_owned(),
                ))
            } else {
                Ok(())
            })
        }
        "run_skill_script" => {
            // Discovery and the header read touch the filesystem; keep them
            // off the runtime worker.
            let arguments = arguments.clone();
            let result = tokio::task::spawn_blocking(move || {
                tools::skills::preflight_strict(&config, &arguments)
            })
            .await
            .map_err(|error| {
                McpError::internal_error(format!("policy preflight task failed: {error}"), None)
            })?;
            Ok(result)
        }
        _ => Ok(Ok(())),
    }
}

impl ServerHandler for T32Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .build(),
        )
        .with_server_info(Implementation::new(
            "lauterbach-trace32-mcp",
            env!("CARGO_PKG_VERSION"),
        ))
        .with_instructions(self.instructions.clone())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        // The execution policy filters the advertised surface; the schema
        // contract itself stays frozen at the full 62-tool set.
        let policy = self.config.execution_policy;
        let tools: Vec<rmcp::model::Tool> = crate::schema::all()
            .into_iter()
            .filter(|tool| tools::policy::tool_allowed(policy, tool.name.as_ref()))
            .collect();
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let name = request.name.as_ref();
        let Some(definition) = tools::registry()
            .iter()
            .find(|definition| definition.name == name)
        else {
            let error = Error::InvalidArgument(format!("unknown tool: '{name}'"));
            return Ok(error_result(&error).into());
        };

        if !tools::policy::tool_allowed(self.config.execution_policy, definition.name) {
            let error = Error::Policy(
                definition.name.to_owned(),
                self.config.execution_policy.name().to_owned(),
            );
            return Ok(error_result(&error).into());
        }

        let arguments = serde_json::Value::Object(request.arguments.unwrap_or_default());

        // Resolve the instance this call targets before any handler runs:
        // `instance` is the per-call selector; `connect` additionally treats
        // its existing `port` argument as the selector. `manage_instances`
        // declares no `instance` argument and addresses instances through its
        // own `port`, so dispatch ignores a stray `instance` (no validation,
        // no slot creation) and attaches the default-port slot; the handler
        // only reads `registry()`.
        let port = if name == "manage_instances" {
            self.config.port
        } else {
            let resolved = if name == "connect" {
                resolve_connect_instance(&arguments, &self.config)
            } else {
                resolve_instance(&arguments, &self.config)
            };
            match resolved {
                Ok(port) => port,
                Err(error) => return Ok(error_result(&error).into()),
            }
        };

        // Parameter/header policy gates run before any lazy dial: a call the
        // policy will refuse must not open a session on a non-default
        // instance. The default port's preflight runs inside the redial
        // branch below instead (its empty slot keeps the frozen
        // `RuntimeError`-first precedence).
        match preflight_policy(name, &arguments, Arc::clone(&self.config), port, false).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => return Ok(error_result(&error).into()),
            Err(error) => return Err(error),
        }

        let client = {
            let mut registry = self.registry.lock().await;
            let slot = registry.ensure_slot(port);
            ClientSlot::attach(port, slot, Arc::clone(&self.registry))
        };

        // Instances connect on first use, and dead sessions are redialed.
        // The slot guard is held across `RclClient::connect` so concurrent
        // first calls share one session; the registry guard is not held
        // here. `connect`, `disconnect`, and `manage_instances` own their
        // connection state and must never trigger the lazy path.
        if !manages_own_connection(name) {
            let (host, protocol, timeout) = {
                let registry = self.registry.lock().await;
                registry.target(port)
            };
            let mut guard = client.lock().await;
            // A dead session -- a connection-level failure closed its
            // transport -- is treated like an empty slot: the call redials
            // instead of failing until someone runs `connect`. The dead
            // client keeps its slot until the new dial succeeds. On the
            // default port only a dead session is redialed; an empty
            // default slot stays `RuntimeError(not connected)` (the
            // documented no-lazy-dial contract), while a non-default port
            // dials even from an empty slot.
            let needs_dial = if port == self.config.port {
                guard.as_ref().is_some_and(|existing| existing.is_closed())
            } else {
                guard.as_ref().is_none_or(|existing| existing.is_closed())
            };
            if needs_dial {
                // The dispatch preflight above only gates non-default ports
                // (the empty default slot must keep the frozen
                // `RuntimeError(not connected)`-first precedence), so a
                // redial on the default port repeats the certain-deny
                // parameter/header gates first: a call the policy will
                // refuse must not open a session (docs/tool-spec.md: a
                // policy denial sends no RCL request; a refused call has no
                // side effect).
                match preflight_policy(name, &arguments, Arc::clone(&self.config), port, true).await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => return Ok(error_result(&error).into()),
                    Err(error) => return Err(error),
                }
                match RclClient::connect(&host, port, protocol, timeout).await {
                    Ok(connected) => *guard = Some(connected),
                    Err(error) => return Ok(error_result(&error).into()),
                }
            }
        }

        let context = ToolContext {
            client,
            config: Arc::clone(&self.config),
            pdf_program: self.pdf_program.clone(),
        };

        match (definition.handler)(context, arguments).await {
            Ok(ToolOutput::Text(text)) => {
                Ok(CallToolResult::success(vec![ContentBlock::text(text)]).into())
            }
            Ok(ToolOutput::Json(value)) => match json_tool_result(value) {
                Ok(result) => Ok(result.into()),
                Err(error) => Ok(error_result(&error).into()),
            },
            Err(error) => Ok(error_result(&error).into()),
        }
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        let config = self.config.clone();
        // Listing reads `<t32_dir>/pdf`; keep the blocking scan off the async
        // runtime (CLAUDE.md rule 3).
        let entries = tokio::task::spawn_blocking(move || resources::list(&config))
            .await
            .map_err(|error| {
                McpError::internal_error(format!("resource listing task failed: {error}"), None)
            })?;
        Ok(ListResourcesResult::with_all_items(entries))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        resources::read(
            &self.config,
            self.hints_path.as_deref(),
            self.pdf_program.as_deref(),
            &request.uri,
        )
        .await
    }
}

/// Map a JSON tool output to an MCP result: JSON object values are also
/// exposed as `structuredContent`; any other JSON value (array/scalar/null)
/// stays text-only. Both paths put the same compact serialization in the
/// text block, so existing text consumers see byte-identical output.
pub fn json_tool_result(value: serde_json::Value) -> Result<CallToolResult, Error> {
    if value.is_object() {
        return Ok(CallToolResult::structured(value));
    }
    let text = serde_json::to_string(&value)
        .map_err(|error| Error::Command(format!("failed to serialize tool result: {error}")))?;
    Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
}

/// Convert a handler error into the structured, `isError` tool result.
fn error_result(error: &Error) -> CallToolResult {
    let payload = ToolErrorPayload::from_error(error);
    // Serializing a payload of plain strings cannot fail, but the server avoids
    // panicking even on an impossible error: the fallback is itself a valid
    // `{error, message, suggestion}` envelope rather than a different shape.
    let text = serde_json::to_string(&payload).unwrap_or_else(|_| {
        concat!(
            r#"{"error":"ValueError","message":"failed to serialize the error payload","#,
            r#""suggestion":"Check the tool's input schema and retry."}"#
        )
        .to_owned()
    });
    CallToolResult::error(vec![ContentBlock::text(text)])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Protocol;

    fn config_with_tilde_paths() -> Config {
        Config {
            host: "localhost".to_owned(),
            port: 20000,
            protocol: Protocol::Tcp,
            timeout: Duration::from_secs(1),
            execution_policy: crate::tools::policy::ExecutionPolicy::Unrestricted,
            t32_dir: PathBuf::from("~/t32"),
            hints: Some(PathBuf::from("~/t32-hints")),
            cache_dir: PathBuf::from("~/.cache/lauterbach-trace32-mcp"),
            skills: vec![PathBuf::from("~/t32-skills")],
            bind: None,
            token: None,
            allow_origins: Vec::new(),
            instances: Vec::new(),
            verbose: 0,
        }
    }

    #[test]
    fn new_expands_tilde_paths_before_storing_config() {
        // `expand_tilde` can only resolve `~` when a home directory is known;
        // mirror tests/util_hex.rs and skip rather than asserting on a
        // deliberately degraded environment.
        if std::env::var_os("HOME").is_none() {
            eprintln!("skipping: HOME is not set in this environment");
            return;
        }

        let server = T32Server::new(config_with_tilde_paths());

        let expected_t32 = expand_tilde("~/t32");
        let expected_cache = expand_tilde("~/.cache/lauterbach-trace32-mcp");
        let expected_hints = expand_tilde("~/t32-hints");
        let expected_skill = expand_tilde("~/t32-skills");

        assert_eq!(server.config.t32_dir, expected_t32);
        assert_eq!(server.config.cache_dir, expected_cache);
        assert_eq!(server.hints_path.as_deref(), Some(expected_hints.as_path()));
        assert_eq!(server.config.skills, vec![expected_skill.clone()]);

        assert!(!server.config.t32_dir.to_string_lossy().starts_with('~'));
        assert!(!server.config.cache_dir.to_string_lossy().starts_with('~'));
        assert!(
            !server
                .hints_path
                .as_ref()
                .expect("hints path")
                .to_string_lossy()
                .starts_with('~')
        );
        assert!(!expected_skill.to_string_lossy().starts_with('~'));

        // A configured skill root enables the Skills instructions section.
        assert!(server.instructions.contains("trace32://skills"));
    }
}
