//! PAN211x register addresses and field values (Go: `registers-const.go`).
//!
//! Addresses are 7-bit. On I2C the access byte is `reg << 1 | rw` (0 = write,
//! 1 = read). Notation: registers marked (P0) are Page 0 only; (P1) are Page 1
//! only; (shared) are accessible from either page.
//!
//! Bit-field names and functional descriptions come from the ES_Tool v2.x
//! decompiled sources (genconfig_reg.pyc). Where the ES_Tool name differs from
//! the SDK header name, both are noted.

// ── Page 0 register addresses ────────────────────────────────────────────────

/// PAGE_CFG selects the active register bank. (shared)
/// 0x00 = Page 0 (user registers); 0x01 = Page 1 (analog RF / calibration).
/// Always restore to 0x00 after any Page 1 access.
pub const PAGE_CFG: u8 = 0x00;
/// TRX_FIFO is the TX/RX FIFO access point. (P0)
/// Burst-write loads the TX FIFO; burst-read drains the RX FIFO.
pub const TRX_FIFO: u8 = 0x01;
/// STATE_CFG controls the operating state machine. (shared)
/// Write STATE_* values. Must be in STB3 before changing configuration registers.
pub const STATE_CFG: u8 = 0x02;
/// SYS_CFG: system control and soft reset. (P0)
/// `bit[1]` = SOFT_RSTL (active low); `bit[2]` = IRQ_DATA_MUX_EN.
pub const SYS_CFG: u8 = 0x03;
/// SPI_CFG: SPI/I2C bus interface configuration. (P0)
/// `bit[7]` = REG_SPI3_REN (must be set before entering STB3).
/// On Page 1 this address maps to P1_OTP_DATA.
pub const SPI_CFG: u8 = 0x04;
/// XTAL_CFG: crystal load-capacitor trim. (P0)
/// Write (OTP_word4 >> 4) | 0xC0. On Page 1 this address maps to P1_OTP_CTL.
/// ES_Tool calls this IPTAT_CFG (IPTAT bias current trim).
pub const XTAL_CFG: u8 = 0x05;
/// I2C_CFG / LP_CFG: low-power and interface control register. (P0)
/// ES_Tool name: LP_CFG. See LP_CFG_* bit constants below.
/// Default 0x05 = EN_DIG_COREPOWER | PTAT_TEMP_TRIM(0b010).
pub const I2C_CFG: u8 = 0x06;
/// ES_Tool alias for [`I2C_CFG`].
pub const LP_CFG: u8 = 0x06;
/// WMODE_CFG0: protocol, CRC, whitening, endianness. (P0)
/// `[7:6]`=CRC_MODE `[5]`=CHIP_MODE `[4]`=NORDIC_ENHANCE `[3]`=WHITEN_EN `[2]`=CRC_SKIP_ADDR `[1]`=TX_NOACK `[0]`=ENDIAN
pub const WMODE_CFG0: u8 = 0x07;
/// WMODE_CFG1: FIFO size, dynamic payload, enhanced mode, address width. (P0)
/// `[7]`=RX_GOON `[6]`=PRI_EXIT_RX `[5]`=FIFO_128_EN `[4]`=DPY_EN `[3]`=ENHANCE `[1:0]`=ADDR_BYTE_LEN
pub const WMODE_CFG1: u8 = 0x08;
/// RXPLLEN_CFG: fixed RX payload length in bytes. (P0)
/// Ignored when DPY_EN=1.
pub const RXPLLEN_CFG: u8 = 0x09;
/// TXPLLEN_CFG: number of bytes to transmit from FIFO. (P0)
/// Must be written before every TX if length varies.
pub const TXPLLEN_CFG: u8 = 0x0A;
/// RFIRQ_CFG: interrupt mask. (P0)
/// 0 = interrupt enabled; 1 = masked. Use IRQ_* bit constants.
pub const RFIRQ_CFG: u8 = 0x0B;
/// PID_CFG: PID manual control and address-error threshold. (P0)
/// `[7]`=PID_MANUAL_EN `[6:4]`=ADDR_ERR_THR `[3:2]`=RX_PID_MANUAL `[1:0]`=TX_PID_MANUAL
pub const PID_CFG: u8 = 0x0C;
/// TRXTWTL_CFG: TX<->RX switch wait time, bits `[7:0]`. (P0)
pub const TRXTWTL_CFG: u8 = 0x0D;
/// TRXTWTH_CFG: TX<->RX switch wait time, bits `[14:8]`. (P0)
pub const TRXTWTH_CFG: u8 = 0x0E;
/// PIPE0_RXADDR0–4: 5-byte hardware RX address filter for pipe 0. (P0)
/// Byte 0 is the LSB (first byte on air). Default 0xCC×5.
pub const PIPE0_RXADDR0: u8 = 0x0F;
/// Byte 1 of the pipe 0 RX address; see [`PIPE0_RXADDR0`].
pub const PIPE0_RXADDR1: u8 = 0x10;
/// Byte 2 of the pipe 0 RX address; see [`PIPE0_RXADDR0`].
pub const PIPE0_RXADDR2: u8 = 0x11;
/// Byte 3 of the pipe 0 RX address; see [`PIPE0_RXADDR0`].
pub const PIPE0_RXADDR3: u8 = 0x12;
/// Byte 4 of the pipe 0 RX address; see [`PIPE0_RXADDR0`].
pub const PIPE0_RXADDR4: u8 = 0x13;
/// TXADDR0–4: TX destination address, same byte order as PIPE0_RXADDR. (P0)
/// Must match the receiver's PIPE0_RXADDR for hardware filtering to pass.
pub const TXADDR0: u8 = 0x14;
/// Byte 1 of the TX address; see [`TXADDR0`].
pub const TXADDR1: u8 = 0x15;
/// Byte 2 of the TX address; see [`TXADDR0`].
pub const TXADDR2: u8 = 0x16;
/// Byte 3 of the TX address; see [`TXADDR0`].
pub const TXADDR3: u8 = 0x17;
/// Byte 4 of the TX address; see [`TXADDR0`].
pub const TXADDR4: u8 = 0x18;
/// PKT_EXT_CFG: auto-insert header bytes, FEC / spread-spectrum. (P0)
/// `[7]`=W_RX_MAX_CTRL_EN `[6]`=HDR_LEN_EXIST `[5:4]`=HDR_LEN_NUMB `[3]`=PRI_TX_FEC `[2]`=PRI_RX_FEC `[1:0]`=PRI_CI_MODE
pub const PKT_EXT_CFG: u8 = 0x19;
/// SCR_CFG / WHITEN_CFG: whitening LFSR seed and address-skip flag. (P0)
/// ES_Tool calls this SCR_CFG (scrambler config); same register.
/// `[7]`=ACCADDR_SCR_DIS (skip address in whitening) `[6:0]`=SCR_INI (seed).
pub const WHITEN_CFG: u8 = 0x1A;
/// ES_Tool alias for [`WHITEN_CFG`].
pub const SCR_CFG: u8 = 0x1A;
/// TXHDR0_CFG: auto-inserted TX header byte 0. (P0)
/// Only used when PKT_EXT_CFG.HDR_LEN_EXIST=1.
/// On Page 1 this address maps to P1_CAL_CTL.
pub const TXHDR0_CFG: u8 = 0x1B;
/// TXHDR1_CFG: auto-inserted TX header byte 1. (P0)
pub const TXHDR1_CFG: u8 = 0x1C;
/// TXRAMADDR_CFG: TX FIFO RAM start offset (normally 0x00). (P0)
pub const TXRAMADDR_CFG: u8 = 0x1D;
/// RXRAMADDR_CFG: RX FIFO RAM start offset (normally 0x00). (P0)
pub const RXRAMADDR_CFG: u8 = 0x1E;
/// RXPIPE_CFG: enable bits for RX pipes 0–5. (P0)
/// `[7:6]`=RESERVED (must not be written) `[5:0]`=PIPE_EN_5..0
pub const RXPIPE_CFG: u8 = 0x1F;
/// PIPE1_RXADDR0–4: 5-byte RX address for pipe 1. (P0)
pub const PIPE1_RXADDR0: u8 = 0x20;
/// Byte 1 of the pipe 1 RX address; see [`PIPE1_RXADDR0`].
pub const PIPE1_RXADDR1: u8 = 0x21;
/// Byte 2 of the pipe 1 RX address; see [`PIPE1_RXADDR0`].
pub const PIPE1_RXADDR2: u8 = 0x22;
/// Byte 3 of the pipe 1 RX address; see [`PIPE1_RXADDR0`].
pub const PIPE1_RXADDR3: u8 = 0x23;
/// Byte 4 of the pipe 1 RX address; see [`PIPE1_RXADDR0`].
pub const PIPE1_RXADDR4: u8 = 0x24;
/// PIPE2–5_RXADDR0: LSB of pipes 2–5 address. (P0)
/// MSBs are shared with pipe 1.
pub const PIPE2_RXADDR0: u8 = 0x25;
/// LSB of the pipe 3 RX address; see [`PIPE2_RXADDR0`].
pub const PIPE3_RXADDR0: u8 = 0x26;
/// LSB of the pipe 4 RX address; see [`PIPE2_RXADDR0`].
pub const PIPE4_RXADDR0: u8 = 0x27;
/// LSB of the pipe 5 RX address; see [`PIPE2_RXADDR0`].
pub const PIPE5_RXADDR0: u8 = 0x28;
/// TXAUTO_CFG: auto-retransmit delay and count (enhanced mode only). (P0)
/// `[7:4]`=ARD (delay = 250µs×(ARD+1)) `[3:0]`=ARC (0=off, max 14).
pub const TXAUTO_CFG: u8 = 0x29;
/// TRXMODE_CFG: TX/RX mode selection and pre-sync options. (P0)
/// `[7]`=TX_CFG_MODE `[6:5]`=RX_CFG_MODE `[4]`=PRE_2BYTE_MODE `[0]`=PRE_SYNC_EN (must stay 1).
pub const TRXMODE_CFG: u8 = 0x2A;
/// RXTIMEOUTL_CFG / RXTIMEOUTH_CFG: 16-bit RX timeout in µs. (P0)
/// Default 0x07D0 = 2000 µs. Write low byte first.
pub const RXTIMEOUTL_CFG: u8 = 0x2B;
/// RX timeout bits `[15:8]`; see [`RXTIMEOUTL_CFG`].
pub const RXTIMEOUTH_CFG: u8 = 0x2C;
/// BLEMATCH_CFG0: BLE sniffer, whitelist filter, length filter. (P0)
/// `[7]`=SNIF_EN `[6:4]`=WL_MATCH_MODE `[3:2]`=BLELEN_MATCH_MODE `[1:0]`=`PATT_MATCH_THRESHOLD[9:8]`
pub const BLEMATCH_CFG0: u8 = 0x2D;
/// BLEMATCH_CFG1: pattern match threshold bits `[7:0]`. (P0)
/// Default 0x28. ES_Tool: never modify.
pub const BLEMATCH_CFG1: u8 = 0x2E;
/// WLIST0–5_CFG: 6-byte BLE whitelist AdvA (byte 0 = `bits[7:0]`). (P0)
pub const WLIST0_CFG: u8 = 0x2F;
/// BLE whitelist AdvA byte 1; see [`WLIST0_CFG`].
pub const WLIST1_CFG: u8 = 0x30;
/// BLE whitelist AdvA byte 2; see [`WLIST0_CFG`].
pub const WLIST2_CFG: u8 = 0x31;
/// BLE whitelist AdvA byte 3; see [`WLIST0_CFG`].
pub const WLIST3_CFG: u8 = 0x32;
/// BLE whitelist AdvA byte 4; see [`WLIST0_CFG`].
pub const WLIST4_CFG: u8 = 0x33;
/// BLE whitelist AdvA byte 5; see [`WLIST0_CFG`].
pub const WLIST5_CFG: u8 = 0x34;
/// BLEMATCHSTART_CFG: packet byte offset where whitelist matching begins. (P0)
/// `[7]`=LQI_EN_2BYTE `[5:0]`=PLD_START_BYTE. Default 0x07.
pub const BLEMATCHSTART_CFG: u8 = 0x35;
/// RF_DATARATE_CFG: air data rate. (P0)
/// `[5:4]`=BW_MODE (0=1Mbps, 1=2Mbps, 3=250kbps). Other bits are reserved.
/// Chip resets to 1 Mbps (full register value 0x45). Use DATARATE_REG_* constants.
pub const RF_DATARATE_CFG: u8 = 0x36;
/// RF_OSC_CFG: oscillator select and demodulator zero-crossing offset. (P0)
/// `[7]`=OSC_SEL (1=external crystal, 0=internal RC) `[6:0]`=ZCONES_OFFSET.
/// Must be written before Page1 OTP read when using 16 MHz crystal.
pub const RF_OSC_CFG: u8 = 0x37;
/// RF_ZC_CFG: demodulator zero-crossing normal shift and scale. (P0)
/// `[6:5]`=ZCNORMAL_SHIFT `[4:0]`=ZCONES_SCALE.
pub const RF_ZC_CFG: u8 = 0x38;
/// RF_CHANNEL_CFG: RF channel. (P0)
/// Center frequency = 2400 + RF_CHANNEL_CFG MHz. Range 0–83.
pub const RF_CHANNEL_CFG: u8 = 0x39;
/// RF_CH_OFFSET_CFG: channel frequency fine offset, bits `[7:0]`. (P0)
pub const RF_CH_OFFSET_CFG: u8 = 0x3A;
/// RF_FREQ_OVR_L / _M / _H: 23-bit manual frequency offset override. (P0)
/// Only active when `RF_FREQ_OVR_H.bit[7]`=FREQUENCY_OFFSET_OVRDWD_SEL=1.
/// This register holds bits `[7:0]`.
pub const RF_FREQ_OVR_L: u8 = 0x3B;
/// Frequency offset override bits `[15:8]`; see [`RF_FREQ_OVR_L`].
pub const RF_FREQ_OVR_M: u8 = 0x3C;
/// Frequency offset override: `[7]`=OVR_SEL `[6:0]`=`bits[22:16]`; see [`RF_FREQ_OVR_L`].
pub const RF_FREQ_OVR_H: u8 = 0x3D;
/// RF_SDNINT_CFG: sigma-delta notch interrupt config. (P0)
/// `[6]`=SDNINT_SEL `[5:0]`=SDNINT_OVRD.
pub const RF_SDNINT_CFG: u8 = 0x3E;
/// RF_FREQ_CORR_RX_L / _H: 16-bit RX frequency correction word. (P0)
/// Loaded into demodulator. See PAN211_SetXTALFreq for 16 MHz values.
/// This register holds bits `[7:0]`.
pub const RF_FREQ_CORR_RX_L: u8 = 0x3F;
/// RX frequency correction bits `[15:8]`; see [`RF_FREQ_CORR_RX_L`].
pub const RF_FREQ_CORR_RX_H: u8 = 0x40;
/// RF_FREQ_CORR_TX_L / _H: 16-bit TX frequency correction word. (P0)
/// Used in carrier-wave mode to cancel crystal frequency deviation.
/// This register holds bits `[7:0]`.
pub const RF_FREQ_CORR_TX_L: u8 = 0x41;
/// TX frequency correction bits `[15:8]`; see [`RF_FREQ_CORR_TX_L`].
pub const RF_FREQ_CORR_TX_H: u8 = 0x42;
/// RF_PA_MODE_CFG: RF PA mode and RX ADC clock control. (P0)
/// `[7]`=RXADC_MODE_MANUAL_EN `[6]`=RXADC_MODE_SEL `[5:4]`=TXPA_MODE_SEL
/// `[3]`=EN_RXADCCLK `[2]`=FSYNVCO_TXCTK `[1:0]`=RXFLTR_IF
/// Written during data-rate configuration and TX power table application.
pub const RF_PA_MODE_CFG: u8 = 0x43;
/// RF_PA_POUT_CFG: TX PA output current and LDO selection. (P0)
/// `[7:4]`=TXPA_POUT_CRNT `[3:0]`=TXPA_LDO_SEL. TX-power dependent.
pub const RF_PA_POUT_CFG: u8 = 0x44;
/// IRQ_MUX_CFG: IRQ pin function selection. (P0)
/// `[3:2]`=OCLK_SEL `[1:0]`=IRQ_MUX (00=IRQ, 01=clock out, 10=PA ctrl).
pub const IRQ_MUX_CFG: u8 = 0x45;
/// RF_AGC_CFG: AGC enable override and IQ filter mode. (P0)
/// `[4]`=AGC_EN_OVRD_SEL `[3]`=AGC_EN_OVRD `[2:0]`=AGC_IQFLTR_MODE.
pub const RF_AGC_CFG: u8 = 0x46;
/// RF_AGC_FLTR_CFG: AGC filter override mode and coefficient. (P0)
/// `[7:6]`=AGC_FLTROVRD_MD `[5:0]`=AGC_IQFLTR_COEFF.
pub const RF_AGC_FLTR_CFG: u8 = 0x47;
/// RF_AGC_WAIT_L: AGC wait time bits `[7:0]`. (P0)
pub const RF_AGC_WAIT_L: u8 = 0x48;
/// RF_AGC_WAIT_H: AGC wait time bits `[12:8]`. (P0)
/// `[4:0]`=AGC_WAIT_TIME_12_8.
pub const RF_AGC_WAIT_H: u8 = 0x49;
/// RF_AGC_SW_WAIT_L: AGC switch wait time bits `[7:0]`. (P0)
pub const RF_AGC_SW_WAIT_L: u8 = 0x4A;
/// RF_AGC_SW_WAIT_H: AGC switch wait time bits `[12:8]` and switch control. (P0)
/// `[6]`=SWITCH_TMR_EN `[5]`=AGC_SWITCH_FREEZE `[4:0]`=AGC_WAIT_TIME_SWITCH_12_8.
pub const RF_AGC_SW_WAIT_H: u8 = 0x4B;
/// RF_AGC_ITER_CFG: AGC freeze and iteration limit. (P0)
/// `[7]`=AGC_FREEZE `[4]`=AGC_ITERATION_FREEZE `[3:0]`=AGC_ITERATION_LIMIT.
pub const RF_AGC_ITER_CFG: u8 = 0x4D;
/// RF_AGC_GAIN_CFG: AGC gain select and manual gain override. (P0)
/// `[6]`=GAIN_SEL (1=use GAIN_OVRD) `[5:0]`=GAIN_OVRD.
/// In non-AGC mode: write 0x7E (GAIN_SEL=1, GAIN_OVRD=62) as recommended baseline,
/// then SetRxGain adjusts GAIN_OVRD: 46 for low gain, 62 for high gain.
pub const RF_AGC_GAIN_CFG: u8 = 0x4E;
/// RF_RSSI_AVG_CFG / RF_RSSI_AVG_CFG2: RSSI averaging config. (P0)
pub const RF_RSSI_AVG_CFG: u8 = 0x4F;
/// RSSI averaging config 2; see [`RF_RSSI_AVG_CFG`].
pub const RF_RSSI_AVG_CFG2: u8 = 0x51;
/// RF_RSSI_ERR_CFG: RSSI error flag enable and gap config. (P0)
/// `[6]`=RSSI_ERR_FLAG_EN `[5:0]`=RSSI_GAP_CFG.
pub const RF_RSSI_ERR_CFG: u8 = 0x53;
/// RF_RSSI_THRESH: RSSI threshold for AGC switching. (P0)
pub const RF_RSSI_THRESH: u8 = 0x54;
/// RF_RSSI_TH1–3: RSSI AGC threshold levels. (P0)
/// Written during Init for non-AGC mode. Values differ for AGC mode.
pub const RF_RSSI_TH1: u8 = 0x55;
/// RSSI AGC threshold level 2; see [`RF_RSSI_TH1`].
pub const RF_RSSI_TH2: u8 = 0x56;
/// RSSI AGC threshold level 3; see [`RF_RSSI_TH1`].
pub const RF_RSSI_TH3: u8 = 0x57;
/// RF_RSSI_INIT: RSSI initial value for AGC. (P0)
pub const RF_RSSI_INIT: u8 = 0x58;
/// RF_RSSI_HYS: RSSI hysteresis for AGC. (P0)
pub const RF_RSSI_HYS: u8 = 0x59;
/// RF_RSSI_FIX0–3: fixed RSSI calibration words. (P0)
/// Set by ES_Tool based on chip mode; not computed.
pub const RF_RSSI_FIX0: u8 = 0x5A;
/// Fixed RSSI calibration word 1; see [`RF_RSSI_FIX0`].
pub const RF_RSSI_FIX1: u8 = 0x5B;
/// Fixed RSSI calibration word 2; see [`RF_RSSI_FIX0`].
pub const RF_RSSI_FIX2: u8 = 0x5C;
/// Fixed RSSI calibration word 3: 0xDC=low-gain RX, 0xD4=high-gain RX.
pub const RF_RSSI_FIX3: u8 = 0x5D;
/// RF_GAIN_WORD0–3: AGC gain table entries. (P0)
/// Fixed calibration values. In high-gain RX mode RF_GAIN_WORD3 changes.
pub const RF_GAIN_WORD0: u8 = 0x5E;
/// AGC gain table entry 1; see [`RF_GAIN_WORD0`].
pub const RF_GAIN_WORD1: u8 = 0x5F;
/// AGC gain table entry 2; see [`RF_GAIN_WORD0`].
pub const RF_GAIN_WORD2: u8 = 0x60;
/// AGC gain table entry 3: 0x2E low-gain, 0x3E high-gain RX.
pub const RF_GAIN_WORD3: u8 = 0x61;
/// RF_RSSI_CONV: RSSI conversion gain. (P0)
pub const RF_RSSI_CONV: u8 = 0x62;
/// RF_RSSI_BYPASS: RSSI bypass control. (P0)
pub const RF_RSSI_BYPASS: u8 = 0x63;
/// RF_LDO_ANA_TIME: LDO analog setup/close timing. (P0)
/// `[7:5]`=LDO_ANA_CLOSE_TIME `[4:0]`=LDO_ANA_SETUP_TIME.
pub const RF_LDO_ANA_TIME: u8 = 0x64;
/// RF_TX_PLL_TIME: TX RF PLL timing. (P0)
/// `[6:4]`=TX_RFPLL_CLOSE_TIME `[3:0]`=TX_RFPLL_SETUP_TIME.
pub const RF_TX_PLL_TIME: u8 = 0x65;
/// RF_TX_ANA_TIME: TX analog setup time. (P0)
/// Written 0x34 during Init.
pub const RF_TX_ANA_TIME: u8 = 0x66;
/// RF_RX_PLL_TIME: RX RF PLL timing. (P0)
/// `[6:4]`=RX_RFPLL_CLOSE_TIME `[2:0]`=TX_ANA_CLOSE_TIME.
pub const RF_RX_PLL_TIME: u8 = 0x67;
/// RF_RX_PLL_SETUP: RX RF PLL setup time. (P0)
/// `[5:0]`=RX_RFPLL_SETUP_TIME. Written 0x0D during Init.
pub const RF_RX_PLL_SETUP: u8 = 0x68;
/// RF_RX_ANA_TIME: RX analog close/setup timing. (P0)
/// `[7:5]`=RX_ANA_CLOSE_TIME `[4:0]`=RX_ANA_SETUP_TIME.
pub const RF_RX_ANA_TIME: u8 = 0x69;
/// RF_EN_DIG_CFG: digital TX/RX and PLL enable override register. (P0)
/// `[7]`=TX_EN_DIG `[6]`=RX_EN_DIG `[5]`=TX_RFPLL_EN `[4]`=RX_RFPLL_EN
/// `[3]`=TX_EN_ANA `[2]`=RX_EN_ANA `[1]`=OSC_BUF_EN `[0]`=LDO_ANA_EN.
/// Written in carrier-wave entry/exit sequence.
pub const RF_EN_DIG_CFG: u8 = 0x6A;
/// RF_PA_EN_CFG: PA enable and ramp control. (P0)
/// `[7]`=EN_PA `[6]`=EN_RAMP `[5:0]`=RAMP_DLY_TIME_UP.
/// Written in carrier-wave entry/exit sequence.
pub const RF_PA_EN_CFG: u8 = 0x6B;
/// RF_PA_BUF_CFG: PA buffer enable and PA outside timing. (P0)
pub const RF_PA_BUF_CFG: u8 = 0x6C;
/// RF_PA2_DLY: PA2 delay time down. (P0)
pub const RF_PA2_DLY: u8 = 0x6D;
/// RF_PA_RAMP_DLY: PA ramp delay select. (P0)
/// `[6:4]`=PA_RAM_DN_DLY_SEL `[2:0]`=PA_RAM_UP_DLY_SEL. Written 0x20 during Init.
pub const RF_PA_RAMP_DLY: u8 = 0x6E;
/// MISC_CFG: ACK pipe, IRQ polarity, PID mode, NDC preamble. (P0)
/// `[6]`=ENH_NOACK_RX_CONT_DIS `[5]`=I_NDC_PREAMBLE_SEL `[4]`=PID_LOW_SEL
/// `[3]`=IRQ_HIGH_EN `[2:0]`=ACK_PIPE.
pub const MISC_CFG: u8 = 0x6F;
/// RF_PH_SHFT_H: phase shift K3/K4 high bits. (P0)
pub const RF_PH_SHFT_H: u8 = 0x70;
/// RF_PH_SHFT_K4: phase shift K4 bits `[6:0]`. (P0)
pub const RF_PH_SHFT_K4: u8 = 0x71;
/// RF_RESERVED_72: reserved register, do not write. (P0)
pub const RF_RESERVED_72: u8 = 0x72;
/// RFIRQFLG: interrupt status flags (write 1 to clear). (P0)
/// Use IRQ_* bit constants.
pub const RFIRQFLG: u8 = 0x73;
/// STATUS0: RX pipe number, CI error, and PID (read-only). (P0)
/// `[7]`=RX_CI_ERR `[6:4]`=RX_SYNC_ADDR (pipe 0–5; 7=FIFO empty) `[3:2]`=RX_PID `[1:0]`=TX_PID.
pub const STATUS0: u8 = 0x74;
/// STATUS1: received header byte 0 (read-only). (P0)
/// Valid after RX_IRQ. In BLE mode = PDU type byte.
pub const STATUS1: u8 = 0x75;
/// STATUS2: received header byte 1 (read-only). (P0)
/// In BLE mode = PDU length byte.
pub const STATUS2: u8 = 0x76;
/// STATUS3: received payload length in bytes (read-only). (P0)
pub const STATUS3: u8 = 0x77;
/// RF_AGC_STATUS: AGC switch count (read-only). (P0)
pub const RF_AGC_STATUS: u8 = 0x78;
/// RF_AGC_STATUS2: EFUSE IRQ, gain index, AGC iteration count (read-only). (P0)
pub const RF_AGC_STATUS2: u8 = 0x79;
/// PKT_RSSI_L / PKT_RSSI_H: 14-bit RSSI of the last received packet (read-only). (P0)
pub const PKT_RSSI_L: u8 = 0x7A;
/// Packet RSSI high bits; see [`PKT_RSSI_L`].
pub const PKT_RSSI_H: u8 = 0x7B;
/// RF_RSSI_ABS_L / _H: 14-bit absolute RSSI value (read-only). (P0)
pub const RF_RSSI_ABS_L: u8 = 0x7C;
/// Absolute RSSI high byte: `[7]`=MAC_IS_IDLE `[6]`=DEMOD_ACK `[5:0]`=`ABS_VAL[13:8]`; see [`RF_RSSI_ABS_L`].
pub const RF_RSSI_ABS_H: u8 = 0x7D;
/// RT_RSSI_L / RT_RSSI_H: 14-bit real-time ambient noise RSSI (read-only). (P0)
/// On Page 1, 0x7F maps to P1_CAL_STATUS_DONE instead.
pub const RT_RSSI_L: u8 = 0x7E;
/// Real-time RSSI high bits; see [`RT_RSSI_L`].
pub const RT_RSSI_H: u8 = 0x7F;

// ── Page 1 register addresses ─────────────────────────────────────────────────

// Select Page 1 with PAGE_CFG = 0x01. Addresses below access different physical
// registers than their Page 0 counterparts. Always restore PAGE_CFG = 0x00
// before returning to normal operation.

/// P1_OTP_DATA: OTP calibration data register. Dual-use with SPI_CFG (0x04).
/// Write 0x04 → read word 2 (value2). Write 0x08 → read word 4 (value4).
pub const P1_OTP_DATA: u8 = 0x04;
/// P1_OTP_CTL: OTP mode control. Dual-use with XTAL_CFG (0x05).
/// Write OTP_CTL_START before reading, OTP_CTL_STOP after.
pub const P1_OTP_CTL: u8 = 0x05;
/// P1_DEMOD_CFG: BLE Coded PHY demodulator control. (P1 only)
/// `bit[5]`=DEMOD_BLE_LONG_RANGE, `bit[4]`=DEMOD_EN_OFF_EST_TIMEOUT.
pub const P1_DEMOD_CFG: u8 = 0x0B;
/// P1_CAL_CTL: calibration FSM control. Dual-use with TXHDR0_CFG (0x1B).
/// `[7]`=FSM_DCOC `[6]`=FSM_BW_CAL `[5]`=FSM_OFST_CAL `[4]`=FSM_2P_CAL
/// `[3]`=FSM_VCO_CAL `[0]`=CAL_EN.
/// Write CAL_* values in sequence. Poll P1_CAL_STATUS_* for completion.
pub const P1_CAL_CTL: u8 = 0x1B;
/// P1_RF_TUNE_27: two-point calibration code offset and cover. (P1)
/// `[7]`=HIGH_RF `[6:5]`=CODE_OFFSET `[4:0]`=TP_CODE_COVER.
/// ES_Tool recommended value: 0xCA (HIGH_RF=1, CODE_OFFSET=4, TP_CODE_COVER=10).
/// Note: SDK example uses 0xAA (CODE_OFFSET=2); ES_Tool and SDK differ on CODE_OFFSET.
pub const P1_RF_TUNE_27: u8 = 0x27;
/// P1_RF_TUNE_32 / P1_RF_TUNE_33: TX Gaussian filter / FSYN DAC config. (P1)
/// 0x32: `[6:5]`=INBAND_DELAY `[4:0]`=GAUSS_SCALE. Init 0x1E.
/// 0x33: `[7:6]`=OUTBAND_DELAY `[5:0]`=DF_SEL. Init 0x19.
pub const P1_RF_TUNE_32: u8 = 0x32;
/// TX Gaussian filter / FSYN DAC config (P1); see [`P1_RF_TUNE_32`].
pub const P1_RF_TUNE_33: u8 = 0x33;
/// P1_RF_TUNE_37: RX LNA and filter enable. (P1)
/// `[7:5]`=EN_RXLNA_CG `[4]`=EN_RXOFSTCMP `[3:0]`=RXLNA_ICORE. Init 0x15.
pub const P1_RF_TUNE_37: u8 = 0x37;
/// P1_RF_TUNE_3A: RX filter tuning. (P1)
/// `[7:6]`=RXFLTRTUNE_OFST `[5:4]`=RXFLTR_GAIN2B `[3]`=RXFLTR_GAIN2A `[2:0]`=RXFLTR_VCM.
/// Bits `[7:6]` are written during data-rate config: 0=1Mbps/2Mbps, 1=250kbps.
/// Init 0x14.
pub const P1_RF_TUNE_3A: u8 = 0x3A;
/// P1_TX_PWR_AMP: TX PA output current (power level). (P1)
/// `[7]`=TXPA_POUT_CRNT `[4]`=TX_DCC_ISEL `[3]`=LDO_PA_BYPASS_EN `[2:0]`=TXPA_POUT_RES.
/// 0x17 = 9 dBm; 0x13 = 0 dBm.
pub const P1_TX_PWR_AMP: u8 = 0x3C;
/// P1_RF_TUNE_3E: FSYN PFD and XO hysteresis config. (P1)
/// `[4]`=EN_FSYNPFD `[3:2]`=FSYNXO_HYS `[1:0]`=FSYNPFD_DELAY. Init 0xF1.
pub const P1_RF_TUNE_3E: u8 = 0x3E;
/// P1_RF_TUNE_3F: FSYN charge pump config. (P1)
/// `[7]`=EN_FSYNCHP `[6]`=EN_FSYNCHP_SHIFT `[4]`=EN_FSYNCP_FV `[3:0]`=FSYNCHP_IOUT.
/// Init 0xD2. For 16 MHz crystal + AGC or 2 Mbps: write 0xD2.
pub const P1_RF_TUNE_3F: u8 = 0x3F;
/// P1_RF_TUNE_40: FSYN LPF config. (P1)
/// `[6:4]`=FSYNCHP_NSHIFT `[3]`=FSYNLPF_C3 `[2:0]`=FSYNCHP_PSHIFT.
/// Init 0x20. For 16 MHz crystal + AGC or 2 Mbps: write 0x20.
pub const P1_RF_TUNE_40: u8 = 0x40;
/// P1_VCO_PA_CTL: FSYN LPF enable and DAC voltage select. (P1)
/// `[7]`=EN_FSYNLPF `[6]`=EN_FSYNLPF_VCDN `[5:4]`=FSYNLPF_DAC_VSEL
/// `[3]`=FSYNLPF_BYP_FT `[2]`=FSYNLPF_R3 `[1:0]`=FSYNLPF_R1.
/// 0xA6 = 16 MHz crystal; 0xA2 = 32 MHz crystal.
pub const P1_VCO_PA_CTL: u8 = 0x41;
/// P1_CW_TUNE: FSYN VCO enable and tuning. (P1)
/// `[7]`=EN_FSYNVCO `[5:4]`=FSYNVCO_VD_SW `[3:0]`=FSYNVCO_ICORE.
/// 0x4E = carrier-wave active; 0x00 = normal (also 0x05 default).
pub const P1_CW_TUNE: u8 = 0x42;
/// P1_PA_TUNE_43: FSYN VCO bias current. OTP-dependent. (P1)
/// `[7:4]`=FSYNVCO_IPOLYIPTAT_IBIAS `[3]`=FSYNVCO_TXCTK `[1:0]`=FSYNVCO_FC_TUNE.
/// Write 0x10 | calBit (calBit from OTP word 2 `bit[4]`).
pub const P1_PA_TUNE_43: u8 = 0x43;
/// P1_PA_BIAS: RF matching network capacitor values. (P1)
/// ES_Tool: EN_RFMTCHNTWKPA + C1VAL/C2VAL TX/RX fields.
/// 0xB0 = 9 dBm matching; 0xBD = 0 dBm matching.
pub const P1_PA_BIAS: u8 = 0x46;
/// P1_PA_TUNE_47: IPOLY current trim. OTP-dependent. (P1)
/// `[7]`=EN_IPOLY `[6:4]`=IPOLY_TRIM.
/// Write 0x83 | ((value2 >> 1) & 0x70).
pub const P1_PA_TUNE_47: u8 = 0x47;
/// P1_TX_PWR_CTL: LDO analog and RFFE trim. (P1)
/// `[7:4]`=LDO_ANA_TRIM `[3:0]`=LDO_RFFE_TRIM.
/// 0x88 for both 0 dBm and 9 dBm.
pub const P1_TX_PWR_CTL: u8 = 0x48;
/// P1_TX_DAC: TX DAC configuration. (P1)
/// `[7]`=TX_DAC_GC (1=high gain for 1Mbps/2Mbps; 0=low gain for 250kbps)
/// `[6:4]`=TX_DAC_ISEL (always 4) `[3]`=TX_DAC_CLKINV `[2:0]`=TX_DAC_VSEL.
/// Written during data-rate configuration.
pub const P1_TX_DAC: u8 = 0x49;
/// P1_RF_TUNE_4C: FSYN XO cap and TX DAC bandwidth. (P1)
/// `[7]`=FSYNXO_CAP2 `[6]`=EN_TX_DAC `[5]`=TX_DAC_BW (1=wide for 2Mbps, 0=narrow)
/// `[4]`=FSYNXO_STARTUP_FAST `[3:0]`=LDO_HP_TRIM.
/// Init 0x48. TX_DAC_BW bit written during data-rate config.
pub const P1_RF_TUNE_4C: u8 = 0x4C;
/// P1_CAL_STATUS_PHASE1: RX filter calibration done flag. (P1)
/// `[7]`=RXFIL_CAL_DONE_3. Poll `bit[7]` after CAL_PHASE1.
pub const P1_CAL_STATUS_PHASE1: u8 = 0x6D;
/// P1_CAL_STATUS_VCO: VCO calibration status. (P1)
/// `[7]`=TWO_POINT_CAL_DONE `[6]`=VCOAT_MCHCALDONE `[5]`=VCO_READY `[4:0]`=TWO_POINT_CODE.
/// Poll `bit[6]` (VCOAT_MCHCALDONE) after CAL_VCO.
pub const P1_CAL_STATUS_VCO: u8 = 0x70;
/// P1_CAL_STATUS_DONE: frequency / phase-2 calibration done. Dual-use with RT_RSSI_H (0x7F).
/// `[7]`=REGION_BIN_SRCH_DONE. Poll `bit[7]` after CAL_FREQ or CAL_PHASE2.
pub const P1_CAL_STATUS_DONE: u8 = 0x7F;

// ── STATE_CFG operation codes ─────────────────────────────────────────────────

/// STATE_STB3_INIT: STB3 with EN_LS_3V=0. Written first during Init to reset
/// the state machine before EN_LS_3V is asserted via STATE_STB3.
pub const STATE_STB3_INIT: u8 = 0x04;
/// STATE_STB3: Standby 3 with EN_LS_3V=1 (bit 6). Primary idle state.
/// Enter before modifying any configuration register.
pub const STATE_STB3: u8 = 0x74;
/// STATE_TX: Transmit mode with EN_LS_3V=1.
pub const STATE_TX: u8 = 0x75;
/// STATE_RX: Receive mode with EN_LS_3V=1.
pub const STATE_RX: u8 = 0x76;
/// STATE_SLEEP: enter low-power sleep (register contents retained).
/// Sequence: write STATE_STB3, then STATE_SLEEP.
pub const STATE_SLEEP: u8 = 0x21;
/// STATE_WAKE: exit sleep. Follow with STATE_STB3 and 1 ms crystal delay.
pub const STATE_WAKE: u8 = 0x22;

// ── RFIRQFLG / RFIRQ_CFG bit constants ───────────────────────────────────────

// Used in both the mask register (RFIRQ_CFG) and the flag register (RFIRQFLG).
// In RFIRQ_CFG: 0 = interrupt enabled, 1 = masked.
// In RFIRQFLG: write 1 to clear the flag.

/// TX complete.
pub const IRQ_TX: u8 = 0x80;
/// Max retransmits reached.
pub const IRQ_MAX_RT: u8 = 0x40;
/// Address match error.
pub const IRQ_ADDR_ERR: u8 = 0x20;
/// CRC error.
pub const IRQ_CRC_ERR: u8 = 0x10;
/// Payload length error.
pub const IRQ_LEN_ERR: u8 = 0x08;
/// Duplicate PID.
pub const IRQ_PID_ERR: u8 = 0x04;
/// RX timeout.
pub const IRQ_RX_TIMEOUT: u8 = 0x02;
/// Valid packet received.
pub const IRQ_RX: u8 = 0x01;
/// All flags.
pub const IRQ_ALL: u8 = 0xFF;

// ── SPI_CFG values ────────────────────────────────────────────────────────────

/// SPI_CFG_INIT_3W must be written before entering STB3.
/// REG_SPI3_REN=1 enables 3-wire SPI reads; 0b011 are reserved constant bits.
/// After soft-reset, reading SPI_CFG should return this value (chip-present check).
pub const SPI_CFG_INIT_3W: u8 = 0x83;

// ── SYS_CFG values ────────────────────────────────────────────────────────────

/// SYS_CFG_RESET asserts SOFT_RSTL (active low). Delay 1 ms before release.
pub const SYS_CFG_RESET: u8 = 0x00;
/// SYS_CFG_RELEASE releases SOFT_RSTL.
pub const SYS_CFG_RELEASE: u8 = 0x02;
/// SYS_CFG_NORMAL sets IRQ_DATA_MUX_EN=1 and releases reset.
/// Written after OTP read is complete.
pub const SYS_CFG_NORMAL: u8 = 0x06;

// ── LP_CFG (0x06) bit constants ───────────────────────────────────────────────

// ES_Tool name for I2C_CFG. Controls LDO, power management, and IRQ muxing.

/// Enable high-power LDO.
pub const LP_CFG_EN_LDO_HP: u8 = 0x80;
/// Power-up enable.
pub const LP_CFG_PWR_UP: u8 = 0x40;
/// Enable power management.
pub const LP_CFG_EN_PM: u8 = 0x20;
/// CE/interrupt source.
pub const LP_CFG_CE_INT: u8 = 0x10;
/// Mux IRQ signal onto I2C SDA pin (I2C mode: set 1)
pub const LP_CFG_IRQ_I2C_MUX_EN: u8 = 0x08;
/// Temperature trim field, bits `[2:1]`.
pub const LP_CFG_PTAT_TEMP_TRIM: u8 = 0x06;
/// Enable digital core power.
pub const LP_CFG_EN_DIG: u8 = 0x01;

// ── WMODE_CFG0 field values ───────────────────────────────────────────────────

/// CRC mode bits `[7:6]`: CRC off.
pub const CRC_OFF: u8 = 0x00;
/// CRC mode: 1-byte CRC.
pub const CRC_1B: u8 = 0x40;
/// CRC mode: 2-byte CRC.
pub const CRC_2B: u8 = 0x80;
/// CRC mode: 3-byte CRC (required for BLE).
pub const CRC_3B: u8 = 0xC0;
/// CHIP_MODE bit `[5]`: 1 for FS01 / FS32 / BLE.
/// XN297L: CHIP_MODE and NORDIC_ENHANCE both 0. FS01: CHIP_MODE=1, NORDIC_ENHANCE=0.
/// BLE/FS32: both 1.
pub const CHIP_MODE_BIT: u8 = 0x20;
/// NORDIC_ENHANCE bit `[4]`: 1 for FS32 / BLE (not FS01).
pub const NORDIC_ENHANCE_BIT: u8 = 0x10;
/// Composite WORK_MODE value (bits `[5:4]`): XN297L / XN297 compatible.
pub const WORK_MODE_XN297L: u8 = 0x00;
/// WORK_MODE: FS01 mode.
pub const WORK_MODE_FS01: u8 = 0x20;
/// WORK_MODE: FS32 mode.
pub const WORK_MODE_FS32: u8 = 0x30;
/// WORK_MODE: BLE mode (same bits as FS32; differentiated by other config).
pub const WORK_MODE_BLE: u8 = 0x30;
/// WHITEN_EN bit `[3]`.
pub const WHITEN_EN_BIT: u8 = 0x08;
/// CRC_SKIP_ADDR bit `[2]`.
pub const CRC_SKIP_ADDR_BIT: u8 = 0x04;
/// TX_NOACK bit `[1]`.
pub const TX_NOACK_BIT: u8 = 0x02;
/// ENDIAN bit `[0]` set: XN297L-compatible.
pub const ENDIAN_BIG: u8 = 0x01;
/// ENDIAN bit `[0]` clear: BLE.
pub const ENDIAN_LITTLE: u8 = 0x00;

// ── WMODE_CFG1 field values ───────────────────────────────────────────────────

/// Stay in RX after packet received.
pub const RX_GOON_BIT: u8 = 0x80;
/// Force exit RX.
pub const PRI_EXIT_RX_BIT: u8 = 0x40;
/// 128-byte FIFO (vs 64-byte)
pub const FIFO_128_BIT: u8 = 0x20;
/// Dynamic payload length.
pub const DPY_EN_BIT: u8 = 0x10;
/// Enhanced mode (auto-ACK, PID)
pub const ENHANCE_BIT: u8 = 0x08;
/// Address width bits `[1:0]`: 2 bytes.
pub const ADDR_2B: u8 = 0x00;
/// Address width: 3 bytes.
pub const ADDR_3B: u8 = 0x01;
/// Address width: 4 bytes.
pub const ADDR_4B: u8 = 0x02;
/// Address width: 5 bytes.
pub const ADDR_5B: u8 = 0x03;

// ── PKT_EXT_CFG bit constants ─────────────────────────────────────────────────

/// HDR_LEN_EXIST enables auto-insertion of header bytes before the payload.
/// When set, FIFO must contain only payload (no header prefix).
pub const HDR_LEN_EXIST_BIT: u8 = 0x40;
/// HDR_LEN_NUMB (bits `[5:4]`): insert 1 header byte.
pub const HDR_LEN_1_BIT: u8 = 0x10;
/// HDR_LEN_NUMB: insert 2 header bytes.
pub const HDR_LEN_2_BIT: u8 = 0x20;
/// PRI_TX_FEC bit `[3]`: TX FEC / spread spectrum.
pub const PRI_TX_FEC_BIT: u8 = 0x08;
/// PRI_RX_FEC bit `[2]`: RX FEC / spread spectrum.
pub const PRI_RX_FEC_BIT: u8 = 0x04;
/// PRI_CI_MODE (bits `[1:0]`) for S=2.
pub const PRI_CI_S2: u8 = 0x01;
/// PRI_CI_MODE for S=8 (corrected: 0x02 was the reserved value; S8=PRI_CI_MODE=00).
pub const PRI_CI_S8: u8 = 0x00;
/// P1_DEMOD_LR: write to P1_DEMOD_CFG to enable BLE Coded PHY (LongRange) demodulator.
pub const P1_DEMOD_LR: u8 = 0x30;
/// PKT_EXT_CFG_BLE: auto-insert 2-byte BLE header (PDU type + length). 0x60.
pub const PKT_EXT_CFG_BLE: u8 = HDR_LEN_EXIST_BIT | HDR_LEN_2_BIT;

// ── WHITEN_CFG / SCR_CFG values ──────────────────────────────────────────────

/// WHITEN_SKIP_ADDR_BIT / ACCADDR_SCR_DIS: whitening starts after address field.
/// Not needed in BLE WORK_MODE; address skipping is automatic.
pub const WHITEN_SKIP_ADDR_BIT: u8 = 0x80;
/// ES_Tool alias for [`WHITEN_SKIP_ADDR_BIT`].
pub const ACCADDR_SCR_DIS_BIT: u8 = 0x80;
/// WHITEN_DEFAULT: XN297L-compatible whitening seed.
pub const WHITEN_DEFAULT: u8 = 0x7F;
/// Whitening seed for BLE ch 37 / RF_CH 0x02 / 2402 MHz.
/// BLE advertising channel seeds (WORK_MODE_BLE, no SKIP_ADDR bit) follow
/// bit_reverse7(BLE_channel_index | 0x40).
pub const WHITEN_BLE_CH37: u8 = 0x53;
/// Whitening seed for BLE ch 38 / RF_CH 0x1A / 2426 MHz.
pub const WHITEN_BLE_CH38: u8 = 0x33;
/// Whitening seed for BLE ch 39 / RF_CH 0x50 / 2480 MHz.
pub const WHITEN_BLE_CH39: u8 = 0x73;

// ── RXPIPE_CFG bit constants ──────────────────────────────────────────────────

/// RXPIPE_CFG enable bit for pipe 0.
pub const PIPE0_EN: u8 = 0x01;
/// RXPIPE_CFG enable bit for pipe 1.
pub const PIPE1_EN: u8 = 0x02;
/// RXPIPE_CFG enable bit for pipe 2.
pub const PIPE2_EN: u8 = 0x04;
/// RXPIPE_CFG enable bit for pipe 3.
pub const PIPE3_EN: u8 = 0x08;
/// RXPIPE_CFG enable bit for pipe 4.
pub const PIPE4_EN: u8 = 0x10;
/// RXPIPE_CFG enable bit for pipe 5.
pub const PIPE5_EN: u8 = 0x20;

// ── TRXMODE_CFG bit constants ─────────────────────────────────────────────────

/// TX_CFG_MODE bit `[7]`: 0 = single burst, 1 = continuous carrier. Single burst.
pub const TX_SINGLE_BIT: u8 = 0x00;
/// TX_CFG_MODE: continuous carrier.
pub const TX_CONTINUOUS_BIT: u8 = 0x80;
/// RX_CFG_MODE bits `[6:5]`: single.
pub const RX_SINGLE_BIT: u8 = 0x00;
/// RX_CFG_MODE: single with timeout.
pub const RX_TIMEOUT_BIT: u8 = 0x20;
/// RX_CFG_MODE: continuous.
pub const RX_CONTINUOUS_BIT: u8 = 0x40;
/// PRE_2BYTE_MODE bit `[4]`: enable 2-byte preamble.
pub const PRE_2BYTE_MODE_BIT: u8 = 0x10;
/// PRE_SYNC_EN bit `[0]`: preamble detect. Default=1; must remain set.
pub const PRE_SYNC_EN_BIT: u8 = 0x01;
/// TRXMODE_CFG_NORMAL: single TX, continuous RX, pre-sync enabled. 0x41.
pub const TRXMODE_CFG_NORMAL: u8 = TX_SINGLE_BIT | RX_CONTINUOUS_BIT | PRE_SYNC_EN_BIT;

// ── RF_OSC_CFG (0x37) values ──────────────────────────────────────────────────

/// OSC_SEL: 1 = external crystal, 0 = internal RC.
pub const RF_OSC_SEL_BIT: u8 = 0x80;
/// Demodulator zero-crossing offset field.
pub const ZCONES_OFFSET_MASK: u8 = 0x7F;
/// RF_OSC_CFG_16MHZ: preset for 16 MHz external crystal.
/// OSC_SEL=1, ZCONES_OFFSET=0x60. Must be written before Page1 OTP read.
pub const RF_OSC_CFG_16MHZ: u8 = 0xE0;
/// RF_OSC_CFG_32MHZ: chip default for 32 MHz crystal.
/// OSC_SEL=0, ZCONES_OFFSET=0x60.
pub const RF_OSC_CFG_32MHZ: u8 = 0x60;

// ── RF_DATARATE_CFG field values ──────────────────────────────────────────────

// BW_MODE occupies bits [5:4]. Reserved bits [7:6]=0b01 and [3:0]=0b0101
// must be preserved. The chip resets to 0x45 (1 Mbps); ES_Tool typically
// writes only the BW_MODE field, not the full register.

/// Full register value per ES_Tool (DefaultRegPage0 baseline = 0x45):
/// BW_MODE=0 (1 Mbps), the chip default.
pub const DATARATE_REG_1MBPS: u8 = 0x45;
/// Full register value: BW_MODE=1 (2 Mbps).
pub const DATARATE_REG_2MBPS: u8 = 0x55;
/// Full register value: BW_MODE=3 (250 kbps).
pub const DATARATE_REG_250KBPS: u8 = 0x75;
/// BW_MODE field mask (bits `[5:4]`) for read-modify-write.
pub const DATARATE_BW_MASK: u8 = 0x30;
/// BW_MODE: 1 Mbps.
pub const DATARATE_BW_1MBPS: u8 = 0x00;
/// BW_MODE: 2 Mbps.
pub const DATARATE_BW_2MBPS: u8 = 0x10;
/// BW_MODE: 250 kbps.
pub const DATARATE_BW_250KBPS: u8 = 0x30;
/// Legacy name kept for compatibility; use [`DATARATE_REG_1MBPS`].
/// Corrected: was 0x55 (2 Mbps), now matches ES_Tool.
pub const DATARATE_1MBPS: u8 = 0x45;
/// Legacy name kept for compatibility; use [`DATARATE_REG_2MBPS`].
/// Corrected: was 0x65, now matches ES_Tool.
pub const DATARATE_2MBPS: u8 = 0x55;
/// Legacy name kept for compatibility; use [`DATARATE_REG_250KBPS`].
/// Unchanged, was already correct.
pub const DATARATE_250KBPS: u8 = 0x75;

// ── RF_CHANNEL_CFG notable values ─────────────────────────────────────────────

/// RF_CH_CAL is used during Init calibration (2485 MHz, outside ISM channels).
/// Must not be changed; must differ from the operating channel.
pub const RF_CH_CAL: u8 = 0x55;
/// RF_CH of BLE advertising channel 37 (F = 2400 + RF_CH MHz): 2402 MHz.
pub const RF_CH_BLE_37: u8 = 0x02;
/// RF_CH of BLE advertising channel 38: 2426 MHz.
pub const RF_CH_BLE_38: u8 = 0x1A;
/// RF_CH of BLE advertising channel 39: 2480 MHz.
pub const RF_CH_BLE_39: u8 = 0x50;

// ── RF_PA_MODE_CFG bit constants ──────────────────────────────────────────────

// Written during data-rate configuration and TX power table application.

/// TXPA_MODE_SEL field (bits `[5:4]`): TX PA operating mode.
/// 0 = mode 0 (250kbps, FS01, FS32); 2 = mode 2 (1Mbps/2Mbps XN297L/BLE).
pub const RF_PA_MODE_CFG_TXPA_MODE_MASK: u8 = 0x30;
/// TXPA_MODE_SEL mode 0: 250kbps / FS01 / FS32.
pub const RF_PA_MODE_CFG_TXPA_MODE_0: u8 = 0x00;
/// TXPA_MODE_SEL mode 2: 1Mbps / 2Mbps XN297L / BLE.
pub const RF_PA_MODE_CFG_TXPA_MODE_2: u8 = 0x20;
/// FSYNVCO_TXCTK bit `[2]`: FSYN VCO TX clock.
/// 0 = 1Mbps/250kbps; 1 = 2Mbps (XN297L or BLE).
pub const RF_PA_MODE_CFG_FSYNVCO_TXCTK: u8 = 0x04;
/// RXFLTR_IF field (bits `[1:0]`): RX filter IF mode.
/// 2 = standard mode for 1Mbps/2Mbps; 3 = 250kbps.
pub const RF_PA_MODE_CFG_RXFLTR_IF_MASK: u8 = 0x03;
/// RXFLTR_IF: standard mode for 1Mbps/2Mbps.
pub const RF_PA_MODE_CFG_RXFLTR_IF_1M: u8 = 0x02;
/// RXFLTR_IF: 250kbps.
pub const RF_PA_MODE_CFG_RXFLTR_IF_250K: u8 = 0x03;

// ── RF_PA_POUT_CFG bit constants ───────────────────────────────────────────────

/// TXPA_POUT_CRNT field (bits `[7:4]`): TX PA output current.
pub const RF_PA_POUT_CFG_POUT_CRNT_MASK: u8 = 0xF0;
/// TXPA_LDO_SEL field (bits `[3:0]`): TX PA LDO voltage select.
pub const RF_PA_POUT_CFG_LDO_SEL_MASK: u8 = 0x0F;

// ── RF_AGC_GAIN_CFG (0x4E) bit constants ─────────────────────────────────────

/// GAIN_SEL bit `[6]`: 1 = use GAIN_OVRD field; 0 = use AGC-computed gain.
pub const RF_AGC_GAIN_SEL: u8 = 0x40;
/// GAIN_OVRD field (bits `[5:0]`): manual gain override value.
/// Used when GAIN_SEL=1 (non-AGC mode).
pub const RF_AGC_GAIN_OVRD_MASK: u8 = 0x3F;
/// GAIN_OVRD 46: low-gain RX (default for non-AGC).
pub const RF_AGC_GAIN_LOW_RX: u8 = 0x2E;
/// GAIN_OVRD 62: high-gain RX.
pub const RF_AGC_GAIN_HIGH_RX: u8 = 0x3E;
/// GAIN_SEL=1 + GAIN_OVRD=62 (recommended initial value).
pub const RF_AGC_GAIN_CFG_BASELINE: u8 = 0x7E;

// ── BLEMATCH_CFG0 bit constants ───────────────────────────────────────────────

/// SNIF_EN: sniffer, accept all packets.
pub const SNIF_EN_BIT: u8 = 0x80;
/// WL_MATCH_MODE bits `[6:4]` (whitelist filter depth): none.
pub const WL_MATCH_NONE: u8 = 0x00;
/// WL_MATCH_MODE: compare bits `[47:40]`.
pub const WL_MATCH_1B: u8 = 0x10;
/// WL_MATCH_MODE: compare bits `[47:32]`.
pub const WL_MATCH_2B: u8 = 0x20;
/// WL_MATCH_MODE: compare bits `[47:24]`.
pub const WL_MATCH_3B: u8 = 0x30;
/// WL_MATCH_MODE: compare bits `[47:16]`.
pub const WL_MATCH_4B: u8 = 0x40;
/// WL_MATCH_MODE: compare bits `[47:8]`.
pub const WL_MATCH_5B: u8 = 0x50;
/// WL_MATCH_MODE: compare full 48 bits.
pub const WL_MATCH_FULL: u8 = 0x60;
/// BLELEN_MATCH_MODE bits `[3:2]` (length filter): disabled.
pub const BLELEN_DISABLED: u8 = 0x00;
/// BLELEN_MATCH_MODE: equal.
pub const BLELEN_EQUAL: u8 = 0x04;
/// BLELEN_MATCH_MODE: greater than.
pub const BLELEN_GT: u8 = 0x08;
/// BLELEN_MATCH_MODE: less than.
pub const BLELEN_LT: u8 = 0x0C;

// ── MISC_CFG (0x6F) bit constants ────────────────────────────────────────────

/// Disable continuous RX in enhanced no-ack mode.
pub const ENH_NOACK_RX_CONT_DIS_BIT: u8 = 0x40;
/// Select NDC preamble pattern (FS32 mode)
pub const NDC_PREAMBLE_SEL_BIT: u8 = 0x20;
/// PID comparison mode; set in BLE RX.
pub const PID_LOW_SEL_BIT: u8 = 0x10;
/// IRQ pin polarity: 1=active high, 0=active low.
pub const IRQ_HIGH_EN_BIT: u8 = 0x08;
/// ACK pipe selection `[2:0]`.
pub const ACK_PIPE_MASK: u8 = 0x07;

// ── IRQ_MUX_CFG values ────────────────────────────────────────────────────────

/// IRQ_MUX (bits `[1:0]`): interrupt output (default).
pub const IRQ_MUX_IRQ: u8 = 0x00;
/// IRQ_MUX: clock output.
pub const IRQ_MUX_CLK: u8 = 0x01;
/// IRQ_MUX: PA control signal.
pub const IRQ_MUX_PA: u8 = 0x02;
/// OCLK_SEL (bits `[3:2]`), clock frequency when IRQ_MUX=IRQ_MUX_CLK: 1 kHz.
pub const OCLK_1KHZ: u8 = 0x00;
/// OCLK_SEL: 4 kHz.
pub const OCLK_4KHZ: u8 = 0x04;
/// OCLK_SEL: 8 MHz.
pub const OCLK_8MHZ: u8 = 0x08;
/// OCLK_SEL: 16 MHz.
pub const OCLK_16MHZ: u8 = 0x0C;

// ── STATUS0 field constants ───────────────────────────────────────────────────

/// RX coding indicator error.
pub const STATUS0_CI_ERR_BIT: u8 = 0x80;
/// Bits `[6:4]` = received pipe number.
pub const STATUS0_PIPE_MASK: u8 = 0x70;
/// Shift of the received pipe number in STATUS0.
pub const STATUS0_PIPE_SHIFT: u32 = 4;
/// Value when FIFO is empty (pipe=7)
pub const STATUS0_PIPE_EMPTY: u8 = 0x70;

// ── Page 1 calibration control values ─────────────────────────────────────────

// Write to P1_CAL_CTL in this exact order. Poll the corresponding status register
// for completion before advancing to the next step.

/// Trigger VCO calibration; poll P1_CAL_STATUS_VCO `bit[6]`.
pub const CAL_VCO: u8 = 0x08;
/// Trigger thermal calibration; mandatory 55 ms delay.
pub const CAL_THERMAL: u8 = 0x10;
/// Trigger frequency calibration (chip must be in RX); poll P1_CAL_STATUS_DONE `bit[7]`.
pub const CAL_FREQ: u8 = 0x20;
/// Trigger phase calibration 1; poll P1_CAL_STATUS_PHASE1 `bit[7]`.
pub const CAL_PHASE1: u8 = 0x40;
/// Trigger phase calibration 2; poll P1_CAL_STATUS_DONE `bit[7]`.
pub const CAL_PHASE2: u8 = 0x80;
/// Stop all calibration.
pub const CAL_STOP: u8 = 0x00;
/// P1_CAL_STATUS_VCO `bit[6]`: VCOAT match cal done.
pub const CAL_VCO_DONE_BIT: u8 = 0x40;
/// P1_CAL_STATUS_PHASE1 `bit[7]`: phase 1 done.
pub const CAL_PHASE1_DONE_BIT: u8 = 0x80;
/// P1_CAL_STATUS_DONE `bit[7]`: freq / phase 2 done.
pub const CAL_DONE_BIT: u8 = 0x80;

// ── Page 1 OTP constants ──────────────────────────────────────────────────────

/// P1_OTP_CTL: enter OTP read mode.
pub const OTP_CTL_START: u8 = 0x00;
/// P1_OTP_CTL: exit OTP read mode.
pub const OTP_CTL_STOP: u8 = 0x01;
/// P1_OTP_DATA: command to read word 2 (value2)
pub const OTP_READ_WORD2: u8 = 0x04;
/// P1_OTP_DATA: command to read word 4 (value4)
pub const OTP_READ_WORD4: u8 = 0x08;
/// OTP word 2 (value2): bits `[3:0]` must equal [`OTP_VALID_VAL`].
pub const OTP_VALID_MASK: u8 = 0x0F;
/// Required value of the OTP word 2 validity bits.
pub const OTP_VALID_VAL: u8 = 0x01;
/// Bit `[4]`: CAL_BIT → P1_PA_TUNE_43 bit `[0]`.
pub const OTP_CAL_MASK: u8 = 0x10;
/// Bits `[6:4]` after >>1 → P1_PA_TUNE_47 bits `[6:4]`.
pub const OTP_PA_TRIM_MASK: u8 = 0x70;
/// OTP word 4 (value4) bits `[7:4]`: crystal trim → XTAL_CFG upper nibble.
pub const OTP_XTAL_MASK: u8 = 0xF0;

// ── Page 1 TX power preset values ─────────────────────────────────────────────

// Apply together via the TX power sequence.

/// P1_TX_PWR_AMP value for 0 dBm.
pub const TX_PWR_AMP_0DBM: u8 = 0x13;
/// P1_TX_PWR_AMP value for 9 dBm.
pub const TX_PWR_AMP_9DBM: u8 = 0x17;
/// P1_PA_BIAS (matching network) value for 0 dBm.
pub const PA_BIAS_0DBM: u8 = 0xBD;
/// P1_PA_BIAS (matching network) value for 9 dBm.
pub const PA_BIAS_9DBM: u8 = 0xB0;
/// P1_TX_PWR_CTL value (same for both power levels).
pub const TX_PWR_CTL_VAL: u8 = 0x88;
/// RF_PA_POUT_CFG value for 0 dBm.
pub const RF_PA_POUT_CFG_0DBM: u8 = 0x84;
/// RF_PA_POUT_CFG value for 9 dBm.
pub const RF_PA_POUT_CFG_9DBM: u8 = 0x8C;

// ── P1_TX_DAC (0x49) bit constants ───────────────────────────────────────────

/// TX_DAC_GC bit `[7]`: TX DAC gain select.
/// 1 = high gain (1 Mbps / 2 Mbps); 0 = low gain (250 kbps / FS01 / FS32).
pub const P1_TX_DAC_GC_BIT: u8 = 0x80;
/// TX_DAC_ISEL field (bits `[6:4]`): TX DAC current select. Always 4.
pub const P1_TX_DAC_ISEL_MASK: u8 = 0x70;
/// TX_DAC_ISEL value 4 shifted into bits `[6:4]`.
pub const P1_TX_DAC_ISEL_4: u8 = 0x40;

// ── P1_RF_TUNE_4C (0x4C) bit constants ───────────────────────────────────────

/// TX_DAC_BW bit `[5]`: TX DAC bandwidth select.
/// 1 = wide bandwidth (2 Mbps); 0 = narrow (1 Mbps / 250 kbps).
pub const P1_RF_TUNE_4C_TX_DAC_BW: u8 = 0x20;

// ── P1_RF_TUNE_3A (0x3A) bit constants ───────────────────────────────────────

/// RXFLTRTUNE_OFST field (bits `[7:6]`): RX filter tuning offset.
/// 0 = 1 Mbps / 2 Mbps; 1 = 250 kbps.
pub const P1_RF_TUNE_3A_FLTRTUNE_MASK: u8 = 0xC0;
/// RXFLTRTUNE_OFST for 1Mbps and 2Mbps.
pub const P1_RF_TUNE_3A_FLTRTUNE_1MHZ: u8 = 0x00;
/// RXFLTRTUNE_OFST for 250kbps.
pub const P1_RF_TUNE_3A_FLTRTUNE_250K: u8 = 0x40;

// ── P1_VCO_PA_CTL (0x41) preset values ───────────────────────────────────────

/// 16 MHz crystal (EN_FSYNLPF=1, DAC_VSEL, R3/R1).
pub const P1_VCO_PA_CTL_16MHZ: u8 = 0xA6;
/// 32 MHz crystal.
pub const P1_VCO_PA_CTL_32MHZ: u8 = 0xA2;
