//! BOB device type: firmware config and permanent register tags.
//!
//! The firmware uses [`Config`] and the register tags. With the `host`
//! feature, [`device_type`] also describes the board for the hub inventory.
#![no_std]

#[cfg(feature = "host")]
extern crate std;

use bleriot_shared::firmware::{CargoProfile, Chip, ConnectMode, Manifest, OptLevel, PyOcdProfile};
use bleriot_shared::puya;

/// Per-instance firmware configuration, baked into the image.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// Green LED period in milliseconds at start: 0 = off, 1 = on, more = blink.
    pub default_led_period: u32,
}

#[cfg(feature = "host")]
bleriot_shared::rust_literal_struct!(Config { default_led_period });

/// Green LED period in milliseconds: 0 = off, 1 = on, more = blink period.
///
/// Tag 2 is retired. Permanent register tags are never reassigned.
pub const REG_LED: u16 = 1;
/// State of the GPIO inputs PA0..PA6 as bits 0..6 (read-only).
pub const REG_GPIO: u16 = 3;

/// The MCU of the board.
pub const CHIP: Chip = puya::PY32F030X8;

/// The firmware crate and its build and flash policy.
pub const FIRMWARE: Manifest = Manifest {
    package: "bob",
    cargo: CargoProfile {
        features: &[],
        opt_level: OptLevel::Size,
    },
    pyocd: PyOcdProfile {
        frequency_hz: 0,
        load_mode: None,
        rtt_mode: Some(ConnectMode::UnderReset),
        gdb_mode: None,
        reclaim: true,
        reclaim_delay_ms: 1000,
    },
};

/// Returns the BOB device type for the hub inventory.
#[cfg(feature = "host")]
pub fn device_type() -> bleriot_shared::inventory::DeviceType {
    use bleriot_shared::inventory::{DeviceType, RegType, Register};
    use std::vec;

    DeviceType {
        name: "bob".into(),
        chip: CHIP,
        firmware: Some(FIRMWARE),
        registers: vec![
            Register {
                tag: REG_LED,
                name: "led".into(),
                typ: RegType::Int,
                ..Register::default()
            },
            Register {
                tag: REG_GPIO,
                name: "gpio".into(),
                typ: RegType::Int,
                read_only: true,
                ..Register::default()
            },
        ],
    }
}

#[cfg(all(test, feature = "host"))]
mod tests {
    use super::*;
    use bleriot_shared::inventory::RegType;
    use bleriot_shared::literal::RustLiteral;

    #[test]
    fn type_exports_one_writable_led() {
        let device_type = device_type();
        device_type.validate().unwrap();
        let registers = &device_type.registers;
        assert_eq!(registers.len(), 2);

        let led = &registers[0];
        assert_eq!(
            (led.tag, led.name.as_str(), led.typ, led.read_only),
            (1, "led", RegType::Int, false)
        );
        let gpio = &registers[1];
        assert_eq!(
            (gpio.tag, gpio.name.as_str(), gpio.typ, gpio.read_only),
            (3, "gpio", RegType::Int, true)
        );
        assert!(
            registers.iter().all(|register| register.tag != 2),
            "retired register tag 2 was reused"
        );
    }

    #[test]
    fn firmware_profile() {
        let manifest = device_type().firmware.unwrap();
        manifest.validate().unwrap();
        assert_eq!(manifest.package, "bob");
        assert_eq!(manifest.pyocd.rtt_mode, Some(ConnectMode::UnderReset));
        assert!(manifest.pyocd.reclaim);
        assert_eq!(manifest.pyocd.reclaim_delay_ms, 1000);
    }

    #[test]
    fn config_literal_names_this_crate() {
        let literal = Config {
            default_led_period: 500,
        }
        .rust_literal();
        assert!(literal.starts_with("bob_spec::Config {"), "{literal}");
        assert!(literal.contains("default_led_period: 500"), "{literal}");
    }
}
