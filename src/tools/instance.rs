// SPDX-License-Identifier: Apache-2.0

//! Per-instance connection slots and the port-keyed instance registry.
//!
//! Multi-instance (AMP) setups expose one TRACE32 PowerView per Remote API
//! port on the same host. The server keeps one [`RclClient`] slot per port in
//! an [`InstanceRegistry`]; every tool invocation receives a [`ClientSlot`]
//! for the instance it selected, so handlers keep locking
//! `context.client.lock().await` without knowing about the registry.
//!
//! Lock order: the registry mutex guards only slot lookup/creation (and the
//! synchronous configuration accessors); it is never held while waiting for a
//! slot lock or for an RCL exchange. The slot mutex is the one held across a
//! lazy [`RclClient::connect`], which serializes concurrent first calls on the
//! same instance into a single session.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::{Mutex, MutexGuard};

use crate::config::{Config, Protocol};
use crate::rcl::RclClient;

/// Default target used by the detached registries of [`ClientSlot::standalone`]
/// and [`ClientSlot::with_client`].
const DETACHED_HOST: &str = "localhost";
const DETACHED_TIMEOUT: Duration = Duration::from_secs(60);

/// One instance's connection slot plus access to the registry that owns it.
///
/// Cloning a `ClientSlot` is cheap and yields another handle to the same
/// session slot.
#[derive(Clone)]
pub struct ClientSlot {
    port: u16,
    slot: Arc<Mutex<Option<RclClient>>>,
    // The registry seam lets instance-management tools enumerate and control
    // the slots; per-call handlers only touch their own slot.
    registry: Arc<Mutex<InstanceRegistry>>,
}

impl ClientSlot {
    /// Test/embedding constructor: a slot in its own registry, no connection.
    ///
    /// The private registry knows only this port and uses the built-in
    /// target defaults; the server builds its slots through
    /// [`InstanceRegistry::ensure_slot`] instead.
    pub fn standalone(port: u16) -> Self {
        Self::with_client(port, None)
    }

    /// Test constructor: a slot already holding `client` (or empty).
    pub fn with_client(port: u16, client: Option<RclClient>) -> Self {
        let slot = Arc::new(Mutex::new(client));
        let mut registry = InstanceRegistry::detached(port);
        registry.slots.insert(port, Arc::clone(&slot));
        Self {
            port,
            slot,
            registry: Arc::new(Mutex::new(registry)),
        }
    }

    /// Dispatch constructor: bind an existing registry slot to its port.
    pub(crate) fn attach(
        port: u16,
        slot: Arc<Mutex<Option<RclClient>>>,
        registry: Arc<Mutex<InstanceRegistry>>,
    ) -> Self {
        Self {
            port,
            slot,
            registry,
        }
    }

    /// The Remote API port of the selected instance.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Lock the selected instance's connection slot.
    ///
    /// The guard outlives the call only as long as the borrow, exactly like a
    /// direct `Mutex::lock`; handlers hold it across their RCL operations.
    pub async fn lock(&self) -> MutexGuard<'_, Option<RclClient>> {
        self.slot.lock().await
    }

    /// The registry that owns this slot (used by `manage_instances`).
    pub(crate) fn registry(&self) -> &Arc<Mutex<InstanceRegistry>> {
        &self.registry
    }
}

/// One connection slot per TRACE32 Remote API port.
///
/// The registry stores the configured defaults (host, transport, timeout) so
/// that any port -- configured or discovered per call -- can open a session
/// with the same settings the default instance uses. Configuration accessors
/// are synchronous; callers lock the surrounding mutex, copy the values, and
/// release it before dialing.
pub struct InstanceRegistry {
    host: String,
    protocol: Protocol,
    timeout: Duration,
    default_port: u16,
    /// The default port plus every configured extra instance port.
    configured: Vec<u16>,
    slots: BTreeMap<u16, Arc<Mutex<Option<RclClient>>>>,
    /// Set once an explicit `disconnect` targets the default instance, so a
    /// background autoconnect still dialing cannot install a session after
    /// the user asked for none.
    autoconnect_cancelled: Arc<AtomicBool>,
}

impl InstanceRegistry {
    /// Build the registry from the resolved server configuration.
    ///
    /// `default_port` and the configured extra ports form the `configured`
    /// set; the default port is de-duplicated defensively even though
    /// [`Config`] already excludes it from `instances`.
    pub fn new(config: &Config) -> Self {
        let mut configured = Vec::with_capacity(config.instances.len() + 1);
        configured.push(config.port);
        for port in &config.instances {
            if !configured.contains(port) {
                configured.push(*port);
            }
        }
        Self {
            host: config.host.clone(),
            protocol: config.protocol,
            timeout: config.timeout,
            default_port: config.port,
            configured,
            slots: BTreeMap::new(),
            autoconnect_cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    /// A private registry with built-in target defaults and no extra ports.
    fn detached(port: u16) -> Self {
        Self {
            host: DETACHED_HOST.to_owned(),
            protocol: Protocol::Tcp,
            timeout: DETACHED_TIMEOUT,
            default_port: port,
            configured: vec![port],
            slots: BTreeMap::new(),
            autoconnect_cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Handle used by the background autoconnect task to observe an explicit
    /// disconnect of the default instance.
    pub(crate) fn autoconnect_cancelled(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.autoconnect_cancelled)
    }

    /// Stop any background autoconnect attempt for the default instance.
    pub(crate) fn cancel_autoconnect(&mut self) {
        self.autoconnect_cancelled.store(true, Ordering::SeqCst);
    }

    /// Re-arm the background autoconnect after an explicit default-port
    /// `connect` installed a session.
    ///
    /// [`Self::cancel_autoconnect`] is one-way: without this, a cancelled
    /// autoconnect flag would stay set for the rest of the process even
    /// when the user reconnects by hand. Clearing it therefore only matters
    /// for autoconnect tasks spawned *after* the re-arm: `main` spawns the
    /// task once at startup and that task exits on success or cancellation,
    /// so no production caller respawns it today. The flag is observable
    /// only to a future respawn path (or a test that spawns one), and no
    /// dial is started here.
    pub(crate) fn rearm_autoconnect(&mut self) {
        self.autoconnect_cancelled.store(false, Ordering::SeqCst);
    }

    /// The configured default instance port.
    pub fn default_port(&self) -> u16 {
        self.default_port
    }

    /// Ensure a slot exists for `port`; the registry lock is held only here.
    ///
    /// The returned `Arc` is stable for the lifetime of the registry, so
    /// concurrent callers that both ensure the same port share one slot.
    pub fn ensure_slot(&mut self, port: u16) -> Arc<Mutex<Option<RclClient>>> {
        Arc::clone(
            self.slots
                .entry(port)
                .or_insert_with(|| Arc::new(Mutex::new(None))),
        )
    }

    /// Every known instance port, ascending: configured ports plus any port a
    /// call has created a slot for.
    pub fn ports(&self) -> Vec<u16> {
        let mut ports: BTreeSet<u16> = self.configured.iter().copied().collect();
        ports.extend(self.slots.keys().copied());
        ports.into_iter().collect()
    }

    /// Whether `port` was configured at startup (default or `--instance`).
    pub fn is_configured(&self, port: u16) -> bool {
        self.configured.contains(&port)
    }

    /// The connection settings for `port`: host, transport, timeout.
    pub fn target(&self, _port: u16) -> (String, Protocol, Duration) {
        (self.host.clone(), self.protocol, self.timeout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::policy::ExecutionPolicy;
    use std::path::PathBuf;

    fn config(port: u16, instances: Vec<u16>) -> Config {
        Config {
            host: "t32.example".to_owned(),
            port,
            instances,
            protocol: Protocol::Udp,
            timeout: Duration::from_secs(5),
            execution_policy: ExecutionPolicy::Unrestricted,
            t32_dir: PathBuf::from("/t32"),
            hints: None,
            cache_dir: PathBuf::from("/cache"),
            skills: Vec::new(),
            bind: None,
            token: None,
            allow_origins: Vec::new(),
            verbose: 0,
        }
    }

    #[test]
    fn ports_union_configured_and_slot_keys_in_ascending_order() {
        let mut registry = InstanceRegistry::new(&config(20001, vec![20000]));
        assert_eq!(registry.default_port(), 20001);
        assert_eq!(registry.ports(), vec![20000, 20001]);
        assert!(registry.is_configured(20000));
        assert!(registry.is_configured(20001));
        assert!(!registry.is_configured(20005));

        // An unconfigured port becomes visible once its slot exists.
        let _ = registry.ensure_slot(20005);
        assert_eq!(registry.ports(), vec![20000, 20001, 20005]);
        assert!(!registry.is_configured(20005));
    }

    #[test]
    fn target_returns_the_configured_settings() {
        let registry = InstanceRegistry::new(&config(20000, Vec::new()));
        assert_eq!(
            registry.target(20005),
            (
                "t32.example".to_owned(),
                Protocol::Udp,
                Duration::from_secs(5)
            )
        );
    }
}
