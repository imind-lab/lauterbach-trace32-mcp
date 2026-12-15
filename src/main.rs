// SPDX-License-Identifier: Apache-2.0

//! Binary entry point: parse CLI/env, set up stderr logging, serve MCP over
//! stdio or, when `--bind` is set, Streamable HTTP.

use std::process::ExitCode;

use tracing_subscriber::EnvFilter;

use lauterbach_trace32_mcp::config::Config;
use lauterbach_trace32_mcp::mcp::http::serve_http;
use lauterbach_trace32_mcp::mcp::{T32Server, serve};

fn log_level(verbose: u8) -> &'static str {
    match verbose {
        0 => "off",
        1 => "info",
        2 => "debug",
        _ => "trace",
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let config = match Config::load() {
        Ok(config) => config,
        Err(err) => {
            eprintln!("configuration error: {err}");
            return ExitCode::FAILURE;
        }
    };

    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new(log_level(config.verbose)))
        .with_writer(std::io::stderr)
        .init();

    tracing::info!(
        "serving MCP for TRACE32 at {}:{} ({})",
        config.host,
        config.port,
        config.protocol
    );

    // The HTTP options are moved out before the configuration is handed to the
    // server: `serve_http` needs them, and the token must never be logged.
    let bind = config.bind;
    let token = config.token.clone();
    let allow_origins = config.allow_origins.clone();
    let server = T32Server::new(config);
    // Connection attempts happen in the background; startup and serving are
    // never blocked on TRACE32 being reachable.
    server.spawn_autoconnect();

    match bind {
        Some(bind) => match serve_http(server, bind, token, allow_origins).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                // The default log level is off, so a tracing-only report
                // would leave a bind failure (port in use, bad address)
                // completely invisible.
                eprintln!("HTTP transport failed: {error}");
                ExitCode::FAILURE
            }
        },
        None => serve(server).await,
    }
}
