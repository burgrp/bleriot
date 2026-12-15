use std::collections::VecDeque;
use std::fs::File;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixDatagram;
use std::sync::{Arc, Mutex, MutexGuard};

use super::*;
use crate::protocol::{
    CMD_SET_GPIO_VALUES, CMD_SET_SPI_SETTINGS, CMD_SPI_TRANSFER, SPI_STATUS_BUS_BUSY,
    SPI_STATUS_IN_PROGRESS, SPI_STATUS_OK,
};

type Report = [u8; REPORT_LEN];

// --- Raw report I/O double (Go's scriptedHID) ---

/// One scripted write or read: the result, and for reads the bytes copied out.
struct Step {
    result: io::Result<usize>,
    buf: Vec<u8>,
}

fn step(result: io::Result<usize>) -> Step {
    Step {
        result,
        buf: Vec::new(),
    }
}

fn response_step(opcode: u8) -> Step {
    let mut buf = vec![0; REPORT_LEN];
    buf[0] = opcode;
    Step {
        result: Ok(REPORT_LEN),
        buf,
    }
}

fn eagain() -> io::Error {
    io::Error::from_raw_os_error(libc::EAGAIN)
}

#[derive(Default)]
struct Script {
    writes: Vec<Vec<u8>>,
    write_steps: VecDeque<Step>,
    read_steps: VecDeque<Step>,
    close_calls: usize,
    close_err: Option<io::Error>,
}

/// Plays back scripted results; once a script runs out, writes succeed and
/// reads fail with end-of-file. Clones share the script, so a test keeps one
/// to inspect after handing another to a `Device`.
#[derive(Clone, Default)]
struct ScriptedHid(Arc<Mutex<Script>>);

impl ScriptedHid {
    fn new(write_steps: Vec<Step>, read_steps: Vec<Step>) -> ScriptedHid {
        ScriptedHid(Arc::new(Mutex::new(Script {
            write_steps: write_steps.into(),
            read_steps: read_steps.into(),
            ..Script::default()
        })))
    }

    fn reads(read_steps: Vec<Step>) -> ScriptedHid {
        ScriptedHid::new(Vec::new(), read_steps)
    }

    fn script(&self) -> MutexGuard<'_, Script> {
        self.0.lock().unwrap()
    }
}

impl HidTransport for ScriptedHid {
    fn write_report(&mut self, report: &[u8]) -> io::Result<usize> {
        let mut script = self.script();
        script.writes.push(report.to_vec());
        match script.write_steps.pop_front() {
            Some(step) => step.result,
            None => Ok(report.len()),
        }
    }

    fn read_report(&mut self, buf: &mut [u8], _timeout: Duration) -> io::Result<usize> {
        let Some(step) = self.script().read_steps.pop_front() else {
            return Err(io::ErrorKind::UnexpectedEof.into());
        };
        let n = step.buf.len().min(buf.len());
        buf[..n].copy_from_slice(&step.buf[..n]);
        step.result
    }

    fn close(self: Box<Self>) -> io::Result<()> {
        let mut script = self.script();
        script.close_calls += 1;
        script.close_err.take().map_or(Ok(()), Err)
    }
}

/// Accepts every write and never has a response ready (Go's silentHID).
struct SilentHid;

impl HidTransport for SilentHid {
    fn write_report(&mut self, report: &[u8]) -> io::Result<usize> {
        Ok(report.len())
    }

    fn read_report(&mut self, _buf: &mut [u8], _timeout: Duration) -> io::Result<usize> {
        Err(eagain())
    }
}

// --- Command-level double (Go's commandHook) ---

type Requests = Arc<Mutex<Vec<Report>>>;

/// Answers each command through a handler and logs the requests. A handler
/// error surfaces as a write failure.
struct Responder<F> {
    handler: F,
    requests: Requests,
    pending: Option<Report>,
}

impl<F> HidTransport for Responder<F>
where
    F: FnMut(&Report) -> io::Result<Report> + Send,
{
    fn write_report(&mut self, report: &[u8]) -> io::Result<usize> {
        assert_eq!(report[0], 0, "report number");
        let req: Report = report[1..].try_into().expect("65-byte report");
        self.requests.lock().unwrap().push(req);
        self.pending = Some((self.handler)(&req)?);
        Ok(report.len())
    }

    fn read_report(&mut self, buf: &mut [u8], _timeout: Duration) -> io::Result<usize> {
        let resp = self.pending.take().ok_or(io::ErrorKind::UnexpectedEof)?;
        buf[..REPORT_LEN].copy_from_slice(&resp);
        Ok(REPORT_LEN)
    }
}

/// A device whose commands `handler` answers, and the log of its requests.
fn hooked<F>(handler: F) -> (Device, Requests)
where
    F: FnMut(&Report) -> io::Result<Report> + Send + 'static,
{
    let requests = Requests::default();
    let device = Device::from_transport(Responder {
        handler,
        requests: Arc::clone(&requests),
        pending: None,
    });
    (device, requests)
}

fn requests_of(requests: &Requests) -> Vec<Report> {
    requests.lock().unwrap().clone()
}

/// A response echoing the request opcode, other bytes zero.
fn echo(req: &Report) -> io::Result<Report> {
    let mut resp = [0; REPORT_LEN];
    resp[0] = req[0];
    Ok(resp)
}

fn report(prefix: &[u8]) -> Report {
    let mut resp = [0; REPORT_LEN];
    resp[..prefix.len()].copy_from_slice(prefix);
    resp
}

fn injected(msg: &'static str) -> io::Error {
    io::Error::other(msg)
}

/// Reports whether `err` wraps the injected error `msg` (Go's errors.Is).
fn wraps(err: &Error, msg: &str) -> bool {
    match err {
        Error::WriteReport(e) | Error::ReadReport(e) | Error::Io(e) => e.to_string() == msg,
        _ => false,
    }
}

fn spi_request(len: u8) -> Report {
    let mut req = [0; REPORT_LEN];
    req[0] = CMD_SPI_TRANSFER;
    req[1] = len;
    req
}

// --- command ---

#[test]
fn command_writes_numbered_report_and_reads_matching_response() {
    let hid = ScriptedHid::reads(vec![response_step(CMD_SPI_TRANSFER)]);
    let mut d = Device::from_transport(hid.clone());
    let mut req = spi_request(2);
    req[63] = 0xA5;

    let resp = d.command(&req).expect("command");
    assert_eq!(resp[0], req[0]);
    let script = hid.script();
    assert_eq!(script.writes.len(), 1);
    assert_eq!(script.writes[0].len(), REPORT_LEN + 1);
    assert_eq!(script.writes[0][0], 0, "report number");
    assert_eq!(script.writes[0][1..], req);
}

#[test]
fn command_drains_stale_responses() {
    let hid = ScriptedHid::reads(vec![
        response_step(CMD_SET_GPIO_VALUES),
        response_step(CMD_SPI_TRANSFER),
    ]);
    let mut d = Device::from_transport(hid);
    d.command(&spi_request(0))
        .expect("command after stale response");
}

#[test]
fn command_stale_drain_boundary_last_permitted_then_match() {
    let mut steps: Vec<Step> = (1..MAX_STALE_DRAIN)
        .map(|_| response_step(CMD_SET_GPIO_VALUES))
        .collect();
    steps.push(response_step(CMD_SPI_TRANSFER));
    let mut d = Device::from_transport(ScriptedHid::reads(steps));
    d.command(&spi_request(0))
        .expect("command at stale boundary");
}

#[test]
fn command_stale_drain_boundary_too_many() {
    let steps = (0..MAX_STALE_DRAIN)
        .map(|_| response_step(CMD_SET_GPIO_VALUES))
        .collect();
    let mut d = Device::from_transport(ScriptedHid::reads(steps));
    let err = d.command(&spi_request(0)).unwrap_err();
    assert!(
        matches!(
            err,
            Error::ResponseOpcode {
                command: CMD_SPI_TRANSFER,
                response: CMD_SET_GPIO_VALUES
            }
        ),
        "{err}"
    );
    assert!(err.to_string().contains("response opcode"), "{err}");
}

#[test]
fn command_io_errors() {
    struct Case {
        name: &'static str,
        hid: ScriptedHid,
        want: &'static str,
        wraps: Option<&'static str>,
    }
    let cases = [
        Case {
            name: "short write",
            hid: ScriptedHid::new(vec![step(Ok(REPORT_LEN))], Vec::new()),
            want: "short write: 64 bytes",
            wraps: None,
        },
        Case {
            name: "write error",
            hid: ScriptedHid::new(vec![step(Err(injected("write failed")))], Vec::new()),
            want: "write report",
            wraps: Some("write failed"),
        },
        Case {
            name: "short read",
            hid: ScriptedHid::reads(vec![Step {
                result: Ok(REPORT_LEN - 1),
                buf: vec![0; REPORT_LEN - 1],
            }]),
            want: "short response: 63 bytes",
            wraps: None,
        },
        Case {
            name: "read error",
            hid: ScriptedHid::reads(vec![step(Err(injected("read failed")))]),
            want: "read report",
            wraps: Some("read failed"),
        },
    ];
    for case in cases {
        let mut d = Device::from_transport(case.hid);
        let err = d.command(&spi_request(0)).unwrap_err();
        assert!(err.to_string().contains(case.want), "{}: {err}", case.name);
        if let Some(msg) = case.wraps {
            assert!(wraps(&err, msg), "{}: {err} should wrap {msg:?}", case.name);
        }
    }
}

#[test]
fn command_times_out_on_would_block() {
    let cases = [
        (
            "write",
            ScriptedHid::new(vec![step(Err(eagain()))], Vec::new()),
        ),
        ("read", ScriptedHid::reads(vec![step(Err(eagain()))])),
    ];
    for (name, hid) in cases {
        let mut d = Device::from_transport(hid);
        // Go uses 1 ns; zero makes the already-expired deadline deterministic.
        d.command_timeout = Duration::ZERO;
        let result = d.command(&spi_request(0));
        assert!(
            matches!(result, Err(Error::CommandTimeout)),
            "{name}: {result:?}"
        );
    }
}

#[test]
fn command_retries_would_block_until_deadline() {
    let hid = ScriptedHid::new(
        vec![step(Err(eagain())), step(Err(eagain()))],
        vec![step(Err(eagain())), response_step(CMD_SPI_TRANSFER)],
    );
    let mut d = Device::from_transport(hid.clone());
    d.command(&spi_request(0)).expect("command");
    assert_eq!(
        hid.script().writes.len(),
        3,
        "write retried after each EAGAIN"
    );
}

#[test]
fn command_times_out_when_device_stops_responding() {
    let mut d = Device::from_transport(SilentHid);
    d.command_timeout = Duration::from_millis(2);
    let start = Instant::now();
    let result = d.command(&spi_request(0));
    assert!(matches!(result, Err(Error::CommandTimeout)), "{result:?}");
    assert!(start.elapsed() >= Duration::from_millis(2));
}

// --- close ---

#[test]
fn close() {
    let mut d = Device::from_transport(SilentHid);
    d.hid = None;
    d.close().expect("close without a handle");

    let hid = ScriptedHid::default();
    hid.script().close_err = Some(injected("close failed"));
    d.hid = Some(Box::new(hid.clone()));
    let err = d.close().unwrap_err();
    assert!(wraps(&err, "close failed"), "{err}");
    d.close().expect("second close");
    drop(d);
    assert_eq!(hid.script().close_calls, 1);
}

#[test]
fn drop_closes_once() {
    let hid = ScriptedHid::default();
    drop(Device::from_transport(hid.clone()));
    assert_eq!(hid.script().close_calls, 1);
}

#[test]
fn closed_device_rejects_commands() {
    let mut d = Device::from_transport(ScriptedHid::default());
    d.close().expect("close");
    assert!(matches!(d.transfer(&[1]), Err(Error::Closed)));
    assert!(matches!(d.set_gpio(1, true), Err(Error::Closed)));
    assert!(matches!(
        d.configure(DEFAULT_SPI_CONFIG, &[]),
        Err(Error::Closed)
    ));
    // Argument checks still come first.
    assert!(matches!(d.set_gpio(9, true), Err(Error::InvalidPin(9))));
}

#[test]
fn device_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<Device>();
}

// --- transfer ---

#[test]
fn transfer_stalled() {
    let (mut d, requests) = hooked(|req| {
        let mut resp = echo(req)?;
        resp[1] = SPI_STATUS_IN_PROGRESS;
        Ok(resp)
    });
    d.last_tx_bytes = Some(1);

    let result = d.transfer(&[0x42]);
    assert!(matches!(result, Err(Error::TransferStalled)), "{result:?}");
    assert_eq!(requests_of(&requests).len(), MAX_NO_PROGRESS_POLLS);
}

#[test]
fn transfer_resets_no_progress_after_data() {
    let mut commands = 0;
    let (mut d, _) = hooked(move |req| {
        commands += 1;
        let mut resp = echo(req)?;
        if commands == MAX_NO_PROGRESS_POLLS {
            resp[1] = SPI_STATUS_OK;
            resp[2] = 2;
            resp[4..6].copy_from_slice(&[0xAA, 0xBB]);
        } else {
            resp[1] = SPI_STATUS_IN_PROGRESS;
        }
        Ok(resp)
    });
    d.last_tx_bytes = Some(2);

    assert_eq!(d.transfer(&[1, 2]).expect("transfer"), [0xAA, 0xBB]);
}

#[test]
fn transfer_programs_size_only_when_it_changes_and_uses_default_config() {
    let (mut d, requests) = hooked(|req| {
        let mut resp = echo(req)?;
        if req[0] == CMD_SPI_TRANSFER {
            let n = usize::from(req[1]);
            resp[2] = req[1];
            resp[4..4 + n].copy_from_slice(&req[4..4 + n]);
        }
        Ok(resp)
    });

    for _ in 0..2 {
        assert_eq!(d.transfer(&[0x11, 0x22]).expect("transfer"), [0x11, 0x22]);
    }
    let requests = requests_of(&requests);
    let opcodes: Vec<u8> = requests.iter().map(|req| req[0]).collect();
    assert_eq!(
        opcodes,
        [CMD_SET_SPI_SETTINGS, CMD_SPI_TRANSFER, CMD_SPI_TRANSFER],
        "settings then two transfers"
    );
    assert_eq!(requests[0], build_spi_settings(DEFAULT_SPI_CONFIG, 2));
}

#[test]
fn transfer_accumulates_reports_with_drain_request() {
    let mut commands = 0;
    let (mut d, requests) = hooked(move |req| {
        commands += 1;
        let mut resp = echo(req)?;
        resp[2] = 2;
        let data = if commands == 1 { [1, 2] } else { [3, 4] };
        resp[4..6].copy_from_slice(&data);
        Ok(resp)
    });
    d.last_tx_bytes = Some(4);

    assert_eq!(d.transfer(&[9, 8, 7, 6]).expect("transfer"), [1, 2, 3, 4]);
    let lengths: Vec<u8> = requests_of(&requests).iter().map(|req| req[1]).collect();
    assert_eq!(lengths, [4, 0], "data, then a drain request");
}

#[test]
fn transfer_ok_with_no_data_stalls() {
    let (mut d, requests) = hooked(|_| Ok(report(&[CMD_SPI_TRANSFER, SPI_STATUS_OK])));
    d.last_tx_bytes = Some(1);

    let result = d.transfer(&[1]);
    assert!(matches!(result, Err(Error::TransferStalled)), "{result:?}");
    assert_eq!(requests_of(&requests).len(), MAX_NO_PROGRESS_POLLS);
}

#[test]
fn transfer_errors() {
    struct Case {
        name: &'static str,
        last_tx_bytes: Option<usize>,
        response: io::Result<Report>,
        check: fn(&Error) -> bool,
        want: &'static str,
    }
    let cases = [
        Case {
            name: "settings issue",
            last_tx_bytes: None,
            response: Err(injected("issue failed")),
            check: |err| wraps(err, "issue failed"),
            want: "issue failed",
        },
        Case {
            name: "transfer issue",
            last_tx_bytes: Some(1),
            response: Err(injected("issue failed")),
            check: |err| wraps(err, "issue failed"),
            want: "issue failed",
        },
        Case {
            name: "invalid status",
            last_tx_bytes: Some(1),
            response: Ok(report(&[CMD_SPI_TRANSFER, 0x55])),
            check: |err| matches!(err, Error::SpiStatus(0x55)),
            want: "status 0x55",
        },
        Case {
            name: "invalid count",
            last_tx_bytes: Some(1),
            response: Ok(report(&[
                CMD_SPI_TRANSFER,
                SPI_STATUS_OK,
                MAX_TRANSFER as u8 + 1,
            ])),
            check: |err| matches!(err, Error::InvalidReceivedCount(61)),
            want: "reports 61 received bytes",
        },
        Case {
            name: "bus busy",
            last_tx_bytes: Some(1),
            response: Ok(report(&[CMD_SPI_TRANSFER, SPI_STATUS_BUS_BUSY])),
            check: |err| matches!(err, Error::BusBusy),
            want: "SPI bus busy",
        },
    ];
    for case in cases {
        let response = case.response;
        let (mut d, _) = hooked(move |_| match &response {
            Ok(resp) => Ok(*resp),
            Err(err) => Err(io::Error::new(err.kind(), err.to_string())),
        });
        d.last_tx_bytes = case.last_tx_bytes;
        let err = d.transfer(&[1]).unwrap_err();
        assert!((case.check)(&err), "{}: {err}", case.name);
        assert!(err.to_string().contains(case.want), "{}: {err}", case.name);
    }
}

#[test]
fn transfer_rejects_bounds_without_issuing() {
    let (mut d, _) = hooked(|_| panic!("invalid transfer issued a command"));
    for size in [0, MAX_TRANSFER + 1] {
        let result = d.transfer(&vec![0; size]);
        assert!(
            matches!(result, Err(Error::InvalidTransferLength(n)) if n == size),
            "length {size}: {result:?}"
        );
    }
}

// --- configure / set_gpio ---

#[test]
fn configure_defaults_and_initializes_state() {
    let (mut d, requests) = hooked(echo);
    d.gpio_values = 0xFFFF;
    let unset = SpiConfig {
        bit_rate_hz: 0,
        mode: 0,
    };
    d.configure(unset, &[1, 8]).expect("configure");

    assert_eq!(
        requests_of(&requests),
        [
            build_chip_settings((1 << 1) | (1 << 8)),
            build_spi_settings(DEFAULT_SPI_CONFIG, 1)
        ]
    );
    assert_eq!(d.cfg, Some(DEFAULT_SPI_CONFIG));
    assert_eq!(d.last_tx_bytes, Some(1));
    assert_eq!(d.gpio_values, 0);
}

#[test]
fn configure_keeps_explicit_config() {
    let (mut d, requests) = hooked(echo);
    let cfg = SpiConfig {
        bit_rate_hz: 3_000_000,
        mode: 3,
    };
    d.configure(cfg, &[]).expect("configure");
    assert_eq!(requests_of(&requests)[1], build_spi_settings(cfg, 1));
    assert_eq!(d.spi_config(), cfg);
}

#[test]
fn configure_rejects_pins() {
    for pin in [0, 9] {
        let (mut d, _) = hooked(|_| panic!("invalid pin issued a command"));
        let result = d.configure(DEFAULT_SPI_CONFIG, &[pin]);
        assert!(
            matches!(result, Err(Error::InvalidOutputPin(p)) if p == pin),
            "pin {pin}: {result:?}"
        );
    }
}

#[test]
fn configure_propagates_failures() {
    for fail_call in [1, 2] {
        let mut calls = 0;
        let (mut d, requests) = hooked(move |req| {
            calls += 1;
            if calls == fail_call {
                return Err(injected("issue failed"));
            }
            echo(req)
        });
        let err = d.configure(DEFAULT_SPI_CONFIG, &[]).unwrap_err();
        assert!(wraps(&err, "issue failed"), "call {fail_call}: {err}");
        assert_eq!(requests_of(&requests).len(), fail_call);
        assert_eq!(d.cfg, None, "state unchanged after a failure");
    }
}

#[test]
fn set_gpio_preserves_pins_and_propagates_errors() {
    let mut calls = 0;
    let (mut d, requests) = hooked(move |req| {
        calls += 1;
        if calls == 3 {
            return Err(injected("issue failed"));
        }
        echo(req)
    });
    d.set_gpio(1, true).expect("GP1 high");
    d.set_gpio(2, true).expect("GP2 high");
    let err = d.set_gpio(1, false).unwrap_err();
    assert!(wraps(&err, "issue failed"), "{err}");
    assert_eq!(
        requests_of(&requests),
        [
            build_gpio_values(1 << 1),
            build_gpio_values((1 << 1) | (1 << 2)),
            build_gpio_values(1 << 2)
        ],
        "GPIO requests must preserve other pin values"
    );
    for pin in [0, 9] {
        let result = d.set_gpio(pin, true);
        assert!(
            matches!(result, Err(Error::InvalidPin(p)) if p == pin),
            "pin {pin}: {result:?}"
        );
    }
}

// --- the hidraw transport over a socket (no hardware) ---

/// A device over the real hidraw transport, backed by one end of a datagram
/// socket pair; the other end plays the MCP2210.
fn socket_device() -> (Device, UnixDatagram) {
    let (host, chip) = UnixDatagram::pair().expect("socket pair");
    host.set_nonblocking(true).expect("non-blocking");
    let hidraw = Hidraw::from_file(File::from(OwnedFd::from(host)));
    (Device::from_transport(hidraw), chip)
}

/// Answers `count` commands like an MCP2210 whose SPI MISO echoes MOSI, after
/// queueing a stale response as an aborted session would. Returns the raw
/// reports received.
fn emulate_chip(chip: UnixDatagram, count: usize) -> thread::JoinHandle<Vec<Vec<u8>>> {
    thread::spawn(move || {
        chip.send(&report(&[CMD_SET_GPIO_VALUES]))
            .expect("send stale");
        let mut received = Vec::new();
        for _ in 0..count {
            let mut buf = [0; 2 * REPORT_LEN];
            let n = chip.recv(&mut buf).expect("recv");
            let req = &buf[1..=REPORT_LEN];
            let mut resp = report(&[req[0]]);
            if req[0] == CMD_SPI_TRANSFER {
                let len = usize::from(req[1]);
                resp[2] = req[1];
                resp[4..4 + len].copy_from_slice(&req[4..4 + len]);
            }
            chip.send(&resp).expect("send");
            received.push(buf[..n].to_vec());
        }
        received
    })
}

#[test]
fn hidraw_transport_round_trip() {
    let (mut d, chip) = socket_device();
    let emulator = emulate_chip(chip, 2);

    assert_eq!(d.transfer(&[1, 2, 3]).expect("transfer"), [1, 2, 3]);
    let received = emulator.join().expect("emulator");
    assert_eq!(received.len(), 2);
    assert!(
        received
            .iter()
            .all(|r| r.len() == REPORT_LEN + 1 && r[0] == 0)
    );
    assert_eq!(received[0][1..], build_spi_settings(DEFAULT_SPI_CONFIG, 3));
    assert_eq!(received[1][1..], build_spi_transfer(&[1, 2, 3]));
    d.close().expect("close");
}

#[test]
fn hidraw_transport_times_out_silent_device() {
    let (mut d, _chip) = socket_device();
    d.command_timeout = Duration::from_millis(30);
    let start = Instant::now();
    let result = d.set_gpio(1, true);
    assert!(matches!(result, Err(Error::CommandTimeout)), "{result:?}");
    assert!(start.elapsed() >= Duration::from_millis(30));
}

#[test]
fn open_reports_path_and_os_error() {
    let path = "/dev/bleriot-mcp2210-test-missing";
    match Device::open(path) {
        Err(Error::Open { path: p, error }) => {
            assert_eq!(p, path);
            assert_eq!(error.kind(), io::ErrorKind::NotFound);
        }
        other => panic!("open {path}: {other:?}"),
    }
}

#[test]
fn open_dev_path_without_mcp2210_fails_on_first_command() {
    // /dev/null accepts the write and reads as end-of-file at once.
    let mut d = Device::open("/dev/null").expect("open /dev/null");
    let result = d.set_gpio(1, true);
    assert!(matches!(result, Err(Error::ShortResponse(0))), "{result:?}");
    d.close().expect("close");
}
