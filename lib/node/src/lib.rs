//! BleRiot firmware runtime.
//!
//! The runtime owns the radio receive loop, the XTEA codec, and the serialized
//! GET/SET dispatch, so device firmware only implements reading and writing
//! registers by permanent tag. It is `no_std`, needs no allocator, and runs
//! unchanged on the host for tests and node emulation.
//!
//! Firmware builds a [`Node`] and repeatedly awaits [`Node::poll`] or
//! [`Node::poll_with_status`]. Each call processes at most one waiting packet.
//! The only wait inside a poll is the reply guard requested by the hub, which
//! goes through [`Clock::sleep`] so that other tasks can run.
#![no_std]

#[cfg(test)]
extern crate std;

// Prints a diagnostic line over RTT when the `rtt` feature is on. Without it,
// the arguments are still type-checked but nothing is formatted.
macro_rules! report {
    ($($arg:tt)*) => {{
        #[cfg(feature = "rtt")]
        rtt_target::rprintln!($($arg)*);
        #[cfg(not(feature = "rtt"))]
        let _ = format_args!($($arg)*);
    }};
}

#[cfg(feature = "embassy")]
pub mod embassy;
pub mod pan211x;
#[cfg(feature = "py32")]
pub mod py32;

use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll};
use core::time::Duration;

pub use bleriot_shared::config::{ADDR_LEN, KEY_LEN, MAX_RF_CHANNEL, SpreadFactor};
use bleriot_shared::protocol::{Codec, Flags, PACKET_LEN, Packet, PacketType};

/// How long a node stays online after a valid packet when
/// [`Provisioning::online_timeout`] is zero.
pub const DEFAULT_ONLINE_TIMEOUT: Duration = Duration::from_secs(10);

const STATUS_LED_PERIOD: Duration = Duration::from_secs(1);
const STATUS_LED_ON: Duration = Duration::from_millis(200);

/// A node's per-device identity and runtime settings.
///
/// The host `node build` command bakes one value into the firmware image; the
/// generated entry point passes it to the firmware `run` function together with
/// the device config.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Provisioning {
    /// Random, nonzero four-byte RF address.
    pub address: [u8; ADDR_LEN],
    /// Sixteen-byte XTEA shared key; secret.
    pub key: [u8; KEY_LEN],
    /// Raw RF channel (0..83) for receive and transmit.
    pub channel: u8,
    /// BLE Coded PHY spreading factor of the channel.
    pub spread_factor: SpreadFactor,
    /// How long the runtime reports online after a valid packet. Zero selects
    /// [`DEFAULT_ONLINE_TIMEOUT`].
    pub online_timeout: Duration,
}

/// The packet transport of a node.
pub trait Radio {
    /// Transmit failure.
    type Error;

    /// Transmits one packet to `dst`. It must not keep `packet`.
    fn send(&mut self, dst: [u8; ADDR_LEN], packet: &[u8]) -> Result<(), Self::Error>;

    /// Copies at most one received packet into `buf` and returns its length.
    /// It must not wait for a packet. A transport may do bounded recovery here.
    fn receive(&mut self, buf: &mut [u8]) -> Option<usize>;

    /// Reports, once, that the transport lost contact and is about to reset.
    /// The runtime then reports the node offline. The default never reports.
    fn take_interrupted(&mut self) -> bool {
        false
    }
}

/// The application behind the registers, typically a `match` over permanent tags.
pub trait Device {
    /// Returns the current value for a GET, or `None` when the register has no
    /// value. The runtime then sends VALUE with NULL and value 0. Unknown tags
    /// are a device decision.
    fn read(&mut self, tag: u16) -> Option<i32>;

    /// Accepts or starts an idempotent absolute assignment for a SET; `None`
    /// clears the register. The physical action may settle after `write`
    /// returns. Duplicate SET retries may call `write` again and must be
    /// harmless. Ignore unknown or read-only tags.
    fn write(&mut self, tag: u16, value: Option<i32>);

    /// Runs when the radio transport lost contact and is about to reinitialize
    /// the radio, after the runtime reported the node offline. A device can,
    /// for example, put its outputs in a safe state. The default does nothing.
    fn before_radio_recovery(&mut self) {}
}

/// Monotonic time and waiting.
pub trait Clock {
    /// Returns monotonic time since an arbitrary epoch.
    fn now(&self) -> Duration;

    /// Waits for `duration`. Other tasks may run meanwhile.
    fn sleep(&self, duration: Duration) -> impl Future<Output = ()>;
}

/// Connection and heartbeat state returned by [`Node::poll_with_status`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Status {
    /// True until the online timeout passes after the last valid packet.
    pub online: bool,
    /// One-second heartbeat: true for 200 ms, then false for 800 ms.
    pub led: bool,
    /// True on the first call and when `online` or `led` changed since the previous call.
    pub changed: bool,
}

/// The firmware runtime of one device.
pub struct Node<R, D, C> {
    radio: R,
    codec: Codec,
    device: D,
    clock: C,
    address: [u8; ADDR_LEN],
    online_timeout: Duration,
    rx: [u8; PACKET_LEN],
    status_start: Duration,
    online_until: Duration,
    status_initialized: bool,
    status_online: bool,
    status_led: bool,
}

impl<R: Radio, D: Device, C: Clock> Node<R, D, C> {
    /// Builds a node from its provisioning. `radio` must already listen on the
    /// provisioned channel and receive address.
    pub fn new(radio: R, provisioning: &Provisioning, device: D, clock: C) -> Self {
        let online_timeout = if provisioning.online_timeout.is_zero() {
            DEFAULT_ONLINE_TIMEOUT
        } else {
            provisioning.online_timeout
        };
        Node {
            radio,
            codec: Codec::new(provisioning.key),
            device,
            clock,
            address: provisioning.address,
            online_timeout,
            rx: [0; PACKET_LEN],
            status_start: Duration::ZERO,
            online_until: Duration::ZERO,
            status_initialized: false,
            status_online: false,
            status_led: false,
        }
    }

    /// Polls forever and yields to other tasks between polls.
    pub async fn run(&mut self) -> ! {
        loop {
            self.poll().await;
            yield_now().await;
        }
    }

    /// Processes at most one waiting packet without waiting for one.
    ///
    /// Returns true when it handled a packet. Every handled packet refreshes the
    /// online state reported by [`Node::poll_with_status`]; malformed packets and
    /// unsupported packet versions do not.
    pub async fn poll(&mut self) -> bool {
        let Some(len) = self.radio.receive(&mut self.rx) else {
            if self.radio.take_interrupted() {
                self.mark_offline();
                self.device.before_radio_recovery();
            }
            return false;
        };
        if len != PACKET_LEN {
            return false;
        }
        let Ok(request) = self.codec.decode(&self.rx) else {
            return false;
        };
        self.received_at(self.clock.now());
        match request.kind {
            PacketType::Get => {
                let current = self.device.read(request.reg);
                self.wait_guard(request.flags).await;
                // GUARD comes from the request; NULL comes only from the device.
                let flags = Flags {
                    null: current.is_none(),
                    ..request.flags
                };
                let value = current.unwrap_or(0);
                self.send(request.src, PacketType::Value, flags, request.reg, value);
            }
            PacketType::Set => {
                self.wait_guard(request.flags).await;
                // ACK confirms receipt before the device handles the request,
                // which may start an asynchronous action. A later GET observes it.
                // ACK echoes the flags of the request.
                self.send(request.src, PacketType::Ack, request.flags, request.reg, 0);
                let value = (!request.flags.null).then_some(request.value);
                self.device.write(request.reg, value);
            }
            // VALUE and ACK go only from node to hub; consuming one sends nothing.
            PacketType::Value | PacketType::Ack | PacketType::Unknown(_) => {}
        }
        true
    }

    /// Polls once and returns the connection and heartbeat status.
    ///
    /// Call it often enough to observe the heartbeat edges the firmware displays.
    pub async fn poll_with_status(&mut self) -> Status {
        self.poll().await;
        self.status_at(self.clock.now())
    }

    /// Clears the online state, for example before the transport resets the radio.
    pub fn mark_offline(&mut self) {
        self.online_until = Duration::ZERO;
    }

    /// Returns the radio.
    pub fn radio_mut(&mut self) -> &mut R {
        &mut self.radio
    }

    /// Returns the device.
    pub fn device_mut(&mut self) -> &mut D {
        &mut self.device
    }

    fn received_at(&mut self, now: Duration) {
        self.online_until = now + self.online_timeout;
    }

    fn status_at(&mut self, now: Duration) -> Status {
        let first = !self.status_initialized;
        if first {
            self.status_start = now;
        }
        let online = now < self.online_until;
        let phase = now.saturating_sub(self.status_start).as_nanos() % STATUS_LED_PERIOD.as_nanos();
        let led = phase < STATUS_LED_ON.as_nanos();
        let changed = first || online != self.status_online || led != self.status_led;
        self.status_initialized = true;
        self.status_online = online;
        self.status_led = led;
        Status {
            online,
            led,
            changed,
        }
    }

    // The guard gives the hub's half-duplex radio time to switch from transmit to
    // receive. A response echoes it as metadata and never waits a second time.
    async fn wait_guard(&mut self, flags: Flags) {
        if flags.guard_millis != 0 {
            self.clock
                .sleep(Duration::from_millis(u64::from(flags.guard_millis)))
                .await;
        }
    }

    // Sends the single response of a transaction. There are no unsolicited
    // packets and no response cache.
    fn send(&mut self, dst: [u8; ADDR_LEN], kind: PacketType, flags: Flags, reg: u16, value: i32) {
        let packet = Packet {
            src: self.address,
            kind,
            flags,
            reg,
            value,
        };
        let wire = self.codec.encode(&packet);
        let _ = self.radio.send(dst, &wire);
    }
}

/// Returns `Pending` once, so an executor can run other tasks.
pub async fn yield_now() {
    struct YieldNow(bool);

    impl Future for YieldNow {
        type Output = ();

        fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
            if self.0 {
                Poll::Ready(())
            } else {
                self.0 = true;
                cx.waker().wake_by_ref();
                Poll::Pending
            }
        }
    }

    YieldNow(false).await
}

#[cfg(test)]
pub(crate) mod testutil {
    use core::cell::{Cell, RefCell};
    use core::future::Future;
    use core::pin::pin;
    use core::task::{Context, Poll, Waker};
    use core::time::Duration;
    use std::rc::Rc;
    use std::vec::Vec;

    use super::Clock;

    /// Runs a future that never waits for an external wakeup.
    pub fn block_on<F: Future>(future: F) -> F::Output {
        let mut future = pin!(future);
        let mut cx = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
                return output;
            }
        }
    }

    /// A manual clock whose sleeps complete at once and advance time.
    #[derive(Clone, Default)]
    pub struct FakeClock {
        pub now: Rc<Cell<Duration>>,
        pub sleeps: Rc<RefCell<Vec<Duration>>>,
    }

    impl FakeClock {
        pub fn set(&self, now: Duration) {
            self.now.set(now);
        }
    }

    impl Clock for FakeClock {
        fn now(&self) -> Duration {
            self.now.get()
        }

        async fn sleep(&self, duration: Duration) {
            self.sleeps.borrow_mut().push(duration);
            self.now.set(self.now.get() + duration);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testutil::{FakeClock, block_on};
    use super::*;
    use core::cell::RefCell;
    use std::rc::Rc;
    use std::vec;
    use std::vec::Vec;

    const TEST_KEY: [u8; 16] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
    const NODE_SELF: [u8; 4] = [0xDE, 0xAD, 0xBE, 0xEF];
    const HUB: [u8; 4] = [0xFF, 0xFF, 0xFF, 0x01];

    type Events = Rc<RefCell<Vec<&'static str>>>;
    type Sent = Rc<RefCell<Vec<([u8; 4], Vec<u8>)>>>;

    #[derive(Default)]
    struct FakeRadio {
        rx: Vec<Vec<u8>>,
        sent: Sent,
        events: Events,
        fail_send: bool,
        interrupted: bool,
    }

    impl Radio for FakeRadio {
        type Error = ();

        fn send(&mut self, dst: [u8; 4], packet: &[u8]) -> Result<(), ()> {
            self.events.borrow_mut().push("send");
            self.sent.borrow_mut().push((dst, packet.to_vec()));
            if self.fail_send { Err(()) } else { Ok(()) }
        }

        fn receive(&mut self, buf: &mut [u8]) -> Option<usize> {
            if self.rx.is_empty() {
                return None;
            }
            let packet = self.rx.remove(0);
            buf[..packet.len()].copy_from_slice(&packet);
            Some(packet.len())
        }

        fn take_interrupted(&mut self) -> bool {
            core::mem::take(&mut self.interrupted)
        }
    }

    #[derive(Default)]
    struct FakeDevice {
        value: Option<i32>,
        writes: Vec<(u16, Option<i32>)>,
        events: Events,
    }

    impl Device for FakeDevice {
        fn read(&mut self, tag: u16) -> Option<i32> {
            if tag != 1 { None } else { self.value }
        }

        fn write(&mut self, tag: u16, value: Option<i32>) {
            self.events.borrow_mut().push("write");
            self.writes.push((tag, value));
            if tag == 1 {
                self.value = value;
            }
        }

        fn before_radio_recovery(&mut self) {
            self.events.borrow_mut().push("recovery");
        }
    }

    type TestNode = Node<FakeRadio, FakeDevice, FakeClock>;

    fn new_node(device: FakeDevice, online_timeout: Duration) -> (TestNode, FakeClock) {
        let clock = FakeClock::default();
        let events = device.events.clone();
        let radio = FakeRadio {
            events,
            ..FakeRadio::default()
        };
        let provisioning = Provisioning {
            address: NODE_SELF,
            key: TEST_KEY,
            online_timeout,
            ..Provisioning::default()
        };
        (
            Node::new(radio, &provisioning, device, clock.clone()),
            clock,
        )
    }

    fn request(kind: PacketType, flags: Flags, reg: u16, value: i32) -> Vec<u8> {
        Codec::new(TEST_KEY)
            .encode(&Packet {
                src: HUB,
                kind,
                flags,
                reg,
                value,
            })
            .to_vec()
    }

    fn response(node: &TestNode, index: usize) -> ([u8; 4], Packet) {
        let sent = node.radio.sent.borrow();
        let (dst, wire) = &sent[index];
        (*dst, Codec::new(TEST_KEY).decode(wire).unwrap())
    }

    fn sent_count(node: &TestNode) -> usize {
        node.radio.sent.borrow().len()
    }

    #[test]
    fn mark_offline_clears_online_state() {
        let (mut node, _) = new_node(FakeDevice::default(), Duration::ZERO);
        node.received_at(Duration::from_secs(1));
        assert!(node.status_at(Duration::from_secs(1)).online);
        node.mark_offline();
        let status = node.status_at(Duration::from_secs(1));
        assert!(!status.online && status.changed);
        node.received_at(Duration::from_secs(2));
        let status = node.status_at(Duration::from_secs(2));
        assert!(status.online && status.changed);
    }

    #[test]
    fn transport_interruption_reports_offline() {
        let (mut node, _) = new_node(FakeDevice::default(), Duration::ZERO);
        node.received_at(Duration::ZERO);
        node.radio.interrupted = true;
        assert!(!block_on(node.poll()));
        assert!(!node.status_at(Duration::ZERO).online);
        assert_eq!(*node.device.events.borrow(), ["recovery"]);
        assert!(!block_on(node.poll()));
        assert_eq!(
            *node.device.events.borrow(),
            ["recovery"],
            "recovery hook ran twice"
        );
    }

    #[test]
    fn get_replies_with_current_value() {
        let device = FakeDevice {
            value: Some(42),
            ..FakeDevice::default()
        };
        let (mut node, clock) = new_node(device, Duration::ZERO);
        let request_flags = Flags {
            null: true,
            guard_millis: 1,
        };
        node.radio
            .rx
            .push(request(PacketType::Get, request_flags, 1, 0));
        assert!(block_on(node.poll()), "poll did not consume the request");
        assert_eq!(sent_count(&node), 1);
        let (dst, reply) = response(&node, 0);
        assert_eq!((reply.src, dst), (NODE_SELF, HUB));
        assert_eq!(
            (reply.kind, reply.reg, reply.value),
            (PacketType::Value, 1, 42)
        );
        assert_eq!(
            reply.flags,
            Flags {
                null: false,
                guard_millis: 1
            }
        );
        assert_eq!(*clock.sleeps.borrow(), vec![Duration::from_millis(1)]);
    }

    #[test]
    fn get_null_returns_null_and_zero_value() {
        let (mut node, _) = new_node(FakeDevice::default(), Duration::ZERO);
        let request_flags = Flags {
            null: false,
            guard_millis: 1,
        };
        node.radio
            .rx
            .push(request(PacketType::Get, request_flags, 1, 0));
        block_on(node.poll());
        let (_, reply) = response(&node, 0);
        assert_eq!(
            (reply.kind, reply.reg, reply.value),
            (PacketType::Value, 1, 0)
        );
        assert_eq!(
            reply.flags,
            Flags {
                null: true,
                guard_millis: 1
            }
        );
    }

    #[test]
    fn unknown_tag_returns_null() {
        let (mut node, clock) = new_node(FakeDevice::default(), Duration::ZERO);
        node.radio
            .rx
            .push(request(PacketType::Get, Flags::default(), 7, 0));
        block_on(node.poll());
        let (_, reply) = response(&node, 0);
        assert_eq!(
            (reply.kind, reply.flags, reply.reg, reply.value),
            (
                PacketType::Value,
                Flags {
                    null: true,
                    guard_millis: 0
                },
                7,
                0
            )
        );
        assert!(
            clock.sleeps.borrow().is_empty(),
            "zero guard must not sleep"
        );
    }

    #[test]
    fn set_acks_before_write_and_echoes_flags() {
        let (mut node, _) = new_node(FakeDevice::default(), Duration::ZERO);
        let request_flags = Flags {
            null: true,
            guard_millis: 1,
        };
        node.radio
            .rx
            .push(request(PacketType::Set, request_flags, 1, 123));
        block_on(node.poll());
        assert_eq!(*node.device.events.borrow(), vec!["send", "write"]);
        assert_eq!(node.device.writes, vec![(1, None)]);
        let (dst, ack) = response(&node, 0);
        assert_eq!((ack.src, dst), (NODE_SELF, HUB));
        assert_eq!(
            (ack.kind, ack.flags, ack.reg, ack.value),
            (PacketType::Ack, request_flags, 1, 0)
        );
    }

    #[test]
    fn duplicate_set_repeats_idempotent_assignment() {
        let (mut node, _) = new_node(FakeDevice::default(), Duration::ZERO);
        let set = request(PacketType::Set, Flags::default(), 1, 77);
        node.radio.rx.push(set.clone());
        node.radio.rx.push(set);
        block_on(node.poll());
        block_on(node.poll());
        assert_eq!(node.device.writes, vec![(1, Some(77)), (1, Some(77))]);
        assert_eq!(node.device.value, Some(77));
        assert_eq!(sent_count(&node), 2);
    }

    #[test]
    fn set_writes_after_ack_send_failure() {
        let (mut node, _) = new_node(FakeDevice::default(), Duration::ZERO);
        node.radio.fail_send = true;
        node.radio
            .rx
            .push(request(PacketType::Set, Flags::default(), 1, 456));
        assert!(block_on(node.poll()));
        assert_eq!(*node.device.events.borrow(), vec!["send", "write"]);
        assert_eq!(node.device.writes, vec![(1, Some(456))]);
    }

    #[test]
    fn node_to_hub_and_unknown_packet_types_are_silent() {
        let (mut node, _) = new_node(FakeDevice::default(), Duration::ZERO);
        node.radio
            .rx
            .push(request(PacketType::Value, Flags::default(), 1, 10));
        node.radio
            .rx
            .push(request(PacketType::Ack, Flags::default(), 1, 0));
        node.radio
            .rx
            .push(request(PacketType::Unknown(0xFE), Flags::default(), 1, 10));
        for _ in 0..3 {
            assert!(block_on(node.poll()), "poll did not consume the packet");
        }
        assert!(node.device.writes.is_empty());
        assert_eq!(sent_count(&node), 0);
    }

    #[test]
    fn unsupported_packet_version_is_silent() {
        let (mut node, _) = new_node(FakeDevice::default(), Duration::ZERO);
        let mut packet = request(PacketType::Get, Flags::default(), 1, 0);
        packet[4] = bleriot_shared::protocol::PACKET_VERSION + 1;
        node.radio.rx.push(packet);
        assert!(!block_on(node.poll()));
        assert_eq!(sent_count(&node), 0);
    }

    #[test]
    fn poll_ignores_missing_and_malformed_packets() {
        let (mut node, _) = new_node(FakeDevice::default(), Duration::ZERO);
        assert!(!block_on(node.poll()), "empty radio reported a packet");
        node.radio.rx.push(vec![0; PACKET_LEN - 1]);
        assert!(!block_on(node.poll()), "short packet reported as handled");
        assert_eq!(sent_count(&node), 0);
    }

    #[test]
    fn heartbeat_boundaries() {
        let (mut node, _) = new_node(FakeDevice::default(), Duration::ZERO);
        let ms = Duration::from_millis;
        let cases = [
            ("initial", ms(0), true, true),
            ("end of on interval", ms(199), true, false),
            ("start of off interval", ms(200), false, true),
            ("end of off interval", ms(999), false, false),
            ("next cycle", ms(1000), true, true),
            ("same phase", ms(1100), true, false),
        ];
        for (name, now, led, changed) in cases {
            assert_eq!(
                node.status_at(now),
                Status {
                    online: false,
                    led,
                    changed
                },
                "{name}"
            );
        }
    }

    #[test]
    fn heartbeat_is_independent_of_online() {
        let (mut node, _) = new_node(FakeDevice::default(), Duration::ZERO);
        node.received_at(Duration::ZERO);
        assert_eq!(
            node.status_at(Duration::ZERO),
            Status {
                online: true,
                led: true,
                changed: true
            }
        );
        assert_eq!(
            node.status_at(STATUS_LED_ON),
            Status {
                online: true,
                led: false,
                changed: true
            }
        );
    }

    #[test]
    fn online_timeout_and_refresh() {
        let (mut node, _) = new_node(FakeDevice::default(), Duration::ZERO);
        let s = Duration::from_secs;
        node.received_at(s(0));
        assert_eq!(
            node.status_at(s(0)),
            Status {
                online: true,
                led: true,
                changed: true
            }
        );
        node.received_at(s(4));
        assert_eq!(
            node.status_at(s(4)),
            Status {
                online: true,
                led: true,
                changed: false
            }
        );
        assert_eq!(
            node.status_at(s(13)),
            Status {
                online: true,
                led: true,
                changed: false
            }
        );
        assert_eq!(
            node.status_at(s(14)),
            Status {
                online: false,
                led: true,
                changed: true
            }
        );
        node.received_at(s(15));
        assert_eq!(
            node.status_at(s(15)),
            Status {
                online: true,
                led: true,
                changed: true
            }
        );
    }

    #[test]
    fn configured_and_default_online_timeout() {
        let one_ns = Duration::from_nanos(1);
        for (configured, effective) in [
            (Duration::from_secs(3), Duration::from_secs(3)),
            (Duration::ZERO, DEFAULT_ONLINE_TIMEOUT),
        ] {
            let (mut node, _) = new_node(FakeDevice::default(), configured);
            node.received_at(Duration::ZERO);
            assert!(
                node.status_at(effective - one_ns).online,
                "{configured:?}: offline too early"
            );
            assert!(
                !node.status_at(effective).online,
                "{configured:?}: online at the timeout"
            );
        }
        assert_eq!(DEFAULT_ONLINE_TIMEOUT, Duration::from_secs(10));
    }

    #[test]
    fn poll_with_status_uses_poll_result_for_liveness() {
        let (mut node, _) = new_node(FakeDevice::default(), Duration::ZERO);
        assert_eq!(
            block_on(node.poll_with_status()),
            Status {
                online: false,
                led: true,
                changed: true
            }
        );
        node.radio
            .rx
            .push(request(PacketType::Get, Flags::default(), 1, 0));
        let status = block_on(node.poll_with_status());
        assert!(status.online && status.changed);

        let (mut node, _) = new_node(FakeDevice::default(), Duration::ZERO);
        node.radio
            .rx
            .push(request(PacketType::Ack, Flags::default(), 1, 0));
        let status = block_on(node.poll_with_status());
        assert!(
            status.online && status.changed,
            "silently consumed packet keeps liveness"
        );
        assert_eq!(sent_count(&node), 0);

        let (mut node, _) = new_node(FakeDevice::default(), Duration::ZERO);
        node.radio
            .rx
            .push(request(PacketType::Get, Flags::default(), 1, 0));
        assert!(block_on(node.poll()));
        let deadline = node.online_until;
        let status = block_on(node.poll_with_status());
        assert!(status.online && status.changed);

        let mut unsupported = request(PacketType::Get, Flags::default(), 1, 0);
        unsupported[4] = bleriot_shared::protocol::PACKET_VERSION + 1;
        for packet in [vec![0; PACKET_LEN - 1], unsupported] {
            node.radio.rx.push(packet);
            assert!(!block_on(node.poll()), "invalid packet reported as handled");
            assert_eq!(
                node.online_until, deadline,
                "invalid packet moved the deadline"
            );
        }
        let status = node.status_at(deadline);
        assert!(
            !status.online && status.changed,
            "malformed packet extended liveness"
        );
    }

    #[test]
    fn guard_sleep_happens_before_reply() {
        let device = FakeDevice {
            value: Some(1),
            ..FakeDevice::default()
        };
        let (mut node, clock) = new_node(device, Duration::ZERO);
        clock.set(Duration::from_secs(5));
        node.radio.rx.push(request(
            PacketType::Get,
            Flags {
                null: false,
                guard_millis: 20,
            },
            1,
            0,
        ));
        block_on(node.poll());
        assert_eq!(
            clock.now(),
            Duration::from_secs(5) + Duration::from_millis(20)
        );
        assert_eq!(
            node.online_until,
            Duration::from_secs(15),
            "deadline counts from receipt"
        );
    }
}
