//! Setup shared by the dongle functional tests and benchmarks.
//!
//! The harness runs the real hub engine on one USB dongle and the real
//! `bleriot-node` runtime on a second USB dongle. The two exchange packets over
//! the air, with no microcontroller and no mocks, so a test covers the XTEA
//! codec, packet framing, GET/SET transactions, retries, and the reply guard
//! end to end.
//!
//! `BLERIOT_DONGLE_HUB` and `BLERIOT_DONGLE_NODE` select the two dongles as
//! `mcp2210:` or `py32:` followed by a USB serial or device path. The channel
//! and the spreading factor come from [`SPREAD_CONFIGS`]. When a variable is
//! not set, [`Harness::setup`] returns `None` and the caller skips.
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bleriot_shared::config::SpreadFactor;
use bleriot_site::engine::{self, BoxError, BoxFuture, Engine, Wire};
use bleriot_site::node::{Descriptor, Identity, Node};
use bleriot_site::radio::{Dongle, NodeRadio, Radio, mcpdongle};
use tokio_util::sync::CancellationToken;

pub const HUB_ADDR: [u8; 4] = [0xFF, 0xFF, 0xFF, 0x01];
pub const NODE_ADDR: [u8; 4] = [0xDE, 0xAD, 0xBE, 0xEF];
pub const NODE_KEY: [u8; 16] = [
    0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF,
];

/// Register tags of the in-memory node device.
pub const TAG_TEMP: u16 = 1;
pub const TAG_SETTING: u16 = 2;
pub const TAG_UNKNOWN: u16 = 99;

/// One spreading factor and the channel it is tested on.
#[derive(Clone, Copy, Debug)]
pub struct SpreadConfig {
    pub name: &'static str,
    pub channel: u8,
    pub spread: SpreadFactor,
}

/// The full test matrix: S8 (long range) on channel 37 and S2 (faster, shorter
/// range) on channel 38, as the example inventory's far and near channels. No
/// environment variable selects a subset: both factors are always covered.
pub const SPREAD_CONFIGS: [SpreadConfig; 2] = [
    SpreadConfig {
        name: "S8",
        channel: 37,
        spread: SpreadFactor::S8,
    },
    SpreadConfig {
        name: "S2",
        channel: 38,
        spread: SpreadFactor::S2,
    },
];

// Every transaction is many register accesses on both dongles; on the MCP2210
// each access is a USB-HID round trip of about 1 ms. The timeout is generous
// and clears the MCP2210 reply guard (20 ms) plus the engine headroom.
pub const OP_TIMEOUT: Duration = Duration::from_millis(500);
pub const OP_RETRIES: u32 = 3;
pub const WAIT_TIMEOUT: Duration = Duration::from_secs(8);

// Tests in one binary run in parallel, but there is only one pair of dongles.
static DONGLES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn open_dongle(
    value: &str,
    sc: &SpreadConfig,
    address: [u8; 4],
) -> Result<Arc<dyn Dongle>, BoxError> {
    let Some((scheme, selector)) = value
        .split_once(':')
        .filter(|(_, selector)| !selector.is_empty())
    else {
        return Err(format!("expected scheme:selector, got {value:?}").into());
    };
    match scheme {
        "py32" => Ok(Arc::new(bleriot_py32dongle::Dongle::open(
            selector, sc.channel, sc.spread, address,
        )?)),
        "mcp2210" => {
            let device = bleriot_mcp2210::Device::open(selector)?;
            Ok(Arc::new(mcpdongle::Dongle::open(
                device, sc.channel, sc.spread, address,
            )?))
        }
        _ => Err(format!("unsupported dongle scheme {scheme:?}").into()),
    }
}

/// An in-memory node device. An unknown tag reads as null.
#[derive(Clone, Default)]
pub struct MemDevice(Arc<Mutex<HashMap<u16, Option<i32>>>>);

impl MemDevice {
    /// Sets a register value before the stack runs.
    pub fn seed(&self, tag: u16, value: i32) {
        self.0.lock().unwrap().insert(tag, Some(value));
    }
}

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

    // The node runs on its own thread, so it can block.
    async fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

// A fast hub can receive the reply before an MCP2210 node dongle is back in
// receive mode. Only the emulated node is paced: a real node switches locally.
struct PeerReadyRadio {
    inner: Arc<Radio>,
    node_send: Arc<Mutex<()>>,
}

impl engine::Radio for PeerReadyRadio {
    fn send<'a>(
        &'a self,
        dst: [u8; 4],
        payload: &'a [u8],
        guard: Duration,
    ) -> BoxFuture<'a, Result<(), BoxError>> {
        let node_send = self.node_send.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || drop(node_send.lock().unwrap())).await?;
            self.inner.send(dst, payload, guard).await
        })
    }

    fn recv(&self) -> BoxFuture<'_, Option<Wire>> {
        self.inner.recv()
    }

    fn reply_guard(&self) -> Duration {
        self.inner.reply_guard()
    }

    fn max_reply_guard(&self) -> Duration {
        self.inner.max_reply_guard()
    }
}

struct TrackedNodeRadio {
    inner: NodeRadio,
    send: Arc<Mutex<()>>,
}

impl bleriot_node::Radio for TrackedNodeRadio {
    type Error = BoxError;

    fn send(&mut self, dst: [u8; 4], packet: &[u8]) -> Result<(), BoxError> {
        let _sending = self.send.lock().unwrap();
        self.inner.send(dst, packet)
    }

    fn receive(&mut self, buf: &mut [u8]) -> Option<usize> {
        self.inner.receive(buf)
    }
}

/// Both dongles, the hub engine, and the node runtime of one test.
pub struct Harness {
    pub engine: Engine,
    pub device: MemDevice,
    cancel: CancellationToken,
    hub_radio: Arc<Radio>,
    node_stop: Arc<AtomicBool>,
    node_thread: Option<JoinHandle<()>>,
    _dongles: tokio::sync::MutexGuard<'static, ()>,
}

impl Harness {
    /// Opens both dongles on the channel of `sc`, or returns `None` when the
    /// dongle variables are not set.
    pub async fn setup(sc: &SpreadConfig) -> Option<Harness> {
        let (Ok(hub_env), Ok(node_env)) = (
            std::env::var("BLERIOT_DONGLE_HUB"),
            std::env::var("BLERIOT_DONGLE_NODE"),
        ) else {
            eprintln!(
                "skipped: set BLERIOT_DONGLE_HUB and BLERIOT_DONGLE_NODE to run dongle functional tests"
            );
            return None;
        };
        let dongles = DONGLES.lock().await;
        let hub = open_dongle(&hub_env, sc, HUB_ADDR)
            .unwrap_or_else(|err| panic!("hub dongle {hub_env:?}: {err}"));
        let node = match open_dongle(&node_env, sc, NODE_ADDR) {
            Ok(node) => node,
            Err(err) => {
                let _ = hub.close();
                panic!("node dongle {node_env:?}: {err}");
            }
        };

        // The hub radio's receive loop closes the hub dongle on cancellation.
        let cancel = CancellationToken::new();
        let hub_radio = Radio::new(cancel.clone(), hub);
        let node_send = Arc::new(Mutex::new(()));
        let engine = Engine::new(engine::Options {
            hub_addr: HUB_ADDR,
            timeout: OP_TIMEOUT,
            retries: OP_RETRIES,
        });
        engine
            .add_radio(
                sc.channel,
                Arc::new(PeerReadyRadio {
                    inner: hub_radio.clone(),
                    node_send: node_send.clone(),
                }),
            )
            .expect("add radio");
        let identity = Identity {
            address: NODE_ADDR,
            key: NODE_KEY,
        };
        engine.add_node(Arc::new(Node::new(
            "functest",
            sc.channel,
            Descriptor::default(),
            identity,
        )));

        let device = MemDevice::default();
        let node_stop = Arc::new(AtomicBool::new(false));
        let node_thread = std::thread::spawn({
            let radio = TrackedNodeRadio {
                inner: NodeRadio::new(node),
                send: node_send,
            };
            let provisioning = bleriot_node::Provisioning {
                address: NODE_ADDR,
                key: NODE_KEY,
                channel: sc.channel,
                spread_factor: sc.spread,
                ..bleriot_node::Provisioning::default()
            };
            let (device, stop) = (device.clone(), node_stop.clone());
            move || {
                let mut node =
                    bleriot_node::Node::new(radio, &provisioning, device, StdClock(Instant::now()));
                while !stop.load(Ordering::Relaxed) {
                    if !futures::executor::block_on(node.poll()) {
                        std::thread::yield_now();
                    }
                }
                let _ = node.radio_mut().inner.close();
            }
        });

        Some(Harness {
            engine,
            device,
            cancel,
            hub_radio,
            node_stop,
            node_thread: Some(node_thread),
            _dongles: dongles,
        })
    }

    /// Stops the node runtime and closes both dongles.
    pub async fn shutdown(mut self) {
        self.cancel.cancel();
        self.hub_radio.done().await;
        self.node_stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.node_thread.take() {
            let _ = tokio::task::spawn_blocking(move || thread.join()).await;
        }
    }
}
