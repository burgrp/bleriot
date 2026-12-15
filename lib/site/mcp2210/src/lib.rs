//! Linux driver for the Microchip MCP2210 USB-HID-to-SPI bridge.
//!
//! The driver talks to the chip through its raw HID node (`/dev/hidraw*`) with
//! 64-byte reports, without libusb or hidapi, and finds devices through sysfs.
//! It exposes just enough of the MCP2210 command set to configure the SPI
//! master and run fixed-size SPI transactions: what the BleRiot USB radio
//! dongle needs to drive a PAN211x over 3-wire SPI (see
//! `dongle/mcp2210/README.md`).
//!
//! All calls block the calling thread.
#![warn(missing_docs)]

mod device;
mod discovery;
mod error;
mod hidraw;
mod protocol;

pub use device::{Device, HidTransport};
pub use discovery::discover;
pub use error::Error;
pub use protocol::{DEFAULT_SPI_CONFIG, MAX_TRANSFER, REPORT_LEN, SpiConfig};

/// USB vendor ID of a stock MCP2210.
pub const VENDOR_ID: u16 = 0x04D8;
/// USB product ID of a stock MCP2210.
pub const PRODUCT_ID: u16 = 0x00DE;
