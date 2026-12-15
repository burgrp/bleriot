//! Edge-order tests for the bit-bang master using recording fake pins.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use bb_spi::{Error, IoPin, Master};
use embedded_hal::digital::{self, ErrorKind, ErrorType, OutputPin};

/// One pin operation, in the order the master performed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ev {
    SckHigh,
    SckLow,
    DataOut,
    DataIn,
    DataHigh,
    DataLow,
    DataRead(bool),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Fault;

impl digital::Error for Fault {
    fn kind(&self) -> ErrorKind {
        ErrorKind::Other
    }
}

#[derive(Default)]
struct Bus {
    log: Vec<Ev>,
    /// 1-based pin operation that fails (and is not logged).
    fail_at: Option<usize>,
    ops: usize,
    /// Levels the slave presents on DATA, consumed one per read.
    input: VecDeque<bool>,
}

impl Bus {
    fn op(&mut self, ev: Ev) -> Result<(), Fault> {
        self.ops += 1;
        if self.fail_at == Some(self.ops) {
            return Err(Fault);
        }
        self.log.push(ev);
        Ok(())
    }
}

type Shared = Rc<RefCell<Bus>>;

struct Sck(Shared);

impl ErrorType for Sck {
    type Error = Fault;
}

impl OutputPin for Sck {
    fn set_high(&mut self) -> Result<(), Fault> {
        self.0.borrow_mut().op(Ev::SckHigh)
    }

    fn set_low(&mut self) -> Result<(), Fault> {
        self.0.borrow_mut().op(Ev::SckLow)
    }
}

struct Data(Shared);

impl IoPin for Data {
    type Error = Fault;

    fn set_as_output(&mut self) -> Result<(), Fault> {
        self.0.borrow_mut().op(Ev::DataOut)
    }

    fn set_as_input(&mut self) -> Result<(), Fault> {
        self.0.borrow_mut().op(Ev::DataIn)
    }

    fn set_high(&mut self) -> Result<(), Fault> {
        self.0.borrow_mut().op(Ev::DataHigh)
    }

    fn set_low(&mut self) -> Result<(), Fault> {
        self.0.borrow_mut().op(Ev::DataLow)
    }

    fn is_high(&mut self) -> Result<bool, Fault> {
        let mut bus = self.0.borrow_mut();
        let level = bus.input.pop_front().expect("unexpected DATA read");
        bus.op(Ev::DataRead(level))?;
        Ok(level)
    }
}

fn bit(b: u8, n: u32) -> bool {
    (b >> n) & 1 == 1
}

/// Creates a master on `bus` and clears the log of the construction edge.
fn master(bus: &Shared) -> Master<Sck, Data> {
    let m = Master::new(Sck(bus.clone()), Data(bus.clone())).unwrap();
    bus.borrow_mut().log.clear();
    m
}

/// The pin sequence that [`Master::write_byte`] must produce for `b`, written
/// out bit by bit.
fn expected_write(b: u8) -> Vec<Ev> {
    let level = |n| if bit(b, n) { Ev::DataHigh } else { Ev::DataLow };
    let mut evs = vec![Ev::DataOut];
    for n in (1..8).rev() {
        evs.extend([level(n), Ev::SckHigh, Ev::SckLow]);
    }
    evs.extend([level(0), Ev::SckHigh, Ev::DataIn, Ev::SckLow]);
    evs
}

#[test]
fn new_drives_sck_low_and_leaves_data_alone() {
    let bus = Shared::default();
    let _m = Master::new(Sck(bus.clone()), Data(bus.clone())).unwrap();
    assert_eq!(bus.borrow().log, [Ev::SckLow]);
}

#[test]
fn write_byte_is_msb_first_mode_0() {
    for b in [0xA5, 0x00, 0xFF, 0x01, 0x80, 0x5A] {
        let bus = Shared::default();
        let mut m = master(&bus);
        m.write_byte(b).unwrap();
        assert_eq!(bus.borrow().log, expected_write(b), "byte {b:#04x}");
    }
}

#[test]
fn write_byte_releases_data_between_8th_rising_and_falling_edge() {
    let bus = Shared::default();
    let mut m = master(&bus);
    m.write_byte(0x3C).unwrap();
    let log = &bus.borrow().log;
    let nth = |n: usize, ev: Ev| {
        log.iter()
            .enumerate()
            .filter(|&(_, e)| *e == ev)
            .nth(n - 1)
            .map(|(i, _)| i)
            .unwrap()
    };
    assert_eq!(log.iter().filter(|e| **e == Ev::DataIn).count(), 1);
    let release = nth(1, Ev::DataIn);
    assert!(nth(8, Ev::SckHigh) < release && release < nth(8, Ev::SckLow));
    assert_eq!(log.last(), Some(&Ev::SckLow));
    // DATA only changes while SCK is low.
    let mut sck_high = false;
    for e in log {
        match e {
            Ev::SckHigh => sck_high = true,
            Ev::SckLow => sck_high = false,
            Ev::DataHigh | Ev::DataLow | Ev::DataOut => assert!(!sck_high, "{log:?}"),
            _ => {}
        }
    }
}

#[test]
fn read_byte_samples_msb_first_while_sck_high() {
    let bus = Shared::default();
    let mut m = master(&bus);
    let byte = 0b1100_0011;
    bus.borrow_mut().input = (0..8).rev().map(|n| bit(byte, n)).collect();
    assert_eq!(m.read_byte().unwrap(), byte);
    let mut expected = vec![Ev::DataIn];
    for n in (0..8).rev() {
        expected.extend([Ev::SckHigh, Ev::DataRead(bit(byte, n)), Ev::SckLow]);
    }
    assert_eq!(bus.borrow().log, expected);
}

#[test]
fn read_after_write_never_drives_data() {
    let bus = Shared::default();
    let mut m = master(&bus);
    bus.borrow_mut().input = [true, false, true, false, false, true, false, true].into();
    m.write_byte(0x0F << 1).unwrap();
    assert_eq!(m.read_byte().unwrap(), 0xA5);
    let log = &bus.borrow().log;
    let first_release = log.iter().position(|e| *e == Ev::DataIn).unwrap();
    assert_eq!(log.iter().filter(|e| **e == Ev::DataOut).count(), 1);
    assert!(
        log[first_release..]
            .iter()
            .all(|e| !matches!(e, Ev::DataOut | Ev::DataHigh | Ev::DataLow))
    );
}

#[test]
fn pin_errors_are_reported_by_pin() {
    let bus = Shared::default();
    bus.borrow_mut().fail_at = Some(1);
    assert_eq!(
        Master::new(Sck(bus.clone()), Data(bus.clone())).err(),
        Some(Error::Sck(Fault))
    );

    // Operation 1 is `new`; the write continues with DATA output (2), the first
    // bit level (3), and the first rising edge (4).
    for (fail_at, want) in [
        (2, Error::Data(Fault)),
        (3, Error::Data(Fault)),
        (4, Error::Sck(Fault)),
    ] {
        let bus = Shared::default();
        bus.borrow_mut().fail_at = Some(fail_at);
        let mut m = Master::new(Sck(bus.clone()), Data(bus.clone())).unwrap();
        assert_eq!(m.write_byte(0xFF), Err(want), "fail at {fail_at}");
    }

    // The release before the 8th falling edge is operation 1 + 1 + 7 * 3 + 2 + 1.
    let bus = Shared::default();
    bus.borrow_mut().fail_at = Some(26);
    let mut m = Master::new(Sck(bus.clone()), Data(bus.clone())).unwrap();
    assert_eq!(m.write_byte(0x00), Err(Error::Data(Fault)));
    assert_eq!(bus.borrow().log.last(), Some(&Ev::SckHigh));

    // Reading: DATA input (2), SCK high (3), sample (4).
    let bus = Shared::default();
    bus.borrow_mut().fail_at = Some(4);
    bus.borrow_mut().input = [true; 8].into();
    let mut m = Master::new(Sck(bus.clone()), Data(bus.clone())).unwrap();
    assert_eq!(m.read_byte(), Err(Error::Data(Fault)));
}

#[test]
fn release_returns_pins() {
    let bus = Shared::default();
    let (Sck(a), Data(b)) = master(&bus).release();
    assert!(Rc::ptr_eq(&a, &bus) && Rc::ptr_eq(&b, &bus));
}

#[test]
fn error_display() {
    let e: Error<&str, &str> = Error::Sck("stuck");
    assert_eq!(e.to_string(), "SCK pin: stuck");
    let e: Error<&str, &str> = Error::Data("stuck");
    assert_eq!(e.to_string(), "DATA pin: stuck");
}
