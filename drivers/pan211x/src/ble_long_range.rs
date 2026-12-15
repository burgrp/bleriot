//! BLE long-range (LE Coded PHY) mode (Go: `ble-longrange.go`).

use crate::common::{self, read, write, write_all};
use crate::regs::*;
use crate::{Clock, Error, MAX_CHANNEL, Registers, SerialInterface};

/// Wait between the soft-reset steps of [`DriverBleLongRange::init`].
const RESET_STEP_US: u32 = 1_000;

/// BLE Coded PHY spreading factor for transmission.
///
/// It sets the CI field of outgoing packets. The receiver detects the spread
/// factor of each incoming packet from its CI field, so S=2 and S=8 nodes can
/// share a network.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum SpreadFactor {
    /// S=8: highest range, about 125 kbps.
    #[default]
    S8 = 0,
    /// S=2: medium range, about 500 kbps.
    S2 = 1,
}

impl SpreadFactor {
    /// Returns the numeric value: S8 = 0, S2 = 1.
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Returns the spread factor for a numeric value, or `None` if unknown.
    pub const fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(SpreadFactor::S8),
            1 => Some(SpreadFactor::S2),
            _ => None,
        }
    }
}

impl TryFrom<u8> for SpreadFactor {
    type Error = u8;

    /// Converts a numeric value; an unknown value is returned as the error.
    fn try_from(value: u8) -> Result<Self, u8> {
        SpreadFactor::from_u8(value).ok_or(value)
    }
}

/// 4-byte BLE access address, used as the node identifier.
///
/// [`DriverBleLongRange::enable_rx_address`] writes it to an RX pipe filter, and
/// [`DriverBleLongRange::send`] writes it to TXADDR.
pub type AddressBle = [u8; 4];

/// Configuration for [`DriverBleLongRange::init`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct ConfigBleLongRange {
    /// Spreading factor of transmitted packets.
    pub spread_factor: SpreadFactor,
    /// Fixed payload length in bytes, also the largest payload
    /// [`DriverBleLongRange::send`] accepts.
    pub payload_len: u8,
    /// Bus between the host and the chip.
    pub serial_interface: SerialInterface,
}

/// PAN211x driver for BLE long-range mode: 16 MHz crystal, 9 dBm TX power,
/// fixed payload length.
///
/// The driver owns its register bus `R` and clock `C`. Use
/// [`registers_mut`](Self::registers_mut) to reach a bus that also carries
/// other functions, such as dongle LEDs or deferred transport errors.
#[derive(Debug)]
pub struct DriverBleLongRange<R, C> {
    registers: R,
    clock: C,
    payload_len: u8,
}

impl<R, C> DriverBleLongRange<R, C> {
    /// Creates a driver. No register is accessed until [`init`](Self::init).
    pub const fn new(registers: R, clock: C) -> Self {
        Self {
            registers,
            clock,
            payload_len: 0,
        }
    }

    /// Returns the register bus.
    pub const fn registers(&self) -> &R {
        &self.registers
    }

    /// Returns the register bus mutably.
    pub const fn registers_mut(&mut self) -> &mut R {
        &mut self.registers
    }

    /// Returns the clock.
    pub const fn clock(&self) -> &C {
        &self.clock
    }

    /// Returns the clock mutably.
    pub const fn clock_mut(&mut self) -> &mut C {
        &mut self.clock
    }

    /// Releases the register bus and the clock.
    pub fn release(self) -> (R, C) {
        (self.registers, self.clock)
    }
}

impl<R: Registers, C: Clock> DriverBleLongRange<R, C> {
    /// Initializes the chip for BLE long range: soft reset, factory calibration
    /// from eFuse, mode configuration, and RF calibration. The chip ends in RX
    /// on the calibration channel ([`RF_CH_CAL`], 2485 MHz) with the whitening
    /// seed of BLE channel 37. The Go documentation claims channel 37
    /// (2402 MHz), but the register writes are the same in both drivers.
    ///
    /// Call [`set_channel_ble`](Self::set_channel_ble) or
    /// [`set_channel_rf`](Self::set_channel_rf) afterwards. Returns
    /// [`Error::NoDevice`] if the eFuse data is invalid, for example because no
    /// chip answers, and [`Error::Calibration`] if a calibration phase fails.
    /// The fixed waits take about 58 ms.
    pub fn init(&mut self, cfg: &ConfigBleLongRange) -> Result<(), Error<R::Error>> {
        self.payload_len = cfg.payload_len;
        let r = &mut self.registers;
        let clock = &mut self.clock;

        // Step 1: ensure Page 0.
        write(r, PAGE_CFG, 0x00)?;

        // Step 2: enter STB3 with soft reset to bring all Page 0 registers to defaults.
        write(r, STATE_CFG, STATE_STB3_INIT)?;
        clock.delay_us(RESET_STEP_US);
        write(r, STATE_CFG, STATE_STB3)?;
        clock.delay_us(RESET_STEP_US);
        write(r, SYS_CFG, SYS_CFG_RESET)?;
        clock.delay_us(RESET_STEP_US);
        write(r, SYS_CFG, SYS_CFG_RELEASE)?;
        // The soft reset disables 3-wire SPI reads; enable them before any read.
        if cfg.serial_interface == SerialInterface::Spi3W {
            write(r, SPI_CFG, SPI_CFG_INIT_3W)?;
        }
        // Required for the 16 MHz crystal before any Page 1 access.
        write(r, RF_OSC_CFG, RF_OSC_CFG_16MHZ)?;

        // Step 3: read eFuse factory calibration from Page 1.
        write_all(
            r,
            &[
                (PAGE_CFG, 0x01),
                (P1_OTP_CTL, OTP_CTL_START),
                (P1_OTP_DATA, OTP_READ_WORD2),
            ],
        )?;
        let value2 = read(r, P1_OTP_DATA)?;
        write(r, P1_OTP_DATA, OTP_READ_WORD4)?;
        let value4 = read(r, P1_OTP_DATA)?;
        write(r, P1_OTP_CTL, OTP_CTL_STOP)?;
        if value2 & OTP_VALID_MASK != OTP_VALID_VAL {
            return Err(Error::NoDevice);
        }
        let cal_bit = u8::from(value2 & OTP_CAL_MASK == 0);
        write(r, P1_PA_TUNE_47, 0x83 | ((value2 >> 1) & 0x70))?;
        write(r, P1_PA_TUNE_43, 0x10 | cal_bit)?;

        // Step 4: Page 1 pre-configuration.
        write_all(r, &PAGE1_CONFIG)?;

        // Step 5: Page 0 configuration.
        write_all(
            r,
            &[
                (PAGE_CFG, 0x00),
                (XTAL_CFG, (value4 >> 4) | 0xC0),
                (LP_CFG, 0x0D),
                // 0xFC: 3-byte CRC | BLE mode | whitening | CRC_SKIP_ADDR | LSB first.
                (
                    WMODE_CFG0,
                    CRC_3B | WORK_MODE_BLE | WHITEN_EN_BIT | CRC_SKIP_ADDR_BIT | ENDIAN_LITTLE,
                ),
                // 0xB2: RX_GOON | 128-byte FIFO | DPY_EN | 4-byte address.
                (
                    WMODE_CFG1,
                    RX_GOON_BIT | FIFO_128_BIT | DPY_EN_BIT | ADDR_4B,
                ),
                // ADDR_ERR_THR (bits [6:4]) = 0: exact address match.
                (PID_CFG, 0x00),
                (RXPLLEN_CFG, cfg.payload_len),
                (TXPLLEN_CFG, cfg.payload_len),
                (RFIRQ_CFG, 0x7F),
                // One auto-inserted header byte, TX and RX FEC, spread factor in bits [1:0].
                (
                    PKT_EXT_CFG,
                    HDR_LEN_EXIST_BIT
                        | HDR_LEN_1_BIT
                        | PRI_TX_FEC_BIT
                        | PRI_RX_FEC_BIT
                        | cfg.spread_factor.as_u8(),
                ),
                // Every BLE mode needs ACCADDR_SCR_DIS: the access address is never whitened.
                (WHITEN_CFG, ACCADDR_SCR_DIS_BIT | ble_whiten_seed(37)),
                (TXAUTO_CFG, 0x00),
                // 0x40: continuous RX; PRE_SYNC_EN = 0 (the LR demodulator detects the preamble).
                (TRXMODE_CFG, RX_CONTINUOUS_BIT),
                (BLEMATCH_CFG0, BLELEN_EQUAL),
                (WLIST1_CFG, 0xCC),
                (WLIST2_CFG, 0xCC),
                (WLIST3_CFG, 0xCC),
                (WLIST4_CFG, 0xCC),
                (WLIST5_CFG, 0xCC),
                (BLEMATCHSTART_CFG, 0x00),
                (RF_CHANNEL_CFG, RF_CH_CAL),
                (RF_PA_MODE_CFG, 0x32), // 16 MHz value
                (RF_PA_POUT_CFG, RF_PA_POUT_CFG_9DBM),
                (RF_RSSI_TH1, 0xDD),
                (RF_RSSI_TH2, 0xC9),
                (RF_RSSI_TH3, 0xB7),
                // RF_RSSI_FIX0–3 and RF_GAIN_WORD0–3 are not written on 16 MHz.
                (RF_TX_ANA_TIME, 0x64),  // 16 MHz value
                (RF_RX_PLL_SETUP, 0x19), // 16 MHz value
                (RF_PA_RAMP_DLY, 0x40),  // 16 MHz value
                (MISC_CFG, PID_LOW_SEL_BIT),
            ],
        )?;

        // Step 6: RF calibration, five phases in strict order on Page 1.
        common::run_calibration(r, clock)
    }

    /// Tunes to BLE logical channel `ble_ch_index` (0–39). Uses the BLE channel
    /// map and the BLE whitening seed, so packets stay compliant with LE Coded
    /// PHY peers. Channels 37–39 are the advertising channels.
    ///
    /// Returns [`Error::InvalidChannel`] for an index above 39.
    pub fn set_channel_ble(&mut self, ble_ch_index: u8) -> Result<(), Error<R::Error>> {
        let rf_ch = ble_channel_to_rf(ble_ch_index).ok_or(Error::InvalidChannel)?;
        self.set_channel(rf_ch, ble_whiten_seed(ble_ch_index))
    }

    /// Tunes to raw RF channel `rf_ch` (0–[`MAX_CHANNEL`], 2400 + `rf_ch` MHz)
    /// with the 7-bit whitening seed `whiten_seed` (bit 7 is ignored). The
    /// transmitter and the receiver must use the same seed.
    ///
    /// This bypasses the BLE channel map and the BLE whitening seed, so
    /// standard BLE peers cannot decode the packets. It is meant for
    /// proprietary links that control both ends, for example to use a quiet
    /// part of the band. Channels near 0 and 83 spill outside the ISM band, so
    /// keep a margin from the edges.
    ///
    /// Returns [`Error::InvalidChannel`] for a channel above [`MAX_CHANNEL`].
    pub fn set_channel_rf(&mut self, rf_ch: u8, whiten_seed: u8) -> Result<(), Error<R::Error>> {
        if rf_ch > MAX_CHANNEL {
            return Err(Error::InvalidChannel);
        }
        self.set_channel(rf_ch, whiten_seed & 0x7F)
    }

    /// Writes the RF channel and whitening seed in STB3, then returns to RX.
    /// ACCADDR_SCR_DIS is always set: the BLE framing requires it for the
    /// receiver to sync.
    fn set_channel(&mut self, rf_ch: u8, whiten_seed: u8) -> Result<(), Error<R::Error>> {
        let r = &mut self.registers;
        common::ensure_stb3(r)?;
        write(r, RF_CHANNEL_CFG, rf_ch)?;
        write(r, WHITEN_CFG, ACCADDR_SCR_DIS_BIT | whiten_seed)?;
        common::enter_rx(r)
    }

    /// Sets the receive address of pipe `pipe_index` (0–5) and enables the
    /// pipe.
    ///
    /// Pipes 0 and 1 use the full address. Pipes 2–5 use only `addr[0]`; their
    /// upper bytes are shared with pipe 1, so set pipe 1 first. Returns
    /// [`Error::InvalidPipe`] for an index above 5.
    pub fn enable_rx_address(
        &mut self,
        pipe_index: u8,
        addr: AddressBle,
    ) -> Result<(), Error<R::Error>> {
        common::enable_rx_address(&mut self.registers, pipe_index, &addr)
    }

    /// Disables pipe `pipe_index` (0–5) and keeps its stored address. Returns
    /// [`Error::InvalidPipe`] for an index above 5.
    pub fn disable_rx_address(&mut self, pipe_index: u8) -> Result<(), Error<R::Error>> {
        common::disable_rx_address(&mut self.registers, pipe_index)
    }

    /// Transmits `payload` to `dst`, waits up to 10 ms for TX to finish, and
    /// then returns to RX.
    ///
    /// The payload must not exceed the configured payload length; otherwise
    /// returns [`Error::PayloadTooLarge`]. On a TX error, such as
    /// [`Error::Timeout`], the driver still tries to return to RX. A failure to
    /// return to RX is reported only when TX succeeded.
    pub fn send(&mut self, dst: AddressBle, payload: &[u8]) -> Result<(), Error<R::Error>> {
        common::send(
            &mut self.registers,
            &mut self.clock,
            self.payload_len,
            &dst,
            payload,
        )
    }

    /// Checks for a received packet without blocking.
    ///
    /// Returns the packet length after copying the packet into `buf`. A packet
    /// longer than `buf` is truncated. Returns `None` if no packet is pending.
    /// Like the Go driver, it also returns `None` when a register access fails,
    /// and drops the error. A bus that needs those errors must record them
    /// itself; read them back through
    /// [`registers_mut`](Self::registers_mut).
    pub fn receive(&mut self, buf: &mut [u8]) -> Option<usize> {
        common::receive(&mut self.registers, buf)
    }
}

/// Step 4 of [`DriverBleLongRange::init`]: Page 1 pre-configuration for BLE
/// long range with a 16 MHz crystal. P1_RF_TUNE_32/33 (Gaussian filter) are not
/// written: BLE uses its own modulator path.
const PAGE1_CONFIG: [(u8, u8); 10] = [
    // Enables the Coded PHY demodulator path; absent in standard BLE beacon mode.
    (P1_DEMOD_CFG, P1_DEMOD_LR),
    (P1_RF_TUNE_27, 0xAA),
    (P1_RF_TUNE_37, 0x15),
    (P1_RF_TUNE_3A, 0x14),
    (P1_RF_TUNE_3E, 0xF1),
    (P1_RF_TUNE_3F, 0xD2), // 16 MHz only
    (P1_RF_TUNE_40, 0x20), // 16 MHz only
    (P1_VCO_PA_CTL, P1_VCO_PA_CTL_16MHZ),
    (P1_PA_BIAS, PA_BIAS_9DBM),
    (P1_RF_TUNE_4C, 0x48),
];

/// Maps BLE logical channel 0–39 to its RF_CHANNEL_CFG value (2400 + n MHz).
fn ble_channel_to_rf(ch: u8) -> Option<u8> {
    match ch {
        0..=10 => Some(4 + 2 * ch),          // 2404–2424 MHz
        11..=36 => Some(28 + 2 * (ch - 11)), // 2428–2478 MHz (skips 2426 = ch 38)
        37 => Some(RF_CH_BLE_37),            // 2402 MHz
        38 => Some(RF_CH_BLE_38),            // 2426 MHz
        39 => Some(RF_CH_BLE_39),            // 2480 MHz
        _ => None,
    }
}

/// The 7-bit BLE data-whitening seed for channel index 0–39:
/// `bit_reverse7(ch | 0x40)`.
fn ble_whiten_seed(ch: u8) -> u8 {
    (ch | 0x40).reverse_bits() >> 1
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Go loop: shift the low 7 bits out LSB first into the result.
    fn whiten_seed_reference(ch: u8) -> u8 {
        let mut x = ch | 0x40;
        let mut r = 0;
        for _ in 0..7 {
            r = (r << 1) | (x & 1);
            x >>= 1;
        }
        r
    }

    #[test]
    fn whiten_seed_is_bit_reversed_channel() {
        for ch in 0..=u8::MAX {
            assert_eq!(
                ble_whiten_seed(ch),
                whiten_seed_reference(ch),
                "channel {ch}"
            );
        }
        assert_eq!(ble_whiten_seed(37), WHITEN_BLE_CH37);
        assert_eq!(ble_whiten_seed(38), WHITEN_BLE_CH38);
        assert_eq!(ble_whiten_seed(39), WHITEN_BLE_CH39);
    }

    #[test]
    fn ble_channel_map() {
        let mut seen = [false; 128];
        for ch in 0..40 {
            let rf = ble_channel_to_rf(ch).unwrap();
            assert!(
                rf.is_multiple_of(2) && (2..=80).contains(&rf),
                "channel {ch} -> {rf}"
            );
            assert!(!seen[usize::from(rf)], "duplicate RF channel {rf}");
            seen[usize::from(rf)] = true;
        }
        assert_eq!(ble_channel_to_rf(0), Some(4));
        assert_eq!(ble_channel_to_rf(10), Some(24));
        assert_eq!(ble_channel_to_rf(11), Some(28));
        assert_eq!(ble_channel_to_rf(36), Some(78));
        assert_eq!(ble_channel_to_rf(37), Some(2));
        assert_eq!(ble_channel_to_rf(38), Some(26));
        assert_eq!(ble_channel_to_rf(39), Some(80));
        assert!((40..=u8::MAX).all(|ch| ble_channel_to_rf(ch).is_none()));
    }

    #[test]
    fn spread_factor_values_match_go() {
        assert_eq!(SpreadFactor::default(), SpreadFactor::S8);
        assert_eq!((SpreadFactor::S8.as_u8(), SpreadFactor::S2.as_u8()), (0, 1));
        assert_eq!(SpreadFactor::S2.as_u8(), PRI_CI_S2);
        assert_eq!(SpreadFactor::S8.as_u8(), PRI_CI_S8);
        assert_eq!(SpreadFactor::try_from(1), Ok(SpreadFactor::S2));
        assert_eq!(SpreadFactor::try_from(2), Err(2));
        assert_eq!(SpreadFactor::from_u8(0), Some(SpreadFactor::S8));
    }

    #[test]
    fn config_default_is_go_zero_value() {
        let cfg = ConfigBleLongRange::default();
        assert_eq!(cfg.spread_factor, SpreadFactor::S8);
        assert_eq!(cfg.payload_len, 0);
        assert_eq!(cfg.serial_interface, SerialInterface::Spi3W);
        assert_eq!(SerialInterface::Spi3W as u8, 0);
        assert_eq!(SerialInterface::Spi4W as u8, 1);
        assert_eq!(SerialInterface::I2c as u8, 2);
    }
}
