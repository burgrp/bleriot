//! Shared BleRiot code for firmware and host.
//!
//! The always-available modules are `no_std` and allocation-free:
//! [`protocol`] (packet codec and XTEA), [`config`] (identity primitives),
//! [`dongle`] (PY32 dongle USB frames), [`firmware`] (board build and flash
//! policy), and [`puya`] (PY32 chip profiles and memory maps). The `std`
//! feature adds the host-side inventory-as-code model and its helpers.
#![no_std]

#[cfg(any(feature = "std", test))]
extern crate std;

pub mod config;
pub mod dongle;
pub mod firmware;
pub mod protocol;
pub mod puya;

#[cfg(feature = "std")]
pub mod conversion;
#[cfg(feature = "std")]
pub mod inventory;
#[cfg(feature = "std")]
pub mod literal;

#[cfg(feature = "std")]
#[doc(hidden)]
pub mod __private {
    pub use std::format;
    pub use std::string::String;
}
