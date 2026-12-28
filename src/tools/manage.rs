// SPDX-License-Identifier: Apache-2.0

//! Instance management: list, connect, and disconnect TRACE32 instances.
//!
//! Unlike every other tool, `manage_instances` works on the registry itself:
//! it ignores the per-call `instance` argument (it does not declare one) and
//! selects its target through `port`, defaulting to the configured port.
//!
//! Lock order (see [`crate::tools::instance`]): the registry mutex is held
//! only to read settings, clone slot handles, and mutate the autoconnect
//! cancellation flag (the `disconnect` action cancels it, the `connect`
//! action re-arms it). It is always released before any slot mutex is
//! awaited, so an RCL exchange can never pin the registry.

use serde_json::{Value, json};

use crate::config::Config;
use crate::error::Error;
use crate::rcl::RclClient;
use crate::tools::args::Args;
use crate::tools::{ToolContext, ToolFuture, ToolOutput};

/// The registered tool name and argument-error label.
const TOOL: &str = "manage_instances";

/// Resolve the `port` argument, defaulting to the configured port.
///
/// `port` must be a JSON integer in `1..=65535`; an explicitly supplied value
/// that is anything else is rejected with [`Error::InvalidArgument`] naming
/// the offending value (mirroring the dispatch-level `instance` selector).
fn resolve_port(args: &Args, config: &Config) -> Result<u16, Error> {
    let Some(value) = args.value("port") else {
        return Ok(config.port);
    };
    value
        .as_u64()
        .and_then(|raw| u16::try_from(raw).ok())
        .filter(|port| *port != 0)
        .ok_or_else(|| {
            Error::InvalidArgument(format!(
                "invalid port: {value} (expected a port number 1-65535)"
            ))
        })
}

/// Enumerate every known instance with its configured and connected state.
///
/// Ports come back ascending (configured ports plus any port a call created a
/// slot for). Each slot is inspected with `try_lock` after the registry guard
/// is released: a held slot means a handler is currently using (or lazily
/// dialing) that instance, and waiting could block the listing for a whole
/// RCL exchange, so a busy slot is reported conservatively as not connected
/// (`list` does not wait and cannot prove a live session there).
async fn list_instances(context: &ToolContext) -> Result<Value, Error> {
    let registry = context.client.registry();
    let (default_port, entries) = {
        let mut registry = registry.lock().await;
        let default_port = registry.default_port();
        let mut entries = Vec::with_capacity(registry.ports().len());
        for port in registry.ports() {
            let configured = registry.is_configured(port);
            // Ensure the slot exists so `connected` reads the canonical cell
            // every handler uses for this port.
            let slot = registry.ensure_slot(port);
            entries.push((port, configured, slot));
        }
        (default_port, entries)
    };

    let mut instances = Vec::with_capacity(entries.len());
    for (port, configured, slot) in entries {
        let connected = match slot.try_lock() {
            // A client left in the slot after a connection-level failure has
            // a closed transport: every further call would answer "transport
            // is closed", so it is not a live session even though the slot
            // is occupied (a later `connect` replaces it).
            Ok(slot) => slot.as_ref().is_some_and(|client| !client.is_closed()),
            // A handler holds the slot across its RCL exchange (or across a
            // lazy dial), so `list` cannot prove a live session there:
            // report conservatively as not connected rather than wait.
            Err(_) => false,
        };
        instances.push(json!({
            "port": port,
            "configured": configured,
            "connected": connected,
        }));
    }

    Ok(json!({
        "default_port": default_port,
        "instances": instances,
    }))
}

/// Ensure a session exists on the selected instance.
///
/// An existing **live** session is reused, so repeated calls are harmless.
/// A client left in the slot after a connection-level failure has a closed
/// transport — `list` already reports it as disconnected — and is replaced
/// by a fresh dial; on dial failure the previous slot content stays, like
/// the `connect` tool. The first call dials inside the slot lock; the
/// registry guard is already released.
async fn connect_instance(context: &ToolContext, args: &Args) -> Result<Value, Error> {
    let port = resolve_port(args, &context.config)?;
    let registry = context.client.registry();
    let (slot, host, protocol, timeout) = {
        let mut registry = registry.lock().await;
        let (host, protocol, timeout) = registry.target(port);
        let slot = registry.ensure_slot(port);
        (slot, host, protocol, timeout)
    };

    {
        let mut slot = slot.lock().await;
        if slot.as_ref().is_none_or(|client| client.is_closed()) {
            let connected = RclClient::connect(&host, port, protocol, timeout).await?;
            *slot = Some(connected);
        }
    }

    // An explicit default-port `manage_instances` connect re-arms the
    // background autoconnect, exactly like the `connect` tool: the earlier
    // `disconnect` cancellation must not keep the autoconnect dead once a
    // session exists again. The `connect` tool reaches this point only after
    // a successful install, so the mirror gates on a live session in the
    // slot; a slot holding a dead (closed-transport) client was just
    // replaced by a fresh dial above, and an empty slot means the dial
    // failed and the `?` above already returned the error.
    let session_is_live = {
        let slot = slot.lock().await;
        slot.as_ref().is_some_and(|client| !client.is_closed())
    };
    if session_is_live {
        let registry = context.client.registry();
        let mut registry = registry.lock().await;
        if port == registry.default_port() {
            registry.rearm_autoconnect();
        }
    }
    Ok(json!({"port": port, "connected": true}))
}

/// Close the selected instance's session; succeeds when none is open.
async fn disconnect_instance(context: &ToolContext, args: &Args) -> Result<Value, Error> {
    let port = resolve_port(args, &context.config)?;
    let registry = context.client.registry();
    let slot = {
        let mut registry = registry.lock().await;
        if port == registry.default_port() {
            registry.cancel_autoconnect();
        }
        registry.ensure_slot(port)
    };
    let previous = slot.lock().await.take();
    if let Some(mut client) = previous {
        // Closing a session must succeed even if the transport reports an
        // error while shutting down (same rule as the `disconnect` tool).
        let _ = client.disconnect().await;
    }
    Ok(json!({"port": port, "connected": false}))
}

/// Manage instances by Remote API port: list, connect, or disconnect.
pub fn manage_instances(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let args = Args::new(arguments);
        let action = args.required_s(TOOL, "action")?;
        let output = match action.as_str() {
            "list" => list_instances(&context).await?,
            "connect" => connect_instance(&context, &args).await?,
            "disconnect" => disconnect_instance(&context, &args).await?,
            other => {
                return Err(Error::InvalidArgument(format!(
                    "unknown action '{other}' (expected one of: list, connect, disconnect)"
                )));
            }
        };
        Ok(ToolOutput::Json(output))
    })
}
