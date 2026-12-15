//! Byte-exact register traffic against a trace of the TinyGo driver
//! `pan211x/v1.0.2` (github.com/burgrp/tinygo-drivers).
//!
//! The deployed nodes run that driver. The same register traffic gives the
//! same radio configuration, so the driver must match the trace byte for byte
//! to stay compatible with those nodes.
//!
//! `data/tinygo-pan211x-v1.0.2.golden` holds the trace; its header describes
//! the model. Every section is replayed here with the same inputs on two
//! backends:
//!
//! - [`FakeRegisters`], which records each access as the model describes, for
//!   all sections;
//! - the firmware stack, [`pan211x::SpiRegisters`] over [`bb_spi::Master`] on
//!   simulated PAN211x pins, for the sections without injected bus failures.
//!   The simulated slave decodes the bit stream into the same trace lines.
//!
//! The result lines of the trace hold the error messages of the TinyGo driver.
//! [`trace_error`] gives that text for each [`Error`].

mod support;

use std::fmt::Display;

use pan211x::{Config, Error, Pan211x, Registers, SerialInterface, SpreadFactor, dump_state};
use support::{ERR, FakeClock, FakeRegisters, Script, Shared, hex, shared, sim_registers};

const GOLDEN: &str = include_str!("data/tinygo-pan211x-v1.0.2.golden");

/// Golden sections as (name, body), in file order.
fn sections() -> Vec<(&'static str, String)> {
    let mut sections: Vec<(&str, String)> = Vec::new();
    for line in GOLDEN.lines() {
        if let Some(name) = line.strip_prefix("== ") {
            sections.push((name, String::new()));
        } else if let Some((_, body)) = sections.last_mut() {
            body.push_str(line);
            body.push('\n');
        }
    }
    for (_, body) in &mut sections {
        body.truncate(body.trim_end().len());
        body.push('\n');
    }
    sections
}

/// Whether a section injects no bus failure, so the SPI simulation can run it.
fn without_bus_failures(body: &str) -> bool {
    body.lines()
        .filter(|line| line.starts_with("@ "))
        .all(|line| line.contains(" fail=- ") && !line.contains('!'))
}

/// Panics with the first differing line and its context.
fn assert_same(name: &str, backend: &str, expected: &str, actual: &str) {
    if expected == actual {
        return;
    }
    let exp: Vec<&str> = expected.lines().collect();
    let act: Vec<&str> = actual.lines().collect();
    let at = exp
        .iter()
        .zip(&act)
        .position(|(e, a)| e != a)
        .unwrap_or(exp.len().min(act.len()));
    let from = at.saturating_sub(5);
    panic!(
        "{backend}: section {name} differs at line {}\n--- trace\n{}\n--- driver\n{}",
        at + 1,
        exp[from..exp.len().min(at + 5)].join("\n"),
        act[from..act.len().min(at + 5)].join("\n"),
    );
}

/// The text that the golden trace records for `e`: the error message of the
/// TinyGo driver, or the bus error itself.
fn trace_error<E: Display>(e: &Error<E>) -> String {
    let message = match e {
        Error::PayloadTooLarge => "payload too large",
        Error::Timeout => "radio timeout",
        Error::Calibration => "calibration failed",
        Error::NoDevice => "no device",
        Error::InvalidChannel => "invalid channel",
        Error::InvalidPipe => "invalid pipe index",
        Error::Bus(e) => return e.to_string(),
    };
    message.to_string()
}

/// The `si` value of an `init` call line in the trace.
fn si_number(si: SerialInterface) -> u8 {
    match si {
        SerialInterface::Spi3W => 0,
        SerialInterface::Spi4W => 1,
        SerialInterface::I2c => 2,
    }
}

struct Harness<R> {
    st: Shared,
    drv: Pan211x<R, FakeClock>,
    out: String,
}

const SETUP_SCRIPT: Script = &[
    (0x04, &[0x01, 0x40]),
    (0x70, &[0x40]),
    (0x7f, &[0x80]),
    (0x6d, &[0x80]),
];

const INIT_SCRIPT: Script = &[
    (0x04, &[0x51, 0x9a]),
    (0x70, &[0x00, 0x40]),
    (0x7f, &[0x00, 0x80, 0x00, 0x00, 0x80]),
    (0x6d, &[0x7f, 0x80]),
];

const S8: SpreadFactor = SpreadFactor::S8;
const S2: SpreadFactor = SpreadFactor::S2;
const SPI3W: SerialInterface = SerialInterface::Spi3W;
const SPI4W: SerialInterface = SerialInterface::Spi4W;
const I2C: SerialInterface = SerialInterface::I2c;
const DST: [u8; 4] = [0xC0, 0xFF, 0xEE, 0x01];

fn seq(n: usize, start: u8) -> Vec<u8> {
    (0..n).map(|i| start.wrapping_add(i as u8)).collect()
}

impl<R> Harness<R>
where
    R: Registers,
    R::Error: Display,
{
    fn new(st: Shared, registers: R) -> Self {
        Self {
            drv: Pan211x::new(registers, FakeClock(st.clone())),
            st,
            out: String::new(),
        }
    }

    fn emit(&mut self, line: &str) {
        self.out.push_str(line);
        self.out.push('\n');
    }

    fn flush(&mut self) {
        let trace = self.st.borrow_mut().take_trace();
        for line in trace {
            self.emit(&line);
        }
    }

    fn result(&mut self, result: Result<(), Error<R::Error>>) {
        self.flush();
        match result {
            Ok(()) => self.emit("= ok"),
            Err(e) => self.emit(&format!("= err {}", trace_error(&e))),
        }
    }

    fn configure(&mut self, access_us: u64, fail: &[usize], script: Script) {
        let line = self.st.borrow_mut().configure(access_us, fail, script);
        self.emit(&line);
    }

    /// Runs a silent, successful init so the driver knows its payload length.
    fn setup_init(&mut self, payload_len: u8) {
        self.emit(&format!("# setup init len={payload_len}"));
        {
            let mut st = self.st.borrow_mut();
            st.set_record(false);
            st.configure(100, &[], SETUP_SCRIPT);
        }
        let result = self.drv.init(&Config {
            payload_len,
            ..Default::default()
        });
        self.st.borrow_mut().set_record(true);
        result.unwrap();
    }

    fn init(&mut self, spread_factor: SpreadFactor, payload_len: u8, si: SerialInterface) {
        self.emit(&format!(
            "> init sf={} len={payload_len} si={}",
            spread_factor.as_u8(),
            si_number(si)
        ));
        let result = self.drv.init(&Config {
            spread_factor,
            payload_len,
            serial_interface: si,
        });
        self.result(result);
    }

    fn set_channel_rf(&mut self, rf_ch: u8, seed: u8) {
        self.emit(&format!("> set_channel_rf {rf_ch} {seed}"));
        let result = self.drv.set_channel_rf(rf_ch, seed);
        self.result(result);
    }

    fn set_channel_ble(&mut self, ch: u8) {
        self.emit(&format!("> set_channel_ble {ch}"));
        let result = self.drv.set_channel_ble(ch);
        self.result(result);
    }

    fn enable_rx_address(&mut self, pipe: u8, addr: [u8; 4]) {
        self.emit(&format!("> enable_rx_address {pipe} {}", hex(&addr)));
        let result = self.drv.enable_rx_address(pipe, addr);
        self.result(result);
    }

    fn disable_rx_address(&mut self, pipe: u8) {
        self.emit(&format!("> disable_rx_address {pipe}"));
        let result = self.drv.disable_rx_address(pipe);
        self.result(result);
    }

    fn send(&mut self, dst: [u8; 4], payload: &[u8]) {
        self.emit(&format!("> send {} [{}]", hex(&dst), hex(payload)));
        let result = self.drv.send(dst, payload);
        self.result(result);
    }

    fn receive(&mut self, buf_len: usize) {
        self.emit(&format!("> receive {buf_len}"));
        let mut buf = vec![0; buf_len];
        let received = self.drv.receive(&mut buf);
        self.flush();
        match received {
            Some(n) => self.emit(&format!("= some {n} [{}]", hex(&buf[..n]))),
            None => self.emit("= none 0"),
        }
    }

    fn dump(&mut self) {
        self.emit("> dump_state");
        let mut text = String::new();
        dump_state(self.drv.registers_mut(), &mut text).unwrap();
        self.out.push_str(&text);
        self.emit("-- reads");
        self.flush();
        self.emit("= done");
    }
}

/// Replays the calls of golden section `name`.
fn run<R>(name: &str, h: &mut Harness<R>)
where
    R: Registers,
    R::Error: Display,
{
    let payload = seq(13, 0x01);
    match name {
        // ── Init ──
        "init_s8_spi3w" => {
            h.configure(100, &[], INIT_SCRIPT);
            h.init(S8, 13, SPI3W);
        }
        "init_s2_spi3w" => {
            h.configure(100, &[], SETUP_SCRIPT);
            h.init(S2, 13, SPI3W);
        }
        "init_s8_spi4w" => {
            h.configure(100, &[], SETUP_SCRIPT);
            h.init(S8, 32, SPI4W);
        }
        "init_s2_i2c" => {
            h.configure(100, &[], SETUP_SCRIPT);
            h.init(S2, 0, I2C);
        }
        "init_no_device_ff" => {
            h.configure(100, &[], &[(0x04, &[0xff])]);
            h.init(S8, 13, SPI3W);
        }
        "init_no_device_00" => {
            h.configure(100, &[], &[(0x04, &[0x00, 0x9a])]);
            h.init(S8, 13, SPI3W);
        }
        "init_otp_read_error" => {
            h.configure(100, &[], &[(0x04, &[0x01, ERR])]);
            h.init(S8, 13, SPI3W);
        }
        "init_first_write_error" => {
            h.configure(100, &[1], SETUP_SCRIPT);
            h.init(S8, 13, SPI3W);
        }
        "init_pkt_ext_write_error" => {
            h.configure(100, &[36], SETUP_SCRIPT);
            h.init(S2, 13, SPI3W);
        }
        "init_cal_vco_timeout" => {
            h.configure(1000, &[], &[(0x04, &[0x01, 0x40]), (0x70, &[0x00])]);
            h.init(S8, 13, SPI3W);
        }
        "init_cal_vco_done_at_deadline" => {
            h.configure(
                1000,
                &[],
                &[
                    (0x04, &[0x01, 0x40]),
                    (0x70, &[0x00, 0x00, 0x00, 0x00, 0x40]),
                    (0x7f, &[0x80]),
                    (0x6d, &[0x80]),
                ],
            );
            h.init(S8, 13, SPI3W);
        }
        "init_cal_freq_timeout" => {
            h.configure(
                1000,
                &[],
                &[(0x04, &[0x01, 0x40]), (0x70, &[0x40]), (0x7f, &[0x00])],
            );
            h.init(S8, 13, SPI3W);
        }
        "init_cal_phase1_read_error" => {
            h.configure(
                100,
                &[],
                &[
                    (0x04, &[0x01, 0x40]),
                    (0x70, &[0x40]),
                    (0x7f, &[0x80]),
                    (0x6d, &[ERR]),
                ],
            );
            h.init(S8, 13, SPI3W);
        }
        "init_cal_phase2_timeout" => {
            h.configure(
                1000,
                &[],
                &[
                    (0x04, &[0x01, 0x40]),
                    (0x70, &[0x40]),
                    (0x7f, &[0x80, 0x00]),
                    (0x6d, &[0x80]),
                ],
            );
            h.init(S8, 13, SPI3W);
        }
        "init_final_rx_write_error" => {
            h.configure(100, &[74], SETUP_SCRIPT);
            h.init(S8, 13, SPI3W);
        }

        // ── Channels ──
        "set_channel_rf" => {
            h.configure(100, &[], &[]);
            h.set_channel_rf(49, 49);
            h.set_channel_rf(0, 0);
            h.set_channel_rf(83, 0xff);
            h.set_channel_rf(84, 0);
            h.set_channel_rf(255, 1);
        }
        "set_channel_rf_write_error" => {
            h.configure(100, &[2], &[]);
            h.set_channel_rf(49, 49);
            h.configure(100, &[6], &[]);
            h.set_channel_rf(49, 49);
        }
        "set_channel_ble" => {
            h.configure(100, &[], &[]);
            for ch in 0..=40 {
                h.set_channel_ble(ch);
            }
            h.set_channel_ble(255);
        }

        // ── RX pipes ──
        "enable_rx_address" => {
            h.configure(100, &[], &[(0x1f, &[0x00, 0x01, 0xc3, 0x07, 0x0f, 0x1f])]);
            h.enable_rx_address(0, [0x11, 0x22, 0x33, 0x44]);
            h.enable_rx_address(1, [0x55, 0x66, 0x77, 0x88]);
            h.enable_rx_address(2, [0x99, 0xaa, 0xbb, 0xcc]);
            h.enable_rx_address(3, [0xdd, 0xee, 0xff, 0x00]);
            h.enable_rx_address(4, [0x01, 0x02, 0x03, 0x04]);
            h.enable_rx_address(5, [0x05, 0x06, 0x07, 0x08]);
            h.enable_rx_address(6, [0x09, 0x0a, 0x0b, 0x0c]);
            h.enable_rx_address(255, [0; 4]);
        }
        "enable_rx_address_errors" => {
            h.configure(100, &[], &[(0x1f, &[ERR])]);
            h.enable_rx_address(0, [0x11, 0x22, 0x33, 0x44]);
            h.configure(100, &[3], &[]);
            h.enable_rx_address(1, [0x55, 0x66, 0x77, 0x88]);
            h.configure(100, &[4], &[]);
            h.enable_rx_address(4, [0x01, 0x02, 0x03, 0x04]);
        }
        "disable_rx_address" => {
            h.configure(100, &[], &[(0x1f, &[0x3f, 0xff, 0x00])]);
            h.disable_rx_address(0);
            h.disable_rx_address(5);
            h.disable_rx_address(3);
            h.disable_rx_address(6);
        }
        "disable_rx_address_write_error" => {
            h.configure(100, &[3], &[]);
            h.disable_rx_address(1);
        }

        // ── Send ──
        "send_ok" => {
            h.setup_init(13);
            h.configure(100, &[], &[(0x73, &[0x00, 0x00, 0x80])]);
            h.send(DST, &payload);
        }
        "send_sizes" => {
            h.setup_init(13);
            h.configure(100, &[], &[(0x73, &[0x80])]);
            h.send([0x01, 0x02, 0x03, 0x04], &[]);
            h.send(DST, &seq(14, 0x01));
            h.send(DST, &seq(1, 0x42));
        }
        "send_without_init" => {
            h.configure(100, &[], &[(0x73, &[0x80])]);
            h.send(DST, &[]);
            h.send(DST, &seq(1, 0x42));
        }
        "send_tx_timeout" => {
            h.setup_init(13);
            h.configure(1000, &[], &[(0x73, &[0x00])]);
            h.send(DST, &payload);
        }
        "send_tx_done_at_deadline" => {
            h.setup_init(13);
            h.configure(
                1000,
                &[],
                &[(
                    0x73,
                    &[0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80],
                )],
            );
            h.send(DST, &payload);
        }
        "send_tx_read_error" => {
            h.setup_init(13);
            h.configure(100, &[], &[(0x73, &[ERR])]);
            h.send(DST, &payload);
        }
        "send_rx_restore_error" => {
            h.setup_init(13);
            h.configure(100, &[13], &[(0x73, &[0x80])]);
            h.send(DST, &payload);
        }
        "send_tx_timeout_rx_error" => {
            h.setup_init(13);
            h.configure(1000, &[22], &[(0x73, &[0x00])]);
            h.send(DST, &payload);
        }
        "send_write_errors" => {
            h.setup_init(13);
            h.configure(100, &[3], &[(0x73, &[0x80])]);
            h.send(DST, &payload);
            h.configure(100, &[7], &[(0x73, &[0x80])]);
            h.send(DST, &payload);
        }

        // ── Receive ──
        "receive" => {
            h.configure(
                100,
                &[],
                &[
                    (0x73, &[0x00, 0x01, 0xfe, 0x01, 0x01, 0x01]),
                    (0x77, &[0x05, 0x20, 0x00, 0xff]),
                ],
            );
            h.receive(16);
            h.receive(16);
            h.receive(16);
            h.receive(13);
            h.receive(16);
            h.receive(300);
        }
        "receive_errors" => {
            h.configure(100, &[], &[(0x73, &[ERR, 0x01]), (0x77, &[ERR, 0x05])]);
            h.receive(16);
            h.receive(16);
            let pending: Script = &[(0x73, &[0x01]), (0x77, &[0x05])];
            h.configure(100, &[3], pending);
            h.receive(16);
            h.configure(100, &[4], pending);
            h.receive(16);
            h.configure(100, &[1], pending);
            h.receive(16);
        }

        // ── DumpState ──
        "dump_typical" => {
            h.configure(
                100,
                &[],
                &[
                    (0x02, &[0x76]),
                    (0x04, &[0x83]),
                    (0x07, &[0xfc]),
                    (0x08, &[0xb2]),
                    (0x1f, &[0x01]),
                    (0x39, &[0x31]),
                    (0x09, &[0x0d]),
                    (0x0a, &[0x0d]),
                    (0x36, &[0x45]),
                    (0x2a, &[0x40]),
                    (0x73, &[0x81]),
                    (0x0b, &[0x7f]),
                    (0x74, &[0x70]),
                    (0x77, &[0x0d]),
                ],
            );
            h.dump();
        }
        "dump_variants" => {
            // STATE, SPI_CFG, WMODE_CFG0, WMODE_CFG1, RXPIPE_CFG, RF_CHANNEL_CFG,
            // RXPLLEN, TXPLLEN, RF_DATARATE, TRXMODE, RFIRQFLG, RFIRQ_CFG,
            // STATUS0, STATUS3.
            const REGS: [u8; 14] = [
                0x02, 0x04, 0x07, 0x08, 0x1f, 0x39, 0x09, 0x0a, 0x36, 0x2a, 0x73, 0x0b, 0x74, 0x77,
            ];
            for values in [
                [
                    0x99, 0x00, 0x45, 0x4d, 0x2a, 0x00, 0x00, 0x20, 0x75, 0xb1, 0x00, 0x00, 0xa3,
                    0x00,
                ],
                [
                    0x74, 0x7f, 0x96, 0x31, 0xff, 0x53, 0xff, 0x01, 0x55, 0x60, 0xff, 0x24, 0x10,
                    0xff,
                ],
                [
                    0x75, 0x80, 0x20, 0x03, 0xc0, 0xff, 0x80, 0x7f, 0x65, 0x21, 0x5a, 0xa5, 0xff,
                    0x80,
                ],
            ] {
                let script: Vec<[i16; 1]> = values.iter().map(|&v| [v]).collect();
                let script: Vec<(u8, &[i16])> = REGS
                    .iter()
                    .zip(&script)
                    .map(|(&reg, v)| (reg, &v[..]))
                    .collect();
                h.configure(100, &[], &script);
                h.dump();
            }
            h.configure(
                100,
                &[],
                &[(0x02, &[0x21]), (0x07, &[0x10]), (0x2a, &[0x01])],
            );
            h.dump();
            h.configure(100, &[], &[(0x02, &[0x04])]);
            h.dump();
        }
        "dump_read_errors" => {
            h.configure(
                100,
                &[],
                &[
                    (0x02, &[ERR]),
                    (0x04, &[0x83]),
                    (0x07, &[ERR]),
                    (0x08, &[0xb2]),
                    (0x1f, &[0x01]),
                    (0x39, &[ERR]),
                    (0x09, &[0x0d]),
                    (0x0a, &[ERR]),
                    (0x36, &[0x45]),
                    (0x2a, &[0x40]),
                    (0x73, &[ERR]),
                    (0x0b, &[0x7f]),
                    (0x74, &[0x70]),
                    (0x77, &[ERR]),
                ],
            );
            h.dump();
            h.configure(100, &[], &[(0x09, &[ERR]), (0x0a, &[0x0d])]);
            h.dump();
        }
        _ => panic!("no scenario for golden section {name}"),
    }
}

#[test]
fn golden_file_covers_all_scenarios() {
    let names: Vec<&str> = sections().iter().map(|&(name, _)| name).collect();
    assert_eq!(names.len(), 36, "{names:?}");
}

#[test]
fn traffic_matches_golden_trace_with_fake_registers() {
    for (name, expected) in sections() {
        let st = shared();
        let mut h = Harness::new(st.clone(), FakeRegisters(st.clone()));
        run(name, &mut h);
        assert_same(name, "FakeRegisters", &expected, &h.out);
    }
}

#[test]
fn traffic_matches_golden_trace_through_spi_master_and_pins() {
    let mut compared = Vec::new();
    for (name, expected) in sections() {
        if !without_bus_failures(&expected) {
            continue;
        }
        let st = shared();
        let mut h = Harness::new(st.clone(), sim_registers(&st));
        run(name, &mut h);
        assert_eq!(
            st.borrow().violations(),
            [] as [String; 0],
            "section {name}"
        );
        assert_same(name, "SpiRegisters", &expected, &h.out);
        compared.push(name);
    }
    // Every scenario family runs on the pin-level simulation.
    for family in [
        "init_",
        "set_channel",
        "enable_rx",
        "disable_rx",
        "send_",
        "receive",
        "dump_",
    ] {
        assert!(
            compared.iter().any(|name| name.starts_with(family)),
            "{family} not covered: {compared:?}"
        );
    }
}
