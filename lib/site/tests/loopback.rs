//! The hub engine and the node runtime over an in-memory radio link.
//!
//! The dongle functional tests need hardware. This test runs the same stack on
//! any host: the engine and `Radio` on one side, and `NodeRadio` with the
//! `bleriot-node` runtime on the other. It checks that both ends agree on
//! framing, the XTEA codec, GET/SET semantics, and the reply guard.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use bleriot_site::engine::{self, BoxError, Engine, Update};
use bleriot_site::node::{Descriptor, Identity, Node};
use bleriot_site::radio::{Dongle, NodeRadio, Radio};
use tokio_util::sync::CancellationToken;

const HUB: [u8; 4] = [0xFF, 0xFF, 0xFF, 0x01];
const NODE: [u8; 4] = [0xDE, 0xAD, 0xBE, 0xEF];
const KEY: [u8; 16] = [7; 16];
const CHANNEL: u8 = 37;
const HUB_GUARD: Duration = Duration::from_millis(5);

// Delivers each packet to the queue of its destination address.
#[derive(Default)]
struct Air {
    queues: Mutex<HashMap<[u8; 4], VecDeque<Vec<u8>>>>,
    delivered: Condvar,
}

struct LoopbackDongle {
    air: Arc<Air>,
    address: [u8; 4],
    guard: Duration,
}

impl Dongle for LoopbackDongle {
    fn send(&self, dst: [u8; 4], payload: &[u8]) -> Result<(), BoxError> {
        self.air
            .queues
            .lock()
            .unwrap()
            .entry(dst)
            .or_default()
            .push_back(payload.to_vec());
        self.air.delivered.notify_all();
        Ok(())
    }

    fn receive(&self, buf: &mut [u8]) -> Result<Option<usize>, BoxError> {
        let mut queues = self.air.queues.lock().unwrap();
        let Some(packet) = queues.get_mut(&self.address).and_then(VecDeque::pop_front) else {
            return Ok(None);
        };
        buf[..packet.len()].copy_from_slice(&packet);
        Ok(Some(packet.len()))
    }

    fn reply_guard(&self) -> Duration {
        self.guard
    }

    fn wait_ready(&self, timeout: Duration) -> bool {
        let queues = self.air.queues.lock().unwrap();
        let (queues, _) = self
            .air
            .delivered
            .wait_timeout_while(queues, timeout, |queues| {
                queues.get(&self.address).is_none_or(VecDeque::is_empty)
            })
            .unwrap();
        queues
            .get(&self.address)
            .is_some_and(|queue| !queue.is_empty())
    }

    fn close(&self) -> Result<(), BoxError> {
        Ok(())
    }
}

#[derive(Clone, Default)]
struct MemDevice(Arc<Mutex<HashMap<u16, Option<i32>>>>);

impl bleriot_node::Device for MemDevice {
    fn read(&mut self, tag: u16) -> Option<i32> {
        self.0.lock().unwrap().get(&tag).copied().flatten()
    }

    fn write(&mut self, tag: u16, value: Option<i32>) {
        self.0.lock().unwrap().insert(tag, value);
    }
}

struct StdClock(Instant);

impl bleriot_node::Clock for StdClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }

    async fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

// Runs the node runtime on its own thread until `stop` is set.
fn spawn_node(
    air: &Arc<Air>,
    key: [u8; 16],
    device: MemDevice,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    let dongle = Arc::new(LoopbackDongle {
        air: air.clone(),
        address: NODE,
        guard: Duration::ZERO,
    });
    let provisioning = bleriot_node::Provisioning {
        address: NODE,
        key,
        channel: CHANNEL,
        ..Default::default()
    };
    std::thread::spawn(move || {
        let mut node = bleriot_node::Node::new(
            NodeRadio::new(dongle),
            &provisioning,
            device,
            StdClock(Instant::now()),
        );
        while !stop.load(Ordering::Relaxed) {
            if !futures::executor::block_on(node.poll()) {
                std::thread::sleep(Duration::from_micros(100));
            }
        }
    })
}

fn hub(air: &Arc<Air>, cancel: &CancellationToken) -> Engine {
    let engine = Engine::new(engine::Options {
        hub_addr: HUB,
        timeout: Duration::from_millis(200),
        retries: 1,
    });
    let dongle = Arc::new(LoopbackDongle {
        air: air.clone(),
        address: HUB,
        guard: HUB_GUARD,
    });
    engine
        .add_radio(CHANNEL, Radio::new(cancel.clone(), dongle))
        .unwrap();
    engine.add_node(Arc::new(Node::new(
        "loop",
        CHANNEL,
        Descriptor::default(),
        Identity {
            address: NODE,
            key: KEY,
        },
    )));
    engine
}

#[tokio::test(flavor = "multi_thread")]
async fn engine_and_node_runtime_interoperate() {
    let air = Arc::new(Air::default());
    let cancel = CancellationToken::new();
    let engine = hub(&air, &cancel);
    let device = MemDevice::default();
    device.0.lock().unwrap().insert(1, Some(2137));
    let stop = Arc::new(AtomicBool::new(false));
    let node = spawn_node(&air, KEY, device.clone(), stop.clone());

    let started = Instant::now();
    assert_eq!(
        engine.get(&cancel, NODE, 1).await.unwrap(),
        Update {
            value: 2137,
            null: false
        }
    );
    assert!(
        started.elapsed() >= HUB_GUARD,
        "node replied before the reply guard"
    );
    assert!(
        engine.get(&cancel, NODE, 99).await.unwrap().null,
        "unknown tag is not null"
    );

    engine.set(&cancel, NODE, 2, -555).await.unwrap();
    assert_eq!(
        engine.get(&cancel, NODE, 2).await.unwrap(),
        Update {
            value: -555,
            null: false
        }
    );
    assert_eq!(device.0.lock().unwrap().get(&2), Some(&Some(-555)));

    engine.set_null(&cancel, NODE, 2).await.unwrap();
    assert!(
        engine.get(&cancel, NODE, 2).await.unwrap().null,
        "set null did not clear"
    );

    stop.store(true, Ordering::Relaxed);
    node.join().unwrap();
    cancel.cancel();
}

#[tokio::test(flavor = "multi_thread")]
async fn node_with_wrong_key_times_out() {
    let air = Arc::new(Air::default());
    let cancel = CancellationToken::new();
    let engine = hub(&air, &cancel);
    let stop = Arc::new(AtomicBool::new(false));
    let node = spawn_node(&air, [8; 16], MemDevice::default(), stop.clone());

    let err = engine.get(&cancel, NODE, 1).await.unwrap_err();
    assert!(matches!(err, engine::Error::Timeout), "{err}");

    stop.store(true, Ordering::Relaxed);
    node.join().unwrap();
    cancel.cancel();
}
