//! Host driver for the BleRiot PY32F403 USB radio dongle.
//!
//! The dongle firmware owns the PAN211x radio registers and TX-to-RX switching.
//! The host exchanges complete RF packets with it over native USB bulk
//! endpoints, using the frame format of [`bleriot_shared::dongle`]. One command
//! is in flight at a time; received packets arrive as asynchronous events.
//!
//! The driver uses blocking I/O on a reader thread and never depends on an
//! async runtime.

mod usb;

use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bleriot_shared::config::{MAX_RF_CHANNEL, SpreadFactor};
use bleriot_shared::dongle::{
    self, CONFIGURE, FAULT, Frame, FrameError, HELLO, HELLO_LEN, HELLO_SIGNATURE, MAX_FRAME,
    MAX_PAYLOAD, RECEIVED, RESPONSE, Status, TRANSMIT,
};
use bleriot_shared::protocol::PACKET_LEN;

pub use usb::{UsbTransport, discover, validate_descriptors};

const RECEIVE_QUEUE: usize = 32;
const COMMAND_TIMEOUT: Duration = Duration::from_millis(500);

/// Driver failure. Clones share the underlying I/O error.
#[derive(Clone, Debug, thiserror::Error)]
pub enum Error {
    /// No dongle matches an empty selector.
    #[error("py32dongle: device not found")]
    NotFound,
    /// No dongle matches the selector.
    #[error("py32dongle: selector {0:?}: py32dongle: device not found")]
    SelectorNotFound(String),
    /// The dongle is closed.
    #[error("py32dongle: device closed")]
    Closed,
    /// A command got no completion in time.
    #[error("py32dongle: command timeout")]
    CommandTimeout,
    /// The receive queue overflowed; the host did not keep up.
    #[error("py32dongle: receive queue overflow")]
    ReceiveOverflow,
    /// The firmware reported a failure status.
    #[error("py32dongle: firmware: {0}")]
    Firmware(Status),
    /// The channel, spreading factor, or receive address is invalid.
    #[error("py32dongle: invalid radio configuration")]
    InvalidConfiguration,
    /// The HELLO response does not describe compatible firmware.
    #[error("py32dongle: incompatible firmware")]
    IncompatibleFirmware,
    /// An RF packet has the wrong length.
    #[error("py32dongle: RF packet length {0}, want {PACKET_LEN}")]
    PacketLength(usize),
    /// The receive buffer is shorter than one packet.
    #[error("short buffer")]
    ShortBuffer,
    /// A command completion carried an unexpected payload.
    #[error("py32dongle: unexpected command response payload")]
    UnexpectedPayload,
    /// A received-packet event is malformed.
    #[error("py32dongle: invalid receive event")]
    InvalidReceiveEvent,
    /// A fault event is malformed.
    #[error("py32dongle: invalid fault event")]
    InvalidFaultEvent,
    /// A completion matches no pending command.
    #[error("py32dongle: unexpected command completion")]
    UnexpectedCompletion,
    /// A command completed twice.
    #[error("py32dongle: duplicate command completion")]
    DuplicateCompletion,
    /// A frame failed to encode or decode.
    #[error(transparent)]
    Frame(#[from] FrameError),
    /// Writing a bulk OUT packet failed.
    #[error("py32dongle: bulk OUT: {0}")]
    BulkOut(Arc<io::Error>),
    /// Reading a bulk IN packet failed.
    #[error("py32dongle: bulk IN: {0}")]
    BulkIn(Arc<io::Error>),
    /// The random session sequence could not be read.
    #[error("py32dongle: session sequence: {0}")]
    Sequence(String),
    /// USB enumeration, descriptor validation, or device setup failed.
    #[error("py32dongle: {0}")]
    Usb(String),
}

fn io_error(error: io::Error) -> Arc<io::Error> {
    Arc::new(error)
}

/// The bulk transport of one dongle. Linux uses [`UsbTransport`]; tests use fakes.
pub trait Transport: Send + Sync {
    /// Reads one bulk IN packet. A `TimedOut` error means no data arrived within
    /// the transfer timeout; the reader then tries again.
    fn read(&self, buf: &mut [u8]) -> io::Result<usize>;
    /// Writes one bulk OUT packet and returns the number of bytes written.
    fn write(&self, buf: &[u8]) -> io::Result<usize>;
    /// Releases the device after active transfers end. Further transfers fail.
    fn close(&self) -> io::Result<()>;
}

struct Pending {
    kind: u8,
    sequence: u16,
    reply: Option<Frame>,
}

struct State {
    sequence: u16,
    pending: Option<Pending>,
    err: Option<Error>,
    done: bool,
}

struct Inner {
    transport: Box<dyn Transport>,
    command: Mutex<()>,
    state: Mutex<State>,
    changed: Condvar,
    packets: Mutex<VecDeque<[u8; PACKET_LEN]>>,
    ready: Mutex<bool>,
    ready_changed: Condvar,
    command_timeout: Duration,
}

/// One connected PY32F403 radio dongle.
pub struct Dongle {
    inner: Arc<Inner>,
    reader: Mutex<Option<JoinHandle<()>>>,
    closed: Mutex<Option<Result<(), Error>>>,
}

impl fmt::Debug for Dongle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dongle").finish_non_exhaustive()
    }
}

impl Dongle {
    /// Opens the dongle that `selector` names (a USB serial or a
    /// `/dev/bus/usb/BBB/DDD` path; empty selects the first), checks its
    /// firmware, and configures its radio.
    pub fn open(
        selector: &str,
        channel: u8,
        sf: SpreadFactor,
        rx_addr: [u8; 4],
    ) -> Result<Dongle, Error> {
        if channel > MAX_RF_CHANNEL || rx_addr == [0; 4] {
            return Err(Error::InvalidConfiguration);
        }
        let transport = usb::open(selector)?;
        let mut seed = [0u8; 2];
        if let Err(err) = getrandom::fill(&mut seed) {
            let _ = transport.close();
            return Err(Error::Sequence(err.to_string()));
        }
        let dongle = Dongle::with_transport(
            Box::new(transport),
            u16::from_le_bytes(seed),
            COMMAND_TIMEOUT,
        );
        if let Err(err) = dongle.initialize(channel, sf, rx_addr) {
            let _ = dongle.close();
            return Err(err);
        }
        Ok(dongle)
    }

    /// Wraps a transport and starts its reader thread. The next command uses
    /// `sequence + 1`, skipping zero.
    pub fn with_transport(
        transport: Box<dyn Transport>,
        sequence: u16,
        command_timeout: Duration,
    ) -> Dongle {
        let inner = Arc::new(Inner {
            transport,
            command: Mutex::new(()),
            state: Mutex::new(State {
                sequence,
                pending: None,
                err: None,
                done: false,
            }),
            changed: Condvar::new(),
            packets: Mutex::new(VecDeque::with_capacity(RECEIVE_QUEUE)),
            ready: Mutex::new(false),
            ready_changed: Condvar::new(),
            command_timeout,
        });
        let reader_inner = inner.clone();
        let reader = std::thread::Builder::new()
            .name("bleriot-py32-rx".into())
            .spawn(move || reader_inner.read_loop())
            .expect("spawn dongle reader thread");
        Dongle {
            inner,
            reader: Mutex::new(Some(reader)),
            closed: Mutex::new(None),
        }
    }

    /// Runs HELLO and CONFIGURE, then discards packets received before the
    /// radio session started.
    pub fn initialize(&self, channel: u8, sf: SpreadFactor, rx_addr: [u8; 4]) -> Result<(), Error> {
        let info = self.inner.command(HELLO, &[])?;
        let payload = info.payload();
        let guard_millis = dongle::REPLY_GUARD.as_millis() as u8;
        if usize::from(info.len) != HELLO_LEN
            || &payload[..4] != HELLO_SIGNATURE
            || usize::from(payload[4]) != PACKET_LEN
            || payload[5] != guard_millis
        {
            return Err(Error::IncompatibleFirmware);
        }
        let mut config = [0u8; 6];
        config[0] = channel;
        config[1] = sf.as_u8();
        config[2..].copy_from_slice(&rx_addr);
        self.inner.command(CONFIGURE, &config)?;
        self.inner.packets.lock().unwrap().clear();
        Ok(())
    }

    /// Transmits one RF packet and returns after the radio is back in receive mode.
    pub fn send(&self, dst: [u8; 4], payload: &[u8]) -> Result<(), Error> {
        if payload.len() != PACKET_LEN {
            return Err(Error::PacketLength(payload.len()));
        }
        let mut tx = [0u8; 4 + PACKET_LEN];
        tx[..4].copy_from_slice(&dst);
        tx[4..].copy_from_slice(payload);
        self.inner.command(TRANSMIT, &tx).map(|_| ())
    }

    /// Returns the reply guard the firmware advertises.
    pub fn reply_guard(&self) -> Duration {
        dongle::REPLY_GUARD
    }

    /// Copies at most one received packet into `buf`; never blocks.
    pub fn receive(&self, buf: &mut [u8]) -> Option<usize> {
        self.receive_with_error(buf).ok().flatten()
    }

    /// Copies at most one received packet into `buf`; never blocks. After a
    /// transport or firmware failure it returns that failure.
    pub fn receive_with_error(&self, buf: &mut [u8]) -> Result<Option<usize>, Error> {
        self.inner.terminal_error()?;
        if buf.len() < PACKET_LEN {
            return Err(Error::ShortBuffer);
        }
        let mut packets = self.inner.packets.lock().unwrap();
        let Some(packet) = packets.pop_front() else {
            return Ok(None);
        };
        let more = !packets.is_empty();
        drop(packets);
        buf[..PACKET_LEN].copy_from_slice(&packet);
        if more {
            self.inner.notify();
        }
        Ok(Some(PACKET_LEN))
    }

    /// Blocks until a packet or a failure was signalled since the last call, or
    /// until `timeout` elapses. Returns true when it consumed a signal.
    pub fn wait_ready(&self, timeout: Duration) -> bool {
        let ready = self.inner.ready.lock().unwrap();
        let (mut ready, _) = self
            .inner
            .ready_changed
            .wait_timeout_while(ready, timeout, |ready| !*ready)
            .unwrap();
        std::mem::take(&mut *ready)
    }

    /// Stops the session, waits for active transfers and the reader, and
    /// releases the device. Later calls return the first result.
    pub fn close(&self) -> Result<(), Error> {
        let mut closed = self.closed.lock().unwrap();
        if let Some(result) = closed.as_ref() {
            return result.clone();
        }
        self.inner.mark_done();
        let result = self
            .inner
            .transport
            .close()
            .map_err(|err| Error::Usb(format!("close: {err}")));
        if let Some(reader) = self.reader.lock().unwrap().take() {
            let _ = reader.join();
        }
        *closed = Some(result.clone());
        result
    }

    #[cfg(test)]
    fn reader_finished(&self) -> bool {
        self.reader
            .lock()
            .unwrap()
            .as_ref()
            .is_none_or(JoinHandle::is_finished)
    }
}

impl Drop for Dongle {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

impl Inner {
    fn command(&self, kind: u8, payload: &[u8]) -> Result<Frame, Error> {
        let _command = self.command.lock().unwrap();
        if payload.len() > MAX_PAYLOAD {
            return Err(Error::Frame(FrameError::Frame));
        }
        let sequence = {
            let mut state = self.state.lock().unwrap();
            if let Some(err) = &state.err {
                return Err(err.clone());
            }
            if state.done {
                return Err(Error::Closed);
            }
            state.sequence = state.sequence.wrapping_add(1);
            if state.sequence == 0 {
                state.sequence = 1;
            }
            state.pending = Some(Pending {
                kind: kind | RESPONSE,
                sequence: state.sequence,
                reply: None,
            });
            state.sequence
        };
        let result = self.exchange(kind, sequence, payload);
        self.state.lock().unwrap().pending = None;
        result
    }

    fn exchange(&self, kind: u8, sequence: u16, payload: &[u8]) -> Result<Frame, Error> {
        let mut frame = Frame {
            kind,
            sequence,
            len: payload.len() as u8,
            ..Frame::default()
        };
        frame.payload[..payload.len()].copy_from_slice(payload);
        let mut buf = [0u8; MAX_FRAME];
        let len = frame.encode(&mut buf)?;
        let deadline = Instant::now() + self.command_timeout;
        match self.transport.write(&buf[..len]) {
            Ok(written) if written == len => {}
            Ok(_) => {
                let err = Error::BulkOut(io_error(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "short write",
                )));
                self.fail(err.clone());
                return Err(err);
            }
            Err(err) => {
                let err = Error::BulkOut(io_error(err));
                self.fail(err.clone());
                return Err(err);
            }
        }

        let mut state = self.state.lock().unwrap();
        loop {
            if let Some(reply) = state
                .pending
                .as_mut()
                .and_then(|pending| pending.reply.take())
            {
                drop(state);
                self.terminal_error()?;
                if reply.status != Status::Ok {
                    return Err(Error::Firmware(reply.status));
                }
                if kind != HELLO && reply.len != 0 {
                    self.fail(Error::UnexpectedPayload);
                    return Err(Error::UnexpectedPayload);
                }
                return Ok(reply);
            }
            if state.done {
                drop(state);
                return Err(self.terminal_error().err().unwrap_or(Error::Closed));
            }
            let now = Instant::now();
            if now >= deadline {
                drop(state);
                self.fail(Error::CommandTimeout);
                return Err(Error::CommandTimeout);
            }
            state = self.changed.wait_timeout(state, deadline - now).unwrap().0;
        }
    }

    fn read_loop(&self) {
        let mut buf = [0u8; MAX_FRAME];
        loop {
            if self.state.lock().unwrap().done {
                return;
            }
            let len = match self.transport.read(&mut buf) {
                Ok(len) => len,
                Err(err) if err.kind() == io::ErrorKind::TimedOut => continue,
                Err(err) => {
                    if !self.state.lock().unwrap().done {
                        self.fail(Error::BulkIn(io_error(err)));
                    }
                    return;
                }
            };
            if let Err(err) = self.handle_frame(&buf[..len.min(buf.len())], len) {
                self.fail(err);
                return;
            }
        }
    }

    fn handle_frame(&self, data: &[u8], len: usize) -> Result<(), Error> {
        if len > MAX_FRAME {
            return Err(Error::Frame(FrameError::Frame));
        }
        let frame = Frame::decode(data)?;
        match frame.kind {
            RECEIVED => {
                if frame.sequence != 0
                    || frame.status != Status::Ok
                    || usize::from(frame.len) != PACKET_LEN
                {
                    return Err(Error::InvalidReceiveEvent);
                }
                let mut packet = [0u8; PACKET_LEN];
                packet.copy_from_slice(frame.payload());
                let mut packets = self.packets.lock().unwrap();
                if packets.len() >= RECEIVE_QUEUE {
                    return Err(Error::ReceiveOverflow);
                }
                packets.push_back(packet);
                drop(packets);
                self.notify();
                Ok(())
            }
            FAULT => {
                if frame.sequence != 0 || frame.status == Status::Ok || frame.len != 0 {
                    Err(Error::InvalidFaultEvent)
                } else {
                    Err(Error::Firmware(frame.status))
                }
            }
            _ => {
                let mut state = self.state.lock().unwrap();
                let Some(pending) = state.pending.as_mut() else {
                    return Err(Error::UnexpectedCompletion);
                };
                if frame.kind != pending.kind || frame.sequence != pending.sequence {
                    return Err(Error::UnexpectedCompletion);
                }
                if pending.reply.is_some() {
                    return Err(Error::DuplicateCompletion);
                }
                pending.reply = Some(frame);
                drop(state);
                self.changed.notify_all();
                Ok(())
            }
        }
    }

    fn notify(&self) {
        *self.ready.lock().unwrap() = true;
        self.ready_changed.notify_all();
    }

    // Records the first terminal failure, ends the session, and wakes waiters.
    fn fail(&self, err: Error) {
        {
            let mut state = self.state.lock().unwrap();
            if state.err.is_none() {
                state.err = Some(err);
            }
            state.done = true;
        }
        self.changed.notify_all();
        self.notify();
    }

    fn mark_done(&self) {
        self.state.lock().unwrap().done = true;
        self.changed.notify_all();
    }

    fn terminal_error(&self) -> Result<(), Error> {
        let state = self.state.lock().unwrap();
        match (&state.err, state.done) {
            (Some(err), _) => Err(err.clone()),
            (None, true) => Err(Error::Closed),
            (None, false) => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;

    struct FakeUsb {
        input: Mutex<mpsc::Receiver<Vec<u8>>>,
        output: mpsc::Sender<Vec<u8>>,
        done: AtomicBool,
        write_err: bool,
        short_write: bool,
    }

    struct UsbHandle {
        input: mpsc::Sender<Vec<u8>>,
        output: mpsc::Receiver<Vec<u8>>,
    }

    fn fake_usb(write_err: bool, short_write: bool) -> (Box<FakeUsb>, UsbHandle) {
        let (input_tx, input) = mpsc::channel();
        let (output, output_rx) = mpsc::channel();
        let usb = Box::new(FakeUsb {
            input: Mutex::new(input),
            output,
            done: AtomicBool::new(false),
            write_err,
            short_write,
        });
        (
            usb,
            UsbHandle {
                input: input_tx,
                output: output_rx,
            },
        )
    }

    impl Transport for FakeUsb {
        fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
            let input = self.input.lock().unwrap();
            loop {
                if self.done.load(Ordering::SeqCst) {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "EOF"));
                }
                match input.recv_timeout(Duration::from_millis(5)) {
                    Ok(data) => {
                        buf[..data.len()].copy_from_slice(&data);
                        return Ok(data.len());
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "EOF"));
                    }
                }
            }
        }

        fn write(&self, buf: &[u8]) -> io::Result<usize> {
            if self.write_err {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "io: read/write on closed pipe",
                ));
            }
            if self.done.load(Ordering::SeqCst) {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"));
            }
            let _ = self.output.send(buf.to_vec());
            Ok(if self.short_write {
                buf.len() - 1
            } else {
                buf.len()
            })
        }

        fn close(&self) -> io::Result<()> {
            self.done.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    impl UsbHandle {
        fn enqueue(&self, frame: Frame) {
            let mut buf = [0u8; MAX_FRAME];
            let len = frame.encode(&mut buf).unwrap();
            self.input.send(buf[..len].to_vec()).unwrap();
        }

        fn await_send(&self) -> Frame {
            let data = self
                .output
                .recv_timeout(Duration::from_secs(1))
                .expect("no bulk OUT command");
            Frame::decode(&data).unwrap()
        }
    }

    fn await_result<T>(result: &mpsc::Receiver<T>) -> T {
        result
            .recv_timeout(Duration::from_secs(1))
            .expect("command did not finish")
    }

    fn run<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> mpsc::Receiver<T> {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(job());
        });
        rx
    }

    fn hello_reply(sequence: u16, guard: u8) -> Frame {
        let mut info = Frame {
            kind: HELLO | RESPONSE,
            sequence,
            len: 6,
            ..Frame::default()
        };
        info.payload[..6].copy_from_slice(&[b'P', b'Y', b'3', b'2', PACKET_LEN as u8, guard]);
        info
    }

    #[test]
    fn initialization_negotiates_firmware_and_configures_radio() {
        let (usb, handle) = fake_usb(false, false);
        let dongle = Arc::new(Dongle::with_transport(usb, 0, COMMAND_TIMEOUT));
        let worker = dongle.clone();
        let result = run(move || worker.initialize(38, SpreadFactor::S2, [1, 2, 3, 4]));
        let hello = handle.await_send();
        assert_eq!((hello.kind, hello.len), (HELLO, 0));
        handle.enqueue(hello_reply(hello.sequence, 1));
        let config = handle.await_send();
        assert_eq!((config.kind, config.len), (CONFIGURE, 6));
        assert_eq!(config.payload(), &[38, 1, 1, 2, 3, 4]);
        handle.enqueue(Frame {
            kind: config.kind | RESPONSE,
            sequence: config.sequence,
            ..Frame::default()
        });
        await_result(&result).unwrap();
    }

    #[test]
    fn incompatible_firmware_cannot_configure_radio() {
        let (usb, handle) = fake_usb(false, false);
        let dongle = Arc::new(Dongle::with_transport(usb, 0, COMMAND_TIMEOUT));
        let worker = dongle.clone();
        let result = run(move || worker.initialize(37, SpreadFactor::S8, [1, 0, 0, 0]));
        let hello = handle.await_send();
        handle.enqueue(hello_reply(hello.sequence, 20));
        assert!(matches!(
            await_result(&result),
            Err(Error::IncompatibleFirmware)
        ));
        assert!(
            handle.output.try_recv().is_err(),
            "incompatible firmware received configuration"
        );
    }

    #[test]
    fn send_uses_one_bulk_command_and_accepts_interleaved_receive() {
        let (usb, handle) = fake_usb(false, false);
        let dongle = Arc::new(Dongle::with_transport(usb, 0xffff, COMMAND_TIMEOUT));
        let dst = [4, 3, 2, 1];
        let payload = [0xa5u8; PACKET_LEN];
        let worker = dongle.clone();
        let result = run(move || worker.send(dst, &payload));
        let command = handle.await_send();
        assert_eq!(
            (command.kind, command.sequence, command.len),
            (TRANSMIT, 1, 17)
        );
        assert_eq!(&command.payload()[..4], &dst);
        assert_eq!(&command.payload()[4..17], &payload);

        let mut event = Frame {
            kind: RECEIVED,
            len: PACKET_LEN as u8,
            ..Frame::default()
        };
        event.payload[..PACKET_LEN].copy_from_slice(&payload);
        handle.enqueue(event);
        assert!(
            dongle.wait_ready(Duration::from_secs(1)),
            "no receive notification"
        );
        assert!(
            result.try_recv().is_err(),
            "send finished before the TX completion"
        );
        let mut buf = [0u8; PACKET_LEN];
        assert_eq!(
            dongle.receive_with_error(&mut buf).unwrap(),
            Some(PACKET_LEN)
        );
        assert_eq!(buf, payload);
        handle.enqueue(Frame {
            kind: command.kind | RESPONSE,
            sequence: command.sequence,
            ..Frame::default()
        });
        await_result(&result).unwrap();
        assert!(
            handle.output.try_recv().is_err(),
            "TX/RX issued an extra bulk OUT command"
        );
    }

    #[test]
    fn command_failure_is_explicit() {
        for name in [
            "firmware",
            "sequence",
            "timeout",
            "short write",
            "write error",
        ] {
            let (usb, handle) = fake_usb(name == "write error", name == "short write");
            let dongle = Arc::new(Dongle::with_transport(usb, 0, Duration::from_millis(20)));
            let worker = dongle.clone();
            let result = run(move || worker.send([1, 0, 0, 0], &[0; PACKET_LEN]));
            if name != "write error" {
                let command = handle.await_send();
                let mut response = Frame {
                    kind: command.kind | RESPONSE,
                    sequence: command.sequence,
                    ..Frame::default()
                };
                match name {
                    "firmware" => {
                        response.status = Status::Radio;
                        handle.enqueue(response);
                    }
                    "sequence" => {
                        response.sequence += 1;
                        handle.enqueue(response);
                    }
                    _ => {}
                }
            }
            let err = await_result(&result).expect_err(name);
            match name {
                "firmware" => assert!(matches!(err, Error::Firmware(Status::Radio)), "{err}"),
                "sequence" => assert!(matches!(err, Error::UnexpectedCompletion), "{err}"),
                "timeout" => assert!(matches!(err, Error::CommandTimeout), "{err}"),
                "short write" => {
                    assert!(
                        matches!(&err, Error::BulkOut(io) if io.kind() == io::ErrorKind::WriteZero),
                        "{err}"
                    )
                }
                _ => assert!(
                    matches!(&err, Error::BulkOut(io) if io.kind() == io::ErrorKind::BrokenPipe),
                    "{err}"
                ),
            }
        }
    }

    #[test]
    fn receive_failure_wakes_supervisor() {
        for name in ["overflow", "malformed", "firmware fault"] {
            let (usb, handle) = fake_usb(false, false);
            let dongle = Dongle::with_transport(usb, 0, COMMAND_TIMEOUT);
            match name {
                "overflow" => {
                    for _ in 0..=RECEIVE_QUEUE {
                        handle.enqueue(Frame {
                            kind: RECEIVED,
                            len: PACKET_LEN as u8,
                            ..Frame::default()
                        });
                    }
                }
                "malformed" => handle.input.send(vec![b'B', b'R']).unwrap(),
                _ => handle.enqueue(Frame {
                    kind: FAULT,
                    status: Status::Radio,
                    ..Frame::default()
                }),
            }
            let deadline = Instant::now() + Duration::from_secs(1);
            while !dongle.reader_finished() {
                assert!(
                    Instant::now() < deadline,
                    "{name}: reader did not stop after the receive failure"
                );
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(
                dongle.wait_ready(Duration::ZERO),
                "{name}: failure did not notify the receive loop"
            );
            let err = dongle
                .receive_with_error(&mut [0; PACKET_LEN])
                .expect_err(name);
            if name == "overflow" {
                assert!(matches!(err, Error::ReceiveOverflow), "{err}");
            }
        }
    }

    #[test]
    fn close_unblocks_command() {
        let (usb, handle) = fake_usb(false, false);
        let dongle = Arc::new(Dongle::with_transport(usb, 0, COMMAND_TIMEOUT));
        let worker = dongle.clone();
        let result = run(move || worker.send([1, 0, 0, 0], &[0; PACKET_LEN]));
        handle.await_send();
        dongle.close().unwrap();
        assert!(matches!(await_result(&result), Err(Error::Closed)));
        dongle.close().unwrap();
    }

    #[test]
    fn send_rejects_wrong_packet_length() {
        let (usb, _handle) = fake_usb(false, false);
        let dongle = Dongle::with_transport(usb, 0, COMMAND_TIMEOUT);
        assert!(matches!(
            dongle.send([1, 0, 0, 0], &[0; 12]),
            Err(Error::PacketLength(12))
        ));
        assert!(matches!(
            dongle.receive_with_error(&mut [0; 12]),
            Err(Error::ShortBuffer)
        ));
    }

    #[test]
    fn open_rejects_invalid_configuration() {
        assert!(matches!(
            Dongle::open("", 84, SpreadFactor::S8, [1, 0, 0, 0]),
            Err(Error::InvalidConfiguration)
        ));
        assert!(matches!(
            Dongle::open("", 37, SpreadFactor::S8, [0; 4]),
            Err(Error::InvalidConfiguration)
        ));
    }
}
