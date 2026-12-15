//! [`Registers`] over the PAN211x 3-wire SPI bus (Go: `registers-spi.go`).

use core::fmt;

use embedded_hal::digital::OutputPin;

use crate::Registers;

/// Byte-level bus for the PAN211x 3-wire SPI (Go: `SPIBus`).
///
/// This is not `embedded_hal::spi::SpiBus`. DATA is bidirectional, so a write
/// and a read are separate operations: the chip takes over DATA on the 8th
/// SCK falling edge of a read command.
pub trait SpiBus {
    /// Bus error.
    type Error: fmt::Debug;

    /// Sends one byte with DATA as output. After the last bit, DATA must be
    /// released (switched to input) before the 8th falling edge so the chip can
    /// drive it for a following read.
    fn write_byte(&mut self, b: u8) -> Result<(), Self::Error>;

    /// Clocks in one byte with DATA as input; the chip drives the line.
    fn read_byte(&mut self) -> Result<u8, Self::Error>;
}

impl<T: SpiBus + ?Sized> SpiBus for &mut T {
    type Error = T::Error;

    fn write_byte(&mut self, b: u8) -> Result<(), Self::Error> {
        T::write_byte(self, b)
    }

    fn read_byte(&mut self) -> Result<u8, Self::Error> {
        T::read_byte(self)
    }
}

impl<SCK: OutputPin, DATA: bb_spi::IoPin> SpiBus for bb_spi::Master<SCK, DATA> {
    type Error = bb_spi::Error<SCK::Error, DATA::Error>;

    fn write_byte(&mut self, b: u8) -> Result<(), Self::Error> {
        bb_spi::Master::write_byte(self, b)
    }

    fn read_byte(&mut self) -> Result<u8, Self::Error> {
        bb_spi::Master::read_byte(self)
    }
}

/// Error of [`RegistersSpi`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SpiError<B, P> {
    /// A byte transfer failed. Displays as the bus error itself.
    Bus(B),
    /// Driving the chip-select pin failed.
    ChipSelect(P),
}

impl<B: fmt::Display, P: fmt::Display> fmt::Display for SpiError<B, P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SpiError::Bus(e) => e.fmt(f),
            SpiError::ChipSelect(e) => write!(f, "chip select: {e}"),
        }
    }
}

impl<B, P> core::error::Error for SpiError<B, P>
where
    B: fmt::Debug + fmt::Display,
    P: fmt::Debug + fmt::Display,
{
}

/// [`Registers`] over 3-wire SPI with an active-low chip select.
///
/// The access byte is `reg << 1` for a read and `reg << 1 | 1` for a write,
/// followed by the data bytes. Each operation asserts CS once. CS is released
/// on every path, error paths included.
#[derive(Debug)]
pub struct RegistersSpi<B, CS> {
    bus: B,
    cs: CS,
}

impl<B, CS: OutputPin> RegistersSpi<B, CS> {
    /// Creates the register interface and deselects the chip (CS high).
    ///
    /// CS must already be an output, preferably created high so that it never
    /// glitches low.
    pub fn new(bus: B, mut cs: CS) -> Result<Self, CS::Error> {
        cs.set_high()?;
        Ok(Self { bus, cs })
    }
}

impl<B, CS> RegistersSpi<B, CS> {
    /// Releases the bus and the chip-select pin.
    pub fn release(self) -> (B, CS) {
        (self.bus, self.cs)
    }
}

impl<B: SpiBus, CS: OutputPin> RegistersSpi<B, CS> {
    /// Runs `op` with CS asserted. CS is released whatever `op` returns. A bus
    /// error takes precedence over a failed release.
    fn transaction<T>(
        &mut self,
        op: impl FnOnce(&mut B) -> Result<T, B::Error>,
    ) -> Result<T, SpiError<B::Error, CS::Error>> {
        if let Err(e) = self.cs.set_low() {
            let _ = self.cs.set_high();
            return Err(SpiError::ChipSelect(e));
        }
        let result = op(&mut self.bus);
        let released = self.cs.set_high();
        let value = result.map_err(SpiError::Bus)?;
        released.map_err(SpiError::ChipSelect)?;
        Ok(value)
    }
}

impl<B: SpiBus, CS: OutputPin> Registers for RegistersSpi<B, CS> {
    type Error = SpiError<B::Error, CS::Error>;

    fn read(&mut self, reg: u8) -> Result<u8, Self::Error> {
        self.transaction(|bus| {
            bus.write_byte(reg << 1)?;
            bus.read_byte()
        })
    }

    fn write(&mut self, reg: u8, value: u8) -> Result<(), Self::Error> {
        self.transaction(|bus| {
            bus.write_byte((reg << 1) | 1)?;
            bus.write_byte(value)
        })
    }

    fn write_buffer(&mut self, reg: u8, data: &[u8]) -> Result<(), Self::Error> {
        self.transaction(|bus| {
            bus.write_byte((reg << 1) | 1)?;
            data.iter().try_for_each(|&b| bus.write_byte(b))
        })
    }

    /// Reads `buf.len()` bytes in one CS assertion; the FIFO advances with
    /// each clocked byte.
    fn read_buffer(&mut self, reg: u8, buf: &mut [u8]) -> Result<(), Self::Error> {
        self.transaction(|bus| {
            bus.write_byte(reg << 1)?;
            for slot in buf {
                *slot = bus.read_byte()?;
            }
            Ok(())
        })
    }
}
