use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bleriot_shared::inventory::RegType;
use bleriot_shared::protocol::{Codec, Flags, Packet, PacketType};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;

use super::metrics::{LATENCY_BUCKET_COUNT, NodeStats, TransactionOperation, TransactionOutcome};
use super::*;
use crate::node::{Descriptor, Identity, Node, Register};

const TEST_KEY: [u8; 16] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
const TEST_KEY2: [u8; 16] = [16, 15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1];
const HUB: [u8; 4] = [0xCC, 0xA0, 0x00, 0x01];
const NODE: [u8; 4] = [0xCC, 0xA0, 0x00, 0x02];
const NODE2: [u8; 4] = [0xCC, 0xA0, 0x00, 0x03];
const CHANNEL: u8 = 10;
const CHANNEL2: u8 = 20;
const REG_TEMP: u16 = 0x1234;
const REG_OTHER: u16 = 0x4321;

fn ms(value: u64) -> Duration {
    Duration::from_millis(value)
}

fn test_descriptor() -> Descriptor {
    Descriptor::new(
        BTreeMap::new(),
        vec![
            Register::new(REG_TEMP, "temperature", RegType::Int),
            Register::new(REG_OTHER, "other", RegType::Int),
        ],
    )
    .unwrap()
}

pub(crate) struct FakeRadio {
    sent: mpsc::UnboundedSender<Wire>,
    rx: tokio::sync::Mutex<mpsc::UnboundedReceiver<Wire>>,
    calls: mpsc::UnboundedSender<()>,
    guard: Mutex<Duration>,
    drop: Mutex<u32>,
    send_err: Mutex<Option<String>>,
}

impl FakeRadio {
    fn set_guard(&self, guard: Duration) {
        *self.guard.lock().unwrap() = guard;
    }
}

impl Radio for FakeRadio {
    fn send<'a>(
        &'a self,
        _dst: [u8; 4],
        payload: &'a [u8],
        _guard: Duration,
    ) -> BoxFuture<'a, Result<(), BoxError>> {
        let result = (|| {
            if let Some(message) = self.send_err.lock().unwrap().clone() {
                return Err(BoxError::from(message));
            }
            let mut drop = self.drop.lock().unwrap();
            if *drop > 0 {
                *drop -= 1;
            } else {
                let _ = self.sent.send(payload.try_into().unwrap());
            }
            Ok(())
        })();
        Box::pin(async move { result })
    }

    fn recv(&self) -> BoxFuture<'_, Option<Wire>> {
        let _ = self.calls.send(());
        Box::pin(async move { self.rx.lock().await.recv().await })
    }

    fn reply_guard(&self) -> Duration {
        *self.guard.lock().unwrap()
    }
}

pub(crate) struct RadioHandle {
    radio: Arc<FakeRadio>,
    sent: mpsc::UnboundedReceiver<Wire>,
    inject: Option<mpsc::UnboundedSender<Wire>>,
    calls: mpsc::UnboundedReceiver<()>,
}

impl RadioHandle {
    fn new() -> RadioHandle {
        let (sent_tx, sent) = mpsc::unbounded_channel();
        let (inject, rx) = mpsc::unbounded_channel();
        let (calls_tx, calls) = mpsc::unbounded_channel();
        let radio = Arc::new(FakeRadio {
            sent: sent_tx,
            rx: tokio::sync::Mutex::new(rx),
            calls: calls_tx,
            guard: Mutex::new(Duration::ZERO),
            drop: Mutex::new(0),
            send_err: Mutex::new(None),
        });
        RadioHandle {
            radio,
            sent,
            inject: Some(inject),
            calls,
        }
    }

    fn inject(
        &self,
        codec: &Codec,
        src: [u8; 4],
        kind: PacketType,
        flags: Flags,
        reg: u16,
        value: i32,
    ) {
        let wire = codec.encode(&Packet {
            src,
            kind,
            flags,
            reg,
            value,
        });
        self.inject_raw(wire);
    }

    fn inject_raw(&self, wire: Wire) {
        self.inject.as_ref().unwrap().send(wire).unwrap();
    }

    async fn next_sent(&mut self, codec: &Codec) -> Packet {
        let wire = self.sent.recv().await.expect("radio closed");
        codec.decode(&wire).unwrap()
    }

    async fn next_call(&mut self) {
        self.calls.recv().await.unwrap();
    }

    fn sent_pending(&self) -> usize {
        self.sent.len()
    }
}

fn add_node(engine: &Engine, name: &str, channel: u8, address: [u8; 4], key: [u8; 16]) -> Codec {
    engine.add_node(Arc::new(Node::new(
        name,
        channel,
        test_descriptor(),
        Identity { address, key },
    )));
    Codec::new(key)
}

fn new_test_engine(timeout: Duration, retries: u32) -> (Engine, RadioHandle, Codec) {
    let engine = Engine::new(Options {
        hub_addr: HUB,
        timeout,
        retries,
    });
    let handle = RadioHandle::new();
    engine.add_radio(CHANNEL, handle.radio.clone()).unwrap();
    let codec = add_node(&engine, "node", CHANNEL, NODE, TEST_KEY);
    (engine, handle, codec)
}

fn spawn_get(
    engine: &Engine,
    cancel: CancellationToken,
    addr: [u8; 4],
    reg: u16,
) -> JoinHandle<Result<Update, Error>> {
    let engine = engine.clone();
    tokio::spawn(async move { engine.get(&cancel, addr, reg).await })
}

fn spawn_set(engine: &Engine, value: i32) -> JoinHandle<Result<(), Error>> {
    let engine = engine.clone();
    tokio::spawn(async move {
        engine
            .set(&CancellationToken::new(), NODE, REG_TEMP, value)
            .await
    })
}

async fn get(engine: &Engine, addr: [u8; 4], reg: u16) -> Result<Update, Error> {
    engine.get(&CancellationToken::new(), addr, reg).await
}

// Lets every other task run until it blocks.
async fn settle() {
    sleep(Duration::from_micros(1)).await;
}

#[tokio::test(start_paused = true)]
async fn get_carries_guard_and_returns_value() {
    let (engine, mut handle, codec) = new_test_engine(ms(50), 1);
    handle.radio.set_guard(ms(20));
    let task = spawn_get(&engine, CancellationToken::new(), NODE, REG_TEMP);
    let request = handle.next_sent(&codec).await;
    assert_eq!(
        (request.kind, request.reg, request.flags.guard_millis),
        (PacketType::Get, REG_TEMP, 20)
    );
    assert_eq!(request.src, HUB);
    handle.inject(
        &codec,
        NODE,
        PacketType::Value,
        request.flags,
        request.reg,
        4242,
    );
    assert_eq!(
        task.await.unwrap().unwrap(),
        Update {
            value: 4242,
            null: false
        }
    );
}

struct ChangingGuardRadio {
    inner: RadioHandle,
    codec: Codec,
    current: Mutex<Duration>,
    guards: Mutex<Vec<u8>>,
}

impl Radio for ChangingGuardRadio {
    fn send<'a>(
        &'a self,
        _dst: [u8; 4],
        payload: &'a [u8],
        guard: Duration,
    ) -> BoxFuture<'a, Result<(), BoxError>> {
        let result = (|| {
            let packet = self.codec.decode(payload)?;
            let encoded = packet.flags.guard_millis;
            let mut current = self.current.lock().unwrap();
            if Duration::from_millis(u64::from(encoded)) != guard || guard < *current {
                return Err(BoxError::from("stale reply guard"));
            }
            let mut guards = self.guards.lock().unwrap();
            guards.push(encoded);
            if guards.len() == 1 {
                *current = ms(20);
            } else {
                self.inner.inject(
                    &self.codec,
                    NODE,
                    PacketType::Value,
                    packet.flags,
                    packet.reg,
                    42,
                );
            }
            Ok(())
        })();
        Box::pin(async move { result })
    }

    fn recv(&self) -> BoxFuture<'_, Option<Wire>> {
        self.inner.radio.recv()
    }

    fn reply_guard(&self) -> Duration {
        *self.current.lock().unwrap()
    }

    fn max_reply_guard(&self) -> Duration {
        ms(20)
    }
}

fn changing_guard_radio(codec: Codec) -> Arc<ChangingGuardRadio> {
    Arc::new(ChangingGuardRadio {
        inner: RadioHandle::new(),
        codec,
        current: Mutex::new(ms(1)),
        guards: Mutex::new(Vec::new()),
    })
}

#[tokio::test(start_paused = true)]
async fn registration_checks_replacement_guard() {
    let engine = Engine::new(Options {
        timeout: ms(15),
        ..Options::default()
    });
    let radio = changing_guard_radio(Codec::new(TEST_KEY));
    assert!(matches!(
        engine.add_radio(CHANNEL, radio),
        Err(Error::GuardTooLarge(_))
    ));
}

#[tokio::test(start_paused = true)]
async fn retry_reencodes_guard_for_replacement_dongle() {
    let engine = Engine::new(Options {
        hub_addr: HUB,
        timeout: ms(40),
        retries: 1,
    });
    let codec = add_node(&engine, "node", CHANNEL, NODE, TEST_KEY);
    let radio = changing_guard_radio(codec);
    engine.add_radio(CHANNEL, radio.clone()).unwrap();
    let update = get(&engine, NODE, REG_TEMP).await.unwrap();
    assert_eq!(update.value, 42);
    assert_eq!(*radio.guards.lock().unwrap(), vec![1, 20]);
}

#[tokio::test(start_paused = true)]
async fn set_and_set_null_carry_guard() {
    let (engine, mut handle, codec) = new_test_engine(ms(50), 1);
    handle.radio.set_guard(ms(7));
    let set = spawn_set(&engine, 250);
    let request = handle.next_sent(&codec).await;
    assert_eq!(
        (request.kind, request.flags.guard_millis),
        (PacketType::Set, 7)
    );
    assert_eq!((request.flags.null, request.value), (false, 250));
    handle.inject(&codec, NODE, PacketType::Ack, request.flags, request.reg, 0);
    set.await.unwrap().unwrap();

    let engine2 = engine.clone();
    let clear = tokio::spawn(async move {
        engine2
            .set_null(&CancellationToken::new(), NODE, REG_TEMP)
            .await
    });
    let request = handle.next_sent(&codec).await;
    assert_eq!(
        (request.kind, request.flags.guard_millis),
        (PacketType::Set, 7)
    );
    assert!(request.flags.null, "null SET flags = {:?}", request.flags);
    handle.inject(&codec, NODE, PacketType::Ack, request.flags, request.reg, 0);
    clear.await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn get_retries_then_succeeds() {
    let (engine, mut handle, codec) = new_test_engine(ms(20), 1);
    *handle.radio.drop.lock().unwrap() = 1;
    let task = spawn_get(&engine, CancellationToken::new(), NODE, REG_TEMP);
    let request = handle.next_sent(&codec).await;
    assert_eq!(request.kind, PacketType::Get);
    handle.inject(
        &codec,
        NODE,
        PacketType::Value,
        request.flags,
        request.reg,
        7,
    );
    assert_eq!(task.await.unwrap().unwrap().value, 7);
}

#[tokio::test(start_paused = true)]
async fn retry_duplicate_cannot_complete_next_transaction() {
    let cases = [
        ("fixed guard", 20, 0, 0, 0),
        ("shorter replacement guard", 100, 80, 1, 50),
    ];
    for (name, timeout, initial_guard, next_guard, duplicate_delay) in cases {
        let (engine, mut handle, codec) = new_test_engine(ms(timeout), 1);
        handle.radio.set_guard(ms(initial_guard));
        let first = spawn_get(&engine, CancellationToken::new(), NODE, REG_TEMP);
        let request = handle.next_sent(&codec).await;
        handle.radio.set_guard(ms(next_guard));
        handle.next_sent(&codec).await;
        handle.inject(
            &codec,
            NODE,
            PacketType::Value,
            request.flags,
            request.reg,
            11,
        );

        let second = spawn_get(&engine, CancellationToken::new(), NODE, REG_TEMP);
        sleep(ms(duplicate_delay)).await;
        handle.inject(
            &codec,
            NODE,
            PacketType::Value,
            request.flags,
            request.reg,
            11,
        );

        assert_eq!(first.await.unwrap().unwrap().value, 11, "{name}: first");
        let request = handle.next_sent(&codec).await;
        handle.inject(
            &codec,
            NODE,
            PacketType::Value,
            request.flags,
            request.reg,
            22,
        );
        assert_eq!(
            second.await.unwrap().unwrap().value,
            22,
            "{name}: retry duplicate escaped drain"
        );
        assert_eq!(
            engine.snapshot_node(NODE).packet.rx_orphan_value,
            1,
            "{name}: drained duplicate"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn retry_duplicate_ack_cannot_complete_next_set() {
    let (engine, mut handle, codec) = new_test_engine(ms(20), 1);
    let first = spawn_set(&engine, 11);
    let request = handle.next_sent(&codec).await;
    handle.next_sent(&codec).await;
    handle.inject(&codec, NODE, PacketType::Ack, request.flags, request.reg, 0);

    let second = spawn_set(&engine, 22);
    handle.inject(&codec, NODE, PacketType::Ack, request.flags, request.reg, 0);
    first.await.unwrap().unwrap();

    let request = handle.next_sent(&codec).await;
    assert_eq!(request.value, 22);
    handle.inject(&codec, NODE, PacketType::Ack, request.flags, request.reg, 0);
    second.await.unwrap().unwrap();
    let packet = engine.snapshot_node(NODE).packet;
    assert_eq!(
        (packet.rx_matched_ack, packet.rx_orphan_ack),
        (2, 1),
        "{packet:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn get_ignores_wrong_source_register_and_type() {
    let (engine, mut handle, codec) = new_test_engine(ms(80), 1);
    let codec2 = add_node(&engine, "other", CHANNEL, NODE2, TEST_KEY2);
    let task = spawn_get(&engine, CancellationToken::new(), NODE, REG_TEMP);
    let request = handle.next_sent(&codec).await;
    handle.inject(
        &codec2,
        NODE2,
        PacketType::Value,
        request.flags,
        REG_TEMP,
        1,
    );
    handle.inject(&codec, NODE, PacketType::Value, request.flags, REG_OTHER, 2);
    handle.inject(&codec, NODE, PacketType::Ack, request.flags, REG_TEMP, 0);
    handle.inject(&codec, NODE, PacketType::Value, request.flags, REG_TEMP, 4);
    assert_eq!(
        task.await.unwrap().unwrap().value,
        4,
        "wrong response completed the transaction"
    );
    let packet = engine.snapshot_node(NODE).packet;
    assert_eq!(
        (
            packet.rx_orphan_value,
            packet.rx_orphan_ack,
            packet.rx_matched_value
        ),
        (1, 1, 1)
    );
    assert_eq!(engine.snapshot_node(NODE2).packet.rx_orphan_value, 1);
}

#[tokio::test(start_paused = true)]
async fn same_channel_transactions_queue() {
    let (engine, mut handle, codec) = new_test_engine(ms(200), 1);
    let first = spawn_get(&engine, CancellationToken::new(), NODE, REG_TEMP);
    let first_request = handle.next_sent(&codec).await;
    let second = spawn_get(&engine, CancellationToken::new(), NODE, REG_TEMP);
    tokio::select! {
        _ = handle.sent.recv() => panic!("second same-channel transaction transmitted before the first completed"),
        _ = sleep(ms(20)) => {}
    }
    handle.inject(
        &codec,
        NODE,
        PacketType::Value,
        first_request.flags,
        first_request.reg,
        1,
    );
    let second_request = handle.next_sent(&codec).await;
    handle.inject(
        &codec,
        NODE,
        PacketType::Value,
        second_request.flags,
        second_request.reg,
        2,
    );
    assert_eq!(first.await.unwrap().unwrap().value, 1);
    assert_eq!(second.await.unwrap().unwrap().value, 2);
}

#[tokio::test(start_paused = true)]
async fn distinct_channels_proceed_concurrently() {
    let engine = Engine::new(Options {
        hub_addr: HUB,
        timeout: ms(200),
        retries: 1,
    });
    let mut radio1 = RadioHandle::new();
    let mut radio2 = RadioHandle::new();
    engine.add_radio(CHANNEL, radio1.radio.clone()).unwrap();
    engine.add_radio(CHANNEL2, radio2.radio.clone()).unwrap();
    let codec1 = add_node(&engine, "one", CHANNEL, NODE, TEST_KEY);
    let codec2 = add_node(&engine, "two", CHANNEL2, NODE2, TEST_KEY2);
    let first = spawn_get(&engine, CancellationToken::new(), NODE, REG_TEMP);
    let second = spawn_get(&engine, CancellationToken::new(), NODE2, REG_TEMP);
    let request1 = radio1.next_sent(&codec1).await;
    let request2 = radio2.next_sent(&codec2).await;
    radio1.inject(
        &codec1,
        NODE,
        PacketType::Value,
        request1.flags,
        request1.reg,
        1,
    );
    radio2.inject(
        &codec2,
        NODE2,
        PacketType::Value,
        request2.flags,
        request2.reg,
        2,
    );
    assert_eq!(first.await.unwrap().unwrap().value, 1);
    assert_eq!(second.await.unwrap().unwrap().value, 2);
}

#[tokio::test(start_paused = true)]
async fn radio_replacement_preserves_channel_gate() {
    let (engine, mut old, codec) = new_test_engine(ms(20), 1);
    let first = spawn_get(&engine, CancellationToken::new(), NODE, REG_TEMP);
    old.next_sent(&codec).await;
    old.next_call().await;

    let second = spawn_get(&engine, CancellationToken::new(), NODE, REG_OTHER);
    settle().await;

    let mut replacement = RadioHandle::new();
    engine
        .add_radio(CHANNEL, replacement.radio.clone())
        .unwrap();
    let retry = old.next_sent(&codec).await;
    old.inject(&codec, NODE, PacketType::Value, retry.flags, retry.reg, 11);
    assert_eq!(
        first.await.unwrap().unwrap().value,
        11,
        "first Get on the old radio"
    );

    let request = replacement.next_sent(&codec).await;
    assert_eq!(request.reg, REG_OTHER);
    replacement.inject(
        &codec,
        NODE,
        PacketType::Value,
        request.flags,
        request.reg,
        22,
    );
    assert_eq!(
        second.await.unwrap().unwrap().value,
        22,
        "queued Get on the replacement radio"
    );
    assert_eq!(
        replacement.sent_pending(),
        0,
        "replacement radio has extra sends"
    );
}

#[tokio::test(start_paused = true)]
async fn cancellation_while_queued() {
    let (engine, mut handle, codec) = new_test_engine(ms(200), 1);
    let first = spawn_get(&engine, CancellationToken::new(), NODE, REG_TEMP);
    let request = handle.next_sent(&codec).await;

    let cancel = CancellationToken::new();
    let queued = spawn_get(&engine, cancel.clone(), NODE, REG_OTHER);
    sleep(ms(10)).await;
    cancel.cancel();
    assert!(matches!(queued.await.unwrap(), Err(Error::Canceled)));
    assert_eq!(
        handle.sent_pending(),
        0,
        "canceled queued transaction transmitted"
    );

    handle.inject(
        &codec,
        NODE,
        PacketType::Value,
        request.flags,
        request.reg,
        1,
    );
    first.await.unwrap().unwrap();
    let get = *engine
        .snapshot_node(NODE)
        .transaction(TransactionOperation::Get);
    assert_eq!(get.outcome(TransactionOutcome::Canceled), 1, "{get:?}");
    assert_eq!(get.outcome(TransactionOutcome::SuccessFirst), 1, "{get:?}");
}

#[tokio::test(start_paused = true)]
async fn dropped_queued_transaction_never_transmits() {
    let (engine, mut handle, codec) = new_test_engine(ms(200), 1);
    let first = spawn_get(&engine, CancellationToken::new(), NODE, REG_TEMP);
    let request = handle.next_sent(&codec).await;
    let queued = spawn_get(&engine, CancellationToken::new(), NODE, REG_OTHER);
    settle().await;
    queued.abort();
    settle().await;
    handle.inject(
        &codec,
        NODE,
        PacketType::Value,
        request.flags,
        request.reg,
        1,
    );
    first.await.unwrap().unwrap();
    sleep(ms(500)).await;
    assert_eq!(
        handle.sent_pending(),
        0,
        "dropped queued transaction transmitted"
    );
}

#[tokio::test(start_paused = true)]
async fn cancellation_prevents_retry() {
    let (engine, mut handle, codec) = new_test_engine(ms(10), 1);
    let cancel = CancellationToken::new();
    let task = spawn_get(&engine, cancel.clone(), NODE, REG_TEMP);
    handle.next_sent(&codec).await;
    sleep(ms(9)).await;
    cancel.cancel();
    assert!(matches!(task.await.unwrap(), Err(Error::Canceled)));
    sleep(ms(100)).await;
    assert_eq!(
        handle.sent_pending(),
        0,
        "retry transmitted after cancellation"
    );
}

#[tokio::test(start_paused = true)]
async fn cancellation_after_send_drains_before_release() {
    let (engine, mut handle, codec) = new_test_engine(ms(40), 0);
    let cancel = CancellationToken::new();
    let first = spawn_get(&engine, cancel.clone(), NODE, REG_TEMP);
    let request = handle.next_sent(&codec).await;
    handle.next_call().await;
    cancel.cancel();
    handle.next_call().await;

    let second = spawn_get(&engine, CancellationToken::new(), NODE, REG_TEMP);
    handle.inject(
        &codec,
        NODE,
        PacketType::Value,
        request.flags,
        request.reg,
        11,
    );
    assert!(matches!(first.await.unwrap(), Err(Error::Canceled)));

    let request = handle.next_sent(&codec).await;
    handle.inject(
        &codec,
        NODE,
        PacketType::Value,
        request.flags,
        request.reg,
        22,
    );
    assert_eq!(
        second.await.unwrap().unwrap().value,
        22,
        "canceled transaction reply escaped drain"
    );
}

#[tokio::test(start_paused = true)]
async fn cancellation_during_retry_success_drain_does_not_release_gate() {
    let (engine, mut handle, codec) = new_test_engine(ms(20), 1);
    handle.radio.set_guard(ms(8));
    let cancel = CancellationToken::new();
    let first = spawn_get(&engine, cancel.clone(), NODE, REG_TEMP);
    let request = handle.next_sent(&codec).await;
    handle.next_call().await;
    handle.next_sent(&codec).await;
    handle.next_call().await;
    handle.inject(
        &codec,
        NODE,
        PacketType::Value,
        request.flags,
        request.reg,
        11,
    );
    handle.next_call().await;
    cancel.cancel();

    let second = spawn_get(&engine, CancellationToken::new(), NODE, REG_TEMP);
    handle.inject(
        &codec,
        NODE,
        PacketType::Value,
        request.flags,
        request.reg,
        11,
    );
    tokio::select! {
        _ = handle.sent.recv() => panic!("next transaction sent while the retry-success drain owned the channel"),
        _ = sleep(ms(5)) => {}
    }
    assert_eq!(
        first.await.unwrap().unwrap().value,
        11,
        "cancellation aborted the successful drain"
    );
    let request = handle.next_sent(&codec).await;
    handle.inject(
        &codec,
        NODE,
        PacketType::Value,
        request.flags,
        request.reg,
        22,
    );
    assert_eq!(
        second.await.unwrap().unwrap().value,
        22,
        "duplicate escaped the canceled drain"
    );
}

#[tokio::test(start_paused = true)]
async fn final_timeout_quarantines_late_reply() {
    let (engine, mut handle, codec) = new_test_engine(ms(20), 1);
    let first = spawn_get(&engine, CancellationToken::new(), NODE, REG_TEMP);
    handle.next_sent(&codec).await;
    let second_attempt = handle.next_sent(&codec).await;
    let late = codec.encode(&Packet {
        src: NODE,
        kind: PacketType::Value,
        flags: second_attempt.flags,
        reg: second_attempt.reg,
        value: 11,
    });
    let inject = handle.inject.clone().unwrap();
    tokio::spawn(async move {
        sleep(ms(22)).await;
        inject.send(late).unwrap();
    });
    assert!(matches!(first.await.unwrap(), Err(Error::Timeout)));

    let second = spawn_get(&engine, CancellationToken::new(), NODE, REG_TEMP);
    let request = handle.next_sent(&codec).await;
    handle.inject(
        &codec,
        NODE,
        PacketType::Value,
        request.flags,
        request.reg,
        22,
    );
    assert_eq!(
        second.await.unwrap().unwrap().value,
        22,
        "late reply escaped quarantine"
    );
}

#[tokio::test(start_paused = true)]
async fn add_radio_rejects_large_guard() {
    let engine = Engine::new(Options {
        hub_addr: HUB,
        timeout: ms(20),
        retries: 1,
    });
    let handle = RadioHandle::new();
    handle.radio.set_guard(ms(20));
    assert!(matches!(
        engine.add_radio(CHANNEL, handle.radio.clone()),
        Err(Error::GuardTooLarge(_))
    ));
}

#[tokio::test(start_paused = true)]
async fn zero_retries_means_one_attempt() {
    let (engine, handle, _) = new_test_engine(ms(10), 0);
    assert!(matches!(
        get(&engine, NODE, REG_TEMP).await,
        Err(Error::Timeout)
    ));
    assert_eq!(handle.sent_pending(), 1);
}

#[tokio::test(start_paused = true)]
async fn closed_receive_stream_while_waiting_ends_transaction() {
    let (engine, mut handle, codec) = new_test_engine(ms(20), 1);
    let task = spawn_get(&engine, CancellationToken::new(), NODE, REG_TEMP);
    handle.next_sent(&codec).await;
    handle.next_call().await;
    handle.inject = None;
    handle.next_sent(&codec).await;
    let result = tokio::time::timeout(ms(100), task)
        .await
        .expect("closed receive stream left the transaction spinning");
    assert!(matches!(result.unwrap(), Err(Error::Timeout)));
    let get = *engine
        .snapshot_node(NODE)
        .transaction(TransactionOperation::Get);
    assert_eq!(
        (get.attempt_initial, get.attempt_retry, get.attempt_timeout),
        (1, 1, 2),
        "{get:?}"
    );
    assert_eq!(get.outcome(TransactionOutcome::Timeout), 1);
}

#[tokio::test(start_paused = true)]
async fn snapshot_counts_get_value() {
    let (engine, mut handle, codec) = new_test_engine(ms(50), 1);
    let task = spawn_get(&engine, CancellationToken::new(), NODE, REG_TEMP);
    let request = handle.next_sent(&codec).await;
    handle.inject(
        &codec,
        NODE,
        PacketType::Value,
        request.flags,
        request.reg,
        1,
    );
    task.await.unwrap().unwrap();
    let stats = engine.snapshot_node(NODE);
    let get = stats.transaction(TransactionOperation::Get);
    assert_eq!(
        (
            get.outcome(TransactionOutcome::SuccessFirst),
            get.attempt_initial,
            get.attempt_retry
        ),
        (1, 1, 0)
    );
    assert_eq!(
        (
            get.latency_count,
            stats.latency.count,
            stats.latency.buckets[LATENCY_BUCKET_COUNT - 1]
        ),
        (1, 1, 1)
    );
    assert_eq!(
        (
            stats.packet.rx_matched_value,
            stats.packet.rx_matched_ack,
            stats.packet.tx_success
        ),
        (1, 0, 1)
    );
}

#[tokio::test(start_paused = true)]
async fn snapshot_counts_set_ack() {
    let (engine, mut handle, codec) = new_test_engine(ms(50), 1);
    let task = spawn_set(&engine, 5);
    let request = handle.next_sent(&codec).await;
    handle.inject(&codec, NODE, PacketType::Ack, request.flags, request.reg, 0);
    task.await.unwrap().unwrap();
    let stats = engine.snapshot_node(NODE);
    assert_eq!(
        stats
            .transaction(TransactionOperation::Set)
            .outcome(TransactionOutcome::SuccessFirst),
        1
    );
    assert_eq!(
        (stats.packet.rx_matched_ack, stats.packet.rx_matched_value),
        (1, 0)
    );
}

#[tokio::test(start_paused = true)]
async fn snapshot_counts_retry_and_timeout() {
    let (engine, mut handle, codec) = new_test_engine(ms(20), 1);
    *handle.radio.drop.lock().unwrap() = 1;
    let task = spawn_get(&engine, CancellationToken::new(), NODE, REG_TEMP);
    let request = handle.next_sent(&codec).await;
    handle.inject(
        &codec,
        NODE,
        PacketType::Value,
        request.flags,
        request.reg,
        1,
    );
    task.await.unwrap().unwrap();
    let get = *engine
        .snapshot_node(NODE)
        .transaction(TransactionOperation::Get);
    assert_eq!(get.outcome(TransactionOutcome::SuccessRetry), 1, "{get:?}");
    assert_eq!(
        (get.attempt_initial, get.attempt_retry, get.attempt_timeout),
        (1, 1, 1),
        "{get:?}"
    );

    let (timeout_engine, _handle, _) = new_test_engine(ms(15), 1);
    assert!(matches!(
        get_value(&timeout_engine).await,
        Err(Error::Timeout)
    ));
    let timed_out = timeout_engine.snapshot_node(NODE);
    let get = timed_out.transaction(TransactionOperation::Get);
    assert_eq!(get.outcome(TransactionOutcome::Timeout), 1, "{get:?}");
    assert_eq!(
        (get.attempt_initial, get.attempt_retry, get.attempt_timeout),
        (1, 1, 2),
        "{get:?}"
    );
    assert_eq!(timed_out.packet.tx_success, 2);
}

async fn get_value(engine: &Engine) -> Result<Update, Error> {
    get(engine, NODE, REG_TEMP).await
}

#[tokio::test(start_paused = true)]
async fn unknown_node_and_known_node_without_radio_accounting() {
    let engine = Engine::new(Options {
        hub_addr: HUB,
        timeout: ms(20),
        retries: 1,
    });
    add_node(&engine, "node", CHANNEL, NODE, TEST_KEY);
    let unknown = [9, 9, 9, 9];
    assert!(matches!(
        get(&engine, unknown, REG_TEMP).await,
        Err(Error::UnknownNode)
    ));
    assert!(matches!(
        get(&engine, NODE, REG_TEMP).await,
        Err(Error::NoRadio)
    ));
    assert_eq!(engine.snapshot_node(unknown), NodeStats::default());
    let get = *engine
        .snapshot_node(NODE)
        .transaction(TransactionOperation::Get);
    assert_eq!(get.outcome(TransactionOutcome::NoRadio), 1);
    assert_eq!((get.attempt_initial, get.attempt_retry), (0, 0));
}

#[tokio::test(start_paused = true)]
async fn initial_send_error_accounting() {
    let (engine, handle, _) = new_test_engine(ms(20), 1);
    *handle.radio.send_err.lock().unwrap() = Some("send failed".into());
    match get(&engine, NODE, REG_TEMP).await {
        Err(Error::Send(err)) => assert_eq!(err.to_string(), "send failed"),
        other => panic!("get = {other:?}, want wrapped send error"),
    }
    let stats = engine.snapshot_node(NODE);
    let get = stats.transaction(TransactionOperation::Get);
    assert_eq!(get.outcome(TransactionOutcome::SendError), 1);
    assert_eq!(
        (
            get.attempt_initial,
            get.attempt_retry,
            get.attempt_send_error,
            get.attempt_timeout
        ),
        (1, 0, 1, 0)
    );
    assert_eq!((stats.packet.tx_success, stats.packet.tx_error), (0, 1));
}

#[tokio::test(start_paused = true)]
async fn send_error_after_timeout_drains_response() {
    let (engine, mut handle, codec) = new_test_engine(ms(20), 1);
    let task = spawn_get(&engine, CancellationToken::new(), NODE, REG_TEMP);
    let request = handle.next_sent(&codec).await;
    *handle.radio.send_err.lock().unwrap() = Some("retry send failed".into());
    handle.next_call().await;
    handle.next_call().await;
    handle.inject(
        &codec,
        NODE,
        PacketType::Value,
        request.flags,
        request.reg,
        7,
    );
    match task.await.unwrap() {
        Err(Error::Send(err)) => assert_eq!(err.to_string(), "retry send failed"),
        other => panic!("get = {other:?}, want wrapped retry send error"),
    }
    let stats = engine.snapshot_node(NODE);
    let get = stats.transaction(TransactionOperation::Get);
    assert_eq!(get.outcome(TransactionOutcome::SendError), 1);
    assert_eq!(
        (
            get.attempt_initial,
            get.attempt_retry,
            get.attempt_send_error,
            get.attempt_timeout
        ),
        (1, 1, 1, 1)
    );
    assert_eq!(
        (
            stats.packet.tx_success,
            stats.packet.tx_error,
            stats.packet.rx_orphan_value
        ),
        (1, 1, 1)
    );
}

#[tokio::test(start_paused = true)]
async fn packet_classification_accounting() {
    let (engine, mut handle, codec) = new_test_engine(ms(80), 0);
    let unknown_addr = [9, 8, 7, 6];
    let unknown_reg = 0x9999;

    let task = spawn_get(&engine, CancellationToken::new(), NODE, REG_TEMP);
    let request = handle.next_sent(&codec).await;
    let flags = request.flags;
    handle.inject(&codec, unknown_addr, PacketType::Value, flags, REG_TEMP, 1);
    let mut invalid_version = codec.encode(&Packet {
        src: NODE,
        kind: PacketType::Value,
        flags,
        reg: REG_TEMP,
        value: 2,
    });
    invalid_version[4] = 0xff;
    handle.inject_raw(invalid_version);
    handle.inject(&codec, NODE, PacketType::Get, flags, REG_TEMP, 3);
    let null = Flags {
        null: true,
        ..flags
    };
    handle.inject(&codec, NODE, PacketType::Value, null, unknown_reg, 0);
    handle.inject(&codec, NODE, PacketType::Value, null, REG_TEMP, 0);
    let update = task.await.unwrap().unwrap();
    assert!(update.null, "get NULL = {update:?}");

    let task = spawn_get(&engine, CancellationToken::new(), NODE, unknown_reg);
    let request = handle.next_sent(&codec).await;
    handle.inject(
        &codec,
        NODE,
        PacketType::Value,
        request.flags,
        request.reg,
        44,
    );
    assert_eq!(
        task.await.unwrap().unwrap(),
        Update {
            value: 44,
            null: false
        }
    );

    assert_eq!(engine.snapshot_node(unknown_addr), NodeStats::default());
    let packet = engine.snapshot_node(NODE).packet;
    assert_eq!(
        (
            packet.rx_total,
            packet.rx_valid,
            packet.rx_invalid_decode,
            packet.rx_invalid_type,
            packet.rx_unknown_register
        ),
        (5, 3, 1, 1, 2),
        "{packet:?}"
    );
    assert_eq!(
        (
            packet.rx_matched_value,
            packet.rx_orphan_value,
            packet.rx_null_value
        ),
        (2, 1, 2),
        "{packet:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn snapshot_unknown_is_zero() {
    let (engine, _handle, _) = new_test_engine(ms(50), 1);
    assert_eq!(engine.snapshot_node([9, 9, 9, 9]), NodeStats::default());
}

#[test]
fn guard_millis_clamps() {
    assert_eq!(guard_millis(Duration::ZERO), 0);
    assert_eq!(guard_millis(Duration::from_micros(999)), 0);
    assert_eq!(guard_millis(ms(20)), 20);
    assert_eq!(guard_millis(ms(500)), 127);
}
