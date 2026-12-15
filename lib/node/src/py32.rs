//! PY32 glue: the PAN211x 3-wire bus on bit-banged GPIO pins.
//!
//! The firmware crate selects the `py32-hal` chip and time-driver features.

use core::convert::Infallible;

use bb_spi::{IoPin, Master};
use pan211x::{SpiError, SpiRegisters};
use py32_hal::Peri;
use py32_hal::gpio::{Flex, Level, Output, Pin, Pull, Speed};

use crate::Provisioning;
use crate::embassy::EmbassyClock;
use crate::pan211x::Pan211xRadio;

const SPEED: Speed = Speed::High;

// The PAN211x needs SCK high and low times of at least 40 ns, valid DATA at most
// 58 ns after a falling SCK edge, and a CSN high time of at least 50 ns
// (PAN211x reference manual V1.6, §9.2.3). Without a delay, the inlined GPIO
// stores give a one-cycle SCK pulse: 42 ns at 24 MHz. Eight cycles are more
// than 100 ns at the 72 MHz of the fastest PY32.
const HOLD_CYCLES: u32 = 8;

/// A push-pull output that holds each level for at least eight CPU cycles. It
/// drives SCK and CSN within the PAN211x timing limits.
pub struct PacedPin<'d>(Output<'d>);

impl embedded_hal::digital::ErrorType for PacedPin<'_> {
    type Error = Infallible;
}

impl embedded_hal::digital::OutputPin for PacedPin<'_> {
    fn set_low(&mut self) -> Result<(), Infallible> {
        self.0.set_low();
        cortex_m::asm::delay(HOLD_CYCLES);
        Ok(())
    }

    fn set_high(&mut self) -> Result<(), Infallible> {
        self.0.set_high();
        cortex_m::asm::delay(HOLD_CYCLES);
        Ok(())
    }
}

/// The bidirectional DATA line of the PAN211x 3-wire bus.
pub struct DataPin<'d>(Flex<'d>);

impl<'d> DataPin<'d> {
    /// Takes the pin as a floating input.
    pub fn new(pin: Peri<'d, impl Pin>) -> Self {
        let mut flex = Flex::new(pin);
        flex.set_as_input(Pull::None);
        DataPin(flex)
    }
}

impl IoPin for DataPin<'_> {
    type Error = Infallible;

    fn set_as_output(&mut self) -> Result<(), Infallible> {
        self.0.set_as_output(SPEED);
        Ok(())
    }

    fn set_as_input(&mut self) -> Result<(), Infallible> {
        self.0.set_as_input(Pull::None);
        Ok(())
    }

    fn set_high(&mut self) -> Result<(), Infallible> {
        self.0.set_high();
        Ok(())
    }

    fn set_low(&mut self) -> Result<(), Infallible> {
        self.0.set_low();
        Ok(())
    }

    fn is_high(&mut self) -> Result<bool, Infallible> {
        Ok(self.0.is_high())
    }
}

/// The PAN211x register bus on PY32 GPIO pins.
pub type Registers<'d> = SpiRegisters<Master<PacedPin<'d>, DataPin<'d>>, PacedPin<'d>>;

/// The PAN211x node transport on PY32 GPIO pins.
pub type Radio<'d> = Pan211xRadio<Registers<'d>, EmbassyClock>;

/// Error of [`radio`].
pub type RadioError = pan211x::Error<SpiError<bb_spi::Error<Infallible, Infallible>, Infallible>>;

/// Starts the PAN211x transport of a node on bit-banged 3-wire SPI pins: the
/// clock `sck`, the bidirectional `data` line, and the active-low chip select
/// `csn`.
///
/// Returns an error only for an invalid provisioned channel. A radio that does
/// not initialize stays offline, and later polls retry it.
pub fn radio<'d>(
    provisioning: &Provisioning,
    sck: Peri<'d, impl Pin>,
    data: Peri<'d, impl Pin>,
    csn: Peri<'d, impl Pin>,
) -> Result<Radio<'d>, RadioError> {
    let sck = PacedPin(Output::new(sck, Level::Low, SPEED));
    let csn = PacedPin(Output::new(csn, Level::High, SPEED));
    let Ok(bus) = Master::new(sck, DataPin::new(data));
    let Ok(registers) = SpiRegisters::new(bus, csn);
    Pan211xRadio::new(registers, EmbassyClock, provisioning)
}
