//! An open MCP2210: HID command exchange, chip/GPIO/SPI configuration, and SPI
//! transfers.

use std::fmt;
use std::io;
use std::thread;
use std::time::{Duration, Instant};

use crate::Error;
use crate::discovery;
use crate::hidraw::Hidraw;
use crate::protocol::{
    DEFAULT_SPI_CONFIG, MAX_TRANSFER, REPORT_LEN, SpiConfig, SpiReply, build_chip_settings,
    build_gpio_values, build_spi_settings, build_spi_transfer, parse_spi_transfer,
};

#[cfg(test)]
mod tests;

/// Bounds one HID request/response exchange. A healthy full-speed USB device
/// responds in milliseconds.
const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_millis(250);

/// Pause before retrying a HID write or read that would block.
const RETRY_INTERVAL: Duration = Duration::from_millis(1);

/// Bounds how many mismatched (stale) responses one command discards while
/// looking for the response to its request.
const MAX_STALE_DRAIN: usize = 16;

/// Bounds consecutive SPI responses that return no data. A 60-byte transaction
/// at 1 MHz completes within one USB HID interval; repeated in-progress or
/// empty responses indicate a wedged bridge.
const MAX_NO_PROGRESS_POLLS: usize = 16;

/// Raw HID report I/O beneath a [`Device`]: the hidraw node opened by
/// [`Device::open`], or a double injected with [`Device::from_transport`].
pub trait HidTransport: Send {
    /// Writes one output report: report number 0 followed by a
    /// [`REPORT_LEN`]-byte command. Returns the bytes written; an
    /// [`io::ErrorKind::WouldBlock`] error is retried until the command deadline.
    fn write_report(&mut self, report: &[u8]) -> io::Result<usize>;

    /// Reads one [`REPORT_LEN`]-byte input report into `buf`, waiting at most
    /// `timeout` for it. Fails with [`io::ErrorKind::WouldBlock`] when none is
    /// available; the read is retried until the command deadline.
    fn read_report(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize>;

    /// Releases the handle, reporting any close error. The default just drops it.
    fn close(self: Box<Self>) -> io::Result<()> {
        Ok(())
    }
}

/// An open connection to one MCP2210.
///
/// Methods block the calling thread. A command whose response does not arrive
/// within 250 ms fails with [`Error::CommandTimeout`]. Dropping the device
/// closes it.
pub struct Device {
    /// The HID handle; `None` once closed.
    hid: Option<Box<dyn HidTransport>>,
    /// SPI parameters programmed by `configure`.
    cfg: Option<SpiConfig>,
    /// Bounds one command exchange; tests shorten it.
    command_timeout: Duration,
    /// SPI "bytes per transaction" currently programmed into the chip, so
    /// `transfer` re-sends the SPI settings only when the size changes.
    last_tx_bytes: Option<usize>,
    /// Last GPIO output bitmap written, so each `set_gpio` preserves the other pins.
    gpio_values: u16,
}

impl Device {
    /// Opens an MCP2210.
    ///
    /// `selector` chooses the device: `""` selects the first MCP2210 found, a
    /// path beginning with `/dev/` opens that hidraw node directly (without
    /// checking that it is an MCP2210), and any other value is matched against
    /// each MCP2210's USB serial string.
    pub fn open(selector: &str) -> Result<Device, Error> {
        let devnode = discovery::resolve(selector)?;
        match Hidraw::open(&devnode) {
            Ok(hidraw) => Ok(Device::from_transport(hidraw)),
            Err(error) => Err(Error::Open {
                path: devnode,
                error,
            }),
        }
    }

    /// Wraps an already-open HID transport, such as a test double.
    pub fn from_transport(transport: impl HidTransport + 'static) -> Device {
        Device {
            hid: Some(Box::new(transport)),
            cfg: None,
            command_timeout: DEFAULT_COMMAND_TIMEOUT,
            last_tx_bytes: None,
            gpio_values: 0,
        }
    }

    /// Programs the chip's GPIO designations and the static SPI parameters.
    /// Call it once before [`transfer`](Device::transfer).
    ///
    /// GP0 is always the SPI chip select. `gpio_outputs` lists GPIO pins (1-8)
    /// to configure as outputs, driven low initially; all other pins stay
    /// inputs. A zero `bit_rate_hz` selects [`DEFAULT_SPI_CONFIG`].
    pub fn configure(&mut self, cfg: SpiConfig, gpio_outputs: &[u8]) -> Result<(), Error> {
        let cfg = if cfg.bit_rate_hz == 0 {
            DEFAULT_SPI_CONFIG
        } else {
            cfg
        };
        let mut out_mask = 0u16;
        for &pin in gpio_outputs {
            if !(1..=8).contains(&pin) {
                return Err(Error::InvalidOutputPin(pin));
            }
            out_mask |= 1 << pin;
        }
        self.command(&build_chip_settings(out_mask))?;
        // Program a placeholder transaction size; transfer re-programs it
        // whenever it changes.
        self.command(&build_spi_settings(cfg, 1))?;
        self.cfg = Some(cfg);
        self.last_tx_bytes = Some(1);
        self.gpio_values = 0;
        Ok(())
    }

    /// Drives GPIO `pin` (1-8) high or low, preserving the other pins' values.
    /// The pin must have been configured as an output.
    pub fn set_gpio(&mut self, pin: u8, high: bool) -> Result<(), Error> {
        if !(1..=8).contains(&pin) {
            return Err(Error::InvalidPin(pin));
        }
        if high {
            self.gpio_values |= 1 << pin;
        } else {
            self.gpio_values &= !(1 << pin);
        }
        self.command(&build_gpio_values(self.gpio_values))?;
        Ok(())
    }

    /// Runs one SPI transaction: clocks out `tx` (1 to [`MAX_TRANSFER`] bytes)
    /// under a single chip-select assertion and returns the bytes clocked in.
    pub fn transfer(&mut self, tx: &[u8]) -> Result<Vec<u8>, Error> {
        if tx.is_empty() || tx.len() > MAX_TRANSFER {
            return Err(Error::InvalidTransferLength(tx.len()));
        }
        if self.last_tx_bytes != Some(tx.len()) {
            // tx.len() <= MAX_TRANSFER, so it fits the 16-bit field.
            self.command(&build_spi_settings(self.spi_config(), tx.len() as u16))?;
            self.last_tx_bytes = Some(tx.len());
        }

        let first = build_spi_transfer(tx);
        // Later requests carry no data; they collect the remaining RX bytes.
        let drain = build_spi_transfer(&[]);
        let mut request = &first;
        let mut rx = Vec::with_capacity(tx.len());
        let mut no_progress = 0;
        while rx.len() < tx.len() {
            let resp = self.command(request)?;
            request = &drain;
            match parse_spi_transfer(&resp)? {
                SpiReply::Data(got) if !got.is_empty() => {
                    rx.extend_from_slice(got);
                    no_progress = 0;
                }
                SpiReply::Data(_) | SpiReply::InProgress => {
                    no_progress += 1;
                    if no_progress >= MAX_NO_PROGRESS_POLLS {
                        return Err(Error::TransferStalled);
                    }
                }
            }
        }
        Ok(rx)
    }

    /// Releases the HID handle. Closing again is a no-op; later commands fail
    /// with [`Error::Closed`].
    pub fn close(&mut self) -> Result<(), Error> {
        match self.hid.take() {
            Some(hid) => hid.close().map_err(Error::Io),
            None => Ok(()),
        }
    }

    /// Returns the SPI parameters programmed by `configure`, or the default if
    /// it was never called.
    fn spi_config(&self) -> SpiConfig {
        self.cfg.unwrap_or(DEFAULT_SPI_CONFIG)
    }

    /// Sends one command report and returns its response.
    ///
    /// The hidraw write contract prepends the report number (0 for the MCP2210,
    /// which does not use numbered reports); reads return the bare report.
    ///
    /// A previous, aborted session can leave unread responses queued on the
    /// device's interrupt-IN endpoint, and the first read would return one of
    /// those instead. Every command yields exactly one response, so the wanted
    /// reply is queued behind any stale ones: responses whose opcode does not
    /// match the request are discarded until the matching one arrives (bounded,
    /// so a wedged device cannot loop forever). One deadline covers the write,
    /// the reads, and the discarded responses.
    fn command(&mut self, req: &[u8; REPORT_LEN]) -> Result<[u8; REPORT_LEN], Error> {
        let hid = self.hid.as_mut().ok_or(Error::Closed)?;
        let mut report = [0; REPORT_LEN + 1];
        report[1..].copy_from_slice(req);
        let deadline = Instant::now() + self.command_timeout;

        loop {
            match hid.write_report(&report) {
                Err(err) if is_would_block(&err) => pause_until(deadline)?,
                Err(err) => return Err(Error::WriteReport(err)),
                Ok(n) if n != report.len() => return Err(Error::ShortWrite(n)),
                Ok(_) => break,
            }
        }

        let mut resp = [0; REPORT_LEN];
        let mut stale = 0;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match hid.read_report(&mut resp, remaining) {
                Err(err) if is_would_block(&err) => pause_until(deadline)?,
                Err(err) => return Err(Error::ReadReport(err)),
                Ok(n) if n != REPORT_LEN => return Err(Error::ShortResponse(n)),
                Ok(_) if resp[0] == req[0] => return Ok(resp),
                Ok(_) => {
                    // A stale response from an earlier aborted command: drop
                    // it and read on.
                    stale += 1;
                    if stale >= MAX_STALE_DRAIN {
                        return Err(Error::ResponseOpcode {
                            command: req[0],
                            response: resp[0],
                        });
                    }
                }
            }
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // Drop cannot report errors; call close to observe them.
        let _ = self.close();
    }
}

impl fmt::Debug for Device {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Device")
            .field("open", &self.hid.is_some())
            .field("cfg", &self.cfg)
            .field("last_tx_bytes", &self.last_tx_bytes)
            .field("gpio_values", &self.gpio_values)
            .finish_non_exhaustive()
    }
}

/// Sleeps briefly before retrying an operation that would block, or fails with
/// [`Error::CommandTimeout`] once the deadline has passed.
fn pause_until(deadline: Instant) -> Result<(), Error> {
    if Instant::now() < deadline {
        thread::sleep(RETRY_INTERVAL);
        Ok(())
    } else {
        Err(Error::CommandTimeout)
    }
}

fn is_would_block(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::WouldBlock
}
