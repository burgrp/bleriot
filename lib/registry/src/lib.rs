//! Client for the [Registry](https://github.com/burgrp/reg) service used by the
//! BleRiot hub, ported from the Go module `github.com/burgrp/reg` v1.0.15.
//!
//! Only the surface the hub needs is provided:
//!
//! * [`Client`] (Go `clientfactory.NewClient` and `Client.Provide`) publishes
//!   registers, keeps them alive by refreshing their TTL, and delivers consumer
//!   change requests received through one shared long-polling loop.
//! * [`ProviderClient`] (Go `wirerest.ProviderClient`) issues single provider
//!   requests, such as one batch publication of many registers.
//!
//! Requests, JSON bodies, timing, retries, and cancellation follow the Go
//! client; deliberate differences are documented on the affected items.

mod client;
mod error;
mod goduration;
mod gojson;
mod gourl;
mod wire;

pub use client::Client;
pub use error::Error;
pub use wire::{ProviderClient, RegisterUpdate};

/// A register value: any JSON value (Go `any`; Go `nil` is [`Value::Null`]).
pub type Value = serde_json::Value;

/// Register metadata (Go `map[string]any`); an empty map is omitted on the wire
/// like a nil or empty Go map.
pub type Metadata = serde_json::Map<String, Value>;
