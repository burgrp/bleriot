//! Register sequences behind the [`Pan211x`](crate::Pan211x) operations, and
//! the state dump.

use core::fmt;

use crate::regs::*;
use crate::{AccessAddress, Clock, Error, Registers};

/// Maximum wait for TX completion.
const TX_TIMEOUT_US: u64 = 10_000;
/// Maximum wait for each polled calibration phase.
const CAL_TIMEOUT_US: u64 = 5_000;
/// Mandatory wait after starting thermal calibration.
const THERMAL_CAL_US: u32 = 55_000;
/// Wait after entering RX before frequency calibration.
const RX_SETTLE_US: u32 = 200;

pub(crate) fn write<R: Registers + ?Sized>(
    r: &mut R,
    reg: u8,
    value: u8,
) -> Result<(), Error<R::Error>> {
    r.write(reg, value).map_err(Error::Bus)
}

pub(crate) fn read<R: Registers + ?Sized>(r: &mut R, reg: u8) -> Result<u8, Error<R::Error>> {
    r.read(reg).map_err(Error::Bus)
}

/// Writes `(register, value)` pairs in order and stops at the first error.
pub(crate) fn write_all<R: Registers + ?Sized>(
    r: &mut R,
    writes: &[(u8, u8)],
) -> Result<(), Error<R::Error>> {
    for &(reg, value) in writes {
        write(r, reg, value)?;
    }
    Ok(())
}

pub(crate) fn enable_rx_address<R: Registers>(
    r: &mut R,
    pipe_index: u8,
    addr: &AccessAddress,
) -> Result<(), Error<R::Error>> {
    if pipe_index > 5 {
        return Err(Error::InvalidPipe);
    }
    ensure_stb3(r)?;
    match pipe_index {
        0 => write_addr_bytes(r, PIPE0_RXADDR0, addr)?,
        1 => write_addr_bytes(r, PIPE1_RXADDR0, addr)?,
        _ => write(r, PIPE2_RXADDR0 + pipe_index - 2, addr[0])?,
    }
    let mask = read(r, RXPIPE_CFG)?;
    write(r, RXPIPE_CFG, mask | (1 << pipe_index))?;
    enter_rx(r)
}

pub(crate) fn disable_rx_address<R: Registers>(
    r: &mut R,
    pipe_index: u8,
) -> Result<(), Error<R::Error>> {
    if pipe_index > 5 {
        return Err(Error::InvalidPipe);
    }
    ensure_stb3(r)?;
    let mask = read(r, RXPIPE_CFG)?;
    write(r, RXPIPE_CFG, mask & !(1 << pipe_index))?;
    enter_rx(r)
}

/// Reads `reg` until `bit` is set. Gives up with [`Error::Timeout`] once
/// `timeout_us` has passed on `clock` since polling started. The bit is checked
/// before the deadline, so a status that arrives with the last read still
/// counts. A clock reading earlier than the start of polling counts as no
/// elapsed time.
pub(crate) fn poll_bit<R: Registers, C: Clock>(
    r: &mut R,
    clock: &mut C,
    reg: u8,
    bit: u8,
    timeout_us: u64,
) -> Result<(), Error<R::Error>> {
    let started = clock.now_us();
    loop {
        if read(r, reg)? & bit != 0 {
            return Ok(());
        }
        if clock.now_us().saturating_sub(started) >= timeout_us {
            return Err(Error::Timeout);
        }
        clock.yield_now();
    }
}

/// Clears all IRQ flags and enters RX through STB3.
pub(crate) fn enter_rx<R: Registers>(r: &mut R) -> Result<(), Error<R::Error>> {
    write_all(
        r,
        &[
            (STATE_CFG, STATE_STB3),
            (RFIRQFLG, IRQ_ALL),
            (STATE_CFG, STATE_RX),
        ],
    )
}

pub(crate) fn ensure_stb3<R: Registers>(r: &mut R) -> Result<(), Error<R::Error>> {
    write(r, STATE_CFG, STATE_STB3)
}

/// Writes `addr` to consecutive registers, starting at `start_reg`.
fn write_addr_bytes<R: Registers>(
    r: &mut R,
    start_reg: u8,
    addr: &AccessAddress,
) -> Result<(), Error<R::Error>> {
    for (i, &b) in addr.iter().enumerate() {
        write(r, start_reg + i as u8, b)?;
    }
    Ok(())
}

/// Transmits `payload` to `dst` and returns to RX.
///
/// The TX error, if any, takes precedence, but entering RX is always
/// attempted. Its error is returned only after a successful TX.
pub(crate) fn send<R: Registers, C: Clock>(
    r: &mut R,
    clock: &mut C,
    max_payload: u8,
    dst: &AccessAddress,
    payload: &[u8],
) -> Result<(), Error<R::Error>> {
    // TXPLLEN_CFG holds the length in one byte, so a payload longer than
    // 255 bytes fails here and never wraps to a short length.
    let len = match u8::try_from(payload.len()) {
        Ok(len) if len <= max_payload => len,
        _ => return Err(Error::PayloadTooLarge),
    };
    ensure_stb3(r)?;
    write_addr_bytes(r, TXADDR0, dst)?;
    write(r, TXPLLEN_CFG, len)?;
    r.write_buffer(TRX_FIFO, payload).map_err(Error::Bus)?;
    write(r, RFIRQFLG, IRQ_ALL)?;
    write(r, STATE_CFG, STATE_TX)?;
    let tx = poll_bit(r, clock, RFIRQFLG, IRQ_TX, TX_TIMEOUT_US);
    let rx = enter_rx(r);
    tx.and(rx)
}

/// Copies a received packet into `buf` without blocking. Returns `None` when
/// no packet is pending or any register access fails.
///
/// The length is clamped to `buf.len()`. A failure to clear the IRQ flags
/// after the FIFO read is ignored.
pub(crate) fn receive<R: Registers>(r: &mut R, buf: &mut [u8]) -> Option<usize> {
    let flags = r.read(RFIRQFLG).ok()?;
    if flags & IRQ_RX == 0 {
        return None;
    }
    let len = usize::from(r.read(STATUS3).ok()?).min(buf.len());
    r.read_buffer(TRX_FIFO, &mut buf[..len]).ok()?;
    let _ = r.write(RFIRQFLG, IRQ_ALL);
    Some(len)
}

/// Runs the five-phase RF calibration on Page 1, then restores Page 0 and
/// enters RX. Must start on Page 0.
pub(crate) fn run_calibration<R: Registers, C: Clock>(
    r: &mut R,
    clock: &mut C,
) -> Result<(), Error<R::Error>> {
    write(r, PAGE_CFG, 0x01)?;

    calibrate(r, clock, CAL_VCO, P1_CAL_STATUS_VCO, CAL_VCO_DONE_BIT)?;

    write(r, P1_CAL_CTL, CAL_THERMAL)?;
    clock.delay_us(THERMAL_CAL_US);

    // Phase 3 requires RX mode; STATE_CFG is shared and accessible from Page 1.
    write(r, STATE_CFG, STATE_RX)?;
    clock.delay_us(RX_SETTLE_US);
    calibrate(r, clock, CAL_FREQ, P1_CAL_STATUS_DONE, CAL_DONE_BIT)?;
    calibrate(
        r,
        clock,
        CAL_PHASE1,
        P1_CAL_STATUS_PHASE1,
        CAL_PHASE1_DONE_BIT,
    )?;
    calibrate(r, clock, CAL_PHASE2, P1_CAL_STATUS_DONE, CAL_DONE_BIT)?;

    write(r, P1_CAL_CTL, CAL_STOP)?;
    write(r, PAGE_CFG, 0x00)?;
    enter_rx(r)
}

/// Starts one calibration phase and waits for its done bit. Any polling
/// failure, a bus error included, becomes [`Error::Calibration`].
fn calibrate<R: Registers, C: Clock>(
    r: &mut R,
    clock: &mut C,
    ctl: u8,
    status_reg: u8,
    done_bit: u8,
) -> Result<(), Error<R::Error>> {
    write(r, P1_CAL_CTL, ctl)?;
    poll_bit(r, clock, status_reg, done_bit, CAL_TIMEOUT_US).map_err(|_| Error::Calibration)
}

/// Writes key register values with their fields decoded, for debugging.
///
/// A line is skipped if a register that it shows fails to read. Only errors
/// of `out` are returned.
pub fn dump_state<R, W>(r: &mut R, out: &mut W) -> fmt::Result
where
    R: Registers + ?Sized,
    W: fmt::Write + ?Sized,
{
    let flag = |v: u8, mask: u8| u8::from(v & mask != 0);

    writeln!(out, "--- PAN211x ---")?;

    if let Ok(v) = r.read(STATE_CFG) {
        let state = match v {
            STATE_STB3 => "STB3",
            STATE_TX => "TX",
            STATE_RX => "RX",
            STATE_SLEEP => "SLEEP",
            STATE_STB3_INIT => "STB3_INIT",
            _ => "unknown",
        };
        writeln!(out, "STATE     : {state}")?;
    }

    if let Ok(v) = r.read(SPI_CFG) {
        writeln!(out, "SPI_CFG   : 3wire_ren={}", flag(v, 0x80))?;
    }

    if let Ok(v) = r.read(WMODE_CFG0) {
        let crc = match v & 0xC0 {
            CRC_1B => "1B",
            CRC_2B => "2B",
            CRC_3B => "3B",
            _ => "OFF",
        };
        let mode = match v & 0x30 {
            WORK_MODE_FS01 => "FS01",
            WORK_MODE_FS32 => "FS32/BLE",
            _ => "XN297L",
        };
        let endian = if v & ENDIAN_BIG != 0 { "BE" } else { "LE" };
        writeln!(
            out,
            "WMODE_CFG0: crc={crc} mode={mode} whiten={} endian={endian}",
            flag(v, WHITEN_EN_BIT)
        )?;
    }

    if let Ok(v) = r.read(WMODE_CFG1) {
        let fifo = if v & FIFO_128_BIT != 0 { "128B" } else { "64B" };
        let addr = match v & 0x03 {
            ADDR_2B => "2B",
            ADDR_3B => "3B",
            ADDR_4B => "4B",
            ADDR_5B => "5B",
            _ => "?",
        };
        writeln!(
            out,
            "WMODE_CFG1: rx_goon={} fifo={fifo} dpy={} enh={} addr={addr}",
            flag(v, RX_GOON_BIT),
            flag(v, DPY_EN_BIT),
            flag(v, ENHANCE_BIT)
        )?;
    }

    if let Ok(v) = r.read(RXPIPE_CFG) {
        out.write_str("RXPIPE_CFG: enabled=")?;
        let enabled = v & 0x3F;
        for pipe in 0..6 {
            if enabled & (1 << pipe) != 0 {
                write!(out, "{pipe}")?;
            }
        }
        if enabled == 0 {
            out.write_str("(none)")?;
        }
        writeln!(out)?;
    }

    if let Ok(v) = r.read(RF_CHANNEL_CFG) {
        let freq = 2400 + u16::from(v);
        writeln!(out, "CHANNEL   : ch= {v} / freq= {freq} MHz")?;
    }

    let rx = r.read(RXPLLEN_CFG);
    let tx = r.read(TXPLLEN_CFG);
    if let (Ok(rx), Ok(tx)) = (rx, tx) {
        writeln!(out, "PAYLOAD   : rx= {rx} tx= {tx} bytes")?;
    }

    if let Ok(v) = r.read(RF_DATARATE_CFG) {
        let rate = match v & DATARATE_BW_MASK {
            DATARATE_BW_2MBPS => "2Mbps",
            DATARATE_BW_250KBPS => "250kbps",
            _ => "1Mbps",
        };
        writeln!(out, "DATARATE  : {rate}")?;
    }

    if let Ok(v) = r.read(TRXMODE_CFG) {
        let tx = if v & TX_CONTINUOUS_BIT != 0 {
            "CW"
        } else {
            "SINGLE"
        };
        let rx = match v & 0x60 {
            RX_TIMEOUT_BIT => "TIMEOUT",
            RX_CONTINUOUS_BIT => "CONT",
            _ => "SINGLE",
        };
        writeln!(
            out,
            "TRXMODE   : tx={tx} rx={rx} presync={}",
            flag(v, PRE_SYNC_EN_BIT)
        )?;
    }

    if let Ok(v) = r.read(RFIRQFLG) {
        out.write_str("RFIRQFLG  : set=")?;
        write_irq_names(out, v)?;
        writeln!(out)?;
    }

    if let Ok(v) = r.read(RFIRQ_CFG) {
        out.write_str("RFIRQ_CFG : masked=")?;
        write_irq_names(out, v)?;
        writeln!(out)?;
    }

    if let Ok(v) = r.read(STATUS0) {
        let pipe = (v & STATUS0_PIPE_MASK) >> STATUS0_PIPE_SHIFT;
        let empty = if pipe == STATUS0_PIPE_EMPTY >> STATUS0_PIPE_SHIFT {
            " (FIFO empty)"
        } else {
            ""
        };
        writeln!(
            out,
            "STATUS0   : pipe={pipe} ci_err={}{empty}",
            flag(v, STATUS0_CI_ERR_BIT)
        )?;
    }

    if let Ok(v) = r.read(STATUS3) {
        writeln!(out, "STATUS3   : rxlen= {v}")?;
    }
    Ok(())
}

/// Writes the names of the IRQ flags set in `v`, separated by spaces, or
/// `(none)`.
fn write_irq_names<W: fmt::Write + ?Sized>(out: &mut W, v: u8) -> fmt::Result {
    const NAMES: [(u8, &str); 8] = [
        (IRQ_TX, "TX"),
        (IRQ_MAX_RT, "MAX_RT"),
        (IRQ_ADDR_ERR, "ADDR_ERR"),
        (IRQ_CRC_ERR, "CRC_ERR"),
        (IRQ_LEN_ERR, "LEN_ERR"),
        (IRQ_PID_ERR, "PID_ERR"),
        (IRQ_RX_TIMEOUT, "RX_TO"),
        (IRQ_RX, "RX"),
    ];
    if v == 0 {
        return out.write_str("(none)");
    }
    let mut sep = "";
    for (mask, name) in NAMES {
        if v & mask != 0 {
            write!(out, "{sep}{name}")?;
            sep = " ";
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DST: AccessAddress = [0xC0, 0xFF, 0xEE, 0x01];

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum BusError {
        EnterRx,
        Tx,
    }

    /// Registers for [`send`]: reads report TX done (or fail with `tx_err`),
    /// and entering RX fails with `rx_err`.
    #[derive(Default)]
    struct SendRegisters {
        rx_err: Option<BusError>,
        tx_err: Option<BusError>,
        rx_entered: bool,
    }

    impl Registers for SendRegisters {
        type Error = BusError;

        fn read(&mut self, _: u8) -> Result<u8, BusError> {
            self.tx_err.map_or(Ok(IRQ_TX), Err)
        }

        fn write(&mut self, reg: u8, value: u8) -> Result<(), BusError> {
            if reg == STATE_CFG && value == STATE_RX {
                self.rx_entered = true;
                return self.rx_err.map_or(Ok(()), Err);
            }
            Ok(())
        }

        fn write_buffer(&mut self, _: u8, _: &[u8]) -> Result<(), BusError> {
            Ok(())
        }

        fn read_buffer(&mut self, _: u8, _: &mut [u8]) -> Result<(), BusError> {
            Ok(())
        }
    }

    /// Reads 0 until `ready_after` reads have been made and 0xFF afterwards,
    /// or fails with `read_err`. Writing `fail_write` fails.
    #[derive(Default)]
    struct Status {
        ready_after: usize,
        read_err: Option<BusError>,
        fail_write: Option<(u8, u8)>,
        reads: usize,
    }

    impl Registers for Status {
        type Error = BusError;

        fn read(&mut self, _: u8) -> Result<u8, BusError> {
            self.reads += 1;
            if let Some(e) = self.read_err {
                return Err(e);
            }
            Ok(if self.reads > self.ready_after {
                0xFF
            } else {
                0
            })
        }

        fn write(&mut self, reg: u8, value: u8) -> Result<(), BusError> {
            if self.fail_write == Some((reg, value)) {
                return Err(BusError::EnterRx);
            }
            Ok(())
        }

        fn write_buffer(&mut self, _: u8, _: &[u8]) -> Result<(), BusError> {
            Ok(())
        }

        fn read_buffer(&mut self, _: u8, _: &mut [u8]) -> Result<(), BusError> {
            Ok(())
        }
    }

    /// Returns the scripted timestamps in order and counts delays and yields.
    /// After the script, time advances by `then_step_us` per call, so a broken
    /// deadline check fails a test instead of hanging it.
    struct ScriptClock<'a> {
        times: &'a [u64],
        then_step_us: u64,
        calls: usize,
        yields: usize,
        delayed_us: u64,
    }

    impl<'a> ScriptClock<'a> {
        fn new(times: &'a [u64]) -> Self {
            Self {
                times,
                then_step_us: 1_000,
                calls: 0,
                yields: 0,
                delayed_us: 0,
            }
        }

        /// A clock that stands still after the script.
        fn frozen(times: &'a [u64]) -> Self {
            Self {
                then_step_us: 0,
                ..Self::new(times)
            }
        }
    }

    impl Clock for ScriptClock<'_> {
        fn now_us(&mut self) -> u64 {
            let last = self.times.len() - 1;
            let beyond = self.calls.saturating_sub(last) as u64;
            let t = self.times[self.calls.min(last)] + beyond * self.then_step_us;
            self.calls += 1;
            t
        }

        fn delay_us(&mut self, us: u32) {
            self.delayed_us += u64::from(us);
        }

        fn yield_now(&mut self) {
            self.yields += 1;
        }
    }

    #[test]
    fn send_returns_receive_restore_error_after_successful_tx() {
        let mut r = SendRegisters {
            rx_err: Some(BusError::EnterRx),
            ..Default::default()
        };
        let mut clock = ScriptClock::new(&[0]);
        assert_eq!(
            send(&mut r, &mut clock, 1, &DST, &[1]),
            Err(Error::Bus(BusError::EnterRx))
        );
    }

    #[test]
    fn send_attempts_receive_restore_after_tx_error() {
        let mut r = SendRegisters {
            tx_err: Some(BusError::Tx),
            rx_err: Some(BusError::EnterRx),
            ..Default::default()
        };
        let mut clock = ScriptClock::new(&[0]);
        assert_eq!(
            send(&mut r, &mut clock, 1, &DST, &[1]),
            Err(Error::Bus(BusError::Tx))
        );
        assert!(r.rx_entered);
    }

    #[test]
    fn send_rejects_payload_longer_than_255_bytes() {
        // The length must not wrap: 256 bytes would pass as 0.
        let mut r = SendRegisters::default();
        let mut clock = ScriptClock::new(&[0]);
        assert_eq!(
            send(&mut r, &mut clock, 255, &DST, &[0; 256]),
            Err(Error::PayloadTooLarge)
        );
        assert_eq!(send(&mut r, &mut clock, 255, &DST, &[0; 255]), Ok(()));
    }

    #[test]
    fn poll_has_no_iteration_limit_while_the_clock_stands_still() {
        let mut r = Status {
            ready_after: 10_000,
            ..Default::default()
        };
        let mut clock = ScriptClock::frozen(&[42]);
        assert_eq!(poll_bit(&mut r, &mut clock, RFIRQFLG, IRQ_TX, 1), Ok(()));
        assert_eq!((r.reads, clock.yields), (10_001, 10_000));
    }

    #[test]
    fn poll_times_out_when_the_clock_reaches_the_deadline() {
        let mut r = Status {
            ready_after: usize::MAX,
            ..Default::default()
        };
        // Polling starts at 100 µs. The checks after each read see elapsed
        // times of 2_500, 4_999, and finally exactly the 5_000 µs timeout.
        let mut clock = ScriptClock::new(&[100, 2_600, 5_099, 5_100]);
        assert_eq!(
            poll_bit(
                &mut r,
                &mut clock,
                P1_CAL_STATUS_VCO,
                CAL_VCO_DONE_BIT,
                5_000
            ),
            Err(Error::Timeout)
        );
        assert_eq!((r.reads, clock.yields), (3, 2));
    }

    #[test]
    fn poll_checks_the_bit_before_the_deadline() {
        let mut r = Status::default();
        let mut clock = ScriptClock::new(&[0, 1_000_000]);
        assert_eq!(poll_bit(&mut r, &mut clock, RFIRQFLG, IRQ_TX, 10), Ok(()));
        assert_eq!(r.reads, 1);
    }

    #[test]
    fn poll_treats_a_clock_step_back_as_no_elapsed_time() {
        // Polling starts at 1_000 µs. The checks at 500 and 0 µs count as no
        // elapsed time, and the check at 6_000 µs reaches the timeout.
        let mut r = Status {
            ready_after: usize::MAX,
            ..Default::default()
        };
        let mut clock = ScriptClock::new(&[1_000, 500, 0, 6_000]);
        assert_eq!(
            poll_bit(&mut r, &mut clock, RFIRQFLG, IRQ_TX, 5_000),
            Err(Error::Timeout)
        );
        assert_eq!(r.reads, 3);
    }

    #[test]
    fn poll_returns_read_errors() {
        let mut r = Status {
            read_err: Some(BusError::Tx),
            ..Default::default()
        };
        let mut clock = ScriptClock::new(&[0]);
        assert_eq!(
            poll_bit(&mut r, &mut clock, RFIRQFLG, IRQ_TX, 5_000),
            Err(Error::Bus(BusError::Tx))
        );
    }

    #[test]
    fn calibration_reports_poll_failures_as_calibration_errors() {
        // A timeout...
        let mut r = Status {
            ready_after: usize::MAX,
            ..Default::default()
        };
        let mut clock = ScriptClock::new(&[0, 10_000]);
        assert_eq!(run_calibration(&mut r, &mut clock), Err(Error::Calibration));
        assert_eq!(r.reads, 1);

        // ...and a read error while polling.
        let mut r = Status {
            read_err: Some(BusError::Tx),
            ..Default::default()
        };
        let mut clock = ScriptClock::new(&[0]);
        assert_eq!(run_calibration(&mut r, &mut clock), Err(Error::Calibration));
    }

    #[test]
    fn calibration_returns_write_errors_unchanged() {
        let mut r = Status {
            fail_write: Some((STATE_CFG, STATE_RX)),
            ..Default::default()
        };
        let mut clock = ScriptClock::new(&[0]);
        assert_eq!(
            run_calibration(&mut r, &mut clock),
            Err(Error::Bus(BusError::EnterRx))
        );
        assert_eq!((r.reads, clock.delayed_us), (1, 55_000));
    }

    #[test]
    fn calibration_runs_all_phases() {
        let mut r = Status::default();
        let mut clock = ScriptClock::new(&[0]);
        assert_eq!(run_calibration(&mut r, &mut clock), Ok(()));
        assert_eq!((r.reads, clock.delayed_us, clock.yields), (4, 55_200, 0));
    }
}
