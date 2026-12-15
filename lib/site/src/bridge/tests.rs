use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bleriot_shared::inventory::{Conversion, RegType};
use serde_json::json;
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio::time::{Instant, sleep, timeout};
use tokio_util::sync::CancellationToken;

use super::*;
use crate::engine::{self, BoxError, BoxFuture, Update};
use crate::node::{Descriptor, Identity, Node, Register};

const NODE: [u8; 4] = [0xCC, 0xA0, 0x00, 0x02];
const CHANNEL: u8 = 10;
const REG_A: u16 = 0x1234;
const REG_B: u16 = 0x5678;

fn ms(value: u64) -> Duration {
    Duration::from_millis(value)
}

struct GetCall {
    addr: [u8; 4],
    reg: u16,
    resp: oneshot::Sender<Result<Update, engine::Error>>,
}

impl GetCall {
    fn answer(self, value: i32) {
        let _ = self.resp.send(Ok(Update { value, null: false }));
    }

    fn reply(self, result: Result<Update, engine::Error>) {
        let _ = self.resp.send(result);
    }
}

#[derive(Default)]
struct SetLog {
    values: Vec<i32>,
    regs: Vec<u16>,
    nulls: u32,
}

struct FakeTx {
    gets: mpsc::UnboundedSender<GetCall>,
    sets: Mutex<SetLog>,
    set_done: mpsc::UnboundedSender<()>,
    set_err: Mutex<bool>,
}

struct TxHandle {
    tx: Arc<FakeTx>,
    gets: mpsc::UnboundedReceiver<GetCall>,
    set_done: mpsc::UnboundedReceiver<()>,
}

impl TxHandle {
    fn new() -> TxHandle {
        let (gets_tx, gets) = mpsc::unbounded_channel();
        let (done_tx, set_done) = mpsc::unbounded_channel();
        let tx = Arc::new(FakeTx {
            gets: gets_tx,
            sets: Mutex::default(),
            set_done: done_tx,
            set_err: Mutex::new(false),
        });
        TxHandle { tx, gets, set_done }
    }

    async fn next_get(&mut self) -> GetCall {
        timeout(Duration::from_secs(1), self.gets.recv())
            .await
            .expect("timed out waiting for GET")
            .unwrap()
    }

    async fn expect_no_get(&mut self, wait: Duration) {
        if let Ok(Some(call)) = timeout(wait, self.gets.recv()).await {
            panic!("unexpected GET: addr={:?} reg={:#x}", call.addr, call.reg);
        }
    }

    async fn wait_set(&mut self) {
        timeout(Duration::from_secs(1), self.set_done.recv())
            .await
            .expect("SET was not called");
    }
}

impl Transactor for FakeTx {
    fn get<'a>(
        &'a self,
        cancel: &'a CancellationToken,
        addr: [u8; 4],
        reg: u16,
    ) -> BoxFuture<'a, Result<Update, engine::Error>> {
        Box::pin(async move {
            let (resp, response) = oneshot::channel();
            if self.gets.send(GetCall { addr, reg, resp }).is_err() {
                return Err(engine::Error::Canceled);
            }
            tokio::select! {
                result = response => result.unwrap_or(Err(engine::Error::Canceled)),
                _ = cancel.cancelled() => Err(engine::Error::Canceled),
            }
        })
    }

    fn set<'a>(
        &'a self,
        _cancel: &'a CancellationToken,
        _addr: [u8; 4],
        reg: u16,
        value: i32,
    ) -> BoxFuture<'a, Result<(), engine::Error>> {
        let mut sets = self.sets.lock().unwrap();
        sets.values.push(value);
        sets.regs.push(reg);
        drop(sets);
        let failed = *self.set_err.lock().unwrap();
        let _ = self.set_done.send(());
        Box::pin(async move {
            if failed {
                Err(engine::Error::Timeout)
            } else {
                Ok(())
            }
        })
    }

    fn set_null<'a>(
        &'a self,
        _cancel: &'a CancellationToken,
        _addr: [u8; 4],
        _reg: u16,
    ) -> BoxFuture<'a, Result<(), engine::Error>> {
        self.sets.lock().unwrap().nulls += 1;
        let _ = self.set_done.send(());
        Box::pin(async move { Ok(()) })
    }
}

struct ProvidedRegister {
    initial: Value,
    metadata: Metadata,
    updates: tokio::sync::Mutex<mpsc::Receiver<Value>>,
    requests: mpsc::Sender<Value>,
}

impl ProvidedRegister {
    async fn receive(&self) -> Value {
        let mut updates = self.updates.lock().await;
        timeout(Duration::from_secs(1), updates.recv())
            .await
            .expect("timed out waiting for Registry update")
            .unwrap()
    }

    async fn expect_none(&self, wait: Duration) {
        let mut updates = self.updates.lock().await;
        if let Ok(Some(value)) = timeout(wait, updates.recv()).await {
            panic!("unexpected Registry update {value}");
        }
    }
}

#[derive(Default)]
struct FakeRegistry {
    provided: Mutex<HashMap<String, Arc<ProvidedRegister>>>,
    fail: Mutex<HashMap<String, String>>,
}

impl FakeRegistry {
    async fn wait_provided(&self, name: &str) -> Arc<ProvidedRegister> {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            if let Some(provided) = self.provided.lock().unwrap().get(name) {
                return provided.clone();
            }
            assert!(
                Instant::now() < deadline,
                "register {name:?} was not provided"
            );
            sleep(ms(1)).await;
        }
    }
}

impl Registry for FakeRegistry {
    fn provide(
        &self,
        _cancel: CancellationToken,
        name: String,
        value: Value,
        metadata: Metadata,
        _ttl: Duration,
    ) -> BoxFuture<'_, Result<Provided, BoxError>> {
        let result = (|| {
            if let Some(err) = self.fail.lock().unwrap().get(&name) {
                return Err(BoxError::from(err.clone()));
            }
            let (updates_tx, updates_rx) = mpsc::channel(32);
            let (requests_tx, requests_rx) = mpsc::channel(32);
            let provided = Arc::new(ProvidedRegister {
                initial: value,
                metadata,
                updates: tokio::sync::Mutex::new(updates_rx),
                requests: requests_tx,
            });
            self.provided.lock().unwrap().insert(name, provided);
            Ok((updates_tx, requests_rx))
        })();
        Box::pin(async move { result })
    }
}

fn float_register(id: u16, name: &str) -> Register {
    let mut register = Register::new(id, name, RegType::Float);
    register.conversion = Conversion::new(
        |raw| Ok(Value::from(f64::from(raw) / 100.0)),
        |value| match value.as_f64() {
            Some(converted) => Ok((converted * 100.0) as i32),
            None => Err(format!("expected float64, got {value}").into()),
        },
    );
    register.metadata.insert("unit".into(), "celsius".into());
    register
}

fn test_node(name: &str, address: [u8; 4], registers: Vec<Register>) -> Arc<Node> {
    let descriptor = Descriptor::new(BTreeMap::new(), registers).unwrap();
    Arc::new(Node::new(
        name,
        CHANNEL,
        descriptor,
        Identity {
            address,
            key: [0; 16],
        },
    ))
}

fn new_bridge(
    tx: Arc<dyn Transactor>,
    registry: Arc<dyn Registry>,
    interval: Duration,
    threshold: u32,
) -> Bridge {
    Bridge::new(
        tx,
        registry,
        Options {
            ttl: Duration::from_secs(1),
            sweep_interval: interval,
            failure_threshold: threshold,
        },
    )
}

fn addr(first: u8) -> [u8; 4] {
    [first, 0, 0, 0]
}

#[tokio::test(start_paused = true)]
async fn provides_nil_before_first_get_completes() {
    let mut tx = TxHandle::new();
    let registry = Arc::new(FakeRegistry::default());
    let bridge = new_bridge(
        tx.tx.clone(),
        registry.clone(),
        Duration::from_secs(3600),
        3,
    );
    let cancel = CancellationToken::new();
    bridge.serve_node(
        cancel.clone(),
        test_node("test", NODE, vec![float_register(REG_A, "temperature")]),
    );
    let call = tx.next_get().await;
    let provided = registry.wait_provided("test.temperature").await;
    assert_eq!(provided.initial, Value::Null);
    let metadata = &provided.metadata;
    assert_eq!(metadata.get("unit"), Some(&json!("celsius")));
    assert_eq!(metadata.get("type"), Some(&json!("float")));
    assert_eq!(metadata.get("device"), Some(&json!("test")));
    assert_eq!(metadata.get("register"), Some(&json!("temperature")));
    assert_eq!(metadata.get("tag"), Some(&json!(REG_A)));
    assert_eq!(metadata.get("readOnly"), Some(&json!(false)));
    call.answer(1234);
    assert_eq!(provided.receive().await, json!(12.34));
    cancel.cancel();
}

#[tokio::test(start_paused = true)]
async fn uses_remapped_registry_name_for_updates_and_requests() {
    let mut tx = TxHandle::new();
    let registry = Arc::new(FakeRegistry::default());
    let bridge = new_bridge(
        tx.tx.clone(),
        registry.clone(),
        Duration::from_secs(3600),
        3,
    );
    let cancel = CancellationToken::new();
    let mut register = float_register(REG_A, "channel.1");
    register.registry_name = "zones.kitchen.valves.radiator".into();
    bridge.serve_node(cancel.clone(), test_node("ssr5a", NODE, vec![register]));

    let provided = registry
        .wait_provided("zones.kitchen.valves.radiator")
        .await;
    assert_eq!(provided.metadata.get("device"), Some(&json!("ssr5a")));
    assert_eq!(provided.metadata.get("register"), Some(&json!("channel.1")));
    assert_eq!(provided.metadata.get("tag"), Some(&json!(REG_A)));
    assert!(
        !registry
            .provided
            .lock()
            .unwrap()
            .contains_key("ssr5a.channel.1"),
        "default name was also provided"
    );
    tx.next_get().await.answer(100);
    assert_eq!(provided.receive().await, json!(1.0));
    provided.requests.send(json!(12.5)).await.unwrap();
    tx.wait_set().await;
    let sets = tx.tx.sets.lock().unwrap();
    assert_eq!(
        (sets.regs.clone(), sets.values.clone()),
        (vec![REG_A], vec![1250])
    );
    drop(sets);
    cancel.cancel();
}

#[tokio::test(start_paused = true)]
async fn provide_failure_does_not_stop_other_registers_or_polling() {
    let mut tx = TxHandle::new();
    let registry = Arc::new(FakeRegistry::default());
    registry
        .fail
        .lock()
        .unwrap()
        .insert("test.a".into(), "registry unavailable".into());
    let bridge = new_bridge(
        tx.tx.clone(),
        registry.clone(),
        Duration::from_secs(3600),
        3,
    );
    let cancel = CancellationToken::new();
    bridge.serve_node(
        cancel.clone(),
        test_node(
            "test",
            NODE,
            vec![float_register(REG_A, "a"), float_register(REG_B, "b")],
        ),
    );
    let provided_b = registry.wait_provided("test.b").await;
    let first = tx.next_get().await;
    assert_eq!(
        first.reg, REG_A,
        "first GET must poll the register whose provider failed"
    );
    first.answer(100);
    let second = tx.next_get().await;
    assert_eq!(second.reg, REG_B);
    second.answer(250);
    assert_eq!(provided_b.receive().await, json!(2.5));
    cancel.cancel();
}

struct ClosedRequestRegistry;

impl Registry for ClosedRequestRegistry {
    fn provide(
        &self,
        _cancel: CancellationToken,
        _name: String,
        _value: Value,
        _metadata: Metadata,
        _ttl: Duration,
    ) -> BoxFuture<'_, Result<Provided, BoxError>> {
        let (updates, _) = mpsc::channel(1);
        let (_, requests) = mpsc::channel(1);
        Box::pin(async move { Ok((updates, requests)) })
    }
}

#[tokio::test(start_paused = true)]
async fn serve_register_exits_when_request_stream_closes() {
    let bridge = new_bridge(
        TxHandle::new().tx,
        Arc::new(ClosedRequestRegistry),
        Duration::from_secs(3600),
        3,
    );
    let job = Arc::new(PolledNode::new(
        CancellationToken::new(),
        test_node("test", NODE, vec![float_register(REG_A, "a")]),
    ));
    let served = tokio::spawn(bridge.inner.clone().serve_register(job, 0));
    timeout(Duration::from_secs(1), served)
        .await
        .expect("serve_register did not exit")
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn first_sweep_does_not_leave_pending_wake() {
    let mut tx = TxHandle::new();
    let bridge = new_bridge(
        tx.tx.clone(),
        Arc::new(FakeRegistry::default()),
        Duration::from_secs(3600),
        3,
    );
    let cancel = CancellationToken::new();
    bridge.serve_node(
        cancel.clone(),
        test_node("test", NODE, vec![float_register(REG_A, "temperature")]),
    );
    tx.next_get().await.answer(1234);
    tx.expect_no_get(ms(40)).await;
    cancel.cancel();
}

#[tokio::test(start_paused = true)]
async fn channel_reads_are_serialized_and_interleaved() {
    let mut tx = TxHandle::new();
    let bridge = new_bridge(tx.tx.clone(), Arc::new(FakeRegistry::default()), ms(20), 3);
    let cancel = CancellationToken::new();
    let registers = || vec![float_register(REG_A, "a"), float_register(REG_B, "b")];
    bridge.serve_node(cancel.clone(), test_node("first", addr(1), registers()));
    let first = tx.next_get().await;
    bridge.serve_node(cancel.clone(), test_node("second", addr(2), registers()));
    tx.expect_no_get(ms(40)).await;
    first.answer(1);
    let expected = [
        (addr(2), REG_A),
        (addr(1), REG_B),
        (addr(2), REG_B),
        (addr(1), REG_A),
    ];
    for (index, (want_addr, want_reg)) in expected.into_iter().enumerate() {
        let call = tx.next_get().await;
        assert_eq!(
            (call.addr, call.reg),
            (want_addr, want_reg),
            "GET {}",
            index + 2
        );
        call.answer(index as i32 + 2);
    }
    cancel.cancel();
}

#[tokio::test(start_paused = true)]
async fn polling_bounds_quiet_node_gaps_regardless_of_register_counts() {
    let mut tx = TxHandle::new();
    let bridge = new_bridge(
        tx.tx.clone(),
        Arc::new(FakeRegistry::default()),
        Duration::from_nanos(1),
        3,
    );
    let cancel = CancellationToken::new();
    let counts = [1usize, 4, 18];
    let jobs: Vec<Arc<PolledNode>> = counts
        .iter()
        .enumerate()
        .map(|(index, &count)| {
            let registers = (1..=count)
                .map(|tag| float_register(tag as u16, &format!("r{tag}")))
                .collect();
            Arc::new(PolledNode::new(
                cancel.clone(),
                test_node(&format!("node{index}"), addr(index as u8 + 1), registers),
            ))
        })
        .collect();
    let poller = Arc::new(ChannelPoller::new(CHANNEL, jobs.clone()));
    bridge
        .inner
        .channels
        .lock()
        .unwrap()
        .insert(CHANNEL, poller.clone());
    poller.watch(jobs[0].clone());
    tokio::spawn(poller.run(bridge.inner.clone()));
    for visit in 0..108 {
        let call = tx.next_get().await;
        let index = visit % counts.len();
        assert_eq!(
            call.addr,
            addr(index as u8 + 1),
            "GET {visit}: quiet node skipped"
        );
        let want_tag = ((visit / counts.len()) % counts[index] + 1) as u16;
        assert_eq!(call.reg, want_tag, "GET {visit}");
        // Each transaction takes time; the paused clock does not advance by itself.
        tokio::time::advance(Duration::from_micros(10)).await;
        call.answer(1234);
    }
    // The next call ensures the preceding sweep's statistics are complete.
    let _pending = tx.next_get().await;
    for (index, &count) in counts.iter().enumerate() {
        let stats = bridge.snapshot_polling(addr(index as u8 + 1));
        assert_eq!(stats.sweeps, (36 / count) as u64, "node {index}: {stats:?}");
        assert!(
            stats.last_started != 0 && stats.last_completed != 0,
            "node {index}: {stats:?}"
        );
        assert!(
            stats.max_gap_micros >= stats.last_gap_micros && stats.consecutive_failures == 0,
            "node {index}: {stats:?}"
        );
    }
    assert_eq!(bridge.snapshot_polling([99, 0, 0, 0]), PollStats::default());
    cancel.cancel();
}

#[tokio::test(start_paused = true)]
async fn completed_sweep_wait_does_not_block_another_ready_node() {
    let node = test_node("n", NODE, vec![float_register(REG_A, "a")]);
    let ready = Arc::new(PolledNode::new(CancellationToken::new(), node.clone()));
    let waiting = Arc::new(PolledNode::new(CancellationToken::new(), node));
    waiting.schedule.lock().unwrap().next_sweep = Some(Instant::now() + Duration::from_secs(3600));
    let poller = ChannelPoller::new(CHANNEL, vec![waiting, ready.clone()]);
    match poller.next(Instant::now()) {
        Next::Poll(job) => assert!(Arc::ptr_eq(&job, &ready), "selected the waiting node"),
        _ => panic!("ready node was not selected"),
    }
    ready.schedule.lock().unwrap().next_sweep = Some(Instant::now() + Duration::from_secs(60));
    match poller.next(Instant::now()) {
        Next::Wait(wait) => assert!(
            wait > Duration::ZERO && wait <= Duration::from_secs(60),
            "wait {wait:?}"
        ),
        _ => panic!("pending sweep was selected"),
    }
}

struct BusyChannel {
    gate: Semaphore,
    gets: Mutex<HashMap<[u8; 4], Vec<Instant>>>,
    sets: Mutex<u64>,
}

impl BusyChannel {
    async fn transact(
        &self,
        cancel: &CancellationToken,
        addr: [u8; 4],
        get: bool,
    ) -> Result<(), engine::Error> {
        let _permit = tokio::select! {
            permit = self.gate.acquire() => permit.unwrap(),
            _ = cancel.cancelled() => return Err(engine::Error::Canceled),
        };
        tokio::select! {
            _ = sleep(ms(20)) => {}
            _ = cancel.cancelled() => return Err(engine::Error::Canceled),
        }
        if get {
            self.gets
                .lock()
                .unwrap()
                .entry(addr)
                .or_default()
                .push(Instant::now());
        } else {
            *self.sets.lock().unwrap() += 1;
        }
        Ok(())
    }
}

impl Transactor for BusyChannel {
    fn get<'a>(
        &'a self,
        cancel: &'a CancellationToken,
        addr: [u8; 4],
        _reg: u16,
    ) -> BoxFuture<'a, Result<Update, engine::Error>> {
        Box::pin(async move {
            self.transact(cancel, addr, true).await.map(|_| Update {
                value: 1,
                null: false,
            })
        })
    }

    fn set<'a>(
        &'a self,
        cancel: &'a CancellationToken,
        addr: [u8; 4],
        _reg: u16,
        _value: i32,
    ) -> BoxFuture<'a, Result<(), engine::Error>> {
        Box::pin(self.transact(cancel, addr, false))
    }

    fn set_null<'a>(
        &'a self,
        cancel: &'a CancellationToken,
        addr: [u8; 4],
        _reg: u16,
    ) -> BoxFuture<'a, Result<(), engine::Error>> {
        Box::pin(self.transact(cancel, addr, false))
    }
}

#[tokio::test(start_paused = true)]
async fn quiet_node_cadence_under_continuous_set_traffic() {
    let cancel = CancellationToken::new();
    let channel = Arc::new(BusyChannel {
        gate: Semaphore::new(1),
        gets: Mutex::default(),
        sets: Mutex::new(0),
    });
    let bridge = new_bridge(
        channel.clone(),
        Arc::new(FakeRegistry::default()),
        Duration::from_secs(1),
        3,
    );
    for (index, count) in [1usize, 4, 18].into_iter().enumerate() {
        let registers = (1..=count)
            .map(|tag| float_register(tag as u16, &format!("r{tag}")))
            .collect();
        bridge.serve_node(
            cancel.clone(),
            test_node(&format!("node{index}"), addr(index as u8 + 1), registers),
        );
    }
    for _ in 0..4 {
        let channel = channel.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move {
            while !cancel.is_cancelled() {
                let _ = channel.set(&cancel, NODE, REG_A, 0).await;
            }
        });
    }
    sleep(Duration::from_secs(20)).await;
    cancel.cancel();
    sleep(ms(100)).await;
    assert!(
        *channel.sets.lock().unwrap() >= 100,
        "insufficient competing SET traffic"
    );
    let gets = channel.gets.lock().unwrap();
    assert_eq!(gets.len(), 3);
    for (addr, visits) in gets.iter() {
        assert!(
            visits.len() >= 15,
            "node {addr:?} polled only {} times",
            visits.len()
        );
        for pair in visits.windows(2) {
            let gap = pair[1] - pair[0];
            assert!(
                gap <= ms(1500),
                "node {addr:?} communication gap {gap:?} exceeds 1.5 s under SET load"
            );
        }
    }
}

#[tokio::test(start_paused = true)]
async fn cancel_first_node_does_not_stop_shared_channel() {
    let mut tx = TxHandle::new();
    let registry = Arc::new(FakeRegistry::default());
    let bridge = new_bridge(
        tx.tx.clone(),
        registry.clone(),
        Duration::from_secs(3600),
        3,
    );
    let first_cancel = CancellationToken::new();
    let second_cancel = CancellationToken::new();
    bridge.serve_node(
        first_cancel.clone(),
        test_node("first", addr(1), vec![float_register(REG_A, "a")]),
    );
    let _first = tx.next_get().await;
    bridge.serve_node(
        second_cancel.clone(),
        test_node("second", addr(2), vec![float_register(REG_A, "a")]),
    );
    first_cancel.cancel();
    let second = tx.next_get().await;
    assert_eq!(second.addr, addr(2));
    second.answer(2);
    let provided = registry.wait_provided("second.a").await;
    assert_eq!(provided.receive().await, json!(0.02));
    second_cancel.cancel();
}

#[tokio::test(start_paused = true)]
async fn cancel_all_and_add_replacement_keeps_one_poller() {
    let mut tx = TxHandle::new();
    let bridge = new_bridge(
        tx.tx.clone(),
        Arc::new(FakeRegistry::default()),
        Duration::from_secs(3600),
        3,
    );
    let first_cancel = CancellationToken::new();
    let second_cancel = CancellationToken::new();
    bridge.serve_node(
        first_cancel.clone(),
        test_node("first", addr(1), vec![float_register(REG_A, "a")]),
    );
    let _first = tx.next_get().await;
    bridge.serve_node(
        second_cancel.clone(),
        test_node("second", addr(2), vec![float_register(REG_A, "a")]),
    );
    first_cancel.cancel();
    second_cancel.cancel();

    let replacement_cancel = CancellationToken::new();
    bridge.serve_node(
        replacement_cancel.clone(),
        test_node("replacement", addr(3), vec![float_register(REG_A, "a")]),
    );
    let mut replacement = tx.next_get().await;
    if replacement.addr == addr(2) {
        // The canceled second job may still enter its GET; it returns at once.
        replacement = tx.next_get().await;
    }
    assert_eq!(replacement.addr, addr(3));
    replacement.answer(3);

    let channels = bridge.inner.channels.lock().unwrap();
    assert_eq!(channels.len(), 1, "channel poller count");
    let state = channels[&CHANNEL].state.lock().unwrap();
    let active = state
        .nodes
        .iter()
        .filter(|job| !job.cancel.is_cancelled())
        .count();
    assert_eq!(active, 1, "active jobs must be the replacement only");
    drop(state);
    drop(channels);
    replacement_cancel.cancel();
}

#[tokio::test(start_paused = true)]
async fn set_waits_for_normal_get_confirmation() {
    let mut tx = TxHandle::new();
    let registry = Arc::new(FakeRegistry::default());
    let bridge = new_bridge(tx.tx.clone(), registry.clone(), ms(20), 3);
    let cancel = CancellationToken::new();
    bridge.serve_node(
        cancel.clone(),
        test_node("test", NODE, vec![float_register(REG_A, "temperature")]),
    );
    let provided = registry.wait_provided("test.temperature").await;
    tx.next_get().await.answer(1000);
    assert_eq!(provided.receive().await, json!(10.0));
    provided.requests.send(json!(18.0)).await.unwrap();
    tx.wait_set().await;
    provided.expect_none(ms(10)).await;
    assert_eq!(tx.tx.sets.lock().unwrap().values, vec![1800]);
    tx.next_get().await.answer(1750);
    assert_eq!(provided.receive().await, json!(17.5));
    cancel.cancel();
}

#[tokio::test(start_paused = true)]
async fn set_null_waits_for_normal_get_confirmation() {
    let mut tx = TxHandle::new();
    let registry = Arc::new(FakeRegistry::default());
    let bridge = new_bridge(tx.tx.clone(), registry.clone(), ms(20), 3);
    let cancel = CancellationToken::new();
    bridge.serve_node(
        cancel.clone(),
        test_node("test", NODE, vec![float_register(REG_A, "temperature")]),
    );
    let provided = registry.wait_provided("test.temperature").await;
    tx.next_get().await.answer(1000);
    provided.receive().await;
    provided.requests.send(Value::Null).await.unwrap();
    tx.wait_set().await;
    provided.expect_none(ms(10)).await;
    {
        let sets = tx.tx.sets.lock().unwrap();
        assert_eq!((sets.nulls, sets.values.len()), (1, 0));
    }
    tx.next_get().await.reply(Ok(Update {
        value: 0,
        null: true,
    }));
    assert_eq!(provided.receive().await, Value::Null);
    cancel.cancel();
}

#[tokio::test(start_paused = true)]
async fn set_liveness_depends_on_acknowledgement() {
    for (name, failed, want_failures, want_offline, want_successes) in [
        ("acknowledged", false, 0, false, 1),
        ("failed", true, 2, true, 0),
    ] {
        let tx = TxHandle::new();
        *tx.tx.set_err.lock().unwrap() = failed;
        let bridge = new_bridge(
            tx.tx.clone(),
            Arc::new(FakeRegistry::default()),
            Duration::from_secs(3600),
            3,
        );
        let node = test_node("test", NODE, vec![float_register(REG_A, "a")]);
        let job = PolledNode::new(CancellationToken::new(), node.clone());
        {
            let mut liveness = job.liveness.lock().unwrap();
            liveness.failures = 2;
            liveness.offline = true;
        }
        bridge
            .inner
            .apply_request(&job, &node.descriptor.registers[0], json!(12.5))
            .await;
        let liveness = job.liveness.lock().unwrap();
        assert_eq!(
            (liveness.failures, liveness.offline, liveness.successes),
            (want_failures, want_offline, want_successes),
            "{name}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn deliver_latest_coalesces_while_consumer_blocked() {
    let latest = Latest::default();
    latest.deliver(json!(1));
    latest.deliver(json!(2));
    latest.deliver(json!(3));
    assert_eq!(latest.take().await, json!(3));
    assert!(
        timeout(ms(10), latest.take()).await.is_err(),
        "an obsolete value remained queued"
    );
}

#[tokio::test(start_paused = true)]
async fn failed_sweeps_nil_node_once_and_polling_recovers() {
    let mut tx = TxHandle::new();
    let registry = Arc::new(FakeRegistry::default());
    let bridge = new_bridge(tx.tx.clone(), registry.clone(), ms(5), 2);
    let cancel = CancellationToken::new();
    bridge.serve_node(
        cancel.clone(),
        test_node(
            "test",
            NODE,
            vec![float_register(REG_A, "a"), float_register(REG_B, "b")],
        ),
    );
    let a = registry.wait_provided("test.a").await;
    let b = registry.wait_provided("test.b").await;
    for value in [100, 200] {
        tx.next_get().await.answer(value);
    }
    assert_eq!(
        (a.receive().await, b.receive().await),
        (json!(1.0), json!(2.0))
    );
    for _ in 0..4 {
        tx.next_get().await.reply(Err(engine::Error::Timeout));
    }
    assert_eq!(
        (a.receive().await, b.receive().await),
        (Value::Null, Value::Null),
        "offline sweep did not publish null for every register"
    );
    for _ in 0..2 {
        tx.next_get().await.reply(Err(engine::Error::Timeout));
    }
    a.expect_none(ms(10)).await;
    for value in [300, 400] {
        tx.next_get().await.answer(value);
    }
    assert_eq!(
        (a.receive().await, b.receive().await),
        (json!(3.0), json!(4.0))
    );
    cancel.cancel();
}

#[tokio::test(start_paused = true)]
async fn any_successful_get_keeps_whole_node_available() {
    let mut tx = TxHandle::new();
    let registry = Arc::new(FakeRegistry::default());
    let bridge = new_bridge(tx.tx.clone(), registry.clone(), ms(5), 2);
    let cancel = CancellationToken::new();
    bridge.serve_node(
        cancel.clone(),
        test_node(
            "test",
            NODE,
            vec![float_register(REG_A, "a"), float_register(REG_B, "b")],
        ),
    );
    let a = registry.wait_provided("test.a").await;
    let b = registry.wait_provided("test.b").await;
    for value in [100, 200] {
        tx.next_get().await.answer(value);
    }
    a.receive().await;
    b.receive().await;
    for sweep in 0..3 {
        tx.next_get().await.answer(300 + sweep);
        tx.next_get().await.reply(Err(engine::Error::Timeout));
        a.receive().await;
    }
    b.expect_none(ms(10)).await;
    cancel.cancel();
}

#[tokio::test(start_paused = true)]
async fn null_decode_error_and_read_only_requests() {
    let mut tx = TxHandle::new();
    let registry = Arc::new(FakeRegistry::default());
    let mut read_only = float_register(REG_A, "sensor");
    read_only.read_only = true;
    read_only.conversion = Conversion::decode_only(|_| Err("invalid sample".into()));
    let bridge = new_bridge(
        tx.tx.clone(),
        registry.clone(),
        Duration::from_secs(3600),
        3,
    );
    let cancel = CancellationToken::new();
    bridge.serve_node(cancel.clone(), test_node("test", NODE, vec![read_only]));
    let provided = registry.wait_provided("test.sensor").await;
    assert_eq!(provided.metadata.get("readOnly"), Some(&json!(true)));
    tx.next_get().await.answer(42);
    assert_eq!(
        provided.receive().await,
        Value::Null,
        "decode error did not publish null"
    );
    provided.requests.send(json!(10.0)).await.unwrap();
    provided.requests.send(Value::Null).await.unwrap();
    if timeout(ms(20), tx.set_done.recv()).await.is_ok() {
        panic!("read-only request issued a SET");
    }
    cancel.cancel();
}
