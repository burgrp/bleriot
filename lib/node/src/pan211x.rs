//! PAN211x radio transport with automatic recovery.
//!
//! [`Pan211xRadio`] drives a PAN211x in BLE long-range mode on the node's
//! provisioned channel and receive address. When the node sends no reply for
//! [`REPLY_TIMEOUT_US`], the transport assumes that the radio stopped
//! receiving: it reports the interruption to the runtime, gives the
//! application one offline poll, and then initializes the radio again. A
//! failed initialization is retried every [`INIT_RETRY_US`].

use core::fmt;

use bleriot_shared::protocol::PACKET_LEN;
use pan211x::{Clock, ConfigBleLongRange, DriverBleLongRange, Error, Registers, SerialInterface};

use crate::{ADDR_LEN, MAX_RF_CHANNEL, Provisioning, Radio, SpreadFactor};

/// Time without a successful reply after which the radio restarts (30 s).
pub const REPLY_TIMEOUT_US: u64 = 30_000_000;
/// Wait between failed initialization attempts (5 s).
pub const INIT_RETRY_US: u64 = 5_000_000;

/// Whether the radio receives, and what the transport has already reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// The radio needs initialization. `error_reported` is set once a failed
    /// initialization is reported, so a series of failures reports only the first.
    Offline { error_reported: bool },
    /// The radio receives. `replied` is set after a successful transmission.
    Ready { replied: bool },
}

/// [`Radio`] over a PAN211x driver with register bus `R` and clock `C`.
pub struct Pan211xRadio<R, C> {
    driver: DriverBleLongRange<R, C>,
    address: [u8; ADDR_LEN],
    channel: u8,
    spread_factor: pan211x::SpreadFactor,
    next_attempt_us: u64,
    state: State,
    interrupted: bool,
}

impl<R, C> Pan211xRadio<R, C>
where
    R: Registers,
    R::Error: fmt::Display,
    C: Clock,
{
    /// Creates the transport and initializes the radio.
    ///
    /// Returns [`Error::InvalidChannel`] when the provisioned channel is out of
    /// range. A failed initialization is not an error: the radio stays offline
    /// and later polls retry it.
    pub fn new(
        registers: R,
        clock: C,
        provisioning: &Provisioning,
    ) -> Result<Self, Error<R::Error>> {
        if provisioning.channel > MAX_RF_CHANNEL {
            return Err(Error::InvalidChannel);
        }
        let mut radio = Self::with_driver(DriverBleLongRange::new(registers, clock), provisioning);
        radio.initialize();
        Ok(radio)
    }

    fn with_driver(driver: DriverBleLongRange<R, C>, provisioning: &Provisioning) -> Self {
        Pan211xRadio {
            driver,
            address: provisioning.address,
            channel: provisioning.channel,
            spread_factor: driver_spread_factor(provisioning.spread_factor),
            next_attempt_us: 0,
            state: State::Offline {
                error_reported: false,
            },
            interrupted: false,
        }
    }

    /// Returns the driver, for example to reach its register bus.
    pub fn driver_mut(&mut self) -> &mut DriverBleLongRange<R, C> {
        &mut self.driver
    }

    fn is_ready(&self) -> bool {
        matches!(self.state, State::Ready { .. })
    }

    fn receive_at(&mut self, now_us: u64, buf: &mut [u8]) -> Option<usize> {
        if now_us >= self.next_attempt_us {
            match self.state {
                State::Ready { replied } => {
                    self.state = State::Offline {
                        error_reported: false,
                    };
                    self.interrupted = true;
                    if replied {
                        report!("PAN211x: reply timeout; restarting");
                    }
                    // The application gets one offline poll before initialization.
                }
                State::Offline { .. } => self.initialize(),
            }
            return None;
        }
        if !self.is_ready() {
            return None;
        }
        self.driver.receive(buf)
    }

    fn initialize(&mut self) {
        let result = self.configure();
        let now_us = self.driver.clock_mut().now_us();
        match result {
            Ok(()) => {
                self.state = State::Ready { replied: false };
                self.next_attempt_us = now_us.saturating_add(REPLY_TIMEOUT_US);
            }
            Err(err) => {
                self.next_attempt_us = now_us.saturating_add(INIT_RETRY_US);
                if self.state
                    != (State::Offline {
                        error_reported: true,
                    })
                {
                    report!("PAN211x: init failed: {}", err);
                }
                self.state = State::Offline {
                    error_reported: true,
                };
            }
        }
    }

    // Each attempt reuses the driver and its bus.
    fn configure(&mut self) -> Result<(), Error<R::Error>> {
        self.driver.init(&ConfigBleLongRange {
            payload_len: PACKET_LEN as u8,
            serial_interface: SerialInterface::Spi3W,
            spread_factor: self.spread_factor,
        })?;
        self.driver.set_channel_rf(self.channel, self.channel)?;
        self.driver.enable_rx_address(0, self.address)
    }
}

impl<R, C> Radio for Pan211xRadio<R, C>
where
    R: Registers,
    R::Error: fmt::Display,
    C: Clock,
{
    type Error = Error<R::Error>;

    /// Transmits a reply. Only a successful transmission extends the recovery deadline.
    fn send(&mut self, dst: [u8; ADDR_LEN], packet: &[u8]) -> Result<(), Self::Error> {
        self.driver.send(dst, packet)?;
        self.next_attempt_us = self
            .driver
            .clock_mut()
            .now_us()
            .saturating_add(REPLY_TIMEOUT_US);
        if let State::Ready { replied } = &mut self.state {
            *replied = true;
        }
        Ok(())
    }

    fn receive(&mut self, buf: &mut [u8]) -> Option<usize> {
        let now_us = self.driver.clock_mut().now_us();
        self.receive_at(now_us, buf)
    }

    fn take_interrupted(&mut self) -> bool {
        core::mem::take(&mut self.interrupted)
    }
}

/// Converts the provisioned spreading factor to the PAN211x driver's.
pub fn driver_spread_factor(sf: SpreadFactor) -> pan211x::SpreadFactor {
    match sf {
        SpreadFactor::S8 => pan211x::SpreadFactor::S8,
        SpreadFactor::S2 => pan211x::SpreadFactor::S2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::Cell;
    use pan211x::regs::*;
    use std::rc::Rc;

    #[derive(Debug, PartialEq)]
    struct BusError;

    impl fmt::Display for BusError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("radio bus unavailable")
        }
    }

    struct FakeRegisters {
        reads: usize,
        writes: usize,
        fail_writes: bool,
        written: [u8; 256],
    }

    impl Default for FakeRegisters {
        fn default() -> Self {
            FakeRegisters {
                reads: 0,
                writes: 0,
                fail_writes: false,
                written: [0; 256],
            }
        }
    }

    impl Registers for FakeRegisters {
        type Error = BusError;

        fn read(&mut self, reg: u8) -> Result<u8, BusError> {
            self.reads += 1;
            Ok(match reg {
                P1_OTP_DATA => OTP_VALID_VAL,
                P1_CAL_STATUS_VCO => CAL_VCO_DONE_BIT,
                P1_CAL_STATUS_DONE => CAL_DONE_BIT,
                P1_CAL_STATUS_PHASE1 => CAL_PHASE1_DONE_BIT,
                RFIRQFLG => IRQ_TX,
                _ => self.written[usize::from(reg)],
            })
        }

        fn write(&mut self, reg: u8, value: u8) -> Result<(), BusError> {
            self.writes += 1;
            if self.fail_writes {
                return Err(BusError);
            }
            self.written[usize::from(reg)] = value;
            Ok(())
        }

        fn write_buffer(&mut self, _: u8, _: &[u8]) -> Result<(), BusError> {
            Ok(())
        }

        fn read_buffer(&mut self, _: u8, _: &mut [u8]) -> Result<(), BusError> {
            Ok(())
        }
    }

    // A manual clock whose delays advance time.
    #[derive(Clone, Default)]
    struct FakeClock(Rc<Cell<u64>>);

    impl Clock for FakeClock {
        fn now_us(&mut self) -> u64 {
            self.0.get()
        }

        fn delay_us(&mut self, us: u32) {
            self.0.set(self.0.get() + u64::from(us));
        }
    }

    fn radio(
        registers: FakeRegisters,
        clock: &FakeClock,
    ) -> Pan211xRadio<FakeRegisters, FakeClock> {
        let mut radio = Pan211xRadio::with_driver(
            DriverBleLongRange::new(registers, clock.clone()),
            &Provisioning::default(),
        );
        radio.state = State::Ready { replied: false };
        radio
    }

    fn registers(radio: &Pan211xRadio<FakeRegisters, FakeClock>) -> &FakeRegisters {
        radio.driver.registers()
    }

    #[test]
    fn recovery_reports_interruption_before_reinitializing_and_paces_retries() {
        let clock = FakeClock::default();
        let mut radio = radio(
            FakeRegisters {
                fail_writes: true,
                ..FakeRegisters::default()
            },
            &clock,
        );
        radio.next_attempt_us = REPLY_TIMEOUT_US;

        radio.receive_at(REPLY_TIMEOUT_US - 1, &mut []);
        assert!(radio.is_ready() && registers(&radio).reads == 1 && !radio.take_interrupted());

        assert_eq!(radio.receive_at(REPLY_TIMEOUT_US, &mut []), None);
        assert!(!radio.is_ready());
        assert_eq!(
            registers(&radio).writes,
            0,
            "deadline initialized before an offline poll"
        );
        assert!(
            radio.take_interrupted(),
            "deadline did not report the interruption"
        );
        assert!(!radio.take_interrupted(), "interruption reported twice");

        clock.0.set(REPLY_TIMEOUT_US + 7);
        radio.receive_at(REPLY_TIMEOUT_US, &mut []);
        assert_eq!((radio.is_ready(), registers(&radio).writes), (false, 1));
        assert_eq!(
            radio.next_attempt_us,
            clock.0.get() + INIT_RETRY_US,
            "failed init did not schedule a retry"
        );

        radio.receive_at(radio.next_attempt_us - 1, &mut []);
        assert_eq!(
            (registers(&radio).reads, registers(&radio).writes),
            (1, 1),
            "retry ran during backoff"
        );
        assert!(!radio.take_interrupted());

        radio.driver.registers_mut().fail_writes = false;
        radio.channel = 49;
        radio.address = [1, 2, 3, 4];
        radio.receive_at(radio.next_attempt_us, &mut []);
        assert!(radio.is_ready(), "retry did not restore the radio");
        assert!(!radio.take_interrupted());
        let written = &registers(&radio).written;
        assert_eq!(written[usize::from(RF_CHANNEL_CFG)], 49);
        assert_eq!(written[usize::from(WHITEN_CFG)], ACCADDR_SCR_DIS_BIT | 49);
        assert_eq!(written[usize::from(STATE_CFG)], STATE_RX);
        assert_ne!(written[usize::from(RXPIPE_CFG)] & 1, 0);
        for (i, value) in radio.address.iter().enumerate() {
            assert_eq!(
                written[usize::from(PIPE0_RXADDR0) + i],
                *value,
                "receive address byte {i}"
            );
        }
    }

    #[test]
    fn only_successful_reply_extends_recovery_deadline() {
        let clock = FakeClock::default();
        clock.0.set(1_000);
        let mut radio = radio(FakeRegisters::default(), &clock);
        radio.send([0; 4], &[]).unwrap();
        let deadline = radio.next_attempt_us;
        assert_eq!(deadline, clock.0.get() + REPLY_TIMEOUT_US);
        assert_eq!(radio.state, State::Ready { replied: true });

        clock.0.set(5_000);
        radio.driver.registers_mut().fail_writes = true;
        assert_eq!(radio.send([0; 4], &[]), Err(Error::Bus(BusError)));
        assert_eq!(
            radio.next_attempt_us, deadline,
            "failed reply extended the deadline"
        );
    }

    #[test]
    fn new_rejects_invalid_channel_and_initializes() {
        let clock = FakeClock::default();
        let provisioning = Provisioning {
            channel: MAX_RF_CHANNEL + 1,
            ..Provisioning::default()
        };
        let err = Pan211xRadio::new(FakeRegisters::default(), clock.clone(), &provisioning).err();
        assert_eq!(err, Some(Error::InvalidChannel));

        let provisioning = Provisioning {
            channel: 37,
            address: [9, 8, 7, 6],
            ..Provisioning::default()
        };
        let radio =
            Pan211xRadio::new(FakeRegisters::default(), clock.clone(), &provisioning).unwrap();
        assert!(radio.is_ready());
        assert_eq!(radio.next_attempt_us, clock.0.get() + REPLY_TIMEOUT_US);
        assert_eq!(registers(&radio).written[usize::from(RF_CHANNEL_CFG)], 37);
    }

    #[test]
    fn spread_factor_values_match_driver() {
        for sf in [SpreadFactor::S8, SpreadFactor::S2] {
            assert_eq!(driver_spread_factor(sf).as_u8(), sf as u8);
        }
    }
}
