//! Connects the polling engine to the Registry.
//!
//! One scheduler per RF channel interleaves register reads between ready
//! nodes. Registry change requests become SET transactions; an ACK is never
//! published optimistically, so Registry values always come from a later GET.

pub mod diag;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Map;
use tokio::sync::{Notify, mpsc};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::{Instrument, error, info, info_span, warn};

use crate::engine::{self, BoxError, BoxFuture, Engine, Update};
use crate::node::{ADDR_LEN, Node, Register};
use crate::unix_now;

pub use diag::{DiagDongle, DiagNode, Diagnostics};

/// Default minimum start-to-start interval of a node's full sweep.
pub const DEFAULT_SWEEP_INTERVAL: Duration = Duration::from_secs(1);
/// Default number of wholly failed sweeps that make a node unavailable.
pub const DEFAULT_FAILURE_THRESHOLD: u32 = 3;
/// Default Registry provider TTL.
pub const DEFAULT_TTL: Duration = Duration::from_secs(30);

/// A Registry value.
pub type Value = serde_json::Value;
/// Registry metadata.
pub type Metadata = Map<String, Value>;
/// The update sender and the change-request receiver of one provided register.
pub type Provided = (mpsc::Sender<Value>, mpsc::Receiver<Value>);

/// The engine surface the bridge needs.
pub trait Transactor: Send + Sync + 'static {
    /// Reads a register.
    fn get<'a>(
        &'a self,
        cancel: &'a CancellationToken,
        addr: [u8; ADDR_LEN],
        reg: u16,
    ) -> BoxFuture<'a, Result<Update, engine::Error>>;
    /// Assigns a register.
    fn set<'a>(
        &'a self,
        cancel: &'a CancellationToken,
        addr: [u8; ADDR_LEN],
        reg: u16,
        value: i32,
    ) -> BoxFuture<'a, Result<(), engine::Error>>;
    /// Clears a register.
    fn set_null<'a>(
        &'a self,
        cancel: &'a CancellationToken,
        addr: [u8; ADDR_LEN],
        reg: u16,
    ) -> BoxFuture<'a, Result<(), engine::Error>>;
}

impl Transactor for Engine {
    fn get<'a>(
        &'a self,
        cancel: &'a CancellationToken,
        addr: [u8; ADDR_LEN],
        reg: u16,
    ) -> BoxFuture<'a, Result<Update, engine::Error>> {
        Box::pin(Engine::get(self, cancel, addr, reg))
    }

    fn set<'a>(
        &'a self,
        cancel: &'a CancellationToken,
        addr: [u8; ADDR_LEN],
        reg: u16,
        value: i32,
    ) -> BoxFuture<'a, Result<(), engine::Error>> {
        Box::pin(Engine::set(self, cancel, addr, reg, value))
    }

    fn set_null<'a>(
        &'a self,
        cancel: &'a CancellationToken,
        addr: [u8; ADDR_LEN],
        reg: u16,
    ) -> BoxFuture<'a, Result<(), engine::Error>> {
        Box::pin(Engine::set_null(self, cancel, addr, reg))
    }
}

/// The Registry surface the bridge needs.
pub trait Registry: Send + Sync + 'static {
    /// Starts providing one register. The provider stops when `cancel` fires.
    fn provide(
        &self,
        cancel: CancellationToken,
        name: String,
        value: Value,
        metadata: Metadata,
        ttl: Duration,
    ) -> BoxFuture<'_, Result<Provided, BoxError>>;
}

/// Bridge settings.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Registry provider TTL; zero selects [`DEFAULT_TTL`].
    pub ttl: Duration,
    /// Minimum start-to-start interval of a node's full sweep; zero selects the default.
    pub sweep_interval: Duration,
    /// Wholly failed sweeps that make a node unavailable; zero selects the default.
    pub failure_threshold: u32,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            ttl: DEFAULT_TTL,
            sweep_interval: DEFAULT_SWEEP_INTERVAL,
            failure_threshold: DEFAULT_FAILURE_THRESHOLD,
        }
    }
}

/// Polling cadence and full-sweep failure statistics of one node.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PollStats {
    /// Unix time of the last GET start.
    pub last_started: i64,
    /// Gap between the last two GET starts, in microseconds.
    pub last_gap_micros: i64,
    /// Largest gap between two GET starts, in microseconds.
    pub max_gap_micros: i64,
    /// Completed full sweeps.
    pub sweeps: u64,
    /// Unix time of the last completed sweep.
    pub last_completed: i64,
    /// Duration of the last completed sweep, in microseconds.
    pub last_duration_micros: i64,
    /// Consecutive sweeps without any successful transaction.
    pub consecutive_failures: u32,
}

/// Publishes node registers to a Registry and applies consumer changes.
#[derive(Clone)]
pub struct Bridge {
    inner: Arc<Inner>,
}

struct Inner {
    tx: Arc<dyn Transactor>,
    registry: Arc<dyn Registry>,
    ttl: Duration,
    sweep_interval: Duration,
    failure_threshold: u32,
    channels: Mutex<HashMap<u8, Arc<ChannelPoller>>>,
}

// A single-value slot: a new value replaces one the consumer has not taken.
#[derive(Default)]
struct Latest {
    slot: Mutex<Option<Value>>,
    notify: Notify,
}

impl Latest {
    fn deliver(&self, value: Value) {
        *self.slot.lock().unwrap() = Some(value);
        self.notify.notify_one();
    }

    async fn take(&self) -> Value {
        loop {
            if let Some(value) = self.slot.lock().unwrap().take() {
                return value;
            }
            self.notify.notified().await;
        }
    }
}

#[derive(Default)]
struct Liveness {
    successes: u64,
    failures: u32,
    offline: bool,
    last_poll: Option<Instant>,
    stats: PollStats,
}

struct Schedule {
    next_register: usize,
    next_sweep: Option<Instant>,
    sweep_started: Instant,
    started_with: u64,
}

struct PolledNode {
    cancel: CancellationToken,
    node: Arc<Node>,
    values: Vec<Latest>,
    liveness: Mutex<Liveness>,
    schedule: Mutex<Schedule>,
}

impl PolledNode {
    fn new(cancel: CancellationToken, node: Arc<Node>) -> PolledNode {
        let values = node
            .descriptor
            .registers
            .iter()
            .map(|_| Latest::default())
            .collect();
        PolledNode {
            cancel,
            node,
            values,
            liveness: Mutex::new(Liveness::default()),
            schedule: Mutex::new(Schedule {
                next_register: 0,
                next_sweep: None,
                sweep_started: Instant::now(),
                started_with: 0,
            }),
        }
    }

    fn note_success(&self) {
        let mut liveness = self.liveness.lock().unwrap();
        liveness.successes += 1;
        liveness.failures = 0;
        liveness.offline = false;
    }

    fn success_count(&self) -> u64 {
        self.liveness.lock().unwrap().successes
    }

    // A sweep without any success counts as failed. At the threshold the node
    // becomes unavailable and every register publishes null once.
    fn note_failed_sweep(&self, started_with: u64, threshold: u32) {
        {
            let mut liveness = self.liveness.lock().unwrap();
            if liveness.successes != started_with {
                return;
            }
            liveness.failures += 1;
            if liveness.failures < threshold || liveness.offline {
                return;
            }
            liveness.offline = true;
        }
        for value in &self.values {
            value.deliver(Value::Null);
        }
    }

    async fn poll_next(&self, bridge: &Inner) {
        if self.cancel.is_cancelled() {
            return;
        }
        let started = Instant::now();
        let index = {
            let mut schedule = self.schedule.lock().unwrap();
            if schedule.next_register == 0 {
                schedule.sweep_started = started;
                schedule.started_with = self.success_count();
            }
            schedule.next_register
        };
        {
            let mut liveness = self.liveness.lock().unwrap();
            if let Some(last) = liveness.last_poll {
                liveness.stats.last_gap_micros = micros(started - last);
                liveness.stats.max_gap_micros = liveness
                    .stats
                    .max_gap_micros
                    .max(liveness.stats.last_gap_micros);
            }
            liveness.last_poll = Some(started);
            liveness.stats.last_started = unix_now();
        }

        let register = &self.node.descriptor.registers[index];
        if let Ok(update) = bridge
            .tx
            .get(&self.cancel, self.node.address, register.id)
            .await
        {
            self.note_success();
            let value = match register_value(register, update) {
                Ok(value) => value,
                Err(err) => {
                    warn!(device = %self.node.name, register = %register.name, raw = update.value, err = %err,
                        "failed to decode polled node value");
                    Value::Null
                }
            };
            self.values[index].deliver(value);
        }
        if self.cancel.is_cancelled() {
            return;
        }

        let completed = {
            let mut schedule = self.schedule.lock().unwrap();
            schedule.next_register += 1;
            if schedule.next_register == self.values.len() {
                schedule.next_register = 0;
                schedule.next_sweep = Some(schedule.sweep_started + bridge.sweep_interval);
                Some((schedule.started_with, schedule.sweep_started))
            } else {
                None
            }
        };
        if let Some((started_with, sweep_started)) = completed {
            self.note_failed_sweep(started_with, bridge.failure_threshold);
            let mut liveness = self.liveness.lock().unwrap();
            liveness.stats.sweeps += 1;
            liveness.stats.last_completed = unix_now();
            liveness.stats.last_duration_micros = micros(sweep_started.elapsed());
        }
    }

    fn poll_stats(&self) -> PollStats {
        let liveness = self.liveness.lock().unwrap();
        PollStats {
            consecutive_failures: liveness.failures,
            ..liveness.stats
        }
    }
}

fn micros(duration: Duration) -> i64 {
    i64::try_from(duration.as_micros()).unwrap_or(i64::MAX)
}

fn register_value(register: &Register, update: Update) -> Result<Value, BoxError> {
    if update.null {
        return Ok(Value::Null);
    }
    register.decode(update.value)
}

#[derive(Default)]
struct PollerState {
    nodes: Vec<Arc<PolledNode>>,
    cursor: usize,
}

enum Next {
    Poll(Arc<PolledNode>),
    Wait(Duration),
    Empty,
}

struct ChannelPoller {
    channel: u8,
    wake: Notify,
    state: Mutex<PollerState>,
}

impl ChannelPoller {
    fn new(channel: u8, nodes: Vec<Arc<PolledNode>>) -> ChannelPoller {
        ChannelPoller {
            channel,
            wake: Notify::new(),
            state: Mutex::new(PollerState { nodes, cursor: 0 }),
        }
    }

    fn add(self: &Arc<Self>, job: Arc<PolledNode>) {
        self.state.lock().unwrap().nodes.push(job.clone());
        self.watch(job);
        self.wake.notify_one();
    }

    fn watch(self: &Arc<Self>, job: Arc<PolledNode>) {
        let poller = self.clone();
        tokio::spawn(async move {
            job.cancel.cancelled().await;
            poller.wake.notify_one();
        });
    }

    // Gives each ready node one GET before visiting it again, including nodes
    // with fewer registers. Completed sweeps wait without delaying other nodes.
    fn next(&self, now: Instant) -> Next {
        let mut state = self.state.lock().unwrap();
        state.nodes.retain(|job| !job.cancel.is_cancelled());
        if state.nodes.is_empty() {
            return Next::Empty;
        }
        let count = state.nodes.len();
        let mut wait: Option<Duration> = None;
        for offset in 0..count {
            let index = (state.cursor + offset) % count;
            let job = &state.nodes[index];
            let next_sweep = job.schedule.lock().unwrap().next_sweep;
            match next_sweep {
                Some(at) if at > now => {
                    let remaining = at - now;
                    wait = Some(wait.map_or(remaining, |current| current.min(remaining)));
                }
                _ => {
                    let job = job.clone();
                    state.cursor = index + 1;
                    return Next::Poll(job);
                }
            }
        }
        Next::Wait(wait.unwrap_or_default())
    }

    async fn run(self: Arc<Self>, bridge: Arc<Inner>) {
        loop {
            match self.next(Instant::now()) {
                Next::Empty => {
                    if bridge.retire_if_empty(&self) {
                        return;
                    }
                }
                Next::Poll(job) => job.poll_next(&bridge).await,
                Next::Wait(wait) => {
                    tokio::select! {
                        _ = self.wake.notified() => {}
                        _ = tokio::time::sleep(wait) => {}
                    }
                }
            }
        }
    }
}

impl Inner {
    fn retire_if_empty(&self, poller: &Arc<ChannelPoller>) -> bool {
        let mut channels = self.channels.lock().unwrap();
        let state = poller.state.lock().unwrap();
        let retired = state.nodes.is_empty()
            && channels
                .get(&poller.channel)
                .is_some_and(|current| Arc::ptr_eq(current, poller));
        if retired {
            channels.remove(&poller.channel);
        }
        retired
    }

    async fn serve_register(self: Arc<Self>, job: Arc<PolledNode>, index: usize) {
        let register = &job.node.descriptor.registers[index];
        let name = if register.registry_name.is_empty() {
            format!("{}.{}", job.node.name, register.name)
        } else {
            register.registry_name.clone()
        };
        let provided = self
            .registry
            .provide(
                job.cancel.clone(),
                name.clone(),
                Value::Null,
                metadata(register, &job.node.name),
                self.ttl,
            )
            .await;
        let (updates, mut requests) = match provided {
            Ok(provided) => provided,
            Err(err) => {
                error!(err = %err, "registry provide failed");
                return;
            }
        };
        info!("providing register to registry");
        loop {
            tokio::select! {
                _ = job.cancel.cancelled() => return,
                value = job.values[index].take() => {
                    tokio::select! {
                        _ = job.cancel.cancelled() => return,
                        _ = updates.send(value) => {}
                    }
                }
                request = requests.recv() => match request {
                    Some(request) => self.apply_request(&job, register, request).await,
                    None => return,
                },
            }
        }
    }

    async fn apply_request(&self, job: &PolledNode, register: &Register, request: Value) {
        if register.read_only {
            warn!(value = %request, "ignoring change request for read-only register");
            return;
        }
        let address = job.node.address;
        let result = if request.is_null() {
            self.tx
                .set_null(&job.cancel, address, register.id)
                .await
                .map_err(BoxError::from)
        } else {
            match register.encode(&request) {
                Ok(wire) => self
                    .tx
                    .set(&job.cancel, address, register.id, wire)
                    .await
                    .map_err(BoxError::from),
                Err(err) => Err(err),
            }
        };
        match result {
            Ok(()) => job.note_success(),
            Err(err) => warn!(value = %request, err = %err, "SET failed"),
        }
    }
}

fn metadata(register: &Register, device: &str) -> Metadata {
    let mut metadata: Metadata = register
        .metadata
        .iter()
        .map(|(key, value)| (key.clone(), Value::String(value.clone())))
        .collect();
    metadata.insert("type".into(), register.typ.as_str().into());
    metadata.insert("device".into(), device.into());
    metadata.insert("register".into(), register.name.clone().into());
    metadata.insert("tag".into(), register.id.into());
    metadata.insert("readOnly".into(), register.read_only.into());
    metadata
}

impl Bridge {
    /// Creates a bridge.
    pub fn new(tx: Arc<dyn Transactor>, registry: Arc<dyn Registry>, options: Options) -> Bridge {
        let ttl = if options.ttl.is_zero() {
            DEFAULT_TTL
        } else {
            options.ttl
        };
        let sweep_interval = if options.sweep_interval.is_zero() {
            DEFAULT_SWEEP_INTERVAL
        } else {
            options.sweep_interval
        };
        let failure_threshold = if options.failure_threshold == 0 {
            DEFAULT_FAILURE_THRESHOLD
        } else {
            options.failure_threshold
        };
        Bridge {
            inner: Arc::new(Inner {
                tx,
                registry,
                ttl,
                sweep_interval,
                failure_threshold,
                channels: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// Adds a node to its channel scheduler and returns at once.
    ///
    /// Every Registry provider starts at null; the first sweep follows
    /// immediately. Cancel `cancel` to stop serving the node.
    pub fn serve_node(&self, cancel: CancellationToken, node: Arc<Node>) {
        if node.descriptor.registers.is_empty() {
            warn!(device = %node.name, "node has no registers to poll");
            return;
        }
        let job = Arc::new(PolledNode::new(cancel, node));
        for (index, register) in job.node.descriptor.registers.iter().enumerate() {
            let name = if register.registry_name.is_empty() {
                format!("{}.{}", job.node.name, register.name)
            } else {
                register.registry_name.clone()
            };
            let span =
                info_span!("register", device = %job.node.name, register = %name, id = register.id);
            tokio::spawn(
                self.inner
                    .clone()
                    .serve_register(job.clone(), index)
                    .instrument(span),
            );
        }
        let channel = job.node.channel;
        let mut channels = self.inner.channels.lock().unwrap();
        match channels.get(&channel) {
            Some(poller) => poller.add(job),
            None => {
                let poller = Arc::new(ChannelPoller::new(channel, vec![job.clone()]));
                channels.insert(channel, poller.clone());
                poller.watch(job);
                tokio::spawn(poller.run(self.inner.clone()));
            }
        }
    }

    /// Returns the polling statistics of a node; an unknown node yields zeros.
    pub fn snapshot_polling(&self, addr: [u8; ADDR_LEN]) -> PollStats {
        let channels = self.inner.channels.lock().unwrap();
        for poller in channels.values() {
            let state = poller.state.lock().unwrap();
            if let Some(job) = state.nodes.iter().find(|job| job.node.address == addr) {
                return job.poll_stats();
            }
        }
        PollStats::default()
    }
}
