//! Host side of the BleRiot request/response protocol.
//!
//! Each RF channel is a half-duplex transaction group: one GET or SET, with its
//! retries, reply waits, and any required response drain, owns the channel at a
//! time. Different channels transact concurrently.

pub mod metrics;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use bleriot_shared::protocol::{self, Codec, Flags, Packet, PacketType};
use tokio::sync::Semaphore;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::node::{ADDR_LEN, Node};
use crate::unix_now;
use metrics::{NodeMetrics, NodeStats, TransactionOperation, TransactionOutcome, inc};

/// Fixed on-wire packet size.
pub const PACKET_LEN: usize = protocol::PACKET_LEN;

/// One received or transmitted packet.
pub type Wire = [u8; PACKET_LEN];

/// Default per-attempt reply timeout.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_millis(50);
/// Default number of retransmissions after the initial send.
pub const DEFAULT_RETRIES: u32 = 3;

// After a final timeout the hub keeps the channel briefly, so a reply delayed in
// the host receive path cannot satisfy the next transaction for the same source
// and register.
const TIMEOUT_QUARANTINE: Duration = Duration::from_millis(10);
/// Reply headroom added to a radio's reply guard.
pub const MIN_REPLY_HEADROOM: Duration = Duration::from_millis(10);

/// A boxed error from a radio or dongle.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// A boxed, sendable future.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The transmit and receive surface the engine needs from one channel radio.
pub trait Radio: Send + Sync {
    /// Transmits `payload` to `dst`. `guard` is the reply guard encoded in the
    /// request. A radio whose live device needs a longer guard must refuse to send.
    fn send<'a>(
        &'a self,
        dst: [u8; ADDR_LEN],
        payload: &'a [u8],
        guard: Duration,
    ) -> BoxFuture<'a, Result<(), BoxError>>;

    /// Waits for the next complete received packet. `None` means the receive
    /// stream has ended. Dropping the future must not lose a packet.
    fn recv(&self) -> BoxFuture<'_, Option<Wire>>;

    /// Returns the reply guard of the live device.
    fn reply_guard(&self) -> Duration;

    /// Returns the largest reply guard that any device of this channel may need.
    fn max_reply_guard(&self) -> Duration {
        self.reply_guard()
    }
}

/// A register value returned by [`Engine::get`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Update {
    /// Raw value; zero when `null` is set.
    pub value: i32,
    /// The register has no value.
    pub null: bool,
}

/// Transaction failure.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Every attempt expired without a matching response.
    #[error("transaction timed out")]
    Timeout,
    /// No node is registered for the address.
    #[error("unknown node address")]
    UnknownNode,
    /// The node's channel has no radio.
    #[error("no radio for node channel")]
    NoRadio,
    /// A radio's reply guard plus headroom exceeds the reply timeout.
    #[error("radio reply guard too large for timeout: {0}")]
    GuardTooLarge(String),
    /// A send failed; it is not retried.
    #[error("send failed: {0}")]
    Send(BoxError),
}

/// Engine settings.
#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// Hub source address; every radio must receive on it.
    pub hub_addr: [u8; ADDR_LEN],
    /// Per-attempt reply timeout. Zero selects [`DEFAULT_TIMEOUT`].
    pub timeout: Duration,
    /// Retransmissions after the initial send. Zero means one attempt.
    pub retries: u32,
}

struct NodeState {
    node: Arc<Node>,
    codec: Codec,
}

// The state of a channel persists when its physical radio is replaced, so old
// and new radios cannot create independent transaction lanes.
struct ChannelState {
    gate: Semaphore,
    radio: RwLock<Arc<dyn Radio>>,
}

impl ChannelState {
    fn radio(&self) -> Arc<dyn Radio> {
        self.radio.read().unwrap().clone()
    }
}

#[derive(Default)]
struct State {
    channels: HashMap<u8, Arc<ChannelState>>,
    nodes: HashMap<[u8; ADDR_LEN], Arc<NodeState>>,
    metrics: HashMap<[u8; ADDR_LEN], Arc<NodeMetrics>>,
}

struct Inner {
    hub_addr: [u8; ADDR_LEN],
    timeout: Duration,
    retries: u32,
    state: Mutex<State>,
}

/// Coordinates transactions across channel radios and nodes. Clones share state.
#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

impl Engine {
    /// Creates an engine.
    pub fn new(options: Options) -> Engine {
        let timeout = if options.timeout.is_zero() {
            DEFAULT_TIMEOUT
        } else {
            options.timeout
        };
        Engine {
            inner: Arc::new(Inner {
                hub_addr: options.hub_addr,
                timeout,
                retries: options.retries,
                state: Mutex::new(State::default()),
            }),
        }
    }

    /// Returns the per-attempt reply timeout.
    pub fn timeout(&self) -> Duration {
        self.inner.timeout
    }

    /// Registers or replaces the one half-duplex radio of `channel`.
    ///
    /// It fails when the radio's largest reply guard plus reply headroom exceeds
    /// the reply timeout.
    pub fn add_radio(&self, channel: u8, radio: Arc<dyn Radio>) -> Result<(), Error> {
        let guard = radio.max_reply_guard();
        if guard + MIN_REPLY_HEADROOM > self.inner.timeout {
            return Err(Error::GuardTooLarge(format!(
                "guard {guard:?} + headroom {MIN_REPLY_HEADROOM:?} exceeds timeout {:?} on channel {channel}",
                self.inner.timeout
            )));
        }
        let mut state = self.inner.state.lock().unwrap();
        match state.channels.get(&channel) {
            Some(existing) => *existing.radio.write().unwrap() = radio,
            None => {
                state.channels.insert(
                    channel,
                    Arc::new(ChannelState {
                        gate: Semaphore::new(1),
                        radio: RwLock::new(radio),
                    }),
                );
            }
        }
        Ok(())
    }

    /// Registers a node and builds its XTEA codec from the provisioned key.
    pub fn add_node(&self, node: Arc<Node>) {
        let codec = Codec::new(node.key);
        let mut state = self.inner.state.lock().unwrap();
        state
            .metrics
            .insert(node.address, Arc::new(NodeMetrics::default()));
        state
            .nodes
            .insert(node.address, Arc::new(NodeState { node, codec }));
    }

    /// Reads a register's current value.
    ///
    /// Dropping the returned future cancels the transaction. Before the first
    /// send it stops at once; after a send it still drains its channel before
    /// the next transaction can use it.
    pub async fn get(&self, addr: [u8; ADDR_LEN], reg: u16) -> Result<Update, Error> {
        self.run(Request::get(addr, reg)).await
    }

    /// Requests a register assignment and returns after the node acknowledges
    /// receipt. The resulting state may settle asynchronously. Cancellation is
    /// as for [`get`](Self::get).
    pub async fn set(&self, addr: [u8; ADDR_LEN], reg: u16, value: i32) -> Result<(), Error> {
        self.run(Request::set(addr, reg, false, value))
            .await
            .map(|_| ())
    }

    /// Requests a register clear and returns after the node acknowledges
    /// receipt. Cancellation is as for [`get`](Self::get).
    pub async fn set_null(&self, addr: [u8; ADDR_LEN], reg: u16) -> Result<(), Error> {
        self.run(Request::set(addr, reg, true, 0)).await.map(|_| ())
    }

    /// Returns a snapshot of a node's diagnostics; an unknown address yields zeros.
    pub fn snapshot_node(&self, addr: [u8; ADDR_LEN]) -> NodeStats {
        let metrics = self.inner.state.lock().unwrap().metrics.get(&addr).cloned();
        metrics
            .map(|metrics| metrics.snapshot())
            .unwrap_or_default()
    }

    // A transaction runs in its own task, so that it can drain its channel
    // after its caller is gone. Dropping this future fires the task's token.
    async fn run(&self, request: Request) -> Result<Update, Error> {
        let token = CancellationToken::new();
        let drop_guard = token.clone().drop_guard();
        let inner = self.inner.clone();
        let task = tokio::spawn(async move { inner.transact(&token, request).await });
        let result = match task.await {
            Ok(result) => result,
            Err(err) => std::panic::resume_unwind(err.into_panic()),
        };
        drop_guard.disarm();
        result.expect("only a dropped caller cancels a transaction")
    }
}

/// One GET or SET transaction.
#[derive(Clone, Copy, Debug)]
struct Request {
    addr: [u8; ADDR_LEN],
    kind: PacketType,
    null: bool,
    reg: u16,
    value: i32,
}

impl Request {
    fn get(addr: [u8; ADDR_LEN], reg: u16) -> Request {
        Request {
            addr,
            kind: PacketType::Get,
            null: false,
            reg,
            value: 0,
        }
    }

    fn set(addr: [u8; ADDR_LEN], reg: u16, null: bool, value: i32) -> Request {
        Request {
            addr,
            kind: PacketType::Set,
            null,
            reg,
            value,
        }
    }

    fn operation(&self) -> TransactionOperation {
        match self.kind {
            PacketType::Set => TransactionOperation::Set,
            _ => TransactionOperation::Get,
        }
    }

    /// The response type that completes the transaction.
    fn response_kind(&self) -> PacketType {
        match self.kind {
            PacketType::Set => PacketType::Ack,
            _ => PacketType::Value,
        }
    }
}

/// How the wait for one reply ended.
enum Wait {
    Reply(Update),
    Timeout,
    Canceled,
}

impl Inner {
    // Returns `None` when `cancel` fires.
    async fn transact(
        &self,
        cancel: &CancellationToken,
        request: Request,
    ) -> Option<Result<Update, Error>> {
        let Request {
            addr,
            kind,
            null,
            reg,
            value,
        } = request;
        let operation = request.operation();
        let started = Instant::now();
        let (node, channel, metrics) = {
            let state = self.state.lock().unwrap();
            let Some(node) = state.nodes.get(&addr).cloned() else {
                return Some(Err(Error::UnknownNode));
            };
            let channel = state.channels.get(&node.node.channel).cloned();
            let metrics = state.metrics.get(&addr).cloned().unwrap_or_default();
            (node, channel, metrics)
        };
        let Some(channel) = channel else {
            metrics.record_outcome(operation, TransactionOutcome::NoRadio);
            return Some(Err(Error::NoRadio));
        };

        let canceled = || {
            metrics.record_outcome(operation, TransactionOutcome::Canceled);
            None
        };
        if cancel.is_cancelled() {
            return canceled();
        }
        let _permit = tokio::select! {
            permit = channel.gate.acquire() => permit.expect("channel gate is never closed"),
            _ = cancel.cancelled() => return canceled(),
        };
        if cancel.is_cancelled() {
            return canceled();
        }

        let radio = channel.radio();
        let want = request.response_kind();
        let transaction = metrics.transaction(operation);
        let mut sent = false;
        let mut drain_guard = Duration::ZERO;
        for attempt in 0..=self.retries {
            if cancel.is_cancelled() {
                if sent {
                    self.drain(radio.as_ref(), drain_guard).await;
                }
                return canceled();
            }
            inc(if attempt == 0 {
                &transaction.attempt_initial
            } else {
                &transaction.attempt_retry
            });
            let guard = radio.reply_guard();
            let attempt_flags = Flags {
                null,
                guard_millis: guard_millis(guard),
            };
            let wire = node.codec.encode(&Packet {
                src: self.hub_addr,
                kind,
                flags: attempt_flags,
                reg,
                value,
            });
            let result = if guard + MIN_REPLY_HEADROOM > self.timeout {
                Err(Error::GuardTooLarge(format!(
                    "guard {guard:?} exceeds timeout {:?}",
                    self.timeout
                )))
            } else {
                let encoded = Duration::from_millis(u64::from(attempt_flags.guard_millis));
                radio.send(addr, &wire, encoded).await.map_err(Error::Send)
            };
            if let Err(err) = result {
                inc(&transaction.attempt_send_error);
                metrics.record_outcome(operation, TransactionOutcome::SendError);
                inc(&metrics.packet.tx_error);
                if sent {
                    self.drain(radio.as_ref(), drain_guard).await;
                }
                return Some(Err(err));
            }
            sent = true;
            drain_guard = drain_guard.max(guard);
            inc(&metrics.packet.tx_success);

            match self
                .wait_for_reply(cancel, radio.as_ref(), addr, reg, want)
                .await
            {
                Wait::Canceled => {
                    self.drain(radio.as_ref(), drain_guard).await;
                    return canceled();
                }
                Wait::Reply(update) => {
                    let outcome = if attempt == 0 {
                        TransactionOutcome::SuccessFirst
                    } else {
                        TransactionOutcome::SuccessRetry
                    };
                    metrics.record_outcome(operation, outcome);
                    metrics.record_success_latency(operation, started.elapsed());
                    if attempt > 0 {
                        // More than one request may have produced a valid reply.
                        self.drain(radio.as_ref(), drain_guard).await;
                    }
                    return Some(Ok(update));
                }
                Wait::Timeout => inc(&transaction.attempt_timeout),
            }
        }

        self.drain(radio.as_ref(), drain_guard).await;
        if cancel.is_cancelled() {
            return canceled();
        }
        metrics.record_outcome(operation, TransactionOutcome::Timeout);
        Some(Err(Error::Timeout))
    }

    async fn wait_for_reply(
        &self,
        cancel: &CancellationToken,
        radio: &dyn Radio,
        addr: [u8; ADDR_LEN],
        reg: u16,
        want: PacketType,
    ) -> Wait {
        let deadline = tokio::time::sleep(self.timeout);
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                _ = cancel.cancelled() => return Wait::Canceled,
                _ = &mut deadline => return Wait::Timeout,
                packet = radio.recv() => {
                    let Some(packet) = packet else {
                        return Wait::Timeout;
                    };
                    if let Some(update) = self.inspect_packet(&packet, Some((addr, reg, want))) {
                        return Wait::Reply(update);
                    }
                }
            }
        }
    }

    // Consumes packets for a bounded interval while the channel is still owned.
    // The radio guard plus reply headroom covers a response that starts at the
    // latest valid turnaround; the quarantine covers host receive latency.
    // Cancellation cannot shorten it: the lane carries no transaction token.
    async fn drain(&self, radio: &dyn Radio, guard: Duration) {
        let interval = TIMEOUT_QUARANTINE.max(guard + MIN_REPLY_HEADROOM);
        let deadline = tokio::time::sleep(interval);
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                _ = &mut deadline => return,
                packet = radio.recv() => match packet {
                    Some(packet) => {
                        self.inspect_packet(&packet, None);
                    }
                    None => return,
                },
            }
        }
    }

    // Authenticates and accounts for a response. It returns the update only for
    // the expected source, register, and type while the channel owner waits;
    // every other valid response is an orphan.
    fn inspect_packet(
        &self,
        packet: &Wire,
        expected: Option<([u8; ADDR_LEN], u16, PacketType)>,
    ) -> Option<Update> {
        let mut source = [0u8; ADDR_LEN];
        source.copy_from_slice(&packet[..ADDR_LEN]);
        let (node, metrics) = {
            let state = self.state.lock().unwrap();
            match (
                state.nodes.get(&source).cloned(),
                state.metrics.get(&source).cloned(),
            ) {
                (Some(node), Some(metrics)) => (node, metrics),
                _ => return None,
            }
        };
        let now = unix_now();
        inc(&metrics.packet.rx_total);
        metrics.packet.last_received.store(now, Ordering::Relaxed);
        let Ok(decoded) = node.codec.decode(packet) else {
            inc(&metrics.packet.rx_invalid_decode);
            return None;
        };
        if !matches!(decoded.kind, PacketType::Value | PacketType::Ack) {
            inc(&metrics.packet.rx_invalid_type);
            return None;
        }
        if node.node.by_id(decoded.reg).is_none() {
            inc(&metrics.packet.rx_unknown_register);
        }
        inc(&metrics.packet.rx_valid);
        metrics.packet.last_valid.store(now, Ordering::Relaxed);

        let matched = expected.is_some_and(|(addr, reg, kind)| {
            source == addr && decoded.reg == reg && decoded.kind == kind
        });
        let null = decoded.flags.null;
        if decoded.kind == PacketType::Value {
            if null {
                inc(&metrics.packet.rx_null_value);
            }
            inc(if matched {
                &metrics.packet.rx_matched_value
            } else {
                &metrics.packet.rx_orphan_value
            });
        } else {
            inc(if matched {
                &metrics.packet.rx_matched_ack
            } else {
                &metrics.packet.rx_orphan_ack
            });
        }
        matched.then_some(Update {
            value: decoded.value,
            null,
        })
    }
}

/// Returns a reply guard in whole milliseconds, clamped to the encodable range.
pub fn guard_millis(duration: Duration) -> u8 {
    u8::try_from(duration.as_millis())
        .unwrap_or(u8::MAX)
        .min(protocol::MAX_GUARD_MILLIS)
}
