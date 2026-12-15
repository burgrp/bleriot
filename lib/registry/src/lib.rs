//! Client for the [Registry](https://github.com/burgrp/reg) service used by the
//! BleRiot hub.
//!
//! Only the provider side is implemented:
//!
//! * [`Client`] publishes registers, keeps them alive by refreshing their TTL,
//!   and delivers consumer change requests received through one shared
//!   long-polling loop.
//! * [`ProviderClient`] sends single provider requests, such as one batch
//!   publication of many registers.

mod client;
mod error;
mod wire;

pub use client::Client;
pub use error::Error;
pub use wire::{ProviderClient, RegisterUpdate};

/// A register value: any JSON value.
pub type Value = serde_json::Value;

/// Register metadata: a JSON object.
pub type Metadata = serde_json::Map<String, Value>;
