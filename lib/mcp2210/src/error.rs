//! Driver errors.

use std::io;
use std::path::PathBuf;

use crate::protocol::MAX_TRANSFER;

/// Errors returned by the MCP2210 driver.
///
/// Variants that add context to an [`io::Error`] include its text in their
/// message and keep it in a field for inspection rather than returning it from
/// [`source`](std::error::Error::source), so chained error reports do not
/// print it twice.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// No MCP2210 is connected.
    #[error("no MCP2210 found")]
    NotFound,
    /// No connected MCP2210 has the requested USB serial.
    #[error("no MCP2210 with serial {0:?}")]
    SerialNotFound(String),
    /// The device stopped accepting commands or producing responses.
    #[error("command timeout")]
    CommandTimeout,
    /// The SPI bus is owned by another master.
    #[error("SPI bus busy")]
    BusBusy,
    /// The chip repeatedly reported an SPI transfer in progress without returning data.
    #[error("SPI transfer stalled")]
    TransferStalled,
    /// Listing the hidraw class directory failed.
    #[error("failed to list {}: {error}", path.display())]
    List {
        /// Directory that could not be listed.
        path: PathBuf,
        /// Underlying OS error.
        error: io::Error,
    },
    /// Opening the hidraw node failed.
    #[error("failed to open {path}: {error}")]
    Open {
        /// Device node that could not be opened.
        path: String,
        /// Underlying OS error.
        error: io::Error,
    },
    /// Writing a command report failed.
    #[error("failed to write report: {0}")]
    WriteReport(io::Error),
    /// A command report was only partially written; holds the bytes written.
    #[error("short write: {0} bytes")]
    ShortWrite(usize),
    /// Reading a response report failed.
    #[error("failed to read report: {0}")]
    ReadReport(io::Error),
    /// A response report was truncated; holds the bytes read.
    #[error("short response: {0} bytes")]
    ShortResponse(usize),
    /// Only responses to other commands arrived, more than the stale-response bound.
    #[error("response opcode 0x{response:02X} for command 0x{command:02X}")]
    ResponseOpcode {
        /// Opcode of the command sent.
        command: u8,
        /// Opcode of the last response discarded.
        response: u8,
    },
    /// A GPIO output pin passed to [`Device::configure`](crate::Device::configure) is outside 1-8.
    #[error("GPIO output pin {0} out of range 1-8")]
    InvalidOutputPin(u8),
    /// A GPIO pin passed to [`Device::set_gpio`](crate::Device::set_gpio) is outside 1-8.
    #[error("GPIO pin {0} out of range 1-8")]
    InvalidPin(u8),
    /// A transfer is empty or longer than [`MAX_TRANSFER`] bytes.
    #[error("transfer length {0} out of range 1-{max}", max = MAX_TRANSFER)]
    InvalidTransferLength(usize),
    /// An SPI response claims more received bytes than a report carries.
    #[error("response reports {0} received bytes")]
    InvalidReceivedCount(u8),
    /// An SPI response carried an unknown status code.
    #[error("SPI transfer status 0x{0:02X}")]
    SpiStatus(u8),
}

impl Error {
    /// Reports whether no matching MCP2210 is connected: [`Error::NotFound`]
    /// or [`Error::SerialNotFound`].
    pub fn is_not_found(&self) -> bool {
        matches!(self, Error::NotFound | Error::SerialNotFound(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages() {
        let os = || io::Error::from_raw_os_error(libc::EIO);
        let cases = [
            (Error::NotFound, "no MCP2210 found".to_owned()),
            (
                Error::SerialNotFound("ab\"c".into()),
                r#"no MCP2210 with serial "ab\"c""#.to_owned(),
            ),
            (Error::CommandTimeout, "command timeout".to_owned()),
            (Error::BusBusy, "SPI bus busy".to_owned()),
            (Error::TransferStalled, "SPI transfer stalled".to_owned()),
            (
                Error::List {
                    path: "/sys/class/hidraw".into(),
                    error: os(),
                },
                format!("failed to list /sys/class/hidraw: {}", os()),
            ),
            (
                Error::Open {
                    path: "/dev/hidraw3".into(),
                    error: os(),
                },
                format!("failed to open /dev/hidraw3: {}", os()),
            ),
            (
                Error::WriteReport(os()),
                format!("failed to write report: {}", os()),
            ),
            (Error::ShortWrite(64), "short write: 64 bytes".to_owned()),
            (
                Error::ReadReport(os()),
                format!("failed to read report: {}", os()),
            ),
            (
                Error::ShortResponse(63),
                "short response: 63 bytes".to_owned(),
            ),
            (
                Error::ResponseOpcode {
                    command: 0x42,
                    response: 0x0A,
                },
                "response opcode 0x0A for command 0x42".to_owned(),
            ),
            (
                Error::InvalidOutputPin(9),
                "GPIO output pin 9 out of range 1-8".to_owned(),
            ),
            (
                Error::InvalidPin(0),
                "GPIO pin 0 out of range 1-8".to_owned(),
            ),
            (
                Error::InvalidTransferLength(61),
                "transfer length 61 out of range 1-60".to_owned(),
            ),
            (
                Error::InvalidReceivedCount(61),
                "response reports 61 received bytes".to_owned(),
            ),
            (Error::SpiStatus(0x5), "SPI transfer status 0x05".to_owned()),
        ];
        for (err, want) in cases {
            assert_eq!(err.to_string(), want);
        }
    }

    #[test]
    fn not_found_covers_both_selector_forms() {
        assert!(Error::NotFound.is_not_found());
        assert!(Error::SerialNotFound("X".into()).is_not_found());
        assert!(!Error::CommandTimeout.is_not_found());
    }

    #[test]
    fn error_is_send_sync_static() {
        fn assert_bounds<T: Send + Sync + 'static>() {}
        assert_bounds::<Error>();
    }
}
