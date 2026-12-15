//! [`Dongle`](super::Dongle) over an MCP2210 USB-to-SPI bridge that drives a
//! PAN211x in BLE long-range mode.
//!
//! This is the host-resident ("dumb dongle") transport: the PAN211x register
//! sequence of every packet runs on the host, so each register access costs a
//! USB-HID round trip.

mod leds;
mod registers;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bleriot_mcp2210::{DEFAULT_SPI_CONFIG, Device};
use bleriot_shared::config::SpreadFactor;
use bleriot_shared::protocol::PACKET_LEN;
use pan211x::{ConfigBleLongRange, DriverBleLongRange, SerialInterface};

use crate::engine::BoxError;
use leds::{LED_GREEN_PIN, LED_RED_PIN, Led};
use registers::McpRegisters;

/// Shared MCP2210 transport error. The register layer keeps one copy for the
/// dongle and returns the other to the PAN211x driver.
pub type TransportError = Arc<bleriot_mcp2210::Error>;

/// Errors of an MCP2210 dongle. Each one displays as its cause.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The MCP2210 rejected a command.
    #[error(transparent)]
    Mcp2210(#[from] bleriot_mcp2210::Error),
    /// The PAN211x driver failed.
    #[error(transparent)]
    Radio(#[from] pan211x::Error<TransportError>),
    /// A register access failed during an operation that the driver reports as successful.
    #[error(transparent)]
    Transport(TransportError),
}

struct HostClock(Instant);

impl pan211x::Clock for HostClock {
    fn now_us(&mut self) -> u64 {
        self.0.elapsed().as_micros() as u64
    }

    fn delay_us(&mut self, us: u32) {
        std::thread::sleep(Duration::from_micros(us.into()));
    }

    fn yield_now(&mut self) {
        std::thread::yield_now();
    }
}

type Driver = DriverBleLongRange<McpRegisters<Device>, HostClock>;

struct Inner {
    driver: Driver,
    // Set by close; it stops further USB commands.
    closed: bool,
}

/// One MCP2210 + PAN211x RF endpoint on a single channel.
///
/// One lock serializes all USB access: transmit, the receive poll, and the LED
/// updates share the one HID device. The red LED shows transmissions and the
/// green LED shows received packets.
pub struct Dongle {
    inner: Arc<Mutex<Inner>>,
    guard: Duration,
    red: Led,
    green: Led,
}

impl Dongle {
    /// Configures the MCP2210, brings up its PAN211x for BLE long range on
    /// `channel` and `spread_factor`, and sets the pipe-0 receive address.
    ///
    /// The spreading factor must match the nodes that this dongle talks to. The
    /// dongle takes ownership of `device`; a failed open closes it.
    pub fn open(
        mut device: Device,
        channel: u8,
        spread_factor: SpreadFactor,
        rx_addr: [u8; 4],
    ) -> Result<Dongle, Error> {
        if let Err(err) = device.configure(DEFAULT_SPI_CONFIG, &[LED_RED_PIN, LED_GREEN_PIN]) {
            let _ = device.close();
            return Err(err.into());
        }
        let mut driver =
            DriverBleLongRange::new(McpRegisters::new(device), HostClock(Instant::now()));
        if let Err(err) = start_radio(&mut driver, channel, spread_factor, rx_addr) {
            let _ = driver.registers_mut().transport_mut().close();
            return Err(err.into());
        }
        let inner = Arc::new(Mutex::new(Inner {
            driver,
            closed: false,
        }));
        let set_pin = {
            let inner = inner.clone();
            Arc::new(move |pin: u8, on: bool| {
                let mut inner = inner.lock().unwrap();
                // LED errors are not fatal: a missed LED update must never stop
                // radio traffic. After close, a late LED timer must not send a
                // command, because a stale HID response would desynchronize the
                // next session on the device.
                if !inner.closed {
                    let _ = inner
                        .driver
                        .registers_mut()
                        .transport_mut()
                        .set_gpio(pin, on);
                }
            })
        };
        Ok(Dongle {
            inner,
            guard: reply_guard(spread_factor),
            red: Led::new(set_pin.clone(), LED_RED_PIN),
            green: Led::new(set_pin, LED_GREEN_PIN),
        })
    }

    /// Transmits `payload` to `dst` and lights the red LED.
    pub fn send(&self, dst: [u8; 4], payload: &[u8]) -> Result<(), Error> {
        self.red.trigger();
        let mut inner = self.inner.lock().unwrap();
        let result = inner.driver.send(dst, payload);
        let transport = inner.driver.registers_mut().take_error();
        match (result, transport) {
            (Err(err), _) => Err(err.into()),
            (Ok(()), Some(err)) => Err(Error::Transport(err)),
            (Ok(()), None) => Ok(()),
        }
    }

    /// Polls for one packet and lights the green LED when one arrives. A
    /// register transport error drops the packet and returns the error.
    pub fn receive(&self, buf: &mut [u8]) -> Result<Option<usize>, Error> {
        let (received, transport) = {
            let mut inner = self.inner.lock().unwrap();
            let received = inner.driver.receive(buf);
            (received, inner.driver.registers_mut().take_error())
        };
        if let Some(err) = transport {
            return Err(Error::Transport(err));
        }
        if received.is_some() {
            self.green.trigger();
        }
        Ok(received)
    }

    /// Returns the reply guard that this dongle asks nodes to wait before they
    /// answer a request (protocol §6, GUARD).
    pub fn reply_guard(&self) -> Duration {
        self.guard
    }

    /// Turns both LEDs off, stops their timers, and closes the MCP2210.
    ///
    /// The LED timers stop first, and their final writes complete. Then the USB
    /// lock is taken, so no command is in progress when the device closes and,
    /// with the closed flag, no command can start after it.
    pub fn close(&self) -> Result<(), Error> {
        self.red.stop();
        self.green.stop();
        let mut inner = self.inner.lock().unwrap();
        if inner.closed {
            return Ok(());
        }
        inner.closed = true;
        Ok(inner.driver.registers_mut().transport_mut().close()?)
    }
}

fn start_radio(
    driver: &mut Driver,
    channel: u8,
    spread_factor: SpreadFactor,
    rx_addr: [u8; 4],
) -> Result<(), pan211x::Error<TransportError>> {
    driver.init(&ConfigBleLongRange {
        payload_len: PACKET_LEN as u8,
        serial_interface: SerialInterface::Spi3W,
        spread_factor: driver_spread_factor(spread_factor),
    })?;
    driver.set_channel_rf(channel, channel)?;
    driver.enable_rx_address(0, rx_addr)
}

/// Converts the inventory spreading factor to the PAN211x driver's.
pub fn driver_spread_factor(sf: SpreadFactor) -> pan211x::SpreadFactor {
    match sf {
        SpreadFactor::S8 => pan211x::SpreadFactor::S8,
        SpreadFactor::S2 => pan211x::SpreadFactor::S2,
    }
}

/// Returns the reply guard (protocol §6) that an MCP2210 dongle at spreading
/// factor `sf` asks nodes to wait. It needs no open device, so the hub can
/// supervise a dongle that is not connected yet.
///
/// Timing budget: after a transmission the driver writes three PAN211x
/// registers to return to RX. On the MCP2210 each register access is at least
/// one USB-HID round trip, so the switch costs about 6–11 ms. 20 ms is an
/// empirical safety value: about two times the worst observed turnaround, and
/// much less than the engine's per-attempt timeout. When the PAN211x is in RX,
/// it captures the reply into its FIFO without the host, so host poll latency
/// after that does not matter.
///
/// The guard does not depend on the spreading factor in practice: the on-air
/// time of the request sets the same end-of-transmission instant for both
/// endpoints. The parameter is a tuning hook for a future MCU-based dongle.
pub fn reply_guard(sf: SpreadFactor) -> Duration {
    match sf {
        SpreadFactor::S2 => Duration::from_millis(20),
        SpreadFactor::S8 => Duration::from_millis(20),
    }
}

impl super::Dongle for Dongle {
    fn send(&self, dst: [u8; 4], payload: &[u8]) -> Result<(), BoxError> {
        Ok(Dongle::send(self, dst, payload)?)
    }

    fn receive(&self, buf: &mut [u8]) -> Result<Option<usize>, BoxError> {
        Ok(Dongle::receive(self, buf)?)
    }

    fn reply_guard(&self) -> Duration {
        self.guard
    }

    fn close(&self) -> Result<(), BoxError> {
        Ok(Dongle::close(self)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::DEFAULT_TIMEOUT;

    #[test]
    fn reply_guard_is_fixed_and_below_engine_timeout() {
        for sf in [SpreadFactor::S8, SpreadFactor::S2] {
            assert_eq!(reply_guard(sf), Duration::from_millis(20), "{sf:?}");
            assert!(reply_guard(sf) < DEFAULT_TIMEOUT, "{sf:?}");
        }
    }

    #[test]
    fn spread_factor_values_match_driver() {
        for sf in [SpreadFactor::S8, SpreadFactor::S2] {
            assert_eq!(driver_spread_factor(sf).as_u8(), sf as u8);
        }
    }
}
