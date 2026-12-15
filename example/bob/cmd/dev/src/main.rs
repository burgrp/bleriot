//! The local BOB inventory and BleRiot CLI.

use bleriot_shared::config::SpreadFactor;
use bleriot_shared::inventory::{Channel, Instance, Inventory};
use bob_spec::Config;

fn main() {
    let far = Channel::new("far", 37, SpreadFactor::S8);
    // A second channel for a node that uses the faster spreading factor.
    let _near = Channel::new("near", 38, SpreadFactor::S2);

    bleriot_site::cli::start(Inventory(vec![Instance {
        name: "bob".into(),
        address: [0xCC, 0x81, 0xAF, 0x84],
        key: [
            0x04, 0xB8, 0xAF, 0x87, 0x5D, 0x55, 0xFC, 0x76, 0xAC, 0x96, 0x7F, 0xA7, 0x94, 0x20,
            0x08, 0x22,
        ],
        channel: far,
        device_type: bob_spec::device_type(),
        config: Config {
            default_led_period: 500,
        }
        .into(),
        ..Instance::default()
    }]));
}
