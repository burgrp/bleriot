//! Test doubles for the integration tests.
//!
//! - [`FakeRegisters`] implements the model in the header of the golden trace:
//!   scripted reads, failure injection by access number, and one trace line
//!   per access.
//! - [`FakeClock`] shares the fake's timeline. Each register access costs
//!   `access_us`, a delay advances time, and both delays and yields are traced.
//! - [`SimSck`], [`SimData`], and [`SimCs`] are pins wired to a simulated
//!   PAN211x 3-wire SPI slave. The slave decodes the bit stream into the same
//!   trace lines and records protocol violations.
#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::convert::Infallible;
use std::fmt::{self, Write as _};
use std::rc::Rc;

use pan211x::regs::TRX_FIFO;
use pan211x::{Clock, Registers, SpiRegisters};

/// Script entry for a read that fails. It lies outside the `u8` range of
/// register values.
pub const ERR: i16 = -1;

/// Scripted read values per register. The last value repeats.
pub type Script<'a> = &'a [(u8, &'a [i16])];

/// Formats bytes as lowercase hex digits without separators.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// Shared state of the fakes: script, failure plan, timeline, and trace.
#[derive(Default)]
pub struct State {
    script: BTreeMap<u8, VecDeque<i16>>,
    fail: BTreeSet<usize>,
    access_us: u64,
    now_us: u64,
    accesses: usize,
    record: bool,
    trace: Vec<String>,
    sim: Sim,
}

pub type Shared = Rc<RefCell<State>>;

pub fn shared() -> Shared {
    Rc::new(RefCell::new(State {
        record: true,
        ..State::default()
    }))
}

impl State {
    /// Replaces the access cost, failure plan, and read script, and restarts
    /// access numbering. Returns the canonical `@` line.
    pub fn configure(&mut self, access_us: u64, fail: &[usize], script: Script) -> String {
        self.access_us = access_us;
        self.accesses = 0;
        self.fail = fail.iter().copied().collect();
        self.script = script
            .iter()
            .map(|&(reg, values)| (reg, values.iter().copied().collect()))
            .collect();
        let fail_text = if fail.is_empty() {
            "-".to_string()
        } else {
            let fail: Vec<String> = fail.iter().map(usize::to_string).collect();
            fail.join(",")
        };
        let script_text = if self.script.is_empty() {
            "-".to_string()
        } else {
            let entries: Vec<String> = self
                .script
                .iter()
                .map(|(reg, values)| {
                    let values: Vec<String> = values
                        .iter()
                        .map(|&v| {
                            if v == ERR {
                                "!".into()
                            } else {
                                format!("{v:02x}")
                            }
                        })
                        .collect();
                    format!("{reg:02x}:{}", values.join(","))
                })
                .collect();
            entries.join(" ")
        };
        format!("@ access={access_us} fail={fail_text} script={script_text}")
    }

    pub fn set_record(&mut self, record: bool) {
        self.record = record;
    }

    pub fn take_trace(&mut self) -> Vec<String> {
        std::mem::take(&mut self.trace)
    }

    pub fn now_us(&self) -> u64 {
        self.now_us
    }

    /// Protocol violations seen by the simulated slave.
    pub fn violations(&self) -> &[String] {
        &self.sim.violations
    }

    /// Chip-select assertions seen by the simulated slave.
    pub fn cs_cycles(&self) -> usize {
        self.sim.cs_cycles
    }

    fn log(&mut self, line: String) {
        if self.record {
            self.trace.push(line);
        }
    }

    /// Counts an access, advances the clock, and reports whether it fails.
    fn access(&mut self) -> bool {
        self.accesses += 1;
        assert!(self.accesses <= 100_000, "runaway register access");
        self.now_us += self.access_us;
        self.fail.contains(&self.accesses)
    }

    /// Pops the next scripted value; the last one repeats; unscripted is 0.
    fn next(&mut self, reg: u8) -> i16 {
        match self.script.get_mut(&reg) {
            Some(values) if values.len() > 1 => values.pop_front().unwrap(),
            Some(values) => values.front().copied().unwrap_or(0),
            None => 0,
        }
    }
}

/// Bus error of [`FakeRegisters`]. It displays as `bus`, the bus error text of
/// the golden trace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BusError;

impl fmt::Display for BusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("bus")
    }
}

impl std::error::Error for BusError {}

/// Scripted, recording [`Registers`].
pub struct FakeRegisters(pub Shared);

impl Registers for FakeRegisters {
    type Error = BusError;

    fn read(&mut self, reg: u8) -> Result<u8, BusError> {
        let mut st = self.0.borrow_mut();
        if st.access() {
            st.log(format!("R {reg:02x} !"));
            return Err(BusError);
        }
        let v = st.next(reg);
        if v == ERR {
            st.log(format!("R {reg:02x} !"));
            return Err(BusError);
        }
        st.log(format!("R {reg:02x} {v:02x}"));
        Ok(u8::try_from(v).unwrap())
    }

    fn write(&mut self, reg: u8, value: u8) -> Result<(), BusError> {
        let mut st = self.0.borrow_mut();
        if st.access() {
            st.log(format!("W {reg:02x} {value:02x} !"));
            return Err(BusError);
        }
        st.log(format!("W {reg:02x} {value:02x}"));
        Ok(())
    }

    fn write_buffer(&mut self, reg: u8, data: &[u8]) -> Result<(), BusError> {
        let mut st = self.0.borrow_mut();
        if st.access() {
            st.log(format!("WB {reg:02x} [{}] !", hex(data)));
            return Err(BusError);
        }
        st.log(format!("WB {reg:02x} [{}]", hex(data)));
        Ok(())
    }

    fn read_buffer(&mut self, reg: u8, buf: &mut [u8]) -> Result<(), BusError> {
        let mut st = self.0.borrow_mut();
        if st.access() {
            st.log(format!("RB {reg:02x} {} !", buf.len()));
            return Err(BusError);
        }
        for (i, b) in buf.iter_mut().enumerate() {
            *b = fifo_byte(i);
        }
        st.log(format!("RB {reg:02x} [{}]", hex(buf)));
        Ok(())
    }
}

/// RX FIFO contents of both fakes: a0 a1 a2 ...
fn fifo_byte(index: usize) -> u8 {
    0xA0u8.wrapping_add(index as u8)
}

/// [`Clock`] on the shared timeline.
pub struct FakeClock(pub Shared);

impl Clock for FakeClock {
    fn now_us(&mut self) -> u64 {
        self.0.borrow().now_us
    }

    fn delay_us(&mut self, us: u32) {
        let mut st = self.0.borrow_mut();
        st.log(format!("S {us}"));
        st.now_us += u64::from(us);
    }

    fn yield_now(&mut self) {
        self.0.borrow_mut().log("Y".into());
    }
}

// ── Simulated PAN211x 3-wire SPI slave ───────────────────────────────────────

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    /// Shifting in the access byte.
    Command,
    /// Shifting in the data bytes of a register write.
    Write(u8),
    /// Driving the data bytes of a register read.
    Read(u8),
}

#[derive(Default)]
struct Sim {
    cs_low: bool,
    sck_high: bool,
    master_output: bool,
    master_level: bool,
    slave_driving: bool,
    slave_level: bool,
    phase: Phase,
    shift: u8,
    bits: u8,
    /// Bytes written by the master after the access byte.
    written: Vec<u8>,
    /// Value of a single-register read, fetched when the access byte arrives.
    read_value: u8,
    /// Bytes whose first bit the slave has presented.
    presented: Vec<u8>,
    /// Bits of the current byte presented so far.
    presented_bits: u8,
    /// Rising edges seen while the slave drives the response.
    sampled_bits: usize,
    violations: Vec<String>,
    cs_cycles: usize,
}

impl State {
    fn violation(&mut self, what: impl Into<String>) {
        self.sim.violations.push(what.into());
    }

    fn sim_cs(&mut self, low: bool) {
        if low == self.sim.cs_low {
            return;
        }
        if self.sim.sck_high {
            self.violation("CS changed while SCK is high");
        }
        if low {
            if self.access() {
                self.violation("failure injection is not supported by the SPI simulation");
            }
            let sim = &mut self.sim;
            sim.cs_low = true;
            sim.cs_cycles += 1;
            sim.phase = Phase::Command;
            sim.shift = 0;
            sim.bits = 0;
            sim.written.clear();
            sim.presented.clear();
            sim.presented_bits = 0;
            sim.sampled_bits = 0;
        } else {
            self.finish_transaction();
            let sim = &mut self.sim;
            sim.cs_low = false;
            sim.slave_driving = false;
            sim.phase = Phase::Idle;
        }
    }

    /// Logs the transaction that ends with CS release.
    fn finish_transaction(&mut self) {
        if self.sim.bits != 0 {
            self.violation(format!(
                "partial byte ({} bits) at CS release",
                self.sim.bits
            ));
        }
        let written = std::mem::take(&mut self.sim.written);
        let presented = std::mem::take(&mut self.sim.presented);
        let line = match self.sim.phase {
            Phase::Idle | Phase::Command => {
                self.violation("CS cycle without an access byte");
                return;
            }
            Phase::Write(TRX_FIFO) => format!("WB {TRX_FIFO:02x} [{}]", hex(&written)),
            Phase::Write(reg) => {
                let [value] = written[..] else {
                    self.violation(format!("write of {} bytes to {reg:02x}", written.len()));
                    return;
                };
                format!("W {reg:02x} {value:02x}")
            }
            Phase::Read(reg) => {
                if !self.sim.sampled_bits.is_multiple_of(8) {
                    self.violation("partial byte read");
                }
                let bytes = &presented[..self.sim.sampled_bits / 8];
                if reg == TRX_FIFO {
                    format!("RB {reg:02x} [{}]", hex(bytes))
                } else if let [value] = bytes {
                    format!("R {reg:02x} {value:02x}")
                } else {
                    self.violation(format!("read of {} bytes from {reg:02x}", bytes.len()));
                    return;
                }
            }
        };
        self.log(line);
    }

    fn sim_sck(&mut self, high: bool) {
        if high == self.sim.sck_high {
            return;
        }
        self.sim.sck_high = high;
        if !self.sim.cs_low {
            return;
        }
        if high {
            self.rising_edge();
        } else {
            self.falling_edge();
        }
    }

    /// The slave samples written bits on rising edges.
    fn rising_edge(&mut self) {
        match self.sim.phase {
            Phase::Command | Phase::Write(_) => {
                if !self.sim.master_output {
                    self.violation("slave sampled a released DATA line");
                }
                let sim = &mut self.sim;
                sim.shift = (sim.shift << 1) | u8::from(sim.master_level);
                sim.bits += 1;
                if sim.bits == 8 {
                    let byte = sim.shift;
                    sim.shift = 0;
                    sim.bits = 0;
                    self.byte_received(byte);
                }
            }
            Phase::Read(_) => self.sim.sampled_bits += 1,
            Phase::Idle => {}
        }
    }

    fn byte_received(&mut self, byte: u8) {
        match self.sim.phase {
            Phase::Command => {
                let reg = byte >> 1;
                if byte & 1 == 1 {
                    self.sim.phase = Phase::Write(reg);
                    return;
                }
                if reg != TRX_FIFO {
                    let v = self.next(reg);
                    if v == ERR {
                        self.violation(
                            "scripted read errors are not supported by the SPI simulation",
                        );
                    }
                    self.sim.read_value = u8::try_from(v).unwrap_or(0);
                }
                self.sim.phase = Phase::Read(reg);
            }
            Phase::Write(_) => self.sim.written.push(byte),
            Phase::Idle | Phase::Read(_) => unreachable!(),
        }
    }

    /// The slave shifts its response out on falling edges, starting with the
    /// falling edge that completes the access byte.
    fn falling_edge(&mut self) {
        let Phase::Read(reg) = self.sim.phase else {
            return;
        };
        if self.sim.master_output {
            self.violation("bus contention: slave drives DATA while the master drives it");
        }
        let sim = &mut self.sim;
        if sim.presented_bits == 0 {
            let byte = if reg == TRX_FIFO {
                fifo_byte(sim.presented.len())
            } else {
                sim.read_value
            };
            sim.presented.push(byte);
        }
        let byte = sim.presented[sim.presented.len() - 1];
        sim.slave_driving = true;
        sim.slave_level = (byte >> (7 - sim.presented_bits)) & 1 == 1;
        sim.presented_bits = (sim.presented_bits + 1) % 8;
    }

    fn sim_data_output(&mut self, output: bool) {
        self.sim.master_output = output;
        if output && self.sim.slave_driving {
            self.violation("bus contention: master drives DATA while the slave drives it");
        }
    }

    fn sim_data_level(&mut self, high: bool) {
        if self.sim.cs_low && self.sim.sck_high && self.sim.master_output {
            self.violation("DATA changed while SCK is high");
        }
        self.sim.master_level = high;
    }

    fn sim_data_read(&mut self) -> bool {
        if self.sim.master_output {
            self.violation("master read DATA while driving it");
            return self.sim.master_level;
        }
        if !self.sim.slave_driving {
            self.violation("master read a floating DATA line");
        }
        self.sim.slave_level
    }
}

/// SCK pin of the simulated bus.
pub struct SimSck(pub Shared);

impl embedded_hal::digital::ErrorType for SimSck {
    type Error = Infallible;
}

impl embedded_hal::digital::OutputPin for SimSck {
    fn set_high(&mut self) -> Result<(), Infallible> {
        self.0.borrow_mut().sim_sck(true);
        Ok(())
    }

    fn set_low(&mut self) -> Result<(), Infallible> {
        self.0.borrow_mut().sim_sck(false);
        Ok(())
    }
}

/// Bidirectional DATA pin of the simulated bus.
pub struct SimData(pub Shared);

impl bb_spi::IoPin for SimData {
    type Error = Infallible;

    fn set_as_output(&mut self) -> Result<(), Infallible> {
        self.0.borrow_mut().sim_data_output(true);
        Ok(())
    }

    fn set_as_input(&mut self) -> Result<(), Infallible> {
        self.0.borrow_mut().sim_data_output(false);
        Ok(())
    }

    fn set_high(&mut self) -> Result<(), Infallible> {
        self.0.borrow_mut().sim_data_level(true);
        Ok(())
    }

    fn set_low(&mut self) -> Result<(), Infallible> {
        self.0.borrow_mut().sim_data_level(false);
        Ok(())
    }

    fn is_high(&mut self) -> Result<bool, Infallible> {
        Ok(self.0.borrow_mut().sim_data_read())
    }
}

/// Active-low chip select of the simulated bus.
pub struct SimCs(pub Shared);

impl embedded_hal::digital::ErrorType for SimCs {
    type Error = Infallible;
}

impl embedded_hal::digital::OutputPin for SimCs {
    fn set_high(&mut self) -> Result<(), Infallible> {
        self.0.borrow_mut().sim_cs(false);
        Ok(())
    }

    fn set_low(&mut self) -> Result<(), Infallible> {
        self.0.borrow_mut().sim_cs(true);
        Ok(())
    }
}

/// The firmware register stack: [`SpiRegisters`] over [`bb_spi::Master`].
pub type SimRegisters = SpiRegisters<bb_spi::Master<SimSck, SimData>, SimCs>;

pub fn sim_registers(st: &Shared) -> SimRegisters {
    let master = bb_spi::Master::new(SimSck(st.clone()), SimData(st.clone())).unwrap();
    SpiRegisters::new(master, SimCs(st.clone())).unwrap()
}
