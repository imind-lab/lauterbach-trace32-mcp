// SPDX-License-Identifier: Apache-2.0

//! MCP Streamable HTTP transport: rmcp service, Origin-host policy, and
//! Bearer authentication.
//!
//! Security model (mirrors the official t32mcp HTTP transport): this crate's
//! default transport is stdio; when `--bind` enables HTTP, loopback is the
//! intended deployment and a non-loopback bind is refused at startup unless
//! a Bearer token and an Origin allowlist are configured. Origin
//! validation is always enforced, so a request carrying a non-allowlisted
//! `Origin` header is rejected even on loopback and even without a token;
//! requests without an `Origin` header (CLI clients) pass. TLS is out of
//! scope: put a TLS reverse proxy in front for network deployments.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::http::header::WWW_AUTHENTICATE;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use tokio::net::TcpListener;

use crate::mcp::T32Server;

/// Compare two byte strings without data-dependent early exit.
fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    let mut difference = left.len() ^ right.len();
    for (index, &byte) in left.iter().enumerate() {
        let other = right.get(index).copied().unwrap_or(0);
        difference |= usize::from(byte ^ other);
    }
    difference == 0
}

/// Whether an `Authorization` header value authorizes this request.
///
/// Accepts exactly `Bearer <token>` with a case-sensitive scheme and token.
/// `header` is the raw header value as UTF-8; malformed values and missing
/// headers are rejected.
pub fn bearer_authorized(header: Option<&str>, token: &str) -> bool {
    header
        .and_then(|value| value.strip_prefix("Bearer "))
        .is_some_and(|presented| constant_time_eq(presented.as_bytes(), token.as_bytes()))
}

/// Build the rmcp server config from the bind address and Origin allowlist.
///
/// Origin validation is always enabled: with an empty allowlist every request
/// that carries an `Origin` header is rejected, while requests without one
/// pass. A concrete bind IP becomes an allowed `Host`; an unspecified bind
/// (`0.0.0.0`/`::`) disables host validation and relies on the Bearer token
/// and Origin allowlist instead.
pub fn server_config(bind: SocketAddr, allow_origins: &[String]) -> StreamableHttpServerConfig {
    let config = StreamableHttpServerConfig::default()
        .with_allowed_origins(allow_origins.iter().cloned())
        .enforce_origin_validation();
    if bind.ip().is_unspecified() {
        config.disable_allowed_hosts()
    } else {
        let mut hosts = vec![
            bind.ip().to_string(),
            "localhost".to_owned(),
            "127.0.0.1".to_owned(),
            "::1".to_owned(),
        ];
        hosts.sort();
        hosts.dedup();
        config.with_allowed_hosts(hosts)
    }
}

#[derive(Clone)]
struct AuthState {
    token: Option<Arc<str>>,
}

async fn require_bearer(State(state): State<AuthState>, request: Request, next: Next) -> Response {
    let Some(expected) = state.token.as_deref() else {
        return next.run(request).await;
    };
    let header = request
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    if bearer_authorized(header, expected) {
        return next.run(request).await;
    }
    (
        StatusCode::UNAUTHORIZED,
        [(WWW_AUTHENTICATE, "Bearer")],
        "unauthorized",
    )
        .into_response()
}

/// Serve MCP over Streamable HTTP on an already-bound listener.
///
/// This is a raw transport entry point: it derives the Host/Origin policy
/// from the listener address and its arguments but does **not** re-validate
/// the startup security policy. Callers (the binary, through
/// [`Config::resolve`](crate::config::Config::resolve)) must already enforce
/// the `--bind`/token/Origin rules before calling it.
pub async fn serve_http_on(
    listener: TcpListener,
    server: T32Server,
    token: Option<String>,
    allow_origins: Vec<String>,
) -> std::io::Result<()> {
    let bind = listener.local_addr()?;
    let service = StreamableHttpService::<T32Server, LocalSessionManager>::new(
        move || Ok(server.clone()),
        Default::default(),
        server_config(bind, &allow_origins),
    );
    let router =
        Router::new()
            .route_service("/mcp", service)
            .layer(middleware::from_fn_with_state(
                AuthState {
                    token: token.map(Arc::from),
                },
                require_bearer,
            ));
    axum::serve(listener, router).await
}

/// Bind `bind` and serve MCP over Streamable HTTP.
///
/// Like [`serve_http_on`], this accepts raw transport parameters and does not
/// re-validate the startup security policy: callers must enforce the
/// `--bind`/token/Origin rules from
/// [`Config::resolve`](crate::config::Config::resolve) first. The serving
/// address is logged only after the bind succeeds, so it reports the real
/// port for `--bind 127.0.0.1:0`.
pub async fn serve_http(
    server: T32Server,
    bind: SocketAddr,
    token: Option<String>,
    allow_origins: Vec<String>,
) -> std::io::Result<()> {
    let listener = TcpListener::bind(bind).await?;
    let actual = listener.local_addr()?;
    // stderr is not the MCP stream in HTTP mode, and the default log level
    // is off: print the real address (including the assigned port for
    // `--bind 127.0.0.1:0`) unconditionally.
    eprintln!("serving MCP over Streamable HTTP on http://{actual}/mcp");
    serve_http_on(listener, server, token, allow_origins).await
}
