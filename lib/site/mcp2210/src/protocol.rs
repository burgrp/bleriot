//! MCP2210 HID command reports (datasheet DS22288A §3): pure request builders
//! and response parsers, unit-tested without hardware.

use crate::Error;

/// Size of every MCP2210 HID command and response report.
pub const REPORT_LEN: usize = 64;

/// Largest SPI transaction [`Device::transfer`](crate::Device::transfer)
/// accepts. The MCP2210 moves up to 60 data bytes per HID report; PAN211x
/// register bursts are far smaller, so one report per transaction suffices.
pub const MAX_TRANSFER: usize = 60;

// Command opcodes.
pub(crate) const CMD_SET_CHIP_SETTINGS: u8 = 0x21;
pub(crate) const CMD_SET_GPIO_VALUES: u8 = 0x30;
pub(crate) const CMD_SET_SPI_SETTINGS: u8 = 0x40;
pub(crate) const CMD_SPI_TRANSFER: u8 = 0x42;

// SPI transfer response status codes (response byte 1).
pub(crate) const SPI_STATUS_OK: u8 = 0x00;
/// SPI transfer in progress; no data accepted.
pub(crate) const SPI_STATUS_IN_PROGRESS: u8 = 0xF8;
/// SPI bus owned by an external master.
pub(crate) const SPI_STATUS_BUS_BUSY: u8 = 0xF7;

/// GP0 pin designation: chip select (active low, driven by the SPI engine
/// around each transaction).
pub(crate) const GP_DESIGNATION_CHIP_SELECT: u8 = 0x01;

/// Static SPI master parameters programmed by
/// [`Device::configure`](crate::Device::configure).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpiConfig {
    /// SPI clock frequency in Hz; 0 selects [`DEFAULT_SPI_CONFIG`].
    pub bit_rate_hz: u32,
    /// SPI mode (0-3).
    pub mode: u8,
}

/// Conservative configuration for the PAN211x: 1 MHz, SPI mode 0 (CPOL=0, CPHA=0).
pub const DEFAULT_SPI_CONFIG: SpiConfig = SpiConfig {
    bit_rate_hz: 1_000_000,
    mode: 0,
};

/// Builds a Set-Chip-Settings (0x21) request that designates GP0 as the SPI
/// chip select and GP1-GP8 as GPIO. Pins whose bit is set in `gpio_outputs`
/// become outputs (initially low); the rest are inputs.
pub(crate) fn build_chip_settings(gpio_outputs: u16) -> [u8; REPORT_LEN] {
    let mut req = [0; REPORT_LEN];
    req[0] = CMD_SET_CHIP_SETTINGS;
    req[4] = GP_DESIGNATION_CHIP_SELECT;
    // req[5..=12] (GP1..GP8) stay 0 = GPIO.
    // req[13..=14] default GPIO output value 0: outputs start low.
    // req[15..=16] default GPIO direction, 1 = input: all inputs except the
    // requested outputs.
    let dir = 0x01FF & !gpio_outputs;
    req[15..17].copy_from_slice(&dir.to_le_bytes());
    // req[17] other chip settings 0: no interrupt counting, bus release on.
    req
}

/// Builds a Set-GPIO-Current-Pin-Value (0x30) request setting every GPIO
/// output level from `values` (bit n = GPn).
pub(crate) fn build_gpio_values(values: u16) -> [u8; REPORT_LEN] {
    let mut req = [0; REPORT_LEN];
    req[0] = CMD_SET_GPIO_VALUES;
    req[4..6].copy_from_slice(&values.to_le_bytes());
    req
}

/// Builds a Set-SPI-Transfer-Settings (0x40) request for the given clock, mode,
/// and bytes per transaction. Chip select GP0 idles high and is driven low for
/// the transaction.
pub(crate) fn build_spi_settings(cfg: SpiConfig, bytes_per_tx: u16) -> [u8; REPORT_LEN] {
    let mut req = [0; REPORT_LEN];
    req[0] = CMD_SET_SPI_SETTINGS;
    req[4..8].copy_from_slice(&cfg.bit_rate_hz.to_le_bytes());
    // Idle chip-select value: GP0 high.
    req[8] = 0x01;
    req[9] = 0x00;
    // Active chip-select value: GP0 low.
    req[10] = 0x00;
    req[11] = 0x00;
    // req[12..=17] inter-byte and chip-select delays stay 0.
    req[18..20].copy_from_slice(&bytes_per_tx.to_le_bytes());
    req[20] = cfg.mode;
    req
}

/// Builds a Transfer-SPI-Data (0x42) request carrying `data` (at most
/// [`MAX_TRANSFER`] bytes). Empty data collects received bytes from a
/// transaction still in progress.
pub(crate) fn build_spi_transfer(data: &[u8]) -> [u8; REPORT_LEN] {
    debug_assert!(data.len() <= MAX_TRANSFER);
    let mut req = [0; REPORT_LEN];
    req[0] = CMD_SPI_TRANSFER;
    req[1] = data.len() as u8;
    req[4..4 + data.len()].copy_from_slice(data);
    req
}

/// Successful outcome of one Transfer-SPI-Data response.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SpiReply<'a> {
    /// Bytes received in this report (possibly none yet).
    Data(&'a [u8]),
    /// The chip accepted no data because a transfer is still completing; retry
    /// to collect the remaining bytes.
    InProgress,
}

/// Validates a Transfer-SPI-Data response and returns the bytes it carries.
pub(crate) fn parse_spi_transfer(resp: &[u8; REPORT_LEN]) -> Result<SpiReply<'_>, Error> {
    match resp[1] {
        SPI_STATUS_OK => {
            let n = resp[2];
            if usize::from(n) > MAX_TRANSFER {
                return Err(Error::InvalidReceivedCount(n));
            }
            Ok(SpiReply::Data(&resp[4..4 + usize::from(n)]))
        }
        SPI_STATUS_IN_PROGRESS => Ok(SpiReply::InProgress),
        SPI_STATUS_BUS_BUSY => Err(Error::BusBusy),
        status => Err(Error::SpiStatus(status)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chip_settings() {
        let req = build_chip_settings(0);
        assert_eq!(req[0], CMD_SET_CHIP_SETTINGS);
        assert_eq!(
            req[4], GP_DESIGNATION_CHIP_SELECT,
            "GP0 must be chip select"
        );
        assert!(req[5..=12].iter().all(|&d| d == 0), "GP1-GP8 must be GPIO");
        assert_eq!((req[15], req[16]), (0xFF, 0x01), "all pins must be inputs");
    }

    #[test]
    fn chip_settings_outputs() {
        // GP1 and GP2 as outputs: clear bits 1 and 2 from the all-inputs 0x01FF.
        let req = build_chip_settings((1 << 1) | (1 << 2));
        assert_eq!((req[13], req[14]), (0, 0), "outputs must start low");
        assert_eq!(u16::from_le_bytes([req[15], req[16]]), 0x01F9);
    }

    #[test]
    fn gpio_values() {
        let req = build_gpio_values((1 << 1) | (1 << 2));
        assert_eq!(req[0], CMD_SET_GPIO_VALUES);
        assert_eq!((req[4], req[5]), (0x06, 0x00));
    }

    #[test]
    fn spi_settings() {
        let cfg = SpiConfig {
            bit_rate_hz: 0x0011_2233,
            mode: 2,
        };
        let req = build_spi_settings(cfg, 0x0102);
        assert_eq!(req[0], CMD_SET_SPI_SETTINGS);
        assert_eq!(req[4..8], [0x33, 0x22, 0x11, 0x00], "bit rate LE");
        assert_eq!((req[8], req[10]), (0x01, 0x00), "CS idle/active");
        assert_eq!((req[18], req[19]), (0x02, 0x01), "bytes per tx LE");
        assert_eq!(req[20], 2, "mode");
    }

    #[test]
    fn spi_transfer() {
        let req = build_spi_transfer(&[0xAA, 0xBB]);
        assert_eq!(req[0], CMD_SPI_TRANSFER);
        assert_eq!(req[1], 2);
        assert_eq!(req[4..6], [0xAA, 0xBB]);

        let empty = build_spi_transfer(&[]);
        assert_eq!(empty[1], 0);
    }

    #[test]
    fn parse_transfer_data() {
        let mut resp = [0; REPORT_LEN];
        resp[0] = CMD_SPI_TRANSFER;
        resp[1] = SPI_STATUS_OK;
        resp[2] = 3;
        resp[4..7].copy_from_slice(&[0x01, 0x02, 0x03]);
        assert_eq!(
            parse_spi_transfer(&resp).unwrap(),
            SpiReply::Data(&[0x01, 0x02, 0x03])
        );
    }

    #[test]
    fn parse_transfer_in_progress() {
        let mut resp = [0; REPORT_LEN];
        resp[1] = SPI_STATUS_IN_PROGRESS;
        assert_eq!(parse_spi_transfer(&resp).unwrap(), SpiReply::InProgress);
    }

    #[test]
    fn parse_transfer_bus_busy() {
        let mut resp = [0; REPORT_LEN];
        resp[1] = SPI_STATUS_BUS_BUSY;
        assert!(matches!(parse_spi_transfer(&resp), Err(Error::BusBusy)));
    }

    #[test]
    fn parse_transfer_received_count_bounds() {
        let mut resp = [0; REPORT_LEN];
        resp[2] = MAX_TRANSFER as u8;
        assert!(matches!(
            parse_spi_transfer(&resp),
            Ok(SpiReply::Data(data)) if data.len() == MAX_TRANSFER
        ));
        resp[2] = MAX_TRANSFER as u8 + 1;
        assert!(matches!(
            parse_spi_transfer(&resp),
            Err(Error::InvalidReceivedCount(61))
        ));
    }
}
