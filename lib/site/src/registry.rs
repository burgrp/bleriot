//! Adapters from the Registry client to the bridge interfaces.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail};
use bleriot_registry::{Client, ProviderClient, RegisterUpdate};
use tokio_util::sync::CancellationToken;

use crate::bridge::diag::{DiagUpdate, DiagnosticBatchRegistry};
use crate::bridge::{self, Metadata, Provided, Value};
use crate::engine::{BoxError, BoxFuture};

/// The Registry endpoints of one hub.
pub(crate) struct Connection {
    /// Resolved Registry base URL.
    pub(crate) url: String,
    /// Per-register providers for the bridge.
    pub(crate) provider: Arc<dyn bridge::Registry>,
    /// Batch publisher for diagnostics.
    pub(crate) batch: Arc<dyn DiagnosticBatchRegistry>,
}

/// Connects to the Registry at `url`. An empty `url` selects the `REGISTRY`
/// environment variable.
pub(crate) fn connect(url: &str) -> Result<Connection> {
    let url = resolve_url(url, std::env::var("REGISTRY").ok())?;
    let client = Client::new(&url)?;
    Ok(Connection {
        provider: Arc::new(client),
        batch: Arc::new(ProviderClient::new(&url)?),
        url,
    })
}

fn resolve_url(flag: &str, env: Option<String>) -> Result<String> {
    let url = if flag.is_empty() {
        env.unwrap_or_default()
    } else {
        flag.to_owned()
    };
    if url.is_empty() {
        bail!("no registry address: set --registry or the REGISTRY environment variable");
    }
    Ok(url)
}

impl bridge::Registry for Client {
    fn provide(
        &self,
        cancel: CancellationToken,
        name: String,
        value: Value,
        metadata: Metadata,
        ttl: Duration,
    ) -> BoxFuture<'_, Result<Provided, BoxError>> {
        Box::pin(
            async move { Ok(Client::provide(self, cancel, &name, value, metadata, ttl).await?) },
        )
    }
}

impl DiagnosticBatchRegistry for ProviderClient {
    fn set_registers<'a>(
        &'a self,
        cancel: &'a CancellationToken,
        updates: BTreeMap<String, DiagUpdate>,
    ) -> BoxFuture<'a, Result<(), BoxError>> {
        let updates = updates
            .into_iter()
            .map(|(name, update)| {
                (
                    name,
                    RegisterUpdate {
                        value: update.value,
                        metadata: update.metadata,
                        ttl: Some(update.ttl),
                    },
                )
            })
            .collect();
        Box::pin(async move { Ok(ProviderClient::set_registers(self, cancel, updates).await?) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_url_prefers_flag() {
        let err = resolve_url("", None).unwrap_err();
        assert_eq!(
            err.to_string(),
            "no registry address: set --registry or the REGISTRY environment variable"
        );
        assert_eq!(
            resolve_url("", Some("http://env:1".into())).unwrap(),
            "http://env:1"
        );
        assert_eq!(
            resolve_url("http://flag:2", Some("http://env:1".into())).unwrap(),
            "http://flag:2"
        );
    }

    #[test]
    fn connect_rejects_unsupported_scheme() {
        assert_eq!(
            connect("http://127.0.0.1:9").unwrap().url,
            "http://127.0.0.1:9"
        );
        assert!(connect("ftp://127.0.0.1").is_err());
    }
}
