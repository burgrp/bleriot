//! Driver for the Panchip PAN211x 2.4 GHz transceiver in BLE long-range mode
//! (BLE Coded PHY, S=2 or S=8, 16 MHz crystal, 9 dBm).
//!
//! The driver [`Pan211x`] is blocking, allocation-free, and generic over two
//! traits:
//!
//! - [`Registers`] for register access. On firmware this is [`SpiRegisters`]
//!   over the bit-bang 3-wire bus [`bb_spi::Master`]. A host can implement it
//!   over a USB-to-SPI bridge instead.
//! - [`Clock`] for the monotonic time that bounds status polls, and for the
//!   fixed waits of the init sequence.
//!
//! The driver supports only BLE long-range mode, not the XN297L mode of the
//! chip. The crate implements [`Registers`] only for SPI; an I2C bus needs its
//! own implementation.
#![no_std]

mod ble_long_range;
mod common;
pub mod regs;
mod spi_registers;

use core::fmt;

pub use ble_long_range::{AccessAddress, Config, Pan211x, SpreadFactor};
pub use common::dump_state;
pub use spi_registers::{SpiBus, SpiError, SpiRegisters};

/// Largest raw RF channel accepted by [`Pan211x::set_channel_rf`]:
/// 2400 + 83 MHz.
pub const MAX_CHANNEL: u8 = 83;

/// Register access over the chip's physical bus.
///
/// Addresses are 7-bit. Each method is one bus transaction.
pub trait Registers {
    /// Bus error.
    type Error: fmt::Debug;

    /// Reads one register.
    fn read(&mut self, reg: u8) -> Result<u8, Self::Error>;

    /// Writes one register.
    fn write(&mut self, reg: u8, value: u8) -> Result<(), Self::Error>;

    /// Writes `data` to `reg` in one burst, for example to load the TX FIFO.
    fn write_buffer(&mut self, reg: u8, data: &[u8]) -> Result<(), Self::Error>;

    /// Reads `buf.len()` bytes from `reg` in one burst, for example to drain
    /// the RX FIFO.
    fn read_buffer(&mut self, reg: u8, buf: &mut [u8]) -> Result<(), Self::Error>;
}

impl<T: Registers + ?Sized> Registers for &mut T {
    type Error = T::Error;

    fn read(&mut self, reg: u8) -> Result<u8, Self::Error> {
        T::read(self, reg)
    }

    fn write(&mut self, reg: u8, value: u8) -> Result<(), Self::Error> {
        T::write(self, reg, value)
    }

    fn write_buffer(&mut self, reg: u8, data: &[u8]) -> Result<(), Self::Error> {
        T::write_buffer(self, reg, data)
    }

    fn read_buffer(&mut self, reg: u8, buf: &mut [u8]) -> Result<(), Self::Error> {
        T::read_buffer(self, reg, buf)
    }
}

/// Monotonic time source and blocking waits for the driver.
///
/// The driver reads [`now_us`](Self::now_us) to bound status polls, calls
/// [`delay_us`](Self::delay_us) for the fixed waits of [`Pan211x::init`], and
/// calls [`yield_now`](Self::yield_now) between status polls.
pub trait Clock {
    /// Returns a monotonic timestamp in microseconds.
    ///
    /// The epoch is arbitrary. The value must never decrease or wrap.
    fn now_us(&mut self) -> u64;

    /// Blocks for at least `us` microseconds.
    fn delay_us(&mut self, us: u32);

    /// Runs between consecutive status polls while the driver waits for the
    /// chip. The default does nothing, so the driver busy-polls.
    fn yield_now(&mut self) {}
}

impl<T: Clock + ?Sized> Clock for &mut T {
    fn now_us(&mut self) -> u64 {
        T::now_us(self)
    }

    fn delay_us(&mut self, us: u32) {
        T::delay_us(self, us)
    }

    fn yield_now(&mut self) {
        T::yield_now(self)
    }
}

/// Bus that connects the chip to its host MCU or bridge.
///
/// [`Pan211x::init`] enables 3-wire SPI reads only for
/// [`Spi3W`](Self::Spi3W).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SerialInterface {
    /// 3-wire SPI with a bidirectional DATA line.
    #[default]
    Spi3W,
    /// 4-wire SPI.
    Spi4W,
    /// I2C.
    I2c,
}

/// Driver error. `E` is the [`Registers`] bus error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Error<E> {
    /// The payload is longer than the configured payload length.
    PayloadTooLarge,
    /// The chip did not report completion in time.
    Timeout,
    /// An RF calibration phase did not complete.
    Calibration,
    /// No chip responded: the factory calibration data is invalid.
    NoDevice,
    /// The channel is out of range.
    InvalidChannel,
    /// The RX pipe index is not 0–5.
    InvalidPipe,
    /// Register access failed.
    Bus(E),
}

/// A bus error is transparent: it displays as the bus error itself, and
/// [`source`](core::error::Error::source) returns the source of the bus error.
impl<E: fmt::Display> fmt::Display for Error<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::PayloadTooLarge => f.write_str("payload too large"),
            Error::Timeout => f.write_str("radio timed out"),
            Error::Calibration => f.write_str("calibration failed"),
            Error::NoDevice => f.write_str("PAN211x not found"),
            Error::InvalidChannel => f.write_str("invalid channel"),
            Error::InvalidPipe => f.write_str("invalid pipe index"),
            Error::Bus(e) => e.fmt(f),
        }
    }
}

impl<E: core::error::Error> core::error::Error for Error<E> {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Error::Bus(e) => e.source(),
            _ => None,
        }
    }
}
