//! Provider side of the Registry REST wire protocol (Go `pkg/wire/rest`).

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::CONTENT_TYPE;
use reqwest::{StatusCode, Url};
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use crate::client::{BoxFuture, Transport};
use crate::error::chain;
use crate::{Error, Metadata, Value, goduration, gojson, gourl};

/// One register of a provider publication (Go `wirerest.RegisterUpdate`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RegisterUpdate {
    /// The register value; [`Value::Null`] is sent as an explicit `null`.
    pub value: Value,
    /// Register metadata; an empty map omits the `metadata` key, like Go's
    /// `omitempty` on a nil or empty map.
    pub metadata: Metadata,
    /// Time to live; zero omits the `ttl` key (the Registry then applies its
    /// default of 10 s).
    pub ttl: Duration,
}

/// Provider wire client (Go `wirerest.ProviderClient`): one HTTP request per
/// call and no retries.
#[derive(Clone)]
pub struct ProviderClient {
    inner: Arc<Inner>,
}

struct Inner {
    base_url: String,
    http: Result<reqwest::Client, String>,
}

/// Body of `PUT /provider` (Go `ProviderPutRequest`).
#[derive(Serialize)]
struct PutRequest<'a> {
    registers: BTreeMap<&'a str, PutRegister<'a>>,
}

/// One register of a `PUT /provider` body (Go `ProviderPutRegister`).
#[derive(Serialize)]
struct PutRegister<'a> {
    value: gojson::Sorted<'a>,
    #[serde(skip_serializing_if = "metadata_is_empty")]
    metadata: gojson::SortedMap<'a>,
    /// Go `rest.Duration` text; `None` for a zero TTL (`omitempty`).
    #[serde(skip_serializing_if = "Option::is_none")]
    ttl: Option<String>,
}

fn metadata_is_empty(metadata: &gojson::SortedMap<'_>) -> bool {
    metadata.0.is_empty()
}

impl<'a> PutRegister<'a> {
    fn new(value: &'a Value, metadata: &'a Metadata, ttl: Duration) -> Result<Self, Error> {
        let ttl = match goduration::nanos(ttl) {
            None => return Err(Error::TtlTooLarge(ttl)),
            Some(0) => None,
            Some(_) => Some(goduration::format(ttl)),
        };
        Ok(PutRegister {
            value: gojson::Sorted(value),
            metadata: gojson::SortedMap(metadata),
            ttl,
        })
    }
}

/// Encodes a `PUT /provider` body exactly like Go's `json.Marshal`.
fn encode_put(registers: BTreeMap<&str, PutRegister<'_>>) -> Result<Vec<u8>, Error> {
    gojson::to_vec(&PutRequest { registers }).map_err(|error| Error::Marshal(error.to_string()))
}

impl ProviderClient {
    /// Creates a client for the Registry at `url` (Go `NewProviderClient`).
    ///
    /// One trailing slash is trimmed and requests go to `<url>/provider`. The
    /// URL is not validated here; a malformed one fails each request.
    pub fn new(url: &str) -> ProviderClient {
        ProviderClient {
            inner: Arc::new(Inner {
                base_url: url.strip_suffix('/').unwrap_or(url).to_owned(),
                http: http_client(),
            }),
        }
    }

    /// Publishes several registers with one `PUT /provider` (Go
    /// `SetRegisters`); only `204 No Content` counts as success.
    ///
    /// # Errors
    ///
    /// [`Error::TtlTooLarge`] before sending, [`Error::CreateRequest`] for a
    /// malformed URL, [`Error::Request`] for transport failures,
    /// [`Error::Status`] for any other status, and [`Error::Cancelled`] when
    /// `cancel` fires first (the request is then aborted).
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
        let body = encode_put(registers)?;
        let url = self.put_url()?;
        cancellable(cancel, self.send_put(url, body)).await
    }

    /// Publishes one register (Go `SetRegister`); see [`Self::set_registers`].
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
        ttl: Duration,
    ) -> Result<(), Error> {
        let register = PutRegister::new(&value, &metadata, ttl)?;
        let body = encode_put(BTreeMap::from([(name, register)]))?;
        let url = self.put_url()?;
        cancellable(cancel, self.send_put(url, body)).await
    }

    /// Takes pending consumer change requests with `GET /provider` (Go
    /// `GetChangeRequests`); the Registry forgets the returned requests.
    ///
    /// Without names the requests of all registers are taken. A non-zero
    /// `wait` long-polls: the Registry answers when a request arrives or the
    /// wait elapses. No client-side timeout applies.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidBaseUrl`] for a malformed URL, [`Error::Request`],
    /// [`Error::Status`] unless `200 OK`, [`Error::Decode`] for a body that
    /// is not a change-request response, and [`Error::Cancelled`].
    pub async fn get_change_requests<I, S>(
        &self,
        cancel: &CancellationToken,
        names: I,
        wait: Duration,
    ) -> Result<BTreeMap<String, Value>, Error>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let url = self.change_requests_url(names, wait)?;
        cancellable(cancel, self.send_get(url)).await
    }

    /// Takes the pending change request of one register (Go
    /// `GetChangeRequest`); `None` when there is none. Unlike Go, a `null`
    /// request is `Some(Value::Null)` rather than indistinguishable from none.
    ///
    /// # Errors
    ///
    /// As for [`Self::get_change_requests`].
    pub async fn get_change_request(
        &self,
        cancel: &CancellationToken,
        name: &str,
        wait: Duration,
    ) -> Result<Option<Value>, Error> {
        let mut requests = self.get_change_requests(cancel, [name], wait).await?;
        Ok(requests.remove(name))
    }

    /// Fails if the HTTP client could not be built.
    pub(crate) fn check_http(&self) -> Result<(), Error> {
        self.http().map(drop)
    }

    fn http(&self) -> Result<&reqwest::Client, Error> {
        self.inner
            .http
            .as_ref()
            .map_err(|error| Error::CreateRequest(format!("HTTP client: {error}")))
    }

    /// `<base>/provider`, as Go's `http.NewRequest` parses it.
    fn put_url(&self) -> Result<Url, Error> {
        let raw = format!("{}/provider", self.inner.base_url);
        let mut url = Url::parse(&raw)
            .map_err(|error| Error::CreateRequest(format!("parse {raw:?}: {error}")))?;
        url.set_fragment(None);
        Ok(url)
    }

    /// `<base>/provider` with `name` parameters and the `wait` duration added
    /// to any query of the base URL, encoded like Go's `url.Values`.
    fn change_requests_url<I, S>(&self, names: I, wait: Duration) -> Result<Url, Error>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let raw = format!("{}/provider", self.inner.base_url);
        let mut url = Url::parse(&raw)
            .map_err(|error| Error::InvalidBaseUrl(format!("parse {raw:?}: {error}")))?;
        let mut query = gourl::parse_query(url.query().unwrap_or_default());
        for name in names {
            let name = name.as_ref().as_bytes().to_vec();
            query.entry(b"name".to_vec()).or_default().push(name);
        }
        if !wait.is_zero() {
            query.insert(
                b"wait".to_vec(),
                vec![goduration::format(wait).into_bytes()],
            );
        }
        let encoded = gourl::encode_query(&query);
        url.set_query(Some(encoded.as_str()).filter(|query| !query.is_empty()));
        url.set_fragment(None);
        Ok(url)
    }

    async fn send_put(&self, url: Url, body: Vec<u8>) -> Result<(), Error> {
        let response = self
            .http()?
            .put(url)
            .header(CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await
            .map_err(|error| Error::Request(chain(&error)))?;
        match response.status() {
            StatusCode::NO_CONTENT => Ok(()),
            status => Err(Error::Status(status.as_u16())),
        }
    }

    async fn send_get(&self, url: Url) -> Result<BTreeMap<String, Value>, Error> {
        let response = self
            .http()?
            .get(url)
            .send()
            .await
            .map_err(|error| Error::Request(chain(&error)))?;
        if response.status() != StatusCode::OK {
            return Err(Error::Status(response.status().as_u16()));
        }
        let body = response
            .bytes()
            .await
            .map_err(|error| Error::Decode(chain(&error)))?;
        decode_change_requests(&body)
    }
}

impl fmt::Debug for ProviderClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderClient")
            .field("base_url", &self.inner.base_url)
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
            let register = PutRegister::new(value, metadata, ttl)?;
            let body = encode_put(BTreeMap::from([(name, register)]))?;
            self.send_put(self.put_url()?, body).await
        })
    }

    fn poll<'a>(
        &'a self,
        names: &'a [String],
        wait: Duration,
    ) -> BoxFuture<'a, Result<BTreeMap<String, Value>, Error>> {
        Box::pin(async move { self.send_get(self.change_requests_url(names, wait)?).await })
    }
}

/// Builds the HTTP client with the connection settings of Go's
/// `http.DefaultTransport` and no overall request timeout, so long polls are
/// never cut short. Proxy environment variables are ignored.
fn http_client() -> Result<reqwest::Client, String> {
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
    builder.build().map_err(|error| chain(&error))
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

/// Decodes a `GET /provider` body like Go's `json.Decoder` filling a
/// `ProviderGetResponse`: only the first JSON value is read, `null` stands for
/// an empty object, a missing `value` is `null`, and field names also match
/// ASCII case-insensitively.
fn decode_change_requests(body: &[u8]) -> Result<BTreeMap<String, Value>, Error> {
    let document = match serde_json::Deserializer::from_slice(body)
        .into_iter::<Value>()
        .next()
    {
        Some(Ok(document)) => document,
        Some(Err(error)) => return Err(Error::Decode(error.to_string())),
        None => return Err(Error::Decode("EOF".into())),
    };
    let registers = match document {
        Value::Null => return Ok(BTreeMap::new()),
        Value::Object(mut fields) => match take_field(&mut fields, "registers") {
            None | Some(Value::Null) => return Ok(BTreeMap::new()),
            Some(Value::Object(registers)) => registers,
            Some(other) => return Err(mismatch(&other, "the registers object")),
        },
        other => return Err(mismatch(&other, "the response object")),
    };
    registers
        .into_iter()
        .map(|(name, register)| match register {
            Value::Null => Ok((name, Value::Null)),
            Value::Object(mut fields) => {
                let value = take_field(&mut fields, "value").unwrap_or(Value::Null);
                Ok((name, value))
            }
            other => Err(mismatch(&other, &format!("register {name:?}"))),
        })
        .collect()
}

/// Removes field `name`, preferring an exact key over a case-insensitive one.
fn take_field(fields: &mut Metadata, name: &str) -> Option<Value> {
    if let Some(value) = fields.remove(name) {
        return Some(value);
    }
    let key = fields
        .keys()
        .find(|key| key.eq_ignore_ascii_case(name))?
        .clone();
    fields.remove(&key)
}

fn mismatch(value: &Value, target: &str) -> Error {
    let kind = match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    };
    Error::Decode(format!("cannot unmarshal {kind} into {target}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn body(updates: &BTreeMap<String, RegisterUpdate>) -> String {
        let registers = updates
            .iter()
            .map(|(name, update)| {
                let register =
                    PutRegister::new(&update.value, &update.metadata, update.ttl).unwrap();
                (name.as_str(), register)
            })
            .collect();
        String::from_utf8(encode_put(registers).unwrap()).unwrap()
    }

    fn update(value: Value, metadata: Value, ttl: Duration) -> RegisterUpdate {
        let Value::Object(metadata) = metadata else {
            panic!("metadata must be an object")
        };
        RegisterUpdate {
            value,
            metadata,
            ttl,
        }
    }

    /// Port of reg `TestPutRegisters_MarshalExplicitNullValue` (provider case).
    #[test]
    fn null_value_is_explicit() {
        let updates = BTreeMap::from([("temp".to_owned(), RegisterUpdate::default())]);
        assert_eq!(body(&updates), r#"{"registers":{"temp":{"value":null}}}"#);
    }

    /// Metadata and TTL are omitted when empty or zero, like Go's `omitempty`;
    /// diagnostics rely on sending updates without metadata.
    #[test]
    fn metadata_and_ttl_are_omitted_when_empty() {
        let first = BTreeMap::from([(
            "diag.hub.main.schema.version".to_owned(),
            update(
                json!(10),
                json!({"type": "int", "readOnly": true}),
                Duration::from_secs(30),
            ),
        )]);
        assert_eq!(
            body(&first),
            r#"{"registers":{"diag.hub.main.schema.version":{"value":10,"metadata":{"readOnly":true,"type":"int"},"ttl":"30s"}}}"#
        );
        let later = BTreeMap::from([(
            "diag.hub.main.schema.version".to_owned(),
            update(json!(10), json!({}), Duration::from_secs(30)),
        )]);
        assert_eq!(
            body(&later),
            r#"{"registers":{"diag.hub.main.schema.version":{"value":10,"ttl":"30s"}}}"#
        );
        let no_ttl = BTreeMap::from([(
            "a".to_owned(),
            update(json!("x"), json!({}), Duration::ZERO),
        )]);
        assert_eq!(body(&no_ttl), r#"{"registers":{"a":{"value":"x"}}}"#);
    }

    /// Byte-for-byte output of Go's `json.Marshal(ProviderPutRequest)` (reg
    /// v1.0.15) for the same registers: sorted keys, Go float format, HTML
    /// escaping, and Go duration text.
    #[test]
    fn batch_body_matches_go() {
        let updates = BTreeMap::from([
            (
                "b<&>".to_owned(),
                update(
                    json!({"z": 1, "a": [{"y": 2, "b": 3.0}], "s": "x<y"}),
                    json!({"unit": "°C", "tag": 7}),
                    Duration::from_millis(1500),
                ),
            ),
            (
                "a".to_owned(),
                update(json!(3.0), json!({}), Duration::from_secs(90 * 60)),
            ),
            (
                "c".to_owned(),
                update(
                    json!([true, false, null, 1e21, 1e-7, -0.5]),
                    json!({}),
                    Duration::from_micros(1),
                ),
            ),
        ]);
        assert_eq!(
            body(&updates),
            concat!(
                r#"{"registers":{"a":{"value":3,"ttl":"1h30m0s"},"#,
                r#""b\u003c\u0026\u003e":{"value":{"a":[{"b":3,"y":2}],"s":"x\u003cy","z":1},"#,
                r#""metadata":{"tag":7,"unit":"°C"},"ttl":"1.5s"},"#,
                r#""c":{"value":[true,false,null,1e+21,1e-7,-0.5],"ttl":"1µs"}}}"#
            )
        );
    }

    #[test]
    fn ttl_beyond_go_range_is_rejected() {
        let value = Value::Null;
        let metadata = Metadata::new();
        let ttl = Duration::from_secs(300 * 365 * 86_400);
        assert!(matches!(
            PutRegister::new(&value, &metadata, ttl),
            Err(Error::TtlTooLarge(rejected)) if rejected == ttl
        ));
    }

    #[test]
    fn change_requests_decode_like_go() {
        let decoded = decode_change_requests(
            br#"{"registers":{"a":{"value":1},"b":{},"c":null,"d":{"Value":"x"},"e":{"value":null}}} trailing"#,
        )
        .unwrap();
        assert_eq!(
            decoded,
            BTreeMap::from([
                ("a".to_owned(), json!(1)),
                ("b".to_owned(), Value::Null),
                ("c".to_owned(), Value::Null),
                ("d".to_owned(), json!("x")),
                ("e".to_owned(), Value::Null),
            ])
        );
        for empty in [
            &b"null"[..],
            b"{}",
            br#"{"registers":null}"#,
            br#"{"Registers":{}}"#,
        ] {
            assert_eq!(decode_change_requests(empty).unwrap(), BTreeMap::new());
        }
        assert_eq!(
            decode_change_requests(br#"{"REGISTERS":{"a":{"value":2}}}"#).unwrap(),
            BTreeMap::from([("a".to_owned(), json!(2))])
        );
        for invalid in [
            &b""[..],
            b"  ",
            b"[]",
            b"5",
            br#"{"registers":[]}"#,
            br#"{"registers":{"a":5}}"#,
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
    fn change_request_url_matches_go() {
        let client = ProviderClient::new("http://registry:8080/");
        let url =
            |names: &[&str], wait| client.change_requests_url(names, wait).unwrap().to_string();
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
            url(&["temp"], Duration::from_micros(500)),
            "http://registry:8080/provider?name=temp&wait=500%C2%B5s"
        );
        // Go keeps (and re-sorts) parameters already present in the base URL,
        // which here swallowed the "/provider" suffix.
        let client = ProviderClient::new("http://registry/api?wait=5s&z=1");
        assert_eq!(
            client
                .change_requests_url(["t"], Duration::from_secs(1))
                .unwrap()
                .to_string(),
            "http://registry/api?name=t&wait=1s&z=1%2Fprovider"
        );
        // A fragment in the base URL swallows the suffix too; it is never sent.
        let client = ProviderClient::new("http://registry/#frag");
        assert_eq!(
            client
                .change_requests_url(["t"], Duration::ZERO)
                .unwrap()
                .to_string(),
            "http://registry/?name=t"
        );
    }

    /// Port of reg `TestProviderClient_BaseURLTrimming`.
    #[test]
    fn one_trailing_slash_is_trimmed() {
        assert_eq!(
            ProviderClient::new("http://example.com/").inner.base_url,
            "http://example.com"
        );
        assert_eq!(
            ProviderClient::new("http://example.com//").inner.base_url,
            "http://example.com/"
        );
        assert_eq!(
            ProviderClient::new("http://example.com/api/v1")
                .put_url()
                .unwrap()
                .as_str(),
            "http://example.com/api/v1/provider"
        );
    }
}
