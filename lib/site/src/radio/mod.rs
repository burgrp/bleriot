//! Adapters between RF dongles and the hub and node interfaces.
//!
//! A [`Dongle`] is any single-channel RF endpoint that can send and receive
//! complete packets over some host transport. [`Radio`] adapts a dongle to the
//! engine; [`Reconnecting`] keeps a physical device connected for the hub's
//! lifetime.

pub mod mcpdongle;
mod py32;
mod reconnect;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::engine::{self, BoxError, BoxFuture, PACKET_LEN, Wire};
pub use reconnect::{DEFAULT_RECONNECT_BACKOFF, DongleState, DongleStats, Opener, Reconnecting};

// The hub is the master of every transaction, so a short poll keeps latency low
// for dongles without a packet-ready signal (the MCP2210 has no interrupt line
// to the host).
const POLL_INTERVAL: Duration = Duration::from_millis(1);
const RECEIVE_QUEUE: usize = 16;

/// A replacement dongle needs a longer reply guard than the request carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("radio: replacement dongle needs a longer reply guard")]
pub struct GuardChanged;

/// No physical device is connected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("radio: dongle offline")]
pub struct Offline;

/// One RF endpoint: a radio on a single channel and receive address, reached
/// over some host transport.
///
/// Methods may block on device I/O. Implementations serialize their own access.
pub trait Dongle: Send + Sync {
    /// Transmits `payload` to `dst` and blocks until the transmission completes.
    fn send(&self, dst: [u8; 4], payload: &[u8]) -> Result<(), BoxError>;

    /// Copies at most one received packet into `buf` and returns its length. It
    /// never blocks. An error is a receive-side transport failure.
    fn receive(&self, buf: &mut [u8]) -> Result<Option<usize>, BoxError>;

    /// Returns the reply guard nodes must wait before they answer a request sent
    /// through this endpoint (protocol §6).
    fn reply_guard(&self) -> Duration;

    /// Returns the largest reply guard any device behind this endpoint may need.
    fn max_reply_guard(&self) -> Duration {
        self.reply_guard()
    }

    /// Transmits a request that encodes `guard`, or fails with [`GuardChanged`]
    /// when the live device needs a longer guard.
    fn send_with_guard(
        &self,
        dst: [u8; 4],
        payload: &[u8],
        guard: Duration,
    ) -> Result<(), BoxError> {
        if self.reply_guard() > guard {
            return Err(Box::new(GuardChanged));
        }
        self.send(dst, payload)
    }

    /// Blocks until a packet or a receive error may be available, or until
    /// `timeout` elapses. Returns true when the dongle signalled. The default
    /// sleeps for `timeout`, which makes the receive loop poll.
    fn wait_ready(&self, timeout: Duration) -> bool {
        std::thread::sleep(timeout);
        false
    }

    /// Releases the dongle and its device.
    fn close(&self) -> Result<(), BoxError>;
}

/// Adapts a [`Dongle`] to the engine: a receive thread forwards each complete
/// packet into a queue until cancellation, then closes the dongle.
pub struct Radio {
    dongle: Arc<dyn Dongle>,
    rx: tokio::sync::Mutex<mpsc::Receiver<Wire>>,
    done: CancellationToken,
}

impl Radio {
    /// Starts the receive loop over `dongle`. It runs until `cancel` fires, then
    /// closes the dongle and ends the receive stream.
    pub fn new(cancel: CancellationToken, dongle: Arc<dyn Dongle>) -> Arc<Radio> {
        let (tx, rx) = mpsc::channel(RECEIVE_QUEUE);
        let done = CancellationToken::new();
        let radio = Arc::new(Radio {
            dongle: dongle.clone(),
            rx: tokio::sync::Mutex::new(rx),
            done: done.clone(),
        });
        std::thread::Builder::new()
            .name("bleriot-radio-rx".into())
            .spawn(move || {
                receive_loop(&cancel, dongle.as_ref(), &tx);
                let _ = dongle.close();
                drop(tx);
                done.cancel();
            })
            .expect("spawn radio receive thread");
        radio
    }

    /// Completes once the receive loop has exited and the dongle is closed.
    /// Wait for it before reopening the same hardware.
    pub async fn done(&self) {
        self.done.cancelled().await;
    }

    /// Returns the wrapped dongle.
    pub fn dongle(&self) -> &Arc<dyn Dongle> {
        &self.dongle
    }
}

impl engine::Radio for Radio {
    fn send<'a>(
        &'a self,
        dst: [u8; 4],
        payload: &'a [u8],
        guard: Duration,
    ) -> BoxFuture<'a, Result<(), BoxError>> {
        let dongle = self.dongle.clone();
        let payload = payload.to_vec();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || dongle.send_with_guard(dst, &payload, guard))
                .await
                .map_err(|err| BoxError::from(format!("radio: send task failed: {err}")))?
        })
    }

    fn recv(&self) -> BoxFuture<'_, Option<Wire>> {
        Box::pin(async move { self.rx.lock().await.recv().await })
    }

    fn reply_guard(&self) -> Duration {
        self.dongle.reply_guard()
    }

    fn max_reply_guard(&self) -> Duration {
        self.dongle.max_reply_guard()
    }
}

fn receive_loop(cancel: &CancellationToken, dongle: &dyn Dongle, tx: &mpsc::Sender<Wire>) {
    let mut buf = [0u8; PACKET_LEN];
    while !cancel.is_cancelled() {
        let notified = dongle.wait_ready(POLL_INTERVAL);
        loop {
            if cancel.is_cancelled() {
                return;
            }
            let Ok(Some(len)) = dongle.receive(&mut buf) else {
                break;
            };
            if len == PACKET_LEN {
                let forwarded = futures::executor::block_on(async {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => false,
                        sent = tx.send(buf) => sent.is_ok(),
                    }
                });
                if !forwarded {
                    return;
                }
            }
            // A notification drains every queued packet; a poll takes one.
            if !notified {
                break;
            }
        }
    }
}

/// Adapts a [`Dongle`] to the node runtime, the node end of the link. It runs
/// no receive thread: the runtime polls it. On the host it lets the node
/// runtime run over real RF for functional tests without a microcontroller.
pub struct NodeRadio {
    dongle: Arc<dyn Dongle>,
    closed: Mutex<bool>,
}

impl NodeRadio {
    /// Wraps a dongle that is already configured for the node's receive address.
    pub fn new(dongle: Arc<dyn Dongle>) -> NodeRadio {
        NodeRadio {
            dongle,
            closed: Mutex::new(false),
        }
    }

    /// Transmits one packet to `dst`.
    pub fn send(&self, dst: [u8; 4], packet: &[u8]) -> Result<(), BoxError> {
        self.dongle.send(dst, packet)
    }

    /// Copies at most one received packet into `buf`; never blocks. Receive
    /// errors read as no packet.
    pub fn receive(&self, buf: &mut [u8]) -> Option<usize> {
        self.dongle.receive(buf).ok().flatten()
    }

    /// Releases the dongle once.
    pub fn close(&self) -> Result<(), BoxError> {
        let mut closed = self.closed.lock().unwrap();
        if std::mem::replace(&mut *closed, true) {
            return Ok(());
        }
        self.dongle.close()
    }
}

impl bleriot_node::Radio for NodeRadio {
    type Error = BoxError;

    fn send(&mut self, dst: [u8; 4], packet: &[u8]) -> Result<(), BoxError> {
        NodeRadio::send(self, dst, packet)
    }

    fn receive(&mut self, buf: &mut [u8]) -> Option<usize> {
        NodeRadio::receive(self, buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Radio as _;
    use std::collections::VecDeque;
    use std::sync::mpsc as std_mpsc;

    #[derive(Default)]
    struct AdapterDongle {
        sends: Mutex<Vec<([u8; 4], Vec<u8>)>>,
        receives: Mutex<VecDeque<Vec<u8>>>,
        consumed: Mutex<Option<std_mpsc::Sender<()>>>,
        guard: Duration,
        send_error: Option<&'static str>,
        closes: Mutex<u32>,
    }

    impl Dongle for AdapterDongle {
        fn send(&self, dst: [u8; 4], payload: &[u8]) -> Result<(), BoxError> {
            self.sends.lock().unwrap().push((dst, payload.to_vec()));
            match self.send_error {
                Some(message) => Err(message.into()),
                None => Ok(()),
            }
        }

        fn receive(&self, buf: &mut [u8]) -> Result<Option<usize>, BoxError> {
            let Some(packet) = self.receives.lock().unwrap().pop_front() else {
                return Ok(None);
            };
            buf[..packet.len()].copy_from_slice(&packet);
            if let Some(consumed) = self.consumed.lock().unwrap().as_ref() {
                let _ = consumed.send(());
            }
            Ok(Some(packet.len()))
        }

        fn reply_guard(&self) -> Duration {
            self.guard
        }

        fn close(&self) -> Result<(), BoxError> {
            *self.closes.lock().unwrap() += 1;
            Ok(())
        }
    }

    #[tokio::test]
    async fn radio_forwards_dongle_operations() {
        let dongle = Arc::new(AdapterDongle {
            guard: Duration::from_millis(17),
            send_error: Some("send failed"),
            ..AdapterDongle::default()
        });
        let cancel = CancellationToken::new();
        let radio = Radio::new(cancel.clone(), dongle.clone());

        let mut payload = vec![5, 6, 7];
        let err = radio
            .send([1, 2, 3, 4], &payload, Duration::from_millis(17))
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), "send failed");
        payload[0] = 0xff;
        assert_eq!(
            dongle.sends.lock().unwrap()[0],
            ([1, 2, 3, 4], vec![5, 6, 7])
        );
        assert_eq!(radio.reply_guard(), Duration::from_millis(17));
        let err = radio
            .send([1, 2, 3, 4], &payload, Duration::from_millis(16))
            .await
            .unwrap_err();
        assert!(
            err.downcast_ref::<GuardChanged>().is_some(),
            "short guard was not rejected: {err}"
        );

        let want: Wire = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        dongle
            .receives
            .lock()
            .unwrap()
            .push_back(vec![0xaa; PACKET_LEN - 1]);
        dongle.receives.lock().unwrap().push_back(want.to_vec());
        assert_eq!(radio.recv().await, Some(want));

        cancel.cancel();
        radio.done().await;
        assert_eq!(
            radio.recv().await,
            None,
            "receive stream stayed open after done"
        );
        assert_eq!(*dongle.closes.lock().unwrap(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cancellation_unblocks_full_output() {
        let (consumed_tx, consumed) = std_mpsc::channel();
        let dongle = Arc::new(AdapterDongle::default());
        *dongle.consumed.lock().unwrap() = Some(consumed_tx);
        let cancel = CancellationToken::new();
        let radio = Radio::new(cancel.clone(), dongle.clone());
        for _ in 0..=RECEIVE_QUEUE {
            dongle
                .receives
                .lock()
                .unwrap()
                .push_back(vec![0x5a; PACKET_LEN]);
            tokio::task::block_in_place(|| consumed.recv().unwrap());
        }
        cancel.cancel();
        radio.done().await;
        while radio.recv().await.is_some() {}
        assert_eq!(*dongle.closes.lock().unwrap(), 1);
    }

    #[test]
    fn node_radio_forwards_dongle_operations() {
        let dongle = Arc::new(AdapterDongle {
            send_error: Some("send failed"),
            ..AdapterDongle::default()
        });
        let radio = NodeRadio::new(dongle.clone());
        let err = radio.send([9, 8, 7, 6], &[1, 3, 5, 7]).unwrap_err();
        assert_eq!(err.to_string(), "send failed");
        assert_eq!(
            dongle.sends.lock().unwrap()[0],
            ([9, 8, 7, 6], vec![1, 3, 5, 7])
        );

        dongle.receives.lock().unwrap().push_back(vec![2, 4, 6, 8]);
        let mut buf = [0u8; 8];
        assert_eq!(radio.receive(&mut buf), Some(4));
        assert_eq!(&buf[..4], &[2, 4, 6, 8]);
        radio.close().unwrap();
        radio.close().unwrap();
        assert_eq!(*dongle.closes.lock().unwrap(), 1);
    }
}
