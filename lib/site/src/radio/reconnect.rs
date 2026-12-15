//! A dongle that keeps a physical device connected for the hub's lifetime.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use tracing::{Instrument, Span, info, warn};

use super::{Dongle, GuardChanged, Offline};
use crate::engine::BoxError;
use crate::unix_now;

/// Wait between reconnection attempts when no backoff is given.
pub const DEFAULT_RECONNECT_BACKOFF: Duration = Duration::from_secs(2);

/// Opens (or reopens) the physical device of a channel.
pub type Opener = Arc<dyn Fn() -> Result<Arc<dyn Dongle>, BoxError> + Send + Sync>;

/// Lifecycle state of a reconnecting channel endpoint.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DongleState {
    /// No device is connected.
    #[default]
    Offline = 0,
    /// A device is connected.
    Connected = 1,
    /// The endpoint is closed and stays offline.
    Closed = 2,
}

/// Snapshot of a reconnecting dongle's state and cumulative traffic counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DongleStats {
    /// Lifecycle state.
    pub state: DongleState,
    /// Unix time in seconds of the last state change.
    pub state_since: i64,
    /// Open attempts.
    pub open_attempts: u64,
    /// Successful opens.
    pub open_successes: u64,
    /// Failed opens.
    pub open_failures: u64,
    /// Unix time of the last open attempt, or 0.
    pub last_open_attempt: i64,
    /// Unix time of the last failed open, or 0.
    pub last_open_failure: i64,
    /// Disconnects of a live device.
    pub disconnects: u64,
    /// Disconnects caused by a send failure.
    pub disconnect_send_errors: u64,
    /// Disconnects caused by a receive failure.
    pub disconnect_receive_errors: u64,
    /// Unix time of the last connect, or 0.
    pub last_connected: i64,
    /// Unix time of the last disconnect, or 0.
    pub last_disconnected: i64,
    /// Send calls.
    pub tx_attempts: u64,
    /// Successful sends.
    pub tx_success: u64,
    /// Sends refused because no device was connected.
    pub tx_offline: u64,
    /// Failed sends other than offline refusals.
    pub tx_errors: u64,
    /// Received packets.
    pub rx_success: u64,
    /// Receive failures.
    pub rx_errors: u64,
}

#[derive(Clone, Copy)]
enum DisconnectCause {
    Send,
    Receive,
}

#[derive(Default)]
struct Counters {
    connected: AtomicBool,
    last_connect: AtomicI64,
    last_disconnect: AtomicI64,
    tx_all: AtomicU64,
    tx_err: AtomicU64,
    rx_all: AtomicU64,
    state_since: AtomicI64,
    open_attempts: AtomicU64,
    open_successes: AtomicU64,
    open_failures: AtomicU64,
    last_open_attempt: AtomicI64,
    last_open_failure: AtomicI64,
    disconnects: AtomicU64,
    disconnect_send_errors: AtomicU64,
    disconnect_receive_errors: AtomicU64,
    tx_success: AtomicU64,
    tx_offline: AtomicU64,
    rx_errors: AtomicU64,
}

#[derive(Default)]
struct Current {
    dongle: Option<Arc<dyn Dongle>>,
    closed: bool,
}

/// Keeps a device of one channel connected and reopens it after a disconnect.
///
/// It is a [`Dongle`] with a stable identity, so the engine keeps one radio per
/// channel while the physical device is unplugged and replugged. A send or
/// receive failure closes the failed device and wakes the supervisor, which
/// reopens it. While offline, sends fail with [`Offline`] and receives return
/// nothing. A selector that resolves the device again on each open, such as a
/// USB serial, reconnects even when the device returns on a different node.
///
/// The construction-time guard bounds every supported device. While connected,
/// [`Dongle::reply_guard`] reports the live device's guard, and
/// [`Dongle::send_with_guard`] rejects a replacement that needs more time than
/// the request permits.
pub struct Reconnecting {
    open: Opener,
    guard: Duration,
    backoff: Duration,
    span: Span,
    wake: Notify,
    current: Mutex<Current>,
    counters: Counters,
}

impl Reconnecting {
    /// Creates the dongle and starts its supervisor, which keeps a device
    /// connected until `cancel` fires or [`Dongle::close`] is called.
    ///
    /// `guard` bounds the reply turnaround of every supported device; a zero
    /// `backoff` selects [`DEFAULT_RECONNECT_BACKOFF`]. Log events use `span`.
    pub fn new(
        cancel: CancellationToken,
        open: Opener,
        guard: Duration,
        backoff: Duration,
        span: Span,
    ) -> Arc<Reconnecting> {
        let backoff = if backoff.is_zero() {
            DEFAULT_RECONNECT_BACKOFF
        } else {
            backoff
        };
        let reconnecting = Arc::new(Reconnecting {
            open,
            guard,
            backoff,
            span: span.clone(),
            wake: Notify::new(),
            current: Mutex::new(Current::default()),
            counters: Counters::default(),
        });
        reconnecting
            .counters
            .state_since
            .store(unix_now(), Ordering::Relaxed);
        tokio::spawn(reconnecting.clone().supervise(cancel).instrument(span));
        reconnecting
    }

    /// Returns a snapshot of the state and traffic counters.
    pub fn stats(&self) -> DongleStats {
        let counters = &self.counters;
        let load = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        let load_i = |counter: &AtomicI64| counter.load(Ordering::Relaxed);
        let state = if self.current.lock().unwrap().closed {
            DongleState::Closed
        } else if counters.connected.load(Ordering::Relaxed) {
            DongleState::Connected
        } else {
            DongleState::Offline
        };
        let offline = load(&counters.tx_offline);
        DongleStats {
            state,
            state_since: load_i(&counters.state_since),
            open_attempts: load(&counters.open_attempts),
            open_successes: load(&counters.open_successes),
            open_failures: load(&counters.open_failures),
            last_open_attempt: load_i(&counters.last_open_attempt),
            last_open_failure: load_i(&counters.last_open_failure),
            disconnects: load(&counters.disconnects),
            disconnect_send_errors: load(&counters.disconnect_send_errors),
            disconnect_receive_errors: load(&counters.disconnect_receive_errors),
            last_connected: load_i(&counters.last_connect),
            last_disconnected: load_i(&counters.last_disconnect),
            tx_attempts: load(&counters.tx_all),
            tx_success: load(&counters.tx_success),
            tx_offline: offline,
            tx_errors: load(&counters.tx_err).saturating_sub(offline),
            rx_success: load(&counters.rx_all),
            rx_errors: load(&counters.rx_errors),
        }
    }

    fn live(&self) -> Option<Arc<dyn Dongle>> {
        self.current.lock().unwrap().dongle.clone()
    }

    fn send_guarded(&self, dst: [u8; 4], payload: &[u8], guard: Duration) -> Result<(), BoxError> {
        let counters = &self.counters;
        counters.tx_all.fetch_add(1, Ordering::Relaxed);
        let Some(dongle) = self.live() else {
            counters.tx_err.fetch_add(1, Ordering::Relaxed);
            counters.tx_offline.fetch_add(1, Ordering::Relaxed);
            return Err(Box::new(Offline));
        };
        if dongle.reply_guard() > guard {
            counters.tx_err.fetch_add(1, Ordering::Relaxed);
            return Err(Box::new(GuardChanged));
        }
        if let Err(err) = dongle.send(dst, payload) {
            counters.tx_err.fetch_add(1, Ordering::Relaxed);
            self.drop_device(&dongle, DisconnectCause::Send, &err);
            return Err(err);
        }
        counters.tx_success.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    // Closes a failed device and clears it so the supervisor reopens it. It does
    // nothing when another thread already replaced the device.
    fn drop_device(&self, dongle: &Arc<dyn Dongle>, cause: DisconnectCause, err: &BoxError) {
        {
            let mut current = self.current.lock().unwrap();
            match &current.dongle {
                Some(live) if same_dongle(live, dongle) => current.dongle = None,
                _ => return,
            }
        }
        let counters = &self.counters;
        counters.connected.store(false, Ordering::Relaxed);
        let now = unix_now();
        counters.last_disconnect.store(now, Ordering::Relaxed);
        counters.state_since.store(now, Ordering::Relaxed);
        counters.disconnects.fetch_add(1, Ordering::Relaxed);
        match cause {
            DisconnectCause::Send => counters
                .disconnect_send_errors
                .fetch_add(1, Ordering::Relaxed),
            DisconnectCause::Receive => counters
                .disconnect_receive_errors
                .fetch_add(1, Ordering::Relaxed),
        };
        let _ = dongle.close();
        self.span
            .in_scope(|| warn!(err = %err, "radio dongle disconnected; reconnecting"));
        self.wake.notify_one();
    }

    // Reopens after a drop and, while offline, retries every backoff. It exits on
    // cancellation or close.
    async fn supervise(self: Arc<Self>, cancel: CancellationToken) {
        let mut logged_failure = false;
        loop {
            let (closed, connected) = {
                let current = self.current.lock().unwrap();
                (current.closed, current.dongle.is_some())
            };
            if closed {
                return;
            }
            if connected {
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = self.wake.notified() => {}
                }
                continue;
            }

            let counters = &self.counters;
            counters.open_attempts.fetch_add(1, Ordering::Relaxed);
            counters
                .last_open_attempt
                .store(unix_now(), Ordering::Relaxed);
            let open = self.open.clone();
            let opened = tokio::task::spawn_blocking(move || open())
                .await
                .unwrap_or_else(|err| {
                    Err(BoxError::from(format!("radio: open task failed: {err}")))
                });
            let opened = opened.and_then(|dongle| {
                if dongle.reply_guard() > self.guard {
                    let _ = dongle.close();
                    Err(BoxError::from(
                        "radio: dongle exceeds configured reply guard",
                    ))
                } else {
                    Ok(dongle)
                }
            });
            let dongle = match opened {
                Ok(dongle) => dongle,
                Err(err) => {
                    counters.open_failures.fetch_add(1, Ordering::Relaxed);
                    counters
                        .last_open_failure
                        .store(unix_now(), Ordering::Relaxed);
                    if !logged_failure {
                        // Warn once per outage, then stay quiet until it recovers.
                        warn!(err = %err, backoff = ?self.backoff, "radio dongle unavailable; retrying");
                        logged_failure = true;
                    }
                    tokio::select! {
                        _ = cancel.cancelled() => return,
                        _ = self.wake.notified() => {}
                        _ = tokio::time::sleep(self.backoff) => {}
                    }
                    continue;
                }
            };

            {
                let mut current = self.current.lock().unwrap();
                if current.closed {
                    drop(current);
                    let _ = dongle.close();
                    return;
                }
                current.dongle = Some(dongle);
            }
            let now = unix_now();
            counters.open_successes.fetch_add(1, Ordering::Relaxed);
            counters.last_connect.store(now, Ordering::Relaxed);
            counters.state_since.store(now, Ordering::Relaxed);
            counters.connected.store(true, Ordering::Relaxed);
            info!("radio dongle connected");
            logged_failure = false;
        }
    }
}

fn same_dongle(left: &Arc<dyn Dongle>, right: &Arc<dyn Dongle>) -> bool {
    std::ptr::addr_eq(Arc::as_ptr(left), Arc::as_ptr(right))
}

impl Dongle for Reconnecting {
    fn send(&self, dst: [u8; 4], payload: &[u8]) -> Result<(), BoxError> {
        self.send_guarded(dst, payload, self.guard)
    }

    fn send_with_guard(
        &self,
        dst: [u8; 4],
        payload: &[u8],
        guard: Duration,
    ) -> Result<(), BoxError> {
        self.send_guarded(dst, payload, guard)
    }

    fn receive(&self, buf: &mut [u8]) -> Result<Option<usize>, BoxError> {
        let Some(dongle) = self.live() else {
            return Ok(None);
        };
        match dongle.receive(buf) {
            Ok(received) => {
                if received.is_some() {
                    self.counters.rx_all.fetch_add(1, Ordering::Relaxed);
                }
                Ok(received)
            }
            Err(err) => {
                self.counters.rx_errors.fetch_add(1, Ordering::Relaxed);
                self.drop_device(&dongle, DisconnectCause::Receive, &err);
                Ok(None)
            }
        }
    }

    fn reply_guard(&self) -> Duration {
        self.live()
            .map_or(self.guard, |dongle| dongle.reply_guard())
    }

    fn max_reply_guard(&self) -> Duration {
        self.guard
    }

    fn wait_ready(&self, timeout: Duration) -> bool {
        match self.live() {
            Some(dongle) => dongle.wait_ready(timeout),
            None => {
                std::thread::sleep(timeout);
                false
            }
        }
    }

    fn close(&self) -> Result<(), BoxError> {
        let dongle = {
            let mut current = self.current.lock().unwrap();
            current.closed = true;
            current.dongle.take()
        };
        self.counters.connected.store(false, Ordering::Relaxed);
        self.counters
            .state_since
            .store(unix_now(), Ordering::Relaxed);
        self.wake.notify_one();
        match dongle {
            Some(dongle) => dongle.close(),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[derive(Default)]
    struct FakeDongle {
        send_err: Mutex<Option<&'static str>>,
        receive_err: Mutex<Option<&'static str>>,
        rx: bool,
        guard: Duration,
        ready: AtomicBool,
        closed: AtomicBool,
        sends: AtomicUsize,
    }

    impl Dongle for FakeDongle {
        fn send(&self, _dst: [u8; 4], _payload: &[u8]) -> Result<(), BoxError> {
            self.sends.fetch_add(1, Ordering::Relaxed);
            match *self.send_err.lock().unwrap() {
                Some(message) => Err(message.into()),
                None => Ok(()),
            }
        }

        fn receive(&self, buf: &mut [u8]) -> Result<Option<usize>, BoxError> {
            if let Some(message) = *self.receive_err.lock().unwrap() {
                return Err(message.into());
            }
            Ok(self.rx.then_some(buf.len()))
        }

        fn reply_guard(&self) -> Duration {
            self.guard
        }

        fn wait_ready(&self, timeout: Duration) -> bool {
            if self.ready.swap(false, Ordering::Relaxed) {
                return true;
            }
            std::thread::sleep(timeout);
            false
        }

        fn close(&self) -> Result<(), BoxError> {
            self.closed.store(true, Ordering::Relaxed);
            Ok(())
        }
    }

    type Devices = Arc<Mutex<Vec<Arc<FakeDongle>>>>;

    fn opener(devices: Devices) -> Opener {
        Arc::new(move || {
            let device = Arc::new(FakeDongle::default());
            devices.lock().unwrap().push(device.clone());
            Ok(device as Arc<dyn Dongle>)
        })
    }

    async fn wait_for(mut condition: impl FnMut() -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline {
            if condition() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        panic!("condition not met within deadline");
    }

    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    #[tokio::test]
    async fn offline_until_opened() {
        let cancel = CancellationToken::new();
        let fail = Arc::new(AtomicBool::new(true));
        let fail_open = fail.clone();
        let open: Opener = Arc::new(move || {
            if fail_open.load(Ordering::Relaxed) {
                return Err("absent".into());
            }
            Ok(Arc::new(FakeDongle::default()) as Arc<dyn Dongle>)
        });
        let dongle = Reconnecting::new(cancel.clone(), open, ms(7), ms(5), Span::none());

        // The guard is known before any device exists, so the hub can start offline.
        assert_eq!(dongle.reply_guard(), ms(7));
        let err = dongle.send([0; 4], &[]).unwrap_err();
        assert!(
            err.downcast_ref::<Offline>().is_some(),
            "send while offline = {err}"
        );
        assert_eq!(dongle.receive(&mut [0; 4]).unwrap(), None);
        wait_for(|| dongle.stats().open_failures > 0).await;
        let stats = dongle.stats();
        assert_eq!(stats.tx_offline, 1, "{stats:?}");
        assert!(stats.open_attempts > 0, "{stats:?}");

        fail.store(false, Ordering::Relaxed);
        wait_for(|| dongle.send([0; 4], &[]).is_ok()).await;
        let stats = dongle.stats();
        assert_eq!(
            (stats.state, stats.open_successes),
            (DongleState::Connected, 1),
            "{stats:?}"
        );
        assert!(stats.tx_success > 0, "{stats:?}");
        dongle.close().unwrap();
        cancel.cancel();
    }

    #[tokio::test]
    async fn reopens_after_send_failure() {
        let devices = Devices::default();
        let dongle = Reconnecting::new(
            CancellationToken::new(),
            opener(devices.clone()),
            Duration::ZERO,
            ms(5),
            Span::none(),
        );
        wait_for(|| dongle.send([0; 4], &[]).is_ok()).await;
        let first = devices.lock().unwrap()[0].clone();
        *first.send_err.lock().unwrap() = Some("disconnected");
        assert!(
            dongle.send([0; 4], &[]).is_err(),
            "send to a failing device succeeded"
        );
        wait_for(|| first.closed.load(Ordering::Relaxed)).await;
        let stats = dongle.stats();
        assert_eq!(
            (stats.disconnect_send_errors, stats.disconnects),
            (1, 1),
            "{stats:?}"
        );
        wait_for(|| devices.lock().unwrap().len() >= 2 && dongle.send([0; 4], &[]).is_ok()).await;
        dongle.close().unwrap();
    }

    #[tokio::test]
    async fn reopens_after_receive_failure() {
        let devices = Devices::default();
        let dongle = Reconnecting::new(
            CancellationToken::new(),
            opener(devices.clone()),
            Duration::ZERO,
            ms(5),
            Span::none(),
        );
        wait_for(|| dongle.send([0; 4], &[]).is_ok()).await;
        let first = devices.lock().unwrap()[0].clone();
        *first.receive_err.lock().unwrap() = Some("disconnected");
        assert_eq!(dongle.receive(&mut [0; 4]).unwrap(), None);
        wait_for(|| first.closed.load(Ordering::Relaxed)).await;
        let stats = dongle.stats();
        assert_eq!(
            (stats.rx_errors, stats.disconnect_receive_errors),
            (1, 1),
            "{stats:?}"
        );
        wait_for(|| devices.lock().unwrap().len() >= 2 && dongle.send([0; 4], &[]).is_ok()).await;
        dongle.close().unwrap();
    }

    #[tokio::test]
    async fn replacement_cannot_transmit_with_stale_guard() {
        let fast = Arc::new(FakeDongle {
            guard: ms(1),
            ..FakeDongle::default()
        });
        let slow = Arc::new(FakeDongle {
            guard: ms(20),
            ..FakeDongle::default()
        });
        let devices = Arc::new(Mutex::new(vec![slow.clone(), fast.clone()]));
        let open: Opener =
            Arc::new(move || Ok(devices.lock().unwrap().pop().unwrap() as Arc<dyn Dongle>));
        let dongle = Reconnecting::new(CancellationToken::new(), open, ms(20), ms(1), Span::none());
        wait_for(|| dongle.stats().state == DongleState::Connected).await;
        let guard = dongle.reply_guard();
        assert_eq!(guard, ms(1));

        // The fast device fails and the slow one replaces it.
        *fast.send_err.lock().unwrap() = Some("unplugged");
        assert!(dongle.send_with_guard([0; 4], &[], guard).is_err());
        wait_for(|| dongle.stats().open_successes == 2).await;
        let err = dongle.send_with_guard([0; 4], &[], guard).unwrap_err();
        assert!(
            err.downcast_ref::<GuardChanged>().is_some(),
            "stale guard send = {err}"
        );
        assert_eq!(
            slow.sends.load(Ordering::Relaxed),
            0,
            "replacement transmitted with the short guard"
        );
        dongle
            .send_with_guard([0; 4], &[], dongle.reply_guard())
            .unwrap();
        assert_eq!(slow.sends.load(Ordering::Relaxed), 1);
        dongle.close().unwrap();
    }

    #[tokio::test]
    async fn rejects_device_that_exceeds_guard() {
        let slow = Arc::new(FakeDongle {
            guard: ms(30),
            ..FakeDongle::default()
        });
        let device = slow.clone();
        let open: Opener = Arc::new(move || Ok(device.clone() as Arc<dyn Dongle>));
        let dongle = Reconnecting::new(CancellationToken::new(), open, ms(20), ms(5), Span::none());
        wait_for(|| dongle.stats().open_failures > 0).await;
        assert!(
            slow.closed.load(Ordering::Relaxed),
            "rejected device stayed open"
        );
        assert_eq!(dongle.stats().state, DongleState::Offline);
        dongle.close().unwrap();
    }

    #[tokio::test]
    async fn forwards_packet_notification() {
        let device = Arc::new(FakeDongle {
            rx: true,
            ..FakeDongle::default()
        });
        device.ready.store(true, Ordering::Relaxed);
        let live = device.clone();
        let open: Opener = Arc::new(move || Ok(live.clone() as Arc<dyn Dongle>));
        let dongle = Reconnecting::new(
            CancellationToken::new(),
            open,
            Duration::ZERO,
            ms(1),
            Span::none(),
        );
        wait_for(|| dongle.stats().state == DongleState::Connected).await;
        assert!(
            dongle.wait_ready(Duration::from_secs(1)),
            "packet notification was lost"
        );
        assert_eq!(dongle.receive(&mut [0; 13]).unwrap(), Some(13));
        dongle.close().unwrap();
    }

    #[tokio::test]
    async fn close_stops_supervisor() {
        let devices = Devices::default();
        let dongle = Reconnecting::new(
            CancellationToken::new(),
            opener(devices.clone()),
            Duration::ZERO,
            ms(5),
            Span::none(),
        );
        wait_for(|| dongle.send([0; 4], &[]).is_ok()).await;
        dongle.close().unwrap();
        assert!(
            devices.lock().unwrap()[0].closed.load(Ordering::Relaxed),
            "close did not close the live device"
        );
        let err = dongle.send([0; 4], &[]).unwrap_err();
        assert!(
            err.downcast_ref::<Offline>().is_some(),
            "send after close = {err}"
        );
        assert_eq!(dongle.stats().state, DongleState::Closed);
        tokio::time::sleep(ms(30)).await;
        assert_eq!(
            devices.lock().unwrap().len(),
            1,
            "supervisor reopened after close"
        );
    }
}
