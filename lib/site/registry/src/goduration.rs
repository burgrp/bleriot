//! Go `time.Duration` text, as sent in `ttl` fields and `wait` query parameters.

use std::time::Duration;

/// Largest Go `time.Duration` in nanoseconds (`math.MaxInt64`).
const MAX_NANOS: u64 = i64::MAX as u64;
const MICROSECOND: u64 = 1_000;
const MILLISECOND: u64 = 1_000_000;
const SECOND: u64 = 1_000_000_000;

/// Returns `duration` in nanoseconds if it fits a Go `time.Duration`.
pub(crate) fn nanos(duration: Duration) -> Option<u64> {
    u64::try_from(duration.as_nanos())
        .ok()
        .filter(|nanos| *nanos <= MAX_NANOS)
}

/// Formats `duration` like Go's `Duration.String`, saturating at the Go maximum.
pub(crate) fn format(duration: Duration) -> String {
    format_nanos(nanos(duration).unwrap_or(MAX_NANOS))
}

/// Port of Go's `Duration.format` for non-negative durations.
fn format_nanos(nanos: u64) -> String {
    // Largest output is "2562047h47m16.854775807s".
    let mut buf = [0u8; 32];
    let mut w = buf.len();
    let mut u = nanos;
    if u < SECOND {
        // Below one second use smaller units, like "1.2ms".
        w -= 1;
        buf[w] = b's';
        w -= 1;
        let precision = if u == 0 {
            buf[w] = b'0';
            return text(&buf[w..]);
        } else if u < MICROSECOND {
            buf[w] = b'n';
            0
        } else if u < MILLISECOND {
            // U+00B5 MICRO SIGN takes two bytes.
            w -= 1;
            buf[w..w + 2].copy_from_slice("µ".as_bytes());
            3
        } else {
            buf[w] = b'm';
            6
        };
        (w, u) = format_fraction(&mut buf[..w], u, precision);
        w = format_integer(&mut buf[..w], u);
    } else {
        w -= 1;
        buf[w] = b's';
        (w, u) = format_fraction(&mut buf[..w], u, 9);
        // u is now whole seconds.
        w = format_integer(&mut buf[..w], u % 60);
        u /= 60;
        if u > 0 {
            w -= 1;
            buf[w] = b'm';
            w = format_integer(&mut buf[..w], u % 60);
            u /= 60;
            // Hours are the largest unit, as days vary in length.
            if u > 0 {
                w -= 1;
                buf[w] = b'h';
                w = format_integer(&mut buf[..w], u);
            }
        }
    }
    text(&buf[w..])
}

/// Writes the fraction `v / 10^precision` without trailing zeros (and without
/// the point when it is zero) to the tail of `buf`; returns the start index
/// and the integer part.
fn format_fraction(buf: &mut [u8], mut v: u64, precision: usize) -> (usize, u64) {
    let mut w = buf.len();
    let mut print = false;
    for _ in 0..precision {
        let digit = (v % 10) as u8;
        print = print || digit != 0;
        if print {
            w -= 1;
            buf[w] = b'0' + digit;
        }
        v /= 10;
    }
    if print {
        w -= 1;
        buf[w] = b'.';
    }
    (w, v)
}

/// Writes `v` in decimal to the tail of `buf`; returns the start index.
fn format_integer(buf: &mut [u8], mut v: u64) -> usize {
    let mut w = buf.len();
    loop {
        w -= 1;
        buf[w] = b'0' + (v % 10) as u8;
        v /= 10;
        if v == 0 {
            return w;
        }
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Expected strings produced by Go's `time.Duration(n).String()`.
    const GO_STRINGS: &[(u64, &str)] = &[
        (0, "0s"),
        (1, "1ns"),
        (999, "999ns"),
        (1_000, "1µs"),
        (1_500, "1.5µs"),
        (999_999, "999.999µs"),
        (1_000_000, "1ms"),
        (1_500_000, "1.5ms"),
        (100_000_000, "100ms"),
        (999_999_999, "999.999999ms"),
        (1_000_000_000, "1s"),
        (1_000_000_001, "1.000000001s"),
        (1_500_000_000, "1.5s"),
        (5_000_000_000, "5s"),
        (59_000_000_000, "59s"),
        (60_000_000_000, "1m0s"),
        (61_000_000_000, "1m1s"),
        (600_000_000_000, "10m0s"),
        (3_600_000_000_000, "1h0m0s"),
        (5_400_000_000_000, "1h30m0s"),
        (7_200_000_000_000, "2h0m0s"),
        (91_815_500_000_000, "25h30m15.5s"),
        (MAX_NANOS, "2562047h47m16.854775807s"),
    ];

    #[test]
    fn formats_like_go() {
        for &(nanos, expected) in GO_STRINGS {
            assert_eq!(format_nanos(nanos), expected, "{nanos} ns");
        }
    }

    /// Port of reg `TestDuration_MarshalJSON` (the text inside the JSON string).
    #[test]
    fn marshal_cases_from_reg() {
        let cases = [
            (Duration::from_secs(5), "5s"),
            (Duration::from_secs(600), "10m0s"),
            (Duration::from_secs(7200), "2h0m0s"),
            (Duration::from_secs(5400), "1h30m0s"),
            (Duration::from_millis(100), "100ms"),
        ];
        for (duration, expected) in cases {
            assert_eq!(format(duration), expected);
        }
    }

    #[test]
    fn go_range_is_enforced() {
        assert_eq!(nanos(Duration::from_nanos(MAX_NANOS)), Some(MAX_NANOS));
        assert_eq!(nanos(Duration::from_nanos(MAX_NANOS + 1)), None);
        assert_eq!(nanos(Duration::MAX), None);
        assert_eq!(format(Duration::MAX), "2562047h47m16.854775807s");
    }
}
