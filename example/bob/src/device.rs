//! Hardware-independent behavior of the bob device.

use core::sync::atomic::{AtomicI32, Ordering};

use bob_spec::{REG_GPIO, REG_LED};

/// The registers of a bob board.
///
/// The green LED period is shared with the LED task through an atomic. `gpio`
/// samples the input pins as bits.
pub struct Device<'a, G> {
    led_period: &'a AtomicI32,
    gpio: G,
}

impl<'a, G: FnMut() -> i32> Device<'a, G> {
    /// Creates the device over the shared LED period and the GPIO sampler.
    pub fn new(led_period: &'a AtomicI32, gpio: G) -> Self {
        Device { led_period, gpio }
    }
}

impl<G: FnMut() -> i32> bleriot_node::Device for Device<'_, G> {
    fn read(&mut self, tag: u16) -> Option<i32> {
        match tag {
            REG_LED => Some(self.led_period.load(Ordering::Relaxed)),
            REG_GPIO => Some((self.gpio)()),
            // An unknown tag reads as null.
            _ => None,
        }
    }

    fn write(&mut self, tag: u16, value: Option<i32>) {
        // Unknown and read-only tags are ignored.
        if tag == REG_LED {
            let period = match value {
                Some(period) if period >= 0 => period,
                _ => 0,
            };
            self.led_period.store(period, Ordering::Relaxed);
        }
    }
}

/// Converts the configured start period of the green LED to the register value.
pub fn initial_period(default_led_period: u32) -> i32 {
    i32::try_from(default_led_period).unwrap_or(i32::MAX)
}

/// One step of the green LED loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blink {
    /// Off for 100 ms.
    Off,
    /// On for 100 ms.
    On,
    /// On, then off, each for this many milliseconds.
    Period(u32),
}

/// Returns what the green LED does for a period register value.
pub fn blink(period: i32) -> Blink {
    match period {
        1 => Blink::On,
        period if period > 1 => Blink::Period(period.unsigned_abs()),
        _ => Blink::Off,
    }
}

/// Reports whether the red LED is on: it shows the heartbeat while the node is offline.
pub fn red_led_on(online: bool, heartbeat: bool) -> bool {
    !online && heartbeat
}

#[cfg(test)]
mod tests {
    use super::*;
    use bleriot_node::Device as _;

    #[test]
    fn red_led_shows_heartbeat_only_offline() {
        let cases = [
            ("online heartbeat off", true, false, false),
            ("online heartbeat on", true, true, false),
            ("offline heartbeat off", false, false, false),
            ("offline heartbeat on", false, true, true),
        ];
        for (name, online, heartbeat, want) in cases {
            assert_eq!(red_led_on(online, heartbeat), want, "{name}");
        }
    }

    #[test]
    fn registers() {
        let period = AtomicI32::new(500);
        let mut device = Device::new(&period, || 0b101);
        assert_eq!(device.read(REG_LED), Some(500));
        assert_eq!(device.read(REG_GPIO), Some(0b101));
        assert_eq!(device.read(2), None, "retired tag");

        device.write(REG_LED, Some(250));
        assert_eq!(period.load(Ordering::Relaxed), 250);
        for value in [None, Some(-5)] {
            device.write(REG_LED, value);
            assert_eq!(period.load(Ordering::Relaxed), 0, "{value:?}");
        }
        device.write(REG_GPIO, Some(7));
        assert_eq!(
            period.load(Ordering::Relaxed),
            0,
            "read-only write changed the LED"
        );
    }

    #[test]
    fn blink_steps() {
        assert_eq!(blink(0), Blink::Off);
        assert_eq!(blink(-1), Blink::Off);
        assert_eq!(blink(1), Blink::On);
        assert_eq!(blink(500), Blink::Period(500));
        assert_eq!(initial_period(500), 500);
        assert_eq!(initial_period(u32::MAX), i32::MAX);
    }
}
