// SPDX-License-Identifier: Apache-2.0

//! [`ServerHandler`] implementation: initialization, tool dispatch, resources.
//!
//! The server holds the shared configuration, the (single) RCL connection slot,
//! the expanded hints path, and the pre-built instructions text. Tool handlers
//! live in [`crate::tools`]; this module only resolves a name to a handler and
//! converts its output into MCP content.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rmcp::ServerHandler;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListResourcesResult, ListToolsResult, PaginatedRequestParams, ReadResourceRequestParams,
    ReadResourceResponse, ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData as McpError, RoleServer};
use tokio::sync::Mutex;

use crate::config::Config;
use crate::error::{Error, ToolErrorPayload};
use crate::mcp::instructions::instructions;
use crate::mcp::resources::{self, Hints};
use crate::rcl::RclClient;
use crate::tools::{self, ToolContext, ToolOutput};
use crate::util::expand_tilde;

/// Delay between background connection attempts.
const AUTOCONNECT_INTERVAL: Duration = Duration::from_secs(5);

/// MCP server state shared by every request.
#[derive(Clone)]
pub struct T32Server {
    config: Arc<Config>,
    /// The active RCL session, if any. Handlers lock this themselves; the
    /// server never holds the guard across a handler call.
    client: Arc<Mutex<Option<RclClient>>>,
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
        let instructions = instructions(startup_hints.text(), policy, !config.skills.is_empty());

        Self {
            config: Arc::new(config),
            client: Arc::new(Mutex::new(None)),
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
        let client = Arc::clone(&self.client);

        tokio::spawn(async move {
            loop {
                match RclClient::connect(&config.host, config.port, config.protocol, config.timeout)
                    .await
                {
                    Ok(mut connected) => {
                        let mut slot = client.lock().await;
                        if slot.is_none() {
                            *slot = Some(connected);
                            tracing::info!(
                                "connected to TRACE32 at {}:{}",
                                config.host,
                                config.port
                            );
                        } else {
                            // An explicit connect won the race; release the
                            // duplicate session instead of replacing it.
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
        // contract itself stays frozen at the full 60-tool set.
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

        let context = ToolContext {
            client: Arc::clone(&self.client),
            config: Arc::clone(&self.config),
            pdf_program: self.pdf_program.clone(),
        };
        let arguments = serde_json::Value::Object(request.arguments.unwrap_or_default());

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
