//! Provider side of the Registry REST API: `PUT /provider` publishes
//! registers and `GET /provider` takes consumer change requests.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use reqwest::{StatusCode, Url};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::client::{BoxFuture, Transport};
use crate::{Error, Metadata, Value};

/// Longest duration the Registry accepts: `i64::MAX` nanoseconds, about 292
/// years.
pub(crate) const MAX_DURATION: Duration = Duration::from_nanos(i64::MAX.unsigned_abs());

/// One register of a provider publication.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RegisterUpdate {
    /// The register value; [`Value::Null`] is sent as an explicit `null`.
    pub value: Value,
    /// Register metadata; an empty map sends no metadata.
    pub metadata: Metadata,
    /// Time to live; with `None` the Registry applies its default of 10 s.
    pub ttl: Option<Duration>,
}

/// Registry client for single provider requests: one HTTP request per call
/// and no retries. Clones share one connection pool.
#[derive(Clone)]
pub struct ProviderClient {
    inner: Arc<Inner>,
}

struct Inner {
    /// The `provider` endpoint below the Registry URL.
    endpoint: Url,
    http: reqwest::Client,
}

/// Body of `PUT /provider`.
#[derive(Serialize)]
struct PutRequest<'a> {
    registers: BTreeMap<&'a str, PutRegister<'a>>,
}

/// One register of a `PUT /provider` body.
#[derive(Serialize)]
struct PutRegister<'a> {
    value: &'a Value,
    #[serde(skip_serializing_if = "Metadata::is_empty")]
    metadata: &'a Metadata,
    #[serde(skip_serializing_if = "Option::is_none")]
    ttl: Option<String>,
}

impl<'a> PutRegister<'a> {
    fn new(value: &'a Value, metadata: &'a Metadata, ttl: Option<Duration>) -> Result<Self, Error> {
        if let Some(ttl) = ttl.filter(|ttl| *ttl > MAX_DURATION) {
            return Err(Error::TtlTooLarge(ttl));
        }
        Ok(PutRegister {
            value,
            metadata,
            ttl: ttl.map(duration_text),
        })
    }
}

/// Body of a `GET /provider` response.
#[derive(Deserialize)]
struct GetResponse {
    registers: BTreeMap<String, ChangeRequest>,
}

/// One change request of a `GET /provider` response.
#[derive(Deserialize)]
struct ChangeRequest {
    value: Value,
}

impl ProviderClient {
    /// Creates a client for the Registry at `url`.
    ///
    /// `url` must be an absolute `http` or `https` URL; `https` requires the
    /// `rustls` feature. Requests go to the `provider` path below `url`: both
    /// `http://host/api` and `http://host/api/` give
    /// `http://host/api/provider`.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidUrl`], [`Error::MissingScheme`],
    /// [`Error::UnsupportedScheme`], [`Error::TlsUnavailable`], or
    /// [`Error::HttpClient`].
    pub fn new(url: &str) -> Result<ProviderClient, Error> {
        let endpoint = provider_endpoint(url)?;
        let http = http_client().map_err(Error::HttpClient)?;
        Ok(ProviderClient {
            inner: Arc::new(Inner { endpoint, http }),
        })
    }

    /// Publishes several registers with one `PUT /provider`; only
    /// `204 No Content` counts as success.
    ///
    /// # Errors
    ///
    /// [`Error::TtlTooLarge`] before sending, [`Error::Request`] for transport
    /// failures, [`Error::Status`] for any other status, and
    /// [`Error::Cancelled`] when `cancel` fires first (the request is then
    /// aborted).
    pub async fn set_registers(
        &self,
        cancel: &CancellationToken,
        updates: BTreeMap<String, RegisterUpdate>,
    ) -> Result<(), Error> {
        let registers = updates
            .iter()
            .map(|(name, update)| {
                let register = PutRegister::new(&update.value, &update.metadata, update.ttl)?;
                Ok((name.as_str(), register))
            })
            .collect::<Result<_, Error>>()?;
        let body = PutRequest { registers };
        cancellable(cancel, self.put(&body)).await
    }

    /// Publishes one register; see [`Self::set_registers`].
    ///
    /// # Errors
    ///
    /// As for [`Self::set_registers`].
    pub async fn set_register(
        &self,
        cancel: &CancellationToken,
        name: &str,
        value: Value,
        metadata: Metadata,
        ttl: Option<Duration>,
    ) -> Result<(), Error> {
        let register = PutRegister::new(&value, &metadata, ttl)?;
        let body = PutRequest {
            registers: BTreeMap::from([(name, register)]),
        };
        cancellable(cancel, self.put(&body)).await
    }

    /// Takes pending consumer change requests with `GET /provider`; the
    /// Registry removes the requests that it returns.
    ///
    /// Without names, the requests of all registers are taken. A non-zero
    /// `wait` long-polls: the Registry answers when a request arrives or the
    /// wait elapses. A `wait` longer than the Registry accepts is clamped. No
    /// client-side timeout applies.
    ///
    /// # Errors
    ///
    /// [`Error::Request`] for transport failures, [`Error::Status`] unless
    /// `200 OK`, [`Error::Decode`] for a body that is not a change-request
    /// response, and [`Error::Cancelled`].
    pub async fn take_change_requests<I, S>(
        &self,
        cancel: &CancellationToken,
        names: I,
        wait: Duration,
    ) -> Result<BTreeMap<String, Value>, Error>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let url = self.change_requests_url(names, wait);
        cancellable(cancel, self.get(url)).await
    }

    /// Takes the pending change request of one register; `None` when there is
    /// none. A request for `null` is `Some(Value::Null)`.
    ///
    /// # Errors
    ///
    /// As for [`Self::take_change_requests`].
    pub async fn take_change_request(
        &self,
        cancel: &CancellationToken,
        name: &str,
        wait: Duration,
    ) -> Result<Option<Value>, Error> {
        let mut requests = self.take_change_requests(cancel, [name], wait).await?;
        Ok(requests.remove(name))
    }

    /// The endpoint with a `name` parameter for each name, and a `wait`
    /// parameter unless `wait` is zero.
    fn change_requests_url<I, S>(&self, names: I, wait: Duration) -> Url
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut url = self.inner.endpoint.clone();
        {
            let mut query = url.query_pairs_mut();
            for name in names {
                query.append_pair("name", name.as_ref());
            }
            if !wait.is_zero() {
                query.append_pair("wait", &duration_text(wait.min(MAX_DURATION)));
            }
        }
        if url.query() == Some("") {
            url.set_query(None);
        }
        url
    }

    async fn put(&self, body: &PutRequest<'_>) -> Result<(), Error> {
        let response = self
            .inner
            .http
            .put(self.inner.endpoint.clone())
            .json(body)
            .send()
            .await
            .map_err(Error::Request)?;
        match response.status() {
            StatusCode::NO_CONTENT => Ok(()),
            status => Err(Error::Status(status)),
        }
    }

    async fn get(&self, url: Url) -> Result<BTreeMap<String, Value>, Error> {
        let response = self
            .inner
            .http
            .get(url)
            .send()
            .await
            .map_err(Error::Request)?;
        let status = response.status();
        if status != StatusCode::OK {
            return Err(Error::Status(status));
        }
        let body = response.bytes().await.map_err(Error::Request)?;
        decode_change_requests(&body)
    }
}

impl fmt::Debug for ProviderClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderClient")
            .field("endpoint", &self.inner.endpoint.as_str())
            .finish_non_exhaustive()
    }
}

impl Transport for ProviderClient {
    fn publish<'a>(
        &'a self,
        name: &'a str,
        value: &'a Value,
        metadata: &'a Metadata,
        ttl: Duration,
    ) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async move {
            let register = PutRegister::new(value, metadata, Some(ttl))?;
            let body = PutRequest {
                registers: BTreeMap::from([(name, register)]),
            };
            self.put(&body).await
        })
    }

    fn poll<'a>(
        &'a self,
        names: &'a [String],
        wait: Duration,
    ) -> BoxFuture<'a, Result<BTreeMap<String, Value>, Error>> {
        Box::pin(self.get(self.change_requests_url(names, wait)))
    }
}

/// Parses the Registry URL and returns its `provider` endpoint.
fn provider_endpoint(url: &str) -> Result<Url, Error> {
    let mut url = match Url::parse(url) {
        Ok(url) => url,
        Err(url::ParseError::RelativeUrlWithoutBase) => return Err(Error::MissingScheme),
        Err(error) => return Err(Error::InvalidUrl(error)),
    };
    match url.scheme() {
        "https" if !cfg!(feature = "rustls") => return Err(Error::TlsUnavailable),
        "http" | "https" => {}
        scheme => return Err(Error::UnsupportedScheme(scheme.to_owned())),
    }
    let base = url.path();
    let path = format!("{}/provider", base.strip_suffix('/').unwrap_or(base));
    url.set_path(&path);
    url.set_fragment(None);
    Ok(url)
}

/// Builds the HTTP client: a 30 s connect timeout, TCP keepalive, and at most
/// two idle connections per host, kept for 90 s. No overall request timeout
/// applies, so long polls are never cut short, and proxy environment
/// variables are ignored.
fn http_client() -> reqwest::Result<reqwest::Client> {
    let builder = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(30))
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(30))
        .tcp_keepalive_interval(Duration::from_secs(15))
        .tcp_keepalive_retries(9)
        .pool_idle_timeout(Duration::from_secs(90))
        .pool_max_idle_per_host(2);
    #[cfg(any(target_os = "android", target_os = "fuchsia", target_os = "linux"))]
    let builder = builder.tcp_user_timeout(None);
    builder.build()
}

/// Formats `duration` in the largest unit that keeps it exact: `30s`,
/// `1500ms`, or `250ns`. The Registry parses durations with Go's
/// `time.ParseDuration`, which accepts all three forms.
fn duration_text(duration: Duration) -> String {
    let subsec_nanos = duration.subsec_nanos();
    if subsec_nanos == 0 {
        format!("{}s", duration.as_secs())
    } else if subsec_nanos.is_multiple_of(1_000_000) {
        format!("{}ms", duration.as_millis())
    } else {
        format!("{}ns", duration.as_nanos())
    }
}

/// Decodes the body of a `GET /provider` response.
fn decode_change_requests(body: &[u8]) -> Result<BTreeMap<String, Value>, Error> {
    let response: GetResponse = serde_json::from_slice(body).map_err(Error::Decode)?;
    Ok(response
        .registers
        .into_iter()
        .map(|(name, request)| (name, request.value))
        .collect())
}

/// Runs `operation` unless `cancel` fires first, which drops (aborts) it.
async fn cancellable<T>(
    cancel: &CancellationToken,
    operation: impl Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(Error::Cancelled),
        result = operation => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn update(value: Value, metadata: Value, ttl: Option<Duration>) -> RegisterUpdate {
        let Value::Object(metadata) = metadata else {
            panic!("metadata must be an object")
        };
        RegisterUpdate {
            value,
            metadata,
            ttl,
        }
    }

    /// The `PUT /provider` body for `updates`, as a JSON value.
    fn body(updates: &BTreeMap<String, RegisterUpdate>) -> Value {
        let registers = updates
            .iter()
            .map(|(name, update)| {
                let register =
                    PutRegister::new(&update.value, &update.metadata, update.ttl).unwrap();
                (name.as_str(), register)
            })
            .collect();
        serde_json::to_value(PutRequest { registers }).unwrap()
    }

    #[test]
    fn put_body_holds_value_metadata_and_ttl() {
        let updates = BTreeMap::from([
            (
                "temp".to_owned(),
                update(
                    json!({"celsius": 25.5, "sensors": [1, 2]}),
                    json!({"unit": "°C", "readOnly": true}),
                    Some(Duration::from_millis(1500)),
                ),
            ),
            ("bare".to_owned(), update(json!("x"), json!({}), None)),
            ("null".to_owned(), RegisterUpdate::default()),
        ]);
        assert_eq!(
            body(&updates),
            json!({"registers": {
                "temp": {
                    "value": {"celsius": 25.5, "sensors": [1, 2]},
                    "metadata": {"unit": "°C", "readOnly": true},
                    "ttl": "1500ms",
                },
                "bare": {"value": "x"},
                "null": {"value": null},
            }})
        );
    }

    /// The body is serde_json's compact output: no metadata key for empty
    /// metadata, and an explicit `null` value.
    #[test]
    fn put_body_text() {
        let value = Value::Null;
        let metadata = Metadata::new();
        let register = PutRegister::new(&value, &metadata, Some(Duration::from_secs(30))).unwrap();
        let body = PutRequest {
            registers: BTreeMap::from([("temp", register)]),
        };
        assert_eq!(
            serde_json::to_string(&body).unwrap(),
            r#"{"registers":{"temp":{"value":null,"ttl":"30s"}}}"#
        );
    }

    #[test]
    fn ttl_longer_than_the_registry_accepts_is_rejected() {
        let value = Value::Null;
        let metadata = Metadata::new();
        let longest = PutRegister::new(&value, &metadata, Some(MAX_DURATION)).unwrap();
        assert_eq!(longest.ttl.as_deref(), Some("9223372036854775807ns"));
        let ttl = MAX_DURATION + Duration::from_nanos(1);
        assert!(matches!(
            PutRegister::new(&value, &metadata, Some(ttl)),
            Err(Error::TtlTooLarge(rejected)) if rejected == ttl
        ));
    }

    #[test]
    fn durations_use_the_largest_exact_unit() {
        let cases = [
            (Duration::ZERO, "0s"),
            (Duration::from_secs(30), "30s"),
            (Duration::from_secs(90 * 60), "5400s"),
            (Duration::from_millis(1), "1ms"),
            (Duration::from_millis(1500), "1500ms"),
            (Duration::from_micros(500), "500000ns"),
            (Duration::from_nanos(1), "1ns"),
            (Duration::from_nanos(1_000_000_001), "1000000001ns"),
        ];
        for (duration, expected) in cases {
            assert_eq!(duration_text(duration), expected, "{duration:?}");
        }
    }

    #[test]
    fn change_requests_decode() {
        let decoded = decode_change_requests(
            b"{\"registers\":{\"a\":{\"value\":1},\"b\":{\"value\":null},\"c\":{\"value\":{\"x\":[true]}}}}\n",
        )
        .unwrap();
        assert_eq!(
            decoded,
            BTreeMap::from([
                ("a".to_owned(), json!(1)),
                ("b".to_owned(), Value::Null),
                ("c".to_owned(), json!({"x": [true]})),
            ])
        );
        assert_eq!(
            decode_change_requests(br#"{"registers":{}}"#).unwrap(),
            BTreeMap::new()
        );
        for invalid in [
            &b""[..],
            b"null",
            b"[]",
            b"{}",
            br#"{"registers":null}"#,
            br#"{"registers":[]}"#,
            br#"{"registers":{"a":5}}"#,
            br#"{"registers":{"a":{}}}"#,
            br#"{"registers":{}} trailing"#,
            b"{",
        ] {
            assert!(
                matches!(decode_change_requests(invalid), Err(Error::Decode(_))),
                "{:?}",
                String::from_utf8_lossy(invalid)
            );
        }
    }

    #[test]
    fn change_requests_url_carries_names_and_wait() {
        let client = ProviderClient::new("http://registry:8080/").unwrap();
        let url = |names: &[&str], wait| client.change_requests_url(names, wait).to_string();
        assert_eq!(url(&[], Duration::ZERO), "http://registry:8080/provider");
        assert_eq!(
            url(&["temp", "humidity"], Duration::ZERO),
            "http://registry:8080/provider?name=temp&name=humidity"
        );
        assert_eq!(
            url(&["a b", "x&y"], Duration::from_secs(30)),
            "http://registry:8080/provider?name=a+b&name=x%26y&wait=30s"
        );
        assert_eq!(
            url(&[], Duration::from_micros(500)),
            "http://registry:8080/provider?wait=500000ns"
        );
        assert_eq!(
            url(&["t"], Duration::MAX),
            "http://registry:8080/provider?name=t&wait=9223372036854775807ns"
        );
    }

    #[test]
    fn endpoint_is_the_provider_path_below_the_url() {
        let endpoint = |url: &str| ProviderClient::new(url).unwrap().inner.endpoint.to_string();
        for url in ["http://example.com", "http://example.com/"] {
            assert_eq!(endpoint(url), "http://example.com/provider");
        }
        for url in ["http://example.com/api/v1", "http://example.com/api/v1/"] {
            assert_eq!(endpoint(url), "http://example.com/api/v1/provider");
        }
        assert_eq!(
            endpoint("http://example.com/#top"),
            "http://example.com/provider"
        );
        // A query of the Registry URL is kept; change requests add to it.
        let client = ProviderClient::new("http://example.com/api?key=1").unwrap();
        assert_eq!(
            client
                .change_requests_url(["t"], Duration::from_secs(1))
                .to_string(),
            "http://example.com/api/provider?key=1&name=t&wait=1s"
        );
    }
}
