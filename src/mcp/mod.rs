// SPDX-License-Identifier: Apache-2.0

//! MCP server wiring: initialization, tool dispatch, and resources.
//!
//! [`server::T32Server`] implements the `ServerHandler` trait; the tool
//! registry lives in [`crate::tools`] and the guidance text in
//! [`instructions`]. [`serve`] runs the server over stdio for the binary.

pub mod http;
pub mod instructions;
pub mod resources;
pub mod server;

pub use instructions::instructions;
pub use server::T32Server;

use std::process::ExitCode;

/// Serve MCP over stdio until the client disconnects.
pub async fn serve(server: T32Server) -> ExitCode {
    match rmcp::serve_server(server, rmcp::transport::stdio()).await {
        Ok(service) => match service.waiting().await {
            Ok(reason) => {
                tracing::info!("MCP server stopped: {reason:?}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                // The default log level is off; a fatal serving error must
                // stay visible without -v (configuration errors already
                // print the same way).
                eprintln!("MCP server task failed: {err}");
                ExitCode::FAILURE
            }
        },
        Err(rmcp::service::ServerInitializeError::ConnectionClosed(_)) => {
            tracing::info!("stdin closed before initialization; exiting");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("failed to serve MCP over stdio: {err}");
            ExitCode::FAILURE
        }
    }
}
