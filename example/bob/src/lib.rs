//! BleRiot firmware for the BOB breakout board (PY32F030 + PAN211x).
//!
//! The board is a complete protocol node: it owns the radio and runs the
//! BleRiot runtime (`bleriot-node`) over the bob device.
//!
//! The node identity (RF address, XTEA key, channel, spreading factor) and the
//! device config are compiled into the image. The generated entry point calls
//! `run` with a `bleriot_node::Provisioning` value and a [`bob_spec::Config`].
//!
//! At start, `run`:
//!
//! - initializes the PAN211x radio in BLE long-range mode on the provisioned
//!   channel and receive address;
//! - builds the bob device and the node runtime, then polls forever: it answers
//!   GET and SET requests, blinks the green LED with the period register, and
//!   shows the offline state on the red LED. Each GET samples the GPIO inputs.
//!
//! The XTEA codec and the register dispatch are in `bleriot-node`; this crate
//! is only the hardware wiring. Diagnostics go to plain-text RTT.
#![cfg_attr(target_os = "none", no_std)]

mod device;

#[cfg(target_os = "none")]
mod firmware;

pub use device::{Blink, Device, blink, initial_period, red_led_on};

#[cfg(target_os = "none")]
pub use cortex_m_rt::entry;
#[cfg(target_os = "none")]
pub use firmware::run;
