//! Public API details: error messages, trait forwarding, and accessors.

mod support;

use std::error::Error as _;
use std::fmt;
use std::rc::Rc;

use pan211x::{
    Clock, ConfigBleLongRange, DriverBleLongRange, Error, MAX_CHANNEL, Registers, SerialInterface,
    SpreadFactor,
};
use support::{BusError, FakeClock, FakeRegisters, shared};

#[test]
fn error_messages_match_go() {
    let cases: [(Error<BusError>, &str); 7] = [
        (Error::PayloadTooLarge, "payload too large"),
        (Error::Timeout, "radio timeout"),
        (Error::Calibration, "calibration failed"),
        (Error::NoDevice, "no device"),
        (Error::InvalidChannel, "invalid channel"),
        (Error::InvalidPipe, "invalid pipe index"),
        (Error::Bus(BusError), "bus"),
    ];
    for (e, message) in cases {
        assert_eq!(e.to_string(), message);
        assert!(e.source().is_none());
    }
}

#[test]
fn bus_errors_are_transparent() {
    #[derive(Debug)]
    struct Cause;

    impl fmt::Display for Cause {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("USB timeout")
        }
    }

    impl std::error::Error for Cause {}

    #[derive(Debug)]
    struct Transport(Cause);

    impl fmt::Display for Transport {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("MCP2210 transfer failed")
        }
    }

    impl std::error::Error for Transport {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.0)
        }
    }

    let e: Error<Transport> = Error::Bus(Transport(Cause));
    assert_eq!(e.to_string(), "MCP2210 transfer failed");
    assert_eq!(e.source().unwrap().to_string(), "USB timeout");

    let boxed: Box<dyn std::error::Error + Send + Sync> = Error::<BusError>::Timeout.into();
    assert_eq!(boxed.to_string(), "radio timeout");
}

#[test]
fn driver_borrows_its_bus_and_clock() {
    let st = shared();
    let mut regs = FakeRegisters(st.clone());
    let mut clock = FakeClock(st.clone());
    st.borrow_mut().configure(0, &[], &[(0x73, &[0x80])]);
    let mut drv = DriverBleLongRange::new(&mut regs, &mut clock);
    assert_eq!(drv.send([1, 2, 3, 4], &[]), Ok(()));
    let (FakeRegisters(regs_state), _) = drv.release();
    let trace = regs_state.borrow_mut().take_trace();
    assert_eq!(trace[..2], ["W 02 74", "W 14 01"]);
}

#[test]
fn accessors_reach_the_bus_and_the_clock() {
    let st = shared();
    let mut drv = DriverBleLongRange::new(FakeRegisters(st.clone()), FakeClock(st.clone()));
    st.borrow_mut().configure(0, &[], &[(0x2a, &[0x40])]);
    assert_eq!(drv.registers_mut().read(0x2a), Ok(0x40));
    drv.clock_mut().delay_us(5);
    assert_eq!(drv.clock_mut().now_us(), 5);
    assert!(Rc::ptr_eq(&drv.registers().0, &drv.clock().0));
    let (FakeRegisters(a), FakeClock(b)) = drv.release();
    assert!(Rc::ptr_eq(&a, &st) && Rc::ptr_eq(&b, &st));
}

/// A host bus that keeps the first transport error, which `receive` cannot
/// report (as `McpRegisters::take_error` in `bleriot-site` does).
struct RecordingBus {
    inner: FakeRegisters,
    error: Option<BusError>,
}

impl RecordingBus {
    fn take_error(&mut self) -> Option<BusError> {
        self.error.take()
    }

    fn record<T>(&mut self, result: Result<T, BusError>) -> Result<T, BusError> {
        if let Err(e) = &result {
            self.error.get_or_insert(*e);
        }
        result
    }
}

impl Registers for RecordingBus {
    type Error = BusError;

    fn read(&mut self, reg: u8) -> Result<u8, BusError> {
        let result = self.inner.read(reg);
        self.record(result)
    }

    fn write(&mut self, reg: u8, value: u8) -> Result<(), BusError> {
        let result = self.inner.write(reg, value);
        self.record(result)
    }

    fn write_buffer(&mut self, reg: u8, data: &[u8]) -> Result<(), BusError> {
        let result = self.inner.write_buffer(reg, data);
        self.record(result)
    }

    fn read_buffer(&mut self, reg: u8, buf: &mut [u8]) -> Result<(), BusError> {
        let result = self.inner.read_buffer(reg, buf);
        self.record(result)
    }
}

#[test]
fn receive_errors_stay_available_through_the_bus() {
    let st = shared();
    let bus = RecordingBus {
        inner: FakeRegisters(st.clone()),
        error: None,
    };
    let mut drv = DriverBleLongRange::new(bus, FakeClock(st.clone()));
    let mut buf = [0; 16];

    st.borrow_mut().configure(0, &[1], &[]);
    assert_eq!(drv.receive(&mut buf), None);
    assert_eq!(drv.registers_mut().take_error(), Some(BusError));

    st.borrow_mut().configure(0, &[], &[]);
    assert_eq!(drv.receive(&mut buf), None);
    assert_eq!(drv.registers_mut().take_error(), None);
}

#[test]
fn default_yield_does_nothing_and_references_forward() {
    struct Ticks(u64);

    impl Clock for Ticks {
        fn now_us(&mut self) -> u64 {
            self.0
        }

        fn delay_us(&mut self, us: u32) {
            self.0 += u64::from(us);
        }
    }

    fn use_clock<C: Clock>(mut clock: C) -> u64 {
        clock.yield_now();
        clock.delay_us(7);
        clock.now_us()
    }

    let mut ticks = Ticks(0);
    assert_eq!(use_clock(&mut ticks), 7);
    assert_eq!(use_clock(&mut &mut ticks), 14);
    assert_eq!(ticks.0, 14);
}

#[test]
fn public_values_match_go() {
    assert_eq!(MAX_CHANNEL, 83);
    assert_eq!(SpreadFactor::S8 as u8, 0);
    assert_eq!(SpreadFactor::S2 as u8, 1);
    assert_eq!(SerialInterface::default(), SerialInterface::Spi3W);
    assert_eq!(
        ConfigBleLongRange::default(),
        ConfigBleLongRange {
            spread_factor: SpreadFactor::S8,
            payload_len: 0,
            serial_interface: SerialInterface::Spi3W,
        }
    );
}
