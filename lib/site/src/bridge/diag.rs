//! Batched, read-only diagnostic registers about the hub's RF health.
//!
//! Hot paths update counters without Registry I/O. Every interval one publisher
//! snapshots the whole catalog and sends at most one batch: changed values plus
//! a rotating cohort of TTL refreshes. A failed batch is retried on the next
//! interval. See `lib/site/DIAGNOSTICS.md` for the catalog.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;
use tracing::{error, info};

use super::{Metadata, PollStats, Value};
use crate::engine::metrics::{
    LatencyStats, NodeStats, TransactionOperation, TransactionOutcome, latency_bucket_label,
};
use crate::engine::{BoxError, BoxFuture, Engine};
use crate::node::ADDR_LEN;
use crate::radio::DongleStats;
use crate::unix_now;

/// Default interval between diagnostic batches.
pub const DEFAULT_DIAGNOSTIC_INTERVAL: Duration = Duration::from_secs(1);
/// Diagnostic schema version.
pub const SCHEMA_VERSION: u64 = 10;

/// One register of a diagnostic batch.
#[derive(Clone, Debug, PartialEq)]
pub struct DiagUpdate {
    /// Value.
    pub value: Value,
    /// Metadata, sent with every update.
    pub metadata: Metadata,
    /// Registry TTL.
    pub ttl: Duration,
}

/// The Registry batch operation needed by the publisher.
pub trait DiagnosticBatchRegistry: Send + Sync + 'static {
    /// Sets all registers of one batch. Dropping the returned future aborts
    /// the request.
    fn set_registers(
        &self,
        updates: BTreeMap<String, DiagUpdate>,
    ) -> BoxFuture<'_, Result<(), BoxError>>;
}

/// Per-node diagnostic counters.
pub trait DiagNodeSource: Send + Sync + 'static {
    /// Returns a node's counters; an unknown address yields zeros.
    fn snapshot_node(&self, addr: [u8; ADDR_LEN]) -> NodeStats;
}

impl DiagNodeSource for Engine {
    fn snapshot_node(&self, addr: [u8; ADDR_LEN]) -> NodeStats {
        Engine::snapshot_node(self, addr)
    }
}

/// A node in the diagnostic catalog.
#[derive(Clone)]
pub struct DiagNode {
    /// Inventory name.
    pub name: String,
    /// RF address.
    pub addr: [u8; ADDR_LEN],
    /// Polling statistics source.
    pub polling: Option<Arc<dyn Fn() -> PollStats + Send + Sync>>,
}

/// A channel endpoint in the diagnostic catalog.
#[derive(Clone)]
pub struct DiagDongle {
    /// Channel name.
    pub name: String,
    /// Connection statistics source.
    pub stats: Arc<dyn Fn() -> DongleStats + Send + Sync>,
}

/// Two catalog entries map to the same Registry path.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("diagnostic name collision: {path} ({first:?} and {second:?})")]
pub struct NameCollision {
    /// Colliding path.
    pub path: String,
    /// First name.
    pub first: String,
    /// Second name.
    pub second: String,
}

#[derive(Default)]
struct PublisherCounters {
    batch_success: u64,
    batch_error: u64,
    values_sent: u64,
    values_coalesced: u64,
    last_publish_success: i64,
    last_publish_error: i64,
}

#[derive(Clone, Debug, PartialEq)]
struct DiagValue {
    value: Value,
    typ: &'static str,
}

fn integer(value: impl Into<Value>) -> DiagValue {
    DiagValue {
        value: value.into(),
        typ: "int",
    }
}

/// The cumulative diagnostics publisher.
pub struct Diagnostics {
    source: Arc<dyn DiagNodeSource>,
    registry: Arc<dyn DiagnosticBatchRegistry>,
    prefix: String,
    interval: Duration,
    ttl: Duration,
    started: i64,
    counters: Mutex<PublisherCounters>,
}

impl Diagnostics {
    /// Creates a publisher. `interval` sets the snapshot and batch cadence (zero
    /// selects 1 s); `ttl` sets Registry expiry (zero selects 30 s).
    pub fn new(
        source: Arc<dyn DiagNodeSource>,
        registry: Arc<dyn DiagnosticBatchRegistry>,
        prefix: &str,
        interval: Duration,
        ttl: Duration,
    ) -> Arc<Diagnostics> {
        Arc::new(Diagnostics {
            source,
            registry,
            prefix: prefix.strip_suffix('.').unwrap_or(prefix).to_string(),
            interval: if interval.is_zero() {
                DEFAULT_DIAGNOSTIC_INTERVAL
            } else {
                interval
            },
            ttl: if ttl.is_zero() {
                Duration::from_secs(30)
            } else {
                ttl
            },
            started: unix_now(),
            counters: Mutex::new(PublisherCounters::default()),
        })
    }

    /// Starts one publisher task for the whole catalog. A name collision is
    /// logged and returned, and publication does not start.
    pub fn serve(
        self: &Arc<Self>,
        cancel: CancellationToken,
        mut nodes: Vec<DiagNode>,
        mut dongles: Vec<DiagDongle>,
    ) -> Result<(), NameCollision> {
        nodes.sort_by(|left, right| left.name.cmp(&right.name));
        dongles.sort_by(|left, right| left.name.cmp(&right.name));
        let mut paths: HashMap<String, String> = HashMap::new();
        let scoped = nodes
            .iter()
            .map(|node| ("node", &node.name))
            .chain(dongles.iter().map(|dongle| ("channel", &dongle.name)));
        for (scope, name) in scoped {
            let path = format!("{}.{scope}.{}", self.prefix, path_component(name));
            if let Some(first) = paths.get(&path) {
                let collision = NameCollision {
                    path,
                    first: first.clone(),
                    second: name.clone(),
                };
                error!(path = %collision.path, first = %collision.first, second = %collision.second, "diagnostic name collision");
                return Err(collision);
            }
            paths.insert(path, name.clone());
        }
        info!(prefix = %self.prefix, nodes = nodes.len(), dongles = dongles.len(), interval = ?self.interval,
            "serving batched diagnostics");
        tokio::spawn(self.clone().run(cancel, nodes, dongles));
        Ok(())
    }

    async fn run(
        self: Arc<Self>,
        cancel: CancellationToken,
        nodes: Vec<DiagNode>,
        dongles: Vec<DiagDongle>,
    ) {
        // Cancellation drops a publication in progress, which aborts its request.
        cancel
            .run_until_cancelled(self.publish_periodically(&nodes, &dongles))
            .await;
    }

    async fn publish_periodically(&self, nodes: &[DiagNode], dongles: &[DiagDongle]) {
        let mut publisher = Publisher::default();
        self.publish(nodes, dongles, &mut publisher).await;
        let mut ticker =
            tokio::time::interval_at(tokio::time::Instant::now() + self.interval, self.interval);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            self.publish(nodes, dongles, &mut publisher).await;
        }
    }

    fn refresh_cohort_count(&self) -> u64 {
        let count = self.ttl.as_nanos() / (2 * self.interval.as_nanos());
        u64::try_from(count).unwrap_or(u64::MAX).max(1)
    }

    async fn publish(&self, nodes: &[DiagNode], dongles: &[DiagDongle], publisher: &mut Publisher) {
        let now = unix_now();
        let values = self.snapshot(nodes, dongles, now);
        let cohorts = self.refresh_cohort_count();
        let mut updates = BTreeMap::new();
        for (index, (name, value)) in values.iter().enumerate() {
            let previous = publisher.last_sent.get(name);
            let changed = previous.is_none_or(|previous| *previous != value.value);
            let refresh = previous.is_some() && index as u64 % cohorts == publisher.tick % cohorts;
            if !changed && !refresh && !publisher.pending.contains(name) {
                continue;
            }
            // The Registry replaces a register's metadata on every update, and
            // an omitted map clears it, so every update carries the metadata.
            updates.insert(
                name.clone(),
                DiagUpdate {
                    value: value.value.clone(),
                    metadata: diag_meta(value.typ),
                    ttl: self.ttl,
                },
            );
        }
        publisher.tick += 1;
        if updates.is_empty() {
            return;
        }
        let names: Vec<String> = updates.keys().cloned().collect();
        let sent_values: Vec<Value> = updates
            .values()
            .map(|update| update.value.clone())
            .collect();
        match self.registry.set_registers(updates).await {
            Err(err) => {
                publisher.pending.extend(names.iter().cloned());
                let mut counters = self.counters.lock().unwrap();
                counters.batch_error += 1;
                counters.last_publish_error = now;
                drop(counters);
                // Log `err` as an error value to show its sources, such as a refused connection.
                error!(
                    values = names.len(),
                    err = &*err,
                    "diagnostics batch publish failed"
                );
            }
            Ok(()) => {
                for (name, value) in names.iter().zip(sent_values) {
                    publisher.pending.remove(name);
                    publisher.last_sent.insert(name.clone(), value);
                }
                let mut counters = self.counters.lock().unwrap();
                counters.batch_success += 1;
                counters.values_sent += names.len() as u64;
                counters.values_coalesced += (values.len() - names.len()) as u64;
                counters.last_publish_success = now;
            }
        }
    }

    fn snapshot(
        &self,
        nodes: &[DiagNode],
        dongles: &[DiagDongle],
        now: i64,
    ) -> BTreeMap<String, DiagValue> {
        let mut values = self.publisher_values();
        let hub = format!("{}.hub.main.", self.prefix);
        values.insert(format!("{hub}process.heartbeat"), integer(now));
        let mut fleet = LatencyStats::default();
        for node in nodes {
            let stats = self.source.snapshot_node(node.addr);
            let base = format!("{}.node.{}.", self.prefix, path_component(&node.name));
            add_node_values(&mut values, &base, &stats);
            let polling = node
                .polling
                .as_ref()
                .map(|polling| polling())
                .unwrap_or_default();
            let mut put = |suffix: &str, value: DiagValue| {
                values.insert(format!("{base}{suffix}"), value);
            };
            put("poll.last.started", integer(polling.last_started));
            put(
                "poll.gap.last.microseconds",
                integer(polling.last_gap_micros),
            );
            put("poll.gap.max.microseconds", integer(polling.max_gap_micros));
            put("sweep.completed", integer(polling.sweeps));
            put("sweep.last.completed", integer(polling.last_completed));
            put(
                "sweep.duration.last.microseconds",
                integer(polling.last_duration_micros),
            );
            put(
                "sweep.failures.consecutive",
                integer(polling.consecutive_failures),
            );
            fleet.count += stats.latency.count;
            fleet.sum_micros += stats.latency.sum_micros;
            for (index, count) in stats.latency.buckets.iter().enumerate() {
                fleet.buckets[index] += count;
            }
        }
        add_latency_values(&mut values, &hub, &fleet);
        for dongle in dongles {
            let base = format!("{}.channel.{}.", self.prefix, path_component(&dongle.name));
            add_dongle_values(&mut values, &base, &(dongle.stats)());
        }
        values
    }

    fn publisher_values(&self) -> BTreeMap<String, DiagValue> {
        let counters = self.counters.lock().unwrap();
        let hub = format!("{}.hub.main.", self.prefix);
        [
            ("schema.version", integer(SCHEMA_VERSION)),
            ("process.started", integer(self.started)),
            ("publisher.batch.success", integer(counters.batch_success)),
            ("publisher.batch.error", integer(counters.batch_error)),
            ("publisher.values.sent", integer(counters.values_sent)),
            (
                "publisher.values.coalesced",
                integer(counters.values_coalesced),
            ),
            (
                "publisher.last.success",
                integer(counters.last_publish_success),
            ),
            ("publisher.last.error", integer(counters.last_publish_error)),
        ]
        .into_iter()
        .map(|(suffix, value)| (format!("{hub}{suffix}"), value))
        .collect()
    }
}

#[derive(Default)]
struct Publisher {
    last_sent: HashMap<String, Value>,
    pending: HashSet<String>,
    tick: u64,
}

fn add_node_values(values: &mut BTreeMap<String, DiagValue>, base: &str, stats: &NodeStats) {
    let packet = &stats.packet;
    let packet_values: [(&str, DiagValue); 9] = [
        ("packet.value.matched", integer(packet.rx_matched_value)),
        ("packet.value.orphan", integer(packet.rx_orphan_value)),
        ("packet.value.null", integer(packet.rx_null_value)),
        ("packet.ack.matched", integer(packet.rx_matched_ack)),
        ("packet.ack.orphan", integer(packet.rx_orphan_ack)),
        ("packet.invalid.decode", integer(packet.rx_invalid_decode)),
        ("packet.invalid.type", integer(packet.rx_invalid_type)),
        ("packet.last.received", integer(packet.last_received)),
        ("packet.last.valid", integer(packet.last_valid)),
    ];
    for (suffix, value) in packet_values {
        values.insert(format!("{base}{suffix}"), value);
    }
    for operation in TransactionOperation::ALL {
        let transaction = stats.transaction(operation);
        let prefix = format!("{base}transaction.{}.", operation.as_str());
        for outcome in TransactionOutcome::ALL {
            values.insert(
                format!("{prefix}outcome.{}", outcome.as_str()),
                integer(transaction.outcome(outcome)),
            );
        }
        values.insert(
            format!("{prefix}attempt.initial"),
            integer(transaction.attempt_initial),
        );
        values.insert(
            format!("{prefix}attempt.retry"),
            integer(transaction.attempt_retry),
        );
        values.insert(
            format!("{prefix}attempt.send_error"),
            integer(transaction.attempt_send_error),
        );
        values.insert(
            format!("{prefix}attempt.timeout"),
            integer(transaction.attempt_timeout),
        );
        values.insert(
            format!("{prefix}latency.success.count"),
            integer(transaction.latency_count),
        );
        values.insert(
            format!("{prefix}latency.success.microseconds"),
            integer(transaction.latency_sum_micros),
        );
    }
}

fn add_latency_values(
    values: &mut BTreeMap<String, DiagValue>,
    base: &str,
    latency: &LatencyStats,
) {
    values.insert(
        format!("{base}latency.success.count"),
        integer(latency.count),
    );
    values.insert(
        format!("{base}latency.success.microseconds"),
        integer(latency.sum_micros),
    );
    for (index, count) in latency.buckets.iter().enumerate() {
        let label: String = latency_bucket_label(index)
            .chars()
            .map(|c| match c {
                '+' => "plus_".to_string(),
                '.' => "_".to_string(),
                other => other.to_string(),
            })
            .collect();
        values.insert(
            format!("{base}latency.success.bucket.le_{label}"),
            integer(*count),
        );
    }
}

fn add_dongle_values(values: &mut BTreeMap<String, DiagValue>, base: &str, stats: &DongleStats) {
    let entries: [(&str, DiagValue); 18] = [
        ("state", integer(stats.state as u64)),
        ("state.since", integer(stats.state_since)),
        ("connection.open.attempt", integer(stats.open_attempts)),
        ("connection.open.success", integer(stats.open_successes)),
        ("connection.open.error", integer(stats.open_failures)),
        (
            "connection.open.last_attempt",
            integer(stats.last_open_attempt),
        ),
        (
            "connection.open.last_error",
            integer(stats.last_open_failure),
        ),
        ("connection.connected_at", integer(stats.last_connected)),
        (
            "connection.disconnected_at",
            integer(stats.last_disconnected),
        ),
        ("connection.disconnect.total", integer(stats.disconnects)),
        (
            "connection.disconnect.send_error",
            integer(stats.disconnect_send_errors),
        ),
        (
            "connection.disconnect.receive_error",
            integer(stats.disconnect_receive_errors),
        ),
        ("packet.tx.attempt", integer(stats.tx_attempts)),
        ("packet.tx.success", integer(stats.tx_success)),
        ("packet.tx.offline", integer(stats.tx_offline)),
        ("packet.tx.error", integer(stats.tx_errors)),
        ("packet.rx.success", integer(stats.rx_success)),
        ("packet.rx.error", integer(stats.rx_errors)),
    ];
    for (suffix, value) in entries {
        values.insert(format!("{base}{suffix}"), value);
    }
}

/// Escapes a node or channel name as one Registry path component: `_` becomes
/// `_u` and `.` becomes `_`, so distinct names never collide.
pub fn path_component(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        match c {
            '_' => out.push_str("_u"),
            '.' => out.push('_'),
            other => out.push(other),
        }
    }
    out
}

fn diag_meta(typ: &str) -> Metadata {
    let mut metadata = Metadata::new();
    metadata.insert("type".into(), typ.into());
    metadata.insert("readOnly".into(), true.into());
    metadata.insert("diagnostic".into(), true.into());
    metadata.insert("schema".into(), SCHEMA_VERSION.into());
    metadata
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::metrics::PacketStats;
    use crate::radio::DongleState;
    use serde_json::json;
    use tokio::sync::mpsc;

    #[derive(Default)]
    struct BatchState {
        batches: Vec<BTreeMap<String, DiagUpdate>>,
        failed: Vec<BTreeMap<String, DiagUpdate>>,
        fail_next: bool,
    }

    struct FakeBatchRegistry {
        state: Mutex<BatchState>,
        notify: mpsc::UnboundedSender<()>,
        failure: mpsc::UnboundedSender<()>,
    }

    struct BatchHandle {
        registry: Arc<FakeBatchRegistry>,
        notify: mpsc::UnboundedReceiver<()>,
        failure: mpsc::UnboundedReceiver<()>,
    }

    impl BatchHandle {
        fn new() -> BatchHandle {
            let (notify_tx, notify) = mpsc::unbounded_channel();
            let (failure_tx, failure) = mpsc::unbounded_channel();
            let registry = Arc::new(FakeBatchRegistry {
                state: Mutex::new(BatchState::default()),
                notify: notify_tx,
                failure: failure_tx,
            });
            BatchHandle {
                registry,
                notify,
                failure,
            }
        }

        async fn wait_batch(&mut self) -> BTreeMap<String, DiagUpdate> {
            tokio::time::timeout(Duration::from_secs(1), self.notify.recv())
                .await
                .expect("timed out waiting for diagnostics batch")
                .unwrap();
            self.registry
                .state
                .lock()
                .unwrap()
                .batches
                .last()
                .unwrap()
                .clone()
        }
    }

    impl DiagnosticBatchRegistry for FakeBatchRegistry {
        fn set_registers(
            &self,
            updates: BTreeMap<String, DiagUpdate>,
        ) -> BoxFuture<'_, Result<(), BoxError>> {
            let mut state = self.state.lock().unwrap();
            let result = if std::mem::take(&mut state.fail_next) {
                state.failed.push(updates);
                let _ = self.failure.send(());
                Err("unavailable".into())
            } else {
                state.batches.push(updates);
                let _ = self.notify.send(());
                Ok(())
            };
            Box::pin(async move { result })
        }
    }

    #[derive(Default)]
    struct FakeSnap(NodeStats);

    impl DiagNodeSource for FakeSnap {
        fn snapshot_node(&self, _addr: [u8; 4]) -> NodeStats {
            self.0
        }
    }

    fn node(name: &str) -> DiagNode {
        DiagNode {
            name: name.into(),
            addr: [1, 0, 0, 0],
            polling: None,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn publishes_polling_schema() {
        assert_eq!(SCHEMA_VERSION, 10);
        let mut stats = NodeStats::default();
        let get = &mut stats.transactions[TransactionOperation::Get as usize];
        get.outcomes[TransactionOutcome::SuccessFirst as usize] = 7;
        get.outcomes[TransactionOutcome::Timeout as usize] = 2;
        (get.attempt_initial, get.attempt_retry, get.attempt_timeout) = (9, 3, 5);
        (get.latency_count, get.latency_sum_micros) = (7, 140_000);
        let set = &mut stats.transactions[TransactionOperation::Set as usize];
        set.outcomes[TransactionOutcome::SuccessRetry as usize] = 1;
        (
            set.attempt_initial,
            set.attempt_retry,
            set.latency_count,
            set.latency_sum_micros,
        ) = (1, 1, 1, 30_000);
        stats.packet = PacketStats {
            rx_matched_value: 7,
            rx_orphan_value: 2,
            rx_null_value: 1,
            rx_matched_ack: 1,
            rx_orphan_ack: 3,
            rx_invalid_decode: 1,
            rx_invalid_type: 3,
            last_received: 1_700_000_000,
            last_valid: 1_700_000_001,
            ..PacketStats::default()
        };
        stats.latency = LatencyStats {
            count: 8,
            sum_micros: 170_000,
            buckets: [1, 2, 3, 4, 5, 6, 7, 8],
        };
        let mut handle = BatchHandle::new();
        let diagnostics = Diagnostics::new(
            Arc::new(FakeSnap(stats)),
            handle.registry.clone(),
            "diag",
            Duration::from_secs(3600),
            Duration::from_secs(30),
        );
        let polling = || PollStats {
            last_started: 1_700_000_002,
            last_gap_micros: 123_000,
            max_gap_micros: 456_000,
            sweeps: 3,
            last_completed: 1_700_000_001,
            last_duration_micros: 789_000,
            consecutive_failures: 1,
        };
        let dongle_stats = || DongleStats {
            state: DongleState::Connected,
            open_attempts: 3,
            tx_errors: 1,
            ..DongleStats::default()
        };
        let cancel = CancellationToken::new();
        diagnostics
            .serve(
                cancel.clone(),
                vec![DiagNode {
                    name: "basement.fan".into(),
                    addr: [1, 2, 3, 4],
                    polling: Some(Arc::new(polling)),
                }],
                vec![DiagDongle {
                    name: "far".into(),
                    stats: Arc::new(dongle_stats),
                }],
            )
            .unwrap();

        let batch = handle.wait_batch().await;
        let wants = [
            ("diag.hub.main.schema.version", json!(10)),
            ("diag.hub.main.latency.success.bucket.le_plus_Inf", json!(8)),
            ("diag.hub.main.latency.success.bucket.le_0_025", json!(1)),
            (
                "diag.node.basement_fan.transaction.get.outcome.success_first",
                json!(7),
            ),
            (
                "diag.node.basement_fan.transaction.get.outcome.timeout",
                json!(2),
            ),
            (
                "diag.node.basement_fan.transaction.get.attempt.retry",
                json!(3),
            ),
            (
                "diag.node.basement_fan.transaction.get.latency.success.microseconds",
                json!(140_000),
            ),
            (
                "diag.node.basement_fan.transaction.set.outcome.success_retry",
                json!(1),
            ),
            ("diag.node.basement_fan.packet.value.matched", json!(7)),
            ("diag.node.basement_fan.packet.value.orphan", json!(2)),
            ("diag.node.basement_fan.packet.value.null", json!(1)),
            ("diag.node.basement_fan.packet.ack.matched", json!(1)),
            (
                "diag.node.basement_fan.packet.last.received",
                json!(1_700_000_000),
            ),
            (
                "diag.node.basement_fan.poll.last.started",
                json!(1_700_000_002),
            ),
            (
                "diag.node.basement_fan.poll.gap.last.microseconds",
                json!(123_000),
            ),
            (
                "diag.node.basement_fan.poll.gap.max.microseconds",
                json!(456_000),
            ),
            ("diag.node.basement_fan.sweep.completed", json!(3)),
            (
                "diag.node.basement_fan.sweep.last.completed",
                json!(1_700_000_001),
            ),
            (
                "diag.node.basement_fan.sweep.duration.last.microseconds",
                json!(789_000),
            ),
            (
                "diag.node.basement_fan.sweep.failures.consecutive",
                json!(1),
            ),
            ("diag.channel.far.state", json!(1)),
            ("diag.channel.far.connection.open.attempt", json!(3)),
            ("diag.channel.far.packet.tx.error", json!(1)),
        ];
        for (name, want) in wants {
            let update = batch.get(name).unwrap_or_else(|| panic!("missing {name}"));
            assert_eq!(update.value, want, "{name}");
            assert_eq!(update.metadata.get("schema"), Some(&json!(10)), "{name}");
            assert_eq!(update.ttl, Duration::from_secs(30), "{name}");
        }
        let node_registers = batch
            .keys()
            .filter(|name| name.starts_with("diag.node.basement_fan."))
            .count();
        assert_eq!(node_registers, 40);
        for name in batch.keys() {
            for stale in [
                ".liveness.",
                ".push",
                ".transaction.poll",
                ".transaction.watch",
                ".transaction.all",
            ] {
                assert!(
                    !name.contains(stale),
                    "legacy diagnostic path published: {name}"
                );
            }
        }
        cancel.cancel();
    }

    #[test]
    fn path_component_avoids_dot_underscore_collisions() {
        let names = ["a.b", "a_b", "a_.b", "a._b", "a_db", "a_ub"];
        let encoded: HashSet<String> = names.iter().map(|name| path_component(name)).collect();
        assert_eq!(encoded.len(), names.len());
    }

    #[test]
    fn path_component_readable_names() {
        for (name, want) in [
            ("cpg.floor", "cpg_floor"),
            ("cpg_floor", "cpg_ufloor"),
            ("cpg-floor", "cpg-floor"),
            ("a.u", "a_u"),
            ("a_", "a_u"),
        ] {
            assert_eq!(path_component(name), want, "{name}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn rejects_name_collisions() {
        for scope in ["node", "channel"] {
            let mut handle = BatchHandle::new();
            let diagnostics = Diagnostics::new(
                Arc::new(FakeSnap::default()),
                handle.registry.clone(),
                "diag",
                Duration::from_secs(3600),
                Duration::from_secs(3600),
            );
            let (nodes, dongles) = if scope == "node" {
                (vec![node("a.u"), node("a_")], vec![])
            } else {
                let stats: Arc<dyn Fn() -> DongleStats + Send + Sync> =
                    Arc::new(DongleStats::default);
                let dongle = |name: &str| DiagDongle {
                    name: name.into(),
                    stats: stats.clone(),
                };
                (vec![], vec![dongle("a.u"), dongle("a_")])
            };
            let err = diagnostics
                .serve(CancellationToken::new(), nodes, dongles)
                .unwrap_err();
            assert_eq!(err.path, format!("diag.{scope}.a_u"));
            assert!(err.to_string().contains("diagnostic name collision"));
            tokio::time::sleep(Duration::from_millis(10)).await;
            assert!(
                handle.notify.try_recv().is_err(),
                "diagnostics published despite a name collision"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn coalesces_unchanged_values_and_retries_failure() {
        let mut handle = BatchHandle::new();
        handle.registry.state.lock().unwrap().fail_next = true;
        let diagnostics = Diagnostics::new(
            Arc::new(FakeSnap::default()),
            handle.registry.clone(),
            "diag",
            Duration::from_millis(5),
            Duration::from_secs(3600),
        );
        let cancel = CancellationToken::new();
        diagnostics
            .serve(cancel.clone(), vec![node("lab")], vec![])
            .unwrap();
        let first = handle.wait_batch().await;
        assert!(
            first.len() >= 10,
            "retry batch contains {} values",
            first.len()
        );
        assert!(
            first.values().all(|update| !update.metadata.is_empty()),
            "retry omitted metadata"
        );
        let second = handle.wait_batch().await;
        assert!(
            second.len() < first.len(),
            "unchanged batch contains {} values, initial {}",
            second.len(),
            first.len()
        );
        assert!(second.contains_key("diag.hub.main.publisher.batch.success"));
        for (name, update) in &second {
            assert!(!update.metadata.is_empty(), "{name} omitted its metadata");
            assert_eq!(
                update.metadata, first[name].metadata,
                "{name} changed its metadata"
            );
        }
        cancel.cancel();
    }

    #[tokio::test(start_paused = true)]
    async fn retries_failed_refresh_cohort() {
        let mut handle = BatchHandle::new();
        let diagnostics = Diagnostics::new(
            Arc::new(FakeSnap::default()),
            handle.registry.clone(),
            "diag",
            Duration::from_millis(5),
            Duration::from_millis(20),
        );
        let cancel = CancellationToken::new();
        diagnostics
            .serve(cancel.clone(), vec![node("lab")], vec![])
            .unwrap();
        handle.wait_batch().await;
        handle.registry.state.lock().unwrap().fail_next = true;
        tokio::time::timeout(Duration::from_secs(1), handle.failure.recv())
            .await
            .expect("timed out waiting for the failed refresh");
        let failed = handle
            .registry
            .state
            .lock()
            .unwrap()
            .failed
            .last()
            .unwrap()
            .clone();
        let retried = handle.wait_batch().await;
        for name in failed.keys() {
            assert!(
                retried.contains_key(name),
                "failed refresh {name} was not retried"
            );
        }
        cancel.cancel();
    }

    #[test]
    fn diag_meta_marks_register_read_only() {
        let metadata = diag_meta("int");
        assert_eq!(metadata.get("type"), Some(&json!("int")));
        assert_eq!(metadata.get("diagnostic"), Some(&json!(true)));
        assert_eq!(metadata.get("readOnly"), Some(&json!(true)));
        assert_eq!(metadata.get("schema"), Some(&json!(10)));
    }

    #[test]
    fn refresh_cohort_count() {
        let make = |interval_ms, ttl_ms| Diagnostics {
            source: Arc::new(FakeSnap::default()),
            registry: BatchHandle::new().registry,
            prefix: "diag".into(),
            interval: Duration::from_millis(interval_ms),
            ttl: Duration::from_millis(ttl_ms),
            started: 0,
            counters: Mutex::new(PublisherCounters::default()),
        };
        assert_eq!(make(1000, 30_000).refresh_cohort_count(), 15);
        assert_eq!(make(1000, 1000).refresh_cohort_count(), 1);
    }
}
