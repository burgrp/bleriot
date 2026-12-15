//! BleRiot Linux hub library.
//!
//! A site program declares its deployment as an
//! [`Inventory`](bleriot_shared::inventory::Inventory) and hands it to
//! `cli::start`. The host owns node keys, register tables, retries, channel
//! scheduling, and the Registry client.

pub mod bridge;
pub mod cli;
pub mod engine;
pub mod firmware;
pub mod node;
pub mod radio;
mod registry;

/// Returns the current Unix time in whole seconds.
pub(crate) fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}
