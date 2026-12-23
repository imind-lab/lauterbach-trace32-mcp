// SPDX-License-Identifier: Apache-2.0

//! Connection lifecycle, diagnostics, and target-state tools.
//!
//! `connect`, `disconnect`, and `manage_instances` may run without an
//! existing session: `connect` resolves its optional arguments against the
//! server configuration and opens the new session *before* taking the
//! selected slot, so a failed attempt leaves the previous connection
//! untouched. `disconnect` always succeeds. Every other handler checks its
//! selected slot first and reports [`Error::NotConnected`] before looking at
//! its arguments.

use std::str::FromStr;
use std::time::Duration;

use serde_json::{Value, json};

use crate::config::{Config, Protocol};
use crate::error::Error;
use crate::rcl::RclClient;
use crate::tools::args::Args;
use crate::tools::{ToolContext, ToolDef, ToolFuture, ToolOutput};

/// Frozen success text of `connect`.
const CONNECTED: &str = "Connected to TRACE32 debugger.";
/// Frozen success text of `disconnect` when a session was open.
const DISCONNECTED: &str = "Disconnected from TRACE32 debugger.";
/// Frozen success text of `disconnect` when nothing was open.
const NO_CONNECTION: &str = "No active connection.";
/// Frozen success text of `ping`.
const PING_OK: &str = "Ping successful — debugger is reachable.";

/// Frozen diagnostic note for an invalid breakpoint configuration message.
const BREAKPOINT_NOTE: &str = "Breakpoint configuration invalid: the breakpoint cannot be armed at this address on this core (outside the hardware breakpoint range or an invalid configuration). Do not retry different breakpoint implementations — confirm the target state/PC and that the ELF load addresses match the running firmware first.";

/// Lower bound of the `connect` timeout, in seconds.
const MIN_CONNECT_TIMEOUT: f64 = 0.1;
/// Upper bound of the `connect` timeout, in seconds.
const MAX_CONNECT_TIMEOUT: f64 = 3600.0;

/// The resolved connection parameters of one `connect` call.
#[derive(Debug, Clone)]
pub struct ConnectTarget {
    pub host: String,
    pub port: u16,
    pub protocol: Protocol,
    pub timeout: Duration,
}

/// Resolve `connect` arguments over the server configuration.
///
/// Missing or invalid values fall back to `config`; the timeout is clamped to
/// `[0.1, 3600]` seconds and `NaN` falls back to the configured timeout.
/// Invalid values never produce a tool error.
///
/// When `port` is absent, a valid `instance` selector also names the dialed
/// port: `connect {"instance": 20001}` opens the session on 20001. The
/// instance port and the dialed port are the same by definition, which is why
/// dispatch stores the session in that instance's slot.
pub fn resolve_connect_args(args: &Args, config: &Config) -> ConnectTarget {
    let host = args.s("node").unwrap_or_else(|| config.host.clone());
    let port = args
        .u64("port")
        .and_then(|value| u16::try_from(value).ok())
        .filter(|value| *value != 0)
        .or_else(|| {
            args.u64("instance")
                .and_then(|value| u16::try_from(value).ok())
                .filter(|value| *value != 0)
        })
        .unwrap_or(config.port);
    let protocol = args
        .s("protocol")
        .and_then(|raw| Protocol::from_str(&raw).ok())
        .unwrap_or(config.protocol);

    let timeout = match args.f64("timeout") {
        Some(seconds) if !seconds.is_nan() => {
            let clamped = seconds.clamp(MIN_CONNECT_TIMEOUT, MAX_CONNECT_TIMEOUT);
            Duration::try_from_secs_f64(clamped).unwrap_or(config.timeout)
        }
        _ => config.timeout,
    };

    ConnectTarget {
        host,
        port,
        protocol,
        timeout,
    }
}

/// The frozen `state_name` label for a raw target state code.
///
/// Codes 0–3 follow the official `T32_GetState` semantics; every other value
/// is `state_<n>`.
pub fn state_name(state: u64) -> String {
    match state {
        0 => "down".to_owned(),
        1 => "bootstall".to_owned(),
        2 => "stopped".to_owned(),
        3 => "running".to_owned(),
        other => format!("state_{other}"),
    }
}

/// The optional `get_message` note for an invalid breakpoint configuration.
///
/// The match is ASCII-case-insensitive and substring based.
pub fn message_note(text: &str) -> Option<&'static str> {
    text.to_lowercase()
        .contains("breakpoint configuration invalid")
        .then_some(BREAKPOINT_NOTE)
}

/// Open a session, replacing any existing one only on success.
pub fn connect(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let args = Args::new(arguments);
        let target = resolve_connect_args(&args, &context.config);

        // Connect before touching the shared slot: a failed attempt must leave
        // the previous session usable.
        let connected =
            RclClient::connect(&target.host, target.port, target.protocol, target.timeout).await?;

        // Replace the slot while still holding the lock, and close the old
        // session inside it: `old.disconnect()` only shuts the transport
        // down (it never re-enters the slot), and holding the lock across the
        // close keeps a concurrent `disconnect` from taking and closing the
        // new session while this call still reports success.
        {
            let mut slot = context.client.lock().await;
            let previous = slot.replace(connected);
            if let Some(mut old) = previous {
                // Replacing a session must succeed even if closing the old one
                // reports a transport error.
                let _ = old.disconnect().await;
            }
        }
        Ok(ToolOutput::Text(CONNECTED.to_owned()))
    })
}

/// Close the shared session; succeeds when there is none.
pub fn disconnect(context: ToolContext, _arguments: Value) -> ToolFuture {
    Box::pin(async move {
        // An explicit disconnect of the default instance must also stop a
        // background autoconnect still dialing, or it would install a session
        // right after this call reported none open.
        let registry = context.client.registry();
        let selected_port = context.client.port();
        {
            let mut registry = registry.lock().await;
            if selected_port == registry.default_port() {
                registry.cancel_autoconnect();
            }
        }
        let previous = {
            let mut slot = context.client.lock().await;
            slot.take()
        };
        match previous {
            Some(mut client) => {
                let _ = client.disconnect().await;
                Ok(ToolOutput::Text(DISCONNECTED.to_owned()))
            }
            None => Ok(ToolOutput::Text(NO_CONNECTION.to_owned())),
        }
    })
}

/// Probe the connected debugger.
pub fn ping(context: ToolContext, _arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;
        client.ping().await?;
        Ok(ToolOutput::Text(PING_OK.to_owned()))
    })
}

/// Read the target state code and its frozen label.
pub fn get_state(context: ToolContext, _arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;
        let state = client.target_state().await?;
        Ok(ToolOutput::Json(json!({
            "state": state.0,
            "state_name": state_name(state.0),
        })))
    })
}

/// Read the latest message text and type, with the optional diagnostic note.
pub fn get_message(context: ToolContext, _arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;
        let message = client.message().await?;

        let mut output = serde_json::Map::new();
        output.insert("text".to_owned(), Value::String(message.text.clone()));
        output.insert("type".to_owned(), Value::from(message.kind));
        if let Some(note) = message_note(&message.text) {
            output.insert("note".to_owned(), Value::String(note.to_owned()));
        }
        Ok(ToolOutput::Json(Value::Object(output)))
    })
}

/// The connection and diagnostic tools implemented by this module.
pub fn tools() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "connect",
            handler: connect,
        },
        ToolDef {
            name: "disconnect",
            handler: disconnect,
        },
        ToolDef {
            name: "ping",
            handler: ping,
        },
        ToolDef {
            name: "get_state",
            handler: get_state,
        },
        ToolDef {
            name: "get_message",
            handler: get_message,
        },
    ]
}
