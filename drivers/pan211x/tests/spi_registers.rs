//! Framing and error paths of `SpiRegisters`.

mod support;

use std::cell::RefCell;
use std::rc::Rc;

use embedded_hal::digital::{self, ErrorKind, ErrorType, OutputPin};
use pan211x::{Registers, SpiBus, SpiError, SpiRegisters};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ev {
    CsLow,
    CsHigh,
    Write(u8),
    Read(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BusFault;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PinFault;

impl digital::Error for PinFault {
    fn kind(&self) -> ErrorKind {
        ErrorKind::Other
    }
}

/// Bus and chip-select log. Failing operations are not logged.
#[derive(Default)]
struct Log {
    events: Vec<Ev>,
    ops: usize,
    /// 1-based operations (bus bytes and CS changes) that fail.
    fail: Vec<usize>,
    next_read: u8,
}

impl Log {
    fn op(&mut self, ev: Ev) -> bool {
        self.ops += 1;
        if self.fail.contains(&self.ops) {
            return true;
        }
        self.events.push(ev);
        false
    }
}

type Shared = Rc<RefCell<Log>>;

struct Bus(Shared);

impl SpiBus for Bus {
    type Error = BusFault;

    fn write_byte(&mut self, b: u8) -> Result<(), BusFault> {
        if self.0.borrow_mut().op(Ev::Write(b)) {
            return Err(BusFault);
        }
        Ok(())
    }

    fn read_byte(&mut self) -> Result<u8, BusFault> {
        let mut log = self.0.borrow_mut();
        let b = log.next_read;
        if log.op(Ev::Read(b)) {
            return Err(BusFault);
        }
        log.next_read = b.wrapping_add(1);
        Ok(b)
    }
}

struct Cs(Shared);

impl ErrorType for Cs {
    type Error = PinFault;
}

impl OutputPin for Cs {
    fn set_low(&mut self) -> Result<(), PinFault> {
        if self.0.borrow_mut().op(Ev::CsLow) {
            return Err(PinFault);
        }
        Ok(())
    }

    fn set_high(&mut self) -> Result<(), PinFault> {
        if self.0.borrow_mut().op(Ev::CsHigh) {
            return Err(PinFault);
        }
        Ok(())
    }
}

/// Creates the register interface with a fresh log; `fail` counts operations
/// after construction.
fn registers(fail: &[usize]) -> (SpiRegisters<Bus, Cs>, Shared) {
    let log = Shared::default();
    let regs = SpiRegisters::new(Bus(log.clone()), Cs(log.clone())).unwrap();
    {
        let mut log = log.borrow_mut();
        log.events.clear();
        log.ops = 0;
        log.next_read = 0x5A;
        log.fail = fail.to_vec();
    }
    (regs, log)
}

fn events(log: &Shared) -> Vec<Ev> {
    log.borrow().events.clone()
}

#[test]
fn new_deselects_the_chip() {
    let log = Shared::default();
    let _regs = SpiRegisters::new(Bus(log.clone()), Cs(log.clone())).unwrap();
    assert_eq!(events(&log), [Ev::CsHigh]);

    let log = Shared::default();
    log.borrow_mut().fail = vec![1];
    let result = SpiRegisters::new(Bus(log.clone()), Cs(log.clone()));
    assert_eq!(result.err(), Some(PinFault));
}

#[test]
fn read_sends_the_read_access_byte_then_clocks_in_the_value() {
    let (mut regs, log) = registers(&[]);
    assert_eq!(regs.read(0x39), Ok(0x5A));
    assert_eq!(
        events(&log),
        [Ev::CsLow, Ev::Write(0x72), Ev::Read(0x5A), Ev::CsHigh]
    );
}

#[test]
fn write_sends_the_write_access_byte_then_the_value() {
    let (mut regs, log) = registers(&[]);
    assert_eq!(regs.write(0x39, 0x31), Ok(()));
    assert_eq!(
        events(&log),
        [Ev::CsLow, Ev::Write(0x73), Ev::Write(0x31), Ev::CsHigh]
    );
}

#[test]
fn buffers_use_one_chip_select_assertion() {
    let (mut regs, log) = registers(&[]);
    regs.write_buffer(0x01, &[1, 2, 3]).unwrap();
    regs.write_buffer(0x01, &[]).unwrap();
    let mut buf = [0; 3];
    regs.read_buffer(0x01, &mut buf).unwrap();
    regs.read_buffer(0x01, &mut []).unwrap();
    assert_eq!(buf, [0x5A, 0x5B, 0x5C]);
    #[rustfmt::skip]
    assert_eq!(events(&log), [
        Ev::CsLow, Ev::Write(0x03), Ev::Write(1), Ev::Write(2), Ev::Write(3), Ev::CsHigh,
        Ev::CsLow, Ev::Write(0x03), Ev::CsHigh,
        Ev::CsLow, Ev::Write(0x02), Ev::Read(0x5A), Ev::Read(0x5B), Ev::Read(0x5C), Ev::CsHigh,
        Ev::CsLow, Ev::Write(0x02), Ev::CsHigh,
    ]);
}

#[test]
fn access_byte_encodes_the_register_and_direction() {
    for reg in 0..0x80 {
        let (mut regs, log) = registers(&[]);
        regs.read(reg).unwrap();
        regs.write(reg, 0).unwrap();
        let ev = events(&log);
        assert_eq!(
            (ev[1], ev[5]),
            (Ev::Write(reg << 1), Ev::Write((reg << 1) | 1))
        );
    }
}

#[test]
fn bus_errors_release_chip_select() {
    // Operation 1 is CS low; later operations are the bus bytes.
    type Op = fn(&mut SpiRegisters<Bus, Cs>) -> Result<(), SpiError<BusFault, PinFault>>;
    let cases: [(&str, Op, usize, &[Ev]); 7] = [
        ("read access", |r| r.read(0x10).map(drop), 2, &[Ev::CsLow]),
        (
            "read value",
            |r| r.read(0x10).map(drop),
            3,
            &[Ev::CsLow, Ev::Write(0x20)],
        ),
        ("write access", |r| r.write(0x10, 7), 2, &[Ev::CsLow]),
        (
            "write value",
            |r| r.write(0x10, 7),
            3,
            &[Ev::CsLow, Ev::Write(0x21)],
        ),
        (
            "write buffer",
            |r| r.write_buffer(0x01, &[1, 2, 3]),
            4,
            &[Ev::CsLow, Ev::Write(0x03), Ev::Write(1)],
        ),
        (
            "read buffer",
            |r| r.read_buffer(0x01, &mut [0; 3]),
            4,
            &[Ev::CsLow, Ev::Write(0x02), Ev::Read(0x5A)],
        ),
        (
            "read buffer access",
            |r| r.read_buffer(0x01, &mut [0; 3]),
            2,
            &[Ev::CsLow],
        ),
    ];
    for (name, op, fail_at, before) in cases {
        let (mut regs, log) = registers(&[fail_at]);
        assert_eq!(op(&mut regs), Err(SpiError::Bus(BusFault)), "{name}");
        let mut expected = before.to_vec();
        expected.push(Ev::CsHigh);
        assert_eq!(events(&log), expected, "{name}");
    }
}

#[test]
fn chip_select_failures() {
    // Asserting CS fails: release it and send nothing.
    let (mut regs, log) = registers(&[1]);
    assert_eq!(regs.write(0x10, 7), Err(SpiError::ChipSelect(PinFault)));
    assert_eq!(events(&log), [Ev::CsHigh]);

    // Releasing CS fails after a good transfer.
    let (mut regs, log) = registers(&[4]);
    assert_eq!(regs.read(0x10), Err(SpiError::ChipSelect(PinFault)));
    assert_eq!(events(&log), [Ev::CsLow, Ev::Write(0x20), Ev::Read(0x5A)]);

    // A bus error takes precedence over a failed release.
    let (mut regs, _) = registers(&[2, 3]);
    assert_eq!(regs.read(0x10), Err(SpiError::Bus(BusFault)));
}

#[test]
fn release_returns_bus_and_chip_select() {
    let (regs, log) = registers(&[]);
    let (Bus(a), Cs(b)) = regs.release();
    assert!(Rc::ptr_eq(&a, &log) && Rc::ptr_eq(&b, &log));
}

#[test]
fn spi_error_display() {
    let bus: SpiError<&str, &str> = SpiError::Bus("DATA pin: stuck");
    assert_eq!(bus.to_string(), "DATA pin: stuck");
    let cs: SpiError<&str, &str> = SpiError::ChipSelect("stuck");
    assert_eq!(cs.to_string(), "chip select: stuck");
}

#[test]
fn registers_over_bit_bang_master_on_simulated_chip() {
    let st = support::shared();
    let mut regs = support::sim_registers(&st);
    st.borrow_mut().configure(0, &[], &[(0x1f, &[0xc3])]);

    regs.write(0x39, 0x31).unwrap();
    assert_eq!(regs.read(0x1f), Ok(0xc3));
    regs.write_buffer(0x01, &[1, 2, 3]).unwrap();
    let mut buf = [0; 4];
    regs.read_buffer(0x01, &mut buf).unwrap();
    assert_eq!(buf, [0xa0, 0xa1, 0xa2, 0xa3]);

    let mut st = st.borrow_mut();
    assert_eq!(st.violations(), [] as [String; 0]);
    assert_eq!(st.cs_cycles(), 4);
    assert_eq!(
        st.take_trace(),
        ["W 39 31", "R 1f c3", "WB 01 [010203]", "RB 01 [a0a1a2a3]"]
    );
}
