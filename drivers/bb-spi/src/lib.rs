//! Bit-bang 3-wire SPI master with one bidirectional DATA pin.
//!
//! The bus runs in SPI mode 0 (CPOL = 0, CPHA = 0), MSB first. The master
//! changes DATA while SCK is low and the slave samples it on the rising edge.
//! Received bits are sampled while SCK is high. DATA carries both directions,
//! as on the PAN211x 3-wire interface. [`Master::write_byte`] therefore
//! releases DATA (switches it to input) after the 8th rising edge and before
//! the 8th falling edge. The slave can then drive the response of a read
//! command without bus contention.
//!
//! Port of `github.com/burgrp/tinygo-drivers/bb/spi` (tag `pan211x/v1.0.2`).
#![no_std]

use core::fmt;

use embedded_hal::digital::OutputPin;

/// A bidirectional GPIO pin that serves as the shared DATA line.
///
/// embedded-hal 1.0 has no trait for switching pin direction. Firmware wraps
/// its HAL's flexible pin (for example `py32_hal::gpio::Flex`) in a newtype
/// that implements this trait.
pub trait IoPin {
    /// Pin error.
    type Error: fmt::Debug;

    /// Switches the pin to a push-pull output that drives the last set level.
    fn set_as_output(&mut self) -> Result<(), Self::Error>;

    /// Switches the pin to a floating input and releases the line to the slave.
    fn set_as_input(&mut self) -> Result<(), Self::Error>;

    /// Drives the line high.
    fn set_high(&mut self) -> Result<(), Self::Error>;

    /// Drives the line low.
    fn set_low(&mut self) -> Result<(), Self::Error>;

    /// Reads the line; `true` means high.
    fn is_high(&mut self) -> Result<bool, Self::Error>;
}

impl<T: IoPin + ?Sized> IoPin for &mut T {
    type Error = T::Error;

    fn set_as_output(&mut self) -> Result<(), Self::Error> {
        T::set_as_output(self)
    }

    fn set_as_input(&mut self) -> Result<(), Self::Error> {
        T::set_as_input(self)
    }

    fn set_high(&mut self) -> Result<(), Self::Error> {
        T::set_high(self)
    }

    fn set_low(&mut self) -> Result<(), Self::Error> {
        T::set_low(self)
    }

    fn is_high(&mut self) -> Result<bool, Self::Error> {
        T::is_high(self)
    }
}

/// Error of a bit-bang transfer: the pin operation that failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Error<S, D> {
    /// Driving the SCK pin failed.
    Sck(S),
    /// Operating the DATA pin failed.
    Data(D),
}

impl<S: fmt::Display, D: fmt::Display> fmt::Display for Error<S, D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Sck(e) => write!(f, "SCK pin: {e}"),
            Error::Data(e) => write!(f, "DATA pin: {e}"),
        }
    }
}

impl<S, D> core::error::Error for Error<S, D>
where
    S: fmt::Debug + fmt::Display,
    D: fmt::Debug + fmt::Display,
{
}

/// Bit-bang 3-wire SPI master (CPOL = 0, CPHA = 0, MSB first).
///
/// There are no explicit delays: the GPIO toggle speed sets the clock rate. On
/// a fast MCU, consecutive pin writes can make SCK pulses shorter than the slave
/// allows (one CPU cycle after inlining). Such firmware must slow the pins down,
/// for example with an [`OutputPin`] wrapper that waits after each level change.
#[derive(Debug)]
pub struct Master<SCK, DATA> {
    sck: SCK,
    data: DATA,
}

impl<SCK: OutputPin, DATA: IoPin> Master<SCK, DATA> {
    /// Creates a master and drives SCK low, the idle level for CPOL = 0.
    ///
    /// SCK must already be an output. DATA is left untouched until the first
    /// transfer.
    pub fn new(mut sck: SCK, data: DATA) -> Result<Self, Error<SCK::Error, DATA::Error>> {
        sck.set_low().map_err(Error::Sck)?;
        Ok(Self { sck, data })
    }

    /// Sends `b` MSB first with DATA as output.
    ///
    /// The last bit is clocked differently. After the 8th rising edge, DATA
    /// switches to input before the 8th falling edge, so a PAN211x can take
    /// over the line for a following [`read_byte`](Self::read_byte).
    pub fn write_byte(&mut self, b: u8) -> Result<(), Error<SCK::Error, DATA::Error>> {
        self.data.set_as_output().map_err(Error::Data)?;
        for bit in (1..8).rev() {
            self.put_bit(b & (1 << bit) != 0)?;
            self.sck_high()?;
            self.sck_low()?;
        }
        self.put_bit(b & 1 != 0)?;
        self.sck_high()?;
        self.data.set_as_input().map_err(Error::Data)?;
        // 8th falling edge: the slave may now drive DATA.
        self.sck_low()
    }

    /// Clocks in one byte MSB first with DATA as input (the slave drives the
    /// line). Each bit is sampled while SCK is high.
    pub fn read_byte(&mut self) -> Result<u8, Error<SCK::Error, DATA::Error>> {
        self.data.set_as_input().map_err(Error::Data)?;
        let mut b = 0;
        for bit in (0..8).rev() {
            self.sck_high()?;
            if self.data.is_high().map_err(Error::Data)? {
                b |= 1 << bit;
            }
            self.sck_low()?;
        }
        Ok(b)
    }

    fn put_bit(&mut self, high: bool) -> Result<(), Error<SCK::Error, DATA::Error>> {
        if high {
            self.data.set_high()
        } else {
            self.data.set_low()
        }
        .map_err(Error::Data)
    }

    fn sck_high(&mut self) -> Result<(), Error<SCK::Error, DATA::Error>> {
        self.sck.set_high().map_err(Error::Sck)
    }

    fn sck_low(&mut self) -> Result<(), Error<SCK::Error, DATA::Error>> {
        self.sck.set_low().map_err(Error::Sck)
    }
}

impl<SCK, DATA> Master<SCK, DATA> {
    /// Releases the pins.
    pub fn release(self) -> (SCK, DATA) {
        (self.sck, self.data)
    }
}
