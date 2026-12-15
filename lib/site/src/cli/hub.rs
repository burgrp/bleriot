//! `hub`: bridge the inventory's RF nodes to the Registry.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use bleriot_shared::config::SpreadFactor;
use bleriot_shared::dongle::REPLY_GUARD;
use bleriot_shared::inventory::Inventory;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, info_span};

use crate::bridge::{self, Bridge, DiagDongle, DiagNode, Diagnostics};
use crate::engine::{self, BoxError, Engine};
use crate::node::{ADDR_LEN, Node, parse_address};
use crate::radio::{self, DEFAULT_RECONNECT_BACKOFF, Dongle, Radio, Reconnecting};

/// Runtime settings of the hub. They come from command-line flags, not the inventory.
#[derive(Clone, Debug)]
pub struct HubOptions {
    /// Registry base URL; empty falls back to the `REGISTRY` environment variable.
    pub registry: String,
    /// Hub RF address as eight hex digits.
    pub hub_address: String,
    /// Per-attempt response wait.
    pub timeout: Duration,
    /// Retransmissions after the first attempt.
    pub retries: u32,
    /// Minimum start-to-start interval of each node's full sweep.
    pub sweep_interval: Duration,
    /// Registry provider TTL.
    pub ttl: Duration,
    /// Diagnostic register prefix; empty disables diagnostics.
    pub diagnostics: String,
    /// Diagnostic batch interval.
    pub diag_interval: Duration,
}

impl Default for HubOptions {
    fn default() -> Self {
        HubOptions {
            registry: String::new(),
            hub_address: "FFFFFF01".into(),
            timeout: engine::DEFAULT_TIMEOUT,
            retries: engine::DEFAULT_RETRIES,
            sweep_interval: bridge::DEFAULT_SWEEP_INTERVAL,
            ttl: bridge::DEFAULT_TTL,
            diagnostics: String::new(),
            diag_interval: bridge::diag::DEFAULT_DIAGNOSTIC_INTERVAL,
        }
    }
}

pub(super) async fn run_hub_until_signal(inventory: Inventory, options: HubOptions) -> Result<()> {
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    tokio::spawn(async move {
        wait_for_signal().await;
        stop.cancel();
    });
    let result = run_hub(cancel.clone(), &inventory, &options, &dongle_types()).await;
    cancel.cancel();
    result
}

async fn wait_for_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    match signal(SignalKind::terminate()) {
        Ok(mut terminate) => {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = terminate.recv() => {}
            }
        }
        Err(_) => {
            let _ = tokio::signal::ctrl_c().await;
        }
    }
}

/// Runs the hub until `cancel` fires.
pub(crate) async fn run_hub(
    cancel: CancellationToken,
    inventory: &Inventory,
    options: &HubOptions,
    types: &[DongleType],
) -> Result<()> {
    inventory.validate().context("inventory")?;
    let inventory = inventory.enabled();
    let hub_addr =
        parse_address(&options.hub_address).map_err(|err| anyhow!("hub-address: {err}"))?;
    let engine = Engine::new(engine::Options {
        hub_addr,
        timeout: options.timeout,
        retries: options.retries,
    });
    let sf_by_channel = inventory.spread_factor_by_channel().context("inventory")?;
    let dongles = start_dongles(
        &cancel,
        &engine,
        hub_addr,
        &sf_by_channel,
        &inventory.channel_names(),
        types,
    )?;
    let nodes = build_nodes(&inventory, &engine)?;

    let registry = crate::registry::connect(&options.registry)?;
    info!(url = %registry.url, "using registry");
    let bridge = Bridge::new(
        Arc::new(engine.clone()),
        registry.provider,
        bridge::Options {
            ttl: options.ttl,
            sweep_interval: options.sweep_interval,
            failure_threshold: bridge::DEFAULT_FAILURE_THRESHOLD,
        },
    );
    for node in &nodes {
        bridge.serve_node(cancel.clone(), node.clone());
        info!(node = %node.name, registers = node.descriptor.registers.len(), channel = node.channel, "serving node");
    }

    if !options.diagnostics.is_empty() {
        let diagnostics = Diagnostics::new(
            Arc::new(engine.clone()),
            registry.batch,
            &options.diagnostics,
            options.diag_interval,
            options.ttl,
        );
        let diag_nodes = nodes
            .iter()
            .map(|node| {
                let bridge = bridge.clone();
                let addr = node.address;
                DiagNode {
                    name: node.name.clone(),
                    addr,
                    polling: Some(Arc::new(move || bridge.snapshot_polling(addr))),
                }
            })
            .collect();
        // A name collision is logged and leaves the hub running without diagnostics.
        let _ = diagnostics.serve(cancel.clone(), diag_nodes, dongles);
    }

    info!(nodes = nodes.len(), "hub running; press Ctrl-C to stop");
    cancel.cancelled().await;
    info!("hub shutting down");
    Ok(())
}

// Converts every inventory instance into a node and registers it with the engine.
fn build_nodes(inventory: &Inventory, engine: &Engine) -> Result<Vec<Arc<Node>>> {
    inventory
        .iter()
        .map(|instance| {
            let node = Arc::new(
                Node::from_instance(instance)
                    .with_context(|| format!("node {:?}", instance.name))?,
            );
            engine.add_node(node.clone());
            Ok(node)
        })
        .collect()
}

/// Lists the selectors of every connected device of one dongle type.
pub(crate) type Discover = Arc<dyn Fn() -> Result<Vec<String>, BoxError> + Send + Sync>;
/// Opens one device by selector and brings up its radio on a channel.
pub(crate) type Open = Arc<
    dyn Fn(&str, u8, SpreadFactor, [u8; ADDR_LEN]) -> Result<Arc<dyn Dongle>, BoxError>
        + Send
        + Sync,
>;
/// Returns a dongle type's reply guard for a spreading factor without opening a device.
pub(crate) type Guard = Arc<dyn Fn(SpreadFactor) -> Duration + Send + Sync>;

/// One supported dongle type. To support a new dongle, add an entry to
/// [`dongle_types`]; nothing else changes.
#[derive(Clone)]
pub(crate) struct DongleType {
    pub(crate) scheme: &'static str,
    pub(crate) discover: Discover,
    pub(crate) open: Open,
    pub(crate) guard: Guard,
}

/// The supported dongle types, in order of preference.
pub(crate) fn dongle_types() -> Vec<DongleType> {
    vec![
        DongleType {
            scheme: "py32",
            discover: Arc::new(|| bleriot_py32_dongle::discover().map_err(BoxError::from)),
            open: Arc::new(|selector, channel, sf, hub_addr| {
                let dongle = bleriot_py32_dongle::Dongle::open(selector, channel, sf, hub_addr)?;
                Ok(Arc::new(dongle) as Arc<dyn Dongle>)
            }),
            guard: Arc::new(|_| REPLY_GUARD),
        },
        DongleType {
            scheme: "mcp2210",
            discover: Arc::new(|| bleriot_mcp2210::discover().map_err(BoxError::from)),
            open: Arc::new(|selector, channel, sf, hub_addr| {
                let device = bleriot_mcp2210::Device::open(selector)?;
                Ok(
                    Arc::new(radio::mcp2210::Dongle::open(device, channel, sf, hub_addr)?)
                        as Arc<dyn Dongle>,
                )
            }),
            guard: Arc::new(radio::mcp2210::reply_guard),
        },
    ]
}

/// No connected dongle is free to serve a channel. The channel supervisor
/// treats it like any open failure: it stays offline and retries.
#[derive(Debug, thiserror::Error)]
#[error("no unassigned radio dongle connected{}", self.open_errors.iter().map(|err| format!("\n{err}")).collect::<String>())]
pub(crate) struct NoFreeDongle {
    pub(crate) open_errors: Vec<String>,
}

// Lends connected dongles to channels on demand. Dongles are interchangeable,
// so any free device serves any orphan channel; a device that disconnects is
// released and may later serve another channel.
pub(crate) struct DongleAssigner {
    types: Vec<DongleType>,
    claimed: Mutex<HashSet<String>>,
}

impl DongleAssigner {
    pub(crate) fn new(types: Vec<DongleType>) -> Arc<DongleAssigner> {
        Arc::new(DongleAssigner {
            types,
            claimed: Mutex::new(HashSet::new()),
        })
    }

    // Opens a connected dongle that no other channel uses. Each free device is
    // tried once; the returned dongle releases its claim when closed.
    pub(crate) fn claim(
        self: &Arc<Self>,
        channel: u8,
        sf: SpreadFactor,
        hub_addr: [u8; ADDR_LEN],
    ) -> Result<Arc<dyn Dongle>, BoxError> {
        let mut failed = HashSet::new();
        let mut open_errors = Vec::new();
        loop {
            let Some((dongle_type, selector, key)) = self.reserve(&failed)? else {
                return Err(Box::new(NoFreeDongle { open_errors }));
            };
            match (dongle_type.open)(&selector, channel, sf, hub_addr) {
                Ok(dongle) => {
                    let assigner = self.clone();
                    let release_key = key.clone();
                    return Ok(Arc::new(ClaimedDongle {
                        inner: dongle,
                        release: Mutex::new(Some(Box::new(move || assigner.unclaim(&release_key)))),
                    }));
                }
                Err(err) => {
                    // Vanished, busy, or not permitted: release it and try another device.
                    self.unclaim(&key);
                    debug!(dongle = %key, err = %err, "radio dongle open failed; trying another device");
                    open_errors.push(format!("{key}: {err}"));
                    failed.insert(key);
                }
            }
        }
    }

    // Discovers devices of every type and marks the first unclaimed one, in
    // sorted selector order within each type.
    fn reserve(
        &self,
        exclude: &HashSet<String>,
    ) -> Result<Option<(DongleType, String, String)>, BoxError> {
        let mut claimed = self.claimed.lock().unwrap();
        for dongle_type in &self.types {
            let mut selectors = (dongle_type.discover)().map_err(|err| {
                BoxError::from(format!("discover {} dongles: {err}", dongle_type.scheme))
            })?;
            selectors.sort();
            for selector in selectors {
                let key = format!("{}:{selector}", dongle_type.scheme);
                if claimed.contains(&key) || exclude.contains(&key) {
                    continue;
                }
                claimed.insert(key.clone());
                return Ok(Some((dongle_type.clone(), selector, key)));
            }
        }
        Ok(None)
    }

    fn unclaim(&self, key: &str) {
        self.claimed.lock().unwrap().remove(key);
    }
}

type Release = Box<dyn FnOnce() + Send>;

// An assigned dongle whose close releases its claim.
struct ClaimedDongle {
    inner: Arc<dyn Dongle>,
    release: Mutex<Option<Release>>,
}

impl Dongle for ClaimedDongle {
    fn send(&self, dst: [u8; 4], payload: &[u8]) -> Result<(), BoxError> {
        self.inner.send(dst, payload)
    }

    fn receive(&self, buf: &mut [u8]) -> Result<Option<usize>, BoxError> {
        self.inner.receive(buf)
    }

    fn reply_guard(&self) -> Duration {
        self.inner.reply_guard()
    }

    fn max_reply_guard(&self) -> Duration {
        self.inner.max_reply_guard()
    }

    fn send_with_guard(
        &self,
        dst: [u8; 4],
        payload: &[u8],
        guard: Duration,
    ) -> Result<(), BoxError> {
        self.inner.send_with_guard(dst, payload, guard)
    }

    fn wait_ready(&self, timeout: Duration) -> bool {
        self.inner.wait_ready(timeout)
    }

    fn close(&self) -> Result<(), BoxError> {
        if let Some(release) = self.release.lock().unwrap().take() {
            release();
        }
        self.inner.close()
    }
}

// Registers one supervised radio per channel and assigns dongles as they
// connect. The hub always starts, even without a dongle: each channel's guard
// is known from its spreading factor, and the channel stays offline until a
// dongle is available.
pub(crate) fn start_dongles(
    cancel: &CancellationToken,
    engine: &Engine,
    hub_addr: [u8; ADDR_LEN],
    sf_by_channel: &BTreeMap<u8, SpreadFactor>,
    channel_names: &BTreeMap<u8, String>,
    types: &[DongleType],
) -> Result<Vec<DiagDongle>> {
    let assigner = DongleAssigner::new(types.to_vec());
    let mut diagnostics = Vec::with_capacity(channel_names.len());
    for (&channel, name) in channel_names {
        let sf = sf_by_channel.get(&channel).copied().unwrap_or_default();
        let claim_from = assigner.clone();
        let open: radio::Opener = Arc::new(move || claim_from.claim(channel, sf, hub_addr));
        let span = info_span!("channel", channel, channel_name = %name);
        let reconnecting = Reconnecting::new(
            cancel.clone(),
            open,
            max_guard(sf, types),
            DEFAULT_RECONNECT_BACKOFF,
            span,
        );
        if let Err(err) =
            engine.add_radio(channel, Radio::new(cancel.clone(), reconnecting.clone()))
        {
            let _ = reconnecting.close();
            return Err(anyhow!("channel {channel}: {err}"));
        }
        let stats = reconnecting.clone();
        diagnostics.push(DiagDongle {
            name: name.clone(),
            stats: Arc::new(move || stats.stats()),
        });
    }
    info!(
        channels = channel_names.len(),
        "radio channels ready; dongles are assigned as they connect"
    );
    Ok(diagnostics)
}

// Bounds every supported dongle type for registration-time timeout validation.
// Transactions use the live device's guard.
fn max_guard(sf: SpreadFactor, types: &[DongleType]) -> Duration {
    types
        .iter()
        .map(|dongle_type| (dongle_type.guard)(sf))
        .max()
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::super::testutil::sample_instance;
    use super::*;
    use crate::engine::Options as EngineOptions;
    use bleriot_shared::inventory::Channel;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[derive(Default)]
    struct StubDongle {
        receive_err: Option<&'static str>,
        ready: AtomicBool,
    }

    impl Dongle for StubDongle {
        fn send(&self, _dst: [u8; 4], _payload: &[u8]) -> Result<(), BoxError> {
            Ok(())
        }

        fn receive(&self, _buf: &mut [u8]) -> Result<Option<usize>, BoxError> {
            match self.receive_err {
                Some(err) => Err(err.into()),
                None => Ok(None),
            }
        }

        fn reply_guard(&self) -> Duration {
            Duration::from_millis(1)
        }

        fn wait_ready(&self, timeout: Duration) -> bool {
            if self.ready.swap(false, Ordering::SeqCst) {
                return true;
            }
            std::thread::sleep(timeout);
            false
        }

        fn close(&self) -> Result<(), BoxError> {
            Ok(())
        }
    }

    fn fake_type(selectors: Vec<&'static str>) -> DongleType {
        DongleType {
            scheme: "fake",
            discover: Arc::new(move || {
                Ok(selectors
                    .iter()
                    .map(|selector| selector.to_string())
                    .collect())
            }),
            open: Arc::new(|_, _, _, _| Ok(Arc::new(StubDongle::default()) as Arc<dyn Dongle>)),
            guard: Arc::new(|_| Duration::from_millis(1)),
        }
    }

    const HUB: [u8; 4] = [0xFF, 0xFF, 0xFF, 0x01];

    #[tokio::test]
    async fn run_hub_skips_disabled_channels() {
        for all_disabled in [false, true] {
            let guards = Arc::new(Mutex::new(Vec::new()));
            let recorded = guards.clone();
            let mut dongle_type = fake_type(vec![]);
            dongle_type.guard = Arc::new(move |sf| {
                recorded.lock().unwrap().push(sf);
                Duration::from_millis(1)
            });
            let mut enabled = sample_instance();
            enabled.disabled = all_disabled;
            let mut disabled = sample_instance();
            disabled.name = "disabled".into();
            disabled.address = [0x99, 0, 0, 0];
            disabled.channel = Channel::new("disabled", 38, SpreadFactor::S8);
            disabled.disabled = true;
            let inventory = Inventory(vec![disabled, enabled.clone()]);
            let cancel = CancellationToken::new();
            cancel.cancel();
            let options = HubOptions {
                registry: "http://127.0.0.1:9".into(),
                timeout: Duration::from_secs(1),
                ..HubOptions::default()
            };
            run_hub(cancel, &inventory, &options, &[dongle_type])
                .await
                .unwrap();
            let want = if all_disabled {
                vec![]
            } else {
                vec![enabled.channel.spread_factor]
            };
            assert_eq!(
                *guards.lock().unwrap(),
                want,
                "all disabled: {all_disabled}"
            );
            assert_eq!(inventory.len(), 2, "run_hub modified the inventory");
        }
    }

    #[tokio::test]
    async fn run_hub_rejects_invalid_hub_address() {
        let options = HubOptions {
            hub_address: "XYZ".into(),
            registry: "http://127.0.0.1:9".into(),
            ..HubOptions::default()
        };
        let err = run_hub(
            CancellationToken::new(),
            &Inventory(vec![sample_instance()]),
            &options,
            &[],
        )
        .await
        .unwrap_err();
        assert!(err.to_string().starts_with("hub-address:"), "{err}");
    }

    #[tokio::test]
    async fn build_nodes_from_enabled_inventory() {
        let enabled = sample_instance();
        let mut disabled = sample_instance();
        disabled.name = "disabled".into();
        disabled.address = [0x99, 0, 0, 0];
        disabled.disabled = true;
        let mut other = sample_instance();
        other.name = "other".into();
        other.address = [0x98, 0, 0, 0];
        let engine = Engine::new(EngineOptions {
            timeout: Duration::from_secs(1),
            ..EngineOptions::default()
        });
        let nodes = build_nodes(
            &Inventory(vec![disabled.clone(), enabled.clone(), other]).enabled(),
            &engine,
        )
        .unwrap();
        let names: Vec<&str> = nodes.iter().map(|node| node.name.as_str()).collect();
        assert_eq!(names, ["kitchen", "other"]);
        let cancel = CancellationToken::new();
        assert!(matches!(
            engine.get(&cancel, disabled.address, 1).await,
            Err(engine::Error::UnknownNode)
        ));
        assert!(matches!(
            engine.set(&cancel, disabled.address, 1, 1).await,
            Err(engine::Error::UnknownNode)
        ));
        assert!(matches!(
            engine.get(&cancel, enabled.address, 1).await,
            Err(engine::Error::NoRadio)
        ));
    }

    #[tokio::test]
    async fn start_dongles_always_starts() {
        let cancel = CancellationToken::new();
        let engine = Engine::new(EngineOptions {
            hub_addr: HUB,
            timeout: Duration::from_secs(1),
            retries: 1,
        });
        let names = BTreeMap::from([(37, "far".to_string()), (38, "near".to_string())]);
        let sfs = BTreeMap::from([(37, SpreadFactor::S8), (38, SpreadFactor::S2)]);
        let diagnostics =
            start_dongles(&cancel, &engine, HUB, &sfs, &names, &[fake_type(vec![])]).unwrap();
        let names: Vec<&str> = diagnostics
            .iter()
            .map(|dongle| dongle.name.as_str())
            .collect();
        assert_eq!(names, ["far", "near"]);
        cancel.cancel();
    }

    #[test]
    fn assigner_claims_each_dongle_once() {
        let assigner = DongleAssigner::new(vec![fake_type(vec!["B", "A"])]);
        let first = assigner.claim(37, SpreadFactor::S8, HUB).unwrap();
        let second = assigner.claim(38, SpreadFactor::S2, HUB).unwrap();
        let err = assigner.claim(39, SpreadFactor::S8, HUB).err().unwrap();
        assert!(
            err.downcast_ref::<NoFreeDongle>().is_some(),
            "third claim = {err}"
        );
        first.close().unwrap();
        let third = assigner.claim(39, SpreadFactor::S8, HUB).unwrap();
        second.close().unwrap();
        third.close().unwrap();
        assert!(assigner.claimed.lock().unwrap().is_empty());
    }

    #[test]
    fn assigner_skips_failed_selector() {
        let opened = Arc::new(Mutex::new(Vec::new()));
        let log = opened.clone();
        let mut dongle_type = fake_type(vec!["B", "A"]);
        dongle_type.open = Arc::new(move |selector, _, _, _| {
            log.lock().unwrap().push(selector.to_string());
            if selector == "A" {
                return Err("device unavailable".into());
            }
            Ok(Arc::new(StubDongle::default()) as Arc<dyn Dongle>)
        });
        let assigner = DongleAssigner::new(vec![dongle_type]);
        assigner
            .claim(37, SpreadFactor::S8, HUB)
            .unwrap()
            .close()
            .unwrap();
        assert_eq!(*opened.lock().unwrap(), ["A", "B"]);
    }

    #[test]
    fn assigner_preserves_open_failures() {
        let mut dongle_type = fake_type(vec!["A"]);
        dongle_type.scheme = "py32";
        dongle_type.open = Arc::new(|_, _, _, _| Err("incompatible firmware".into()));
        let err = DongleAssigner::new(vec![dongle_type])
            .claim(37, SpreadFactor::S8, [1, 0, 0, 0])
            .err()
            .unwrap();
        let no_free = err
            .downcast_ref::<NoFreeDongle>()
            .expect("not NoFreeDongle");
        assert_eq!(no_free.open_errors, ["py32:A: incompatible firmware"]);
        assert!(
            err.to_string()
                .starts_with("no unassigned radio dongle connected\n"),
            "{err}"
        );
    }

    #[test]
    fn assigner_empty_pool() {
        let err = DongleAssigner::new(vec![fake_type(vec![])])
            .claim(37, SpreadFactor::S8, HUB)
            .err()
            .unwrap();
        assert_eq!(err.to_string(), "no unassigned radio dongle connected");
    }

    #[test]
    fn claimed_dongle_preserves_receive_error() {
        let dongle = ClaimedDongle {
            inner: Arc::new(StubDongle {
                receive_err: Some("USB stopped responding"),
                ..StubDongle::default()
            }),
            release: Mutex::new(None),
        };
        let err = dongle.receive(&mut [0; 13]).unwrap_err();
        assert_eq!(err.to_string(), "USB stopped responding");
    }

    #[tokio::test]
    async fn assigned_dongle_forwards_receive_notification() {
        let mut dongle_type = fake_type(vec!["A"]);
        dongle_type.open = Arc::new(|_, _, _, _| {
            let dongle = StubDongle::default();
            dongle.ready.store(true, Ordering::SeqCst);
            Ok(Arc::new(dongle) as Arc<dyn Dongle>)
        });
        let assigner = DongleAssigner::new(vec![dongle_type]);
        let claim_from = assigner.clone();
        let open: radio::Opener =
            Arc::new(move || claim_from.claim(37, SpreadFactor::S8, [1, 0, 0, 0]));
        let reconnecting = Reconnecting::new(
            CancellationToken::new(),
            open,
            Duration::from_millis(1),
            Duration::from_millis(1),
            tracing::Span::none(),
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while reconnecting.stats().state != radio::DongleState::Connected {
            assert!(
                tokio::time::Instant::now() < deadline,
                "dongle did not connect"
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let notified = tokio::task::spawn_blocking({
            let reconnecting = reconnecting.clone();
            move || reconnecting.wait_ready(Duration::from_secs(1))
        })
        .await
        .unwrap();
        assert!(notified, "assignment wrapper lost the packet notification");
        reconnecting.close().unwrap();
    }

    #[test]
    fn max_guard_bounds_all_types() {
        let mut slow = fake_type(vec![]);
        slow.guard = Arc::new(|sf| {
            if sf == SpreadFactor::S8 {
                Duration::from_millis(20)
            } else {
                Duration::from_millis(5)
            }
        });
        let types = [fake_type(vec![]), slow];
        assert_eq!(
            max_guard(SpreadFactor::S8, &types),
            Duration::from_millis(20)
        );
        assert_eq!(
            max_guard(SpreadFactor::S2, &types),
            Duration::from_millis(5)
        );
    }
}
