// SPDX-License-Identifier: Apache-2.0

//! MCP server exposing Lauterbach TRACE32 debugger control as tools.
//!
//! The protocol layer is implemented from the official Remote API
//! specification; the tool contract is documented in `docs/tool-spec.md`.

pub mod catalog;
pub mod config;
pub mod error;
pub mod mcp;
pub mod model;
pub mod rcl;
pub mod schema;
pub mod skills;
pub mod tools;
pub mod util;
pub mod wire;
