//! Frame codec for the USB bulk interface of the PY32F403 radio dongle.
//!
//! Each USB packet carries exactly one frame: an eight-byte header and up to
//! [`MAX_PAYLOAD`] payload bytes. See `dongle/py32f403/README.md`.

use core::fmt;
use core::time::Duration;

/// Dongle protocol version.
pub const VERSION: u8 = 1;
/// Frame header length.
pub const HEADER_LEN: usize = 8;
/// Largest frame: one full-speed bulk packet.
pub const MAX_FRAME: usize = 64;
/// Largest payload.
pub const MAX_PAYLOAD: usize = MAX_FRAME - HEADER_LEN;

/// HELLO command kind.
pub const HELLO: u8 = 1;
/// CONFIGURE command kind.
pub const CONFIGURE: u8 = 2;
/// TRANSMIT command kind.
pub const TRANSMIT: u8 = 3;
/// RECEIVED event kind.
pub const RECEIVED: u8 = 0x40;
/// FAULT event kind.
pub const FAULT: u8 = 0x41;
/// Bit set in the kind of a command completion.
pub const RESPONSE: u8 = 0x80;

/// First four bytes of a successful HELLO response payload.
pub const HELLO_SIGNATURE: &[u8; 4] = b"PY32";
/// Length of a HELLO response payload.
pub const HELLO_LEN: usize = 6;
/// Reply turnaround guard that the dongle advertises.
pub const REPLY_GUARD: Duration = Duration::from_millis(1);

/// USB vendor ID (pid.codes). The PID allocation must be approved before devices are distributed.
pub const VENDOR_ID: u16 = 0x1209;
/// USB product ID.
pub const PRODUCT_ID: u16 = 0x7071;
/// USB product string.
pub const USB_PRODUCT: &str = "BleRiot PY32F403";
/// USB interface number.
pub const USB_INTERFACE: u8 = 0;
/// USB interface subclass.
pub const USB_SUBCLASS: u8 = 0x42;
/// Bulk OUT endpoint address.
pub const ENDPOINT_OUT: u8 = 0x01;
/// Bulk IN endpoint address.
pub const ENDPOINT_IN: u8 = 0x82;

/// Completion and fault status.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Status {
    /// Success.
    #[default]
    Ok = 0,
    /// Invalid command.
    Invalid = 1,
    /// Radio failure.
    Radio = 2,
    /// Radio not configured.
    NotConfigured = 3,
    /// Receive queue overflow.
    Overflow = 4,
    /// Unsupported protocol version.
    Version = 5,
}

impl Status {
    /// Returns the status for a wire value, or `None` for an unknown value.
    pub const fn from_u8(value: u8) -> Option<Status> {
        match value {
            0 => Some(Status::Ok),
            1 => Some(Status::Invalid),
            2 => Some(Status::Radio),
            3 => Some(Status::NotConfigured),
            4 => Some(Status::Overflow),
            5 => Some(Status::Version),
            _ => None,
        }
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Status::Ok => "success",
            Status::Invalid => "invalid command",
            Status::Radio => "radio failure",
            Status::NotConfigured => "radio not configured",
            Status::Overflow => "receive queue overflow",
            Status::Version => "unsupported protocol version",
        })
    }
}

/// Frame codec failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameError {
    /// Malformed frame.
    Frame,
    /// Unsupported protocol version.
    Version,
    /// The output buffer is too small.
    Buffer,
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            FrameError::Frame => "dongle: invalid frame",
            FrameError::Version => "dongle: unsupported protocol version",
            FrameError::Buffer => "dongle: frame buffer too small",
        })
    }
}

impl core::error::Error for FrameError {}

/// One command, completion, or event frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    /// Command or event kind.
    pub kind: u8,
    /// Command sequence; events use 0.
    pub sequence: u16,
    /// Status; requests use [`Status::Ok`].
    pub status: Status,
    /// Payload length.
    pub len: u8,
    /// Payload; bytes after `len` are not sent.
    pub payload: [u8; MAX_PAYLOAD],
}

impl Default for Frame {
    fn default() -> Self {
        Frame {
            kind: 0,
            sequence: 0,
            status: Status::Ok,
            len: 0,
            payload: [0; MAX_PAYLOAD],
        }
    }
}

impl Frame {
    /// Returns the used part of the payload.
    pub fn payload(&self) -> &[u8] {
        &self.payload[..usize::from(self.len).min(MAX_PAYLOAD)]
    }

    /// Writes the frame into `buf` and returns the frame length.
    pub fn encode(&self, buf: &mut [u8]) -> Result<usize, FrameError> {
        let len = usize::from(self.len);
        if len > MAX_PAYLOAD {
            return Err(FrameError::Frame);
        }
        let n = HEADER_LEN + len;
        if buf.len() < n {
            return Err(FrameError::Buffer);
        }
        let sequence = self.sequence.to_le_bytes();
        buf[..HEADER_LEN].copy_from_slice(&[
            b'B',
            b'R',
            VERSION,
            self.kind,
            sequence[0],
            sequence[1],
            self.len,
            self.status as u8,
        ]);
        buf[HEADER_LEN..n].copy_from_slice(&self.payload[..len]);
        Ok(n)
    }

    /// Parses exactly one frame.
    pub fn decode(buf: &[u8]) -> Result<Frame, FrameError> {
        if buf.len() < HEADER_LEN || buf.len() > MAX_FRAME || buf[0] != b'B' || buf[1] != b'R' {
            return Err(FrameError::Frame);
        }
        if buf[2] != VERSION {
            return Err(FrameError::Version);
        }
        let status = Status::from_u8(buf[7]).ok_or(FrameError::Frame)?;
        if usize::from(buf[6]) + HEADER_LEN != buf.len() {
            return Err(FrameError::Frame);
        }
        let mut frame = Frame {
            kind: buf[3],
            sequence: u16::from_le_bytes([buf[4], buf[5]]),
            status,
            len: buf[6],
            payload: [0; MAX_PAYLOAD],
        };
        frame.payload[..buf.len() - HEADER_LEN].copy_from_slice(&buf[HEADER_LEN..]);
        Ok(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transmit_frame() {
        let mut frame = Frame {
            kind: TRANSMIT,
            sequence: 0x1234,
            len: 17,
            ..Frame::default()
        };
        for (i, byte) in frame.payload[..17].iter_mut().enumerate() {
            *byte = i as u8 + 1;
        }
        let mut buf = [0u8; MAX_FRAME];
        let n = frame.encode(&mut buf).unwrap();
        let mut want = [0u8; 25];
        want[..8].copy_from_slice(&[b'B', b'R', 1, 3, 0x34, 0x12, 17, 0]);
        want[8..].copy_from_slice(&frame.payload[..17]);
        assert_eq!(&buf[..n], &want);
        assert_eq!(Frame::decode(&buf[..n]), Ok(frame));
    }

    #[test]
    fn frame_bounds() {
        for len in [0, MAX_PAYLOAD as u8] {
            let frame = Frame {
                kind: HELLO | RESPONSE,
                sequence: 1,
                len,
                ..Frame::default()
            };
            let mut buf = [0u8; MAX_FRAME];
            let n = frame.encode(&mut buf).unwrap();
            assert!(Frame::decode(&buf[..n]).is_ok(), "length {len}");
            assert_eq!(frame.encode(&mut buf[..n - 1]), Err(FrameError::Buffer));
        }
        let oversized = Frame {
            len: MAX_PAYLOAD as u8 + 1,
            ..Frame::default()
        };
        assert_eq!(
            oversized.encode(&mut [0u8; MAX_FRAME + 1]),
            Err(FrameError::Frame)
        );
    }

    #[test]
    fn reject_malformed_frame() {
        let valid = [b'B', b'R', VERSION, HELLO, 1, 0, 0, 0];
        let mut trailing = [0u8; 9];
        trailing[..8].copy_from_slice(&valid);
        let cases: [(&str, &[u8], FrameError); 7] = [
            ("short", &valid[..7], FrameError::Frame),
            (
                "magic",
                &[b'X', b'R', VERSION, HELLO, 1, 0, 0, 0],
                FrameError::Frame,
            ),
            (
                "version",
                &[b'B', b'R', VERSION + 1, HELLO, 1, 0, 0, 0],
                FrameError::Version,
            ),
            (
                "truncated payload",
                &[b'B', b'R', VERSION, HELLO, 1, 0, 1, 0],
                FrameError::Frame,
            ),
            ("trailing bytes", &trailing, FrameError::Frame),
            (
                "unknown status",
                &[b'B', b'R', VERSION, HELLO, 1, 0, 0, 255],
                FrameError::Frame,
            ),
            ("oversized", &[0u8; MAX_FRAME + 1], FrameError::Frame),
        ];
        for (name, data, want) in cases {
            assert_eq!(Frame::decode(data), Err(want), "{name}");
        }
    }

    #[test]
    fn status_strings() {
        assert_eq!(Status::from_u8(4), Some(Status::Overflow));
        assert_eq!(Status::from_u8(6), None);
        assert_eq!(
            std::format!("{}", Status::NotConfigured),
            "radio not configured"
        );
    }
}
