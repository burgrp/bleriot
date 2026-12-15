//! The production [`HidTransport`]: a Linux `/dev/hidraw*` node.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, IntoRawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::time::Duration;

use crate::HidTransport;

/// A hidraw node opened read-write and non-blocking.
///
/// Reads wait for a report with `poll(2)` and then read it without blocking,
/// so a silent device surfaces as [`io::ErrorKind::WouldBlock`] once the
/// timeout passes. Writes go straight to the kernel, whose hidraw write is
/// synchronous regardless of `O_NONBLOCK`.
pub(crate) struct Hidraw {
    file: File,
}

impl Hidraw {
    /// Opens `path` read-write and non-blocking (std adds `O_CLOEXEC`).
    pub(crate) fn open(path: &str) -> io::Result<Hidraw> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)?;
        Ok(Hidraw { file })
    }

    /// Wraps an already-open non-blocking descriptor.
    #[cfg(test)]
    pub(crate) fn from_file(file: File) -> Hidraw {
        Hidraw { file }
    }
}

impl HidTransport for Hidraw {
    fn write_report(&mut self, report: &[u8]) -> io::Result<usize> {
        retry_interrupted(|| self.file.write(report))
    }

    fn read_report(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        wait_readable(&self.file, timeout)?;
        // After a timeout (or a signal) the non-blocking read reports
        // WouldBlock; after a disconnect it reports the kernel's error.
        retry_interrupted(|| self.file.read(buf))
    }

    fn close(self: Box<Self>) -> io::Result<()> {
        let fd = self.file.into_raw_fd();
        // SAFETY: `fd` was just released by the `File` that owned it, so it is
        // open, owned by nothing else, and closed exactly once here.
        if unsafe { libc::close(fd) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

/// Waits up to `timeout` for `file` to have an input report queued, or to
/// report an error or hangup. Returns early on a signal; the caller's
/// non-blocking read settles the outcome either way.
fn wait_readable(file: &File, timeout: Duration) -> io::Result<()> {
    let mut pollfd = libc::pollfd {
        fd: file.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // Round up so a sub-millisecond remainder waits rather than spins.
    let millis =
        libc::c_int::try_from(timeout.as_nanos().div_ceil(1_000_000)).unwrap_or(libc::c_int::MAX);
    // SAFETY: `pollfd` is a valid, exclusively borrowed one-element array that
    // outlives the call, and its descriptor stays open while `file` is borrowed.
    if unsafe { libc::poll(&mut pollfd, 1, millis) } < 0 {
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
    Ok(())
}

/// Repeats `op` while it fails with `EINTR`, as Go's runtime does for file I/O.
fn retry_interrupted<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    loop {
        match op() {
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            result => return result,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixDatagram;
    use std::thread;
    use std::time::Instant;

    use super::*;
    use crate::REPORT_LEN;

    /// A hidraw stand-in: one end of a datagram socket pair (message
    /// boundaries like HID reports), with the other end playing the device.
    fn socket_hidraw() -> (Hidraw, UnixDatagram) {
        let (host, device) = UnixDatagram::pair().expect("socket pair");
        host.set_nonblocking(true).expect("non-blocking");
        (Hidraw::from_file(File::from(OwnedFd::from(host))), device)
    }

    #[test]
    fn read_times_out_with_would_block() {
        let (mut hid, _device) = socket_hidraw();
        let mut buf = [0; REPORT_LEN];
        let start = Instant::now();
        let err = hid
            .read_report(&mut buf, Duration::from_millis(20))
            .expect_err("read from a silent device");
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        assert!(start.elapsed() >= Duration::from_millis(20));
    }

    #[test]
    fn read_returns_queued_report() {
        let (mut hid, device) = socket_hidraw();
        device.send(&[0x42; REPORT_LEN]).expect("send");
        let mut buf = [0; REPORT_LEN];
        let n = hid.read_report(&mut buf, Duration::ZERO).expect("read");
        assert_eq!(n, REPORT_LEN);
        assert_eq!(buf, [0x42; REPORT_LEN]);
    }

    #[test]
    fn read_wakes_when_report_arrives() {
        let (mut hid, device) = socket_hidraw();
        let sender = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            device.send(&[0x30; REPORT_LEN]).expect("send");
            device
        });
        let mut buf = [0; REPORT_LEN];
        let start = Instant::now();
        let n = hid
            .read_report(&mut buf, Duration::from_secs(10))
            .expect("read");
        assert_eq!(n, REPORT_LEN);
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "waited for the timeout"
        );
        sender.join().expect("sender");
    }

    #[test]
    fn write_sends_whole_report_and_close_succeeds() {
        let (mut hid, device) = socket_hidraw();
        let mut report = [0; REPORT_LEN + 1];
        report[1] = 0x21;
        assert_eq!(hid.write_report(&report).expect("write"), REPORT_LEN + 1);
        let mut buf = [0; 2 * REPORT_LEN];
        assert_eq!(device.recv(&mut buf).expect("recv"), REPORT_LEN + 1);
        assert_eq!(buf[..REPORT_LEN + 1], report);
        Box::new(hid).close().expect("close");
    }
}
