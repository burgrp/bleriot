//! `ProviderClient` against a real HTTP server: ports of reg v1.0.15
//! `pkg/wire/rest/provider_test.go` plus exact request checks.

use std::collections::BTreeMap;
use std::time::Duration;

use bleriot_registry::{Error, Metadata, ProviderClient, RegisterUpdate, Value};
use serde_json::json;
use tokio::sync::mpsc;
use tokio::time::{Instant, timeout};
use tokio_util::sync::CancellationToken;

use crate::server::{PATIENCE, Request, Response, Server};

/// A server that records every request and answers with `respond`.
async fn recording_server(
    respond: impl Fn(&Request) -> Response + Send + Sync + 'static,
) -> (Server, mpsc::UnboundedReceiver<Request>) {
    let (requests_tx, requests) = mpsc::unbounded_channel();
    let server = Server::start(move |request, _gone| {
        let response = respond(&request);
        let _ = requests_tx.send(request);
        async move { response }
    })
    .await;
    (server, requests)
}

async fn next(requests: &mut mpsc::UnboundedReceiver<Request>) -> Request {
    timeout(PATIENCE, requests.recv())
        .await
        .expect("no request")
        .unwrap()
}

fn metadata(value: Value) -> Metadata {
    let Value::Object(map) = value else {
        panic!("not an object")
    };
    map
}

/// Port of `TestProviderClient_SetRegisters`, checking the exact Go body:
/// metadata and TTL appear when set and are omitted when empty or zero.
#[tokio::test]
async fn set_registers_sends_the_go_request() {
    let (server, mut requests) = recording_server(|_| Response::status(204)).await;
    let client = ProviderClient::new(&server.url);
    let cancel = CancellationToken::new();
    let updates = BTreeMap::from([
        (
            "temp".to_owned(),
            RegisterUpdate {
                value: json!(25.5),
                metadata: metadata(json!({"unit": "celsius"})),
                ttl: Duration::from_secs(10),
            },
        ),
        (
            "diag.hub.main.process.heartbeat".to_owned(),
            RegisterUpdate {
                value: json!(1765800000),
                metadata: Metadata::new(),
                ttl: Duration::from_secs(30),
            },
        ),
        (
            "bare".to_owned(),
            RegisterUpdate {
                value: Value::Null,
                metadata: Metadata::new(),
                ttl: Duration::ZERO,
            },
        ),
    ]);
    client.set_registers(&cancel, updates).await.unwrap();

    let request = next(&mut requests).await;
    assert_eq!(
        (request.method.as_str(), request.target.as_str()),
        ("PUT", "/provider")
    );
    assert_eq!(request.header("content-type"), Some("application/json"));
    assert_eq!(
        request.body_text(),
        concat!(
            r#"{"registers":{"bare":{"value":null},"#,
            r#""diag.hub.main.process.heartbeat":{"value":1765800000,"ttl":"30s"},"#,
            r#""temp":{"value":25.5,"metadata":{"unit":"celsius"},"ttl":"10s"}}}"#
        )
    );
}

/// Port of `TestProviderClient_SetRegister`.
#[tokio::test]
async fn set_register_sends_one_register() {
    let (server, mut requests) = recording_server(|_| Response::status(204)).await;
    let client = ProviderClient::new(&server.url);
    let cancel = CancellationToken::new();
    let unit = metadata(json!({"unit": "C"}));
    client
        .set_register(&cancel, "temp", json!(25.5), unit, Duration::from_secs(10))
        .await
        .unwrap();
    assert_eq!(
        next(&mut requests).await.body_text(),
        r#"{"registers":{"temp":{"value":25.5,"metadata":{"unit":"C"},"ttl":"10s"}}}"#
    );
}

/// Ports of `TestProviderClient_GetChangeRequests`, `_WithNames` and
/// `_WithWait`.
#[tokio::test]
async fn get_change_requests_query_and_decoding() {
    let (server, mut requests) =
        recording_server(|_| Response::requests(&[("temp", json!(30.0)), ("humidity", json!(70))]))
            .await;
    let client = ProviderClient::new(&server.url);
    let cancel = CancellationToken::new();

    let all = client
        .get_change_requests(&cancel, [] as [&str; 0], Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(
        all,
        BTreeMap::from([
            ("humidity".to_owned(), json!(70)),
            ("temp".to_owned(), json!(30.0))
        ])
    );
    let request = next(&mut requests).await;
    assert_eq!(
        (request.method.as_str(), request.target.as_str()),
        ("GET", "/provider")
    );

    client
        .get_change_requests(&cancel, ["temp", "humidity"], Duration::ZERO)
        .await
        .unwrap();
    let request = next(&mut requests).await;
    assert_eq!(request.query_all("name"), ["temp", "humidity"]);
    assert!(request.query_all("wait").is_empty());

    client
        .get_change_requests(&cancel, ["temp"], Duration::from_secs(30))
        .await
        .unwrap();
    assert_eq!(
        next(&mut requests).await.target,
        "/provider?name=temp&wait=30s"
    );
}

/// Ports of `TestProviderClient_GetChangeRequest` and `_NotExists`; a `null`
/// request stays distinguishable from none.
#[tokio::test]
async fn get_change_request_of_one_register() {
    let (server, _requests) = recording_server(|request| match request.query_all("name")[0] {
        "temp" => Response::requests(&[("temp", json!(30.0))]),
        "off" => Response::requests(&[("off", Value::Null)]),
        _ => Response::requests(&[]),
    })
    .await;
    let client = ProviderClient::new(&server.url);
    let cancel = CancellationToken::new();
    let get = |name| client.get_change_request(&cancel, name, Duration::ZERO);
    assert_eq!(get("temp").await.unwrap(), Some(json!(30.0)));
    assert_eq!(get("off").await.unwrap(), Some(Value::Null));
    assert_eq!(get("missing").await.unwrap(), None);
}

/// Port of `TestProviderClient_ErrorHandling`: only 204 (PUT) and 200 (GET)
/// succeed.
#[tokio::test]
async fn unexpected_statuses_are_errors() {
    let cancel = CancellationToken::new();
    for status in [500, 400, 200] {
        let (server, _requests) = recording_server(move |_| Response::status(status)).await;
        let client = ProviderClient::new(&server.url);
        let result = client
            .set_register(
                &cancel,
                "temp",
                json!(25.5),
                Metadata::new(),
                Duration::from_secs(10),
            )
            .await;
        assert!(
            matches!(result, Err(Error::Status(code)) if code == status),
            "PUT {status}: {result:?}"
        );
    }
    for status in [500, 204] {
        let (server, _requests) = recording_server(move |_| Response::status(status)).await;
        let client = ProviderClient::new(&server.url);
        let result = client
            .get_change_requests(&cancel, ["temp"], Duration::ZERO)
            .await;
        assert!(
            matches!(result, Err(Error::Status(code)) if code == status),
            "GET {status}: {result:?}"
        );
    }
    let (server, _requests) = recording_server(|_| Response {
        status: 200,
        body: b"{\"registers\":".to_vec(),
    })
    .await;
    let client = ProviderClient::new(&server.url);
    let result = client
        .get_change_requests(&cancel, ["temp"], Duration::ZERO)
        .await;
    assert!(matches!(result, Err(Error::Decode(_))), "{result:?}");
}

#[tokio::test]
async fn unreachable_registry_is_a_request_error() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let client = ProviderClient::new(&url);
    let cancel = CancellationToken::new();
    let error = client
        .set_registers(&cancel, BTreeMap::new())
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Request(_)), "{error:?}");
    assert!(error.to_string().starts_with("request failed: "), "{error}");
    let error = client
        .get_change_requests(&cancel, ["a"], Duration::ZERO)
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Request(_)), "{error:?}");

    let malformed = ProviderClient::new("http://exa mple.com");
    let error = malformed
        .set_registers(&cancel, BTreeMap::new())
        .await
        .unwrap_err();
    assert!(matches!(error, Error::CreateRequest(_)), "{error:?}");
    let error = malformed
        .get_change_requests(&cancel, ["a"], Duration::ZERO)
        .await
        .unwrap_err();
    assert!(matches!(error, Error::InvalidBaseUrl(_)), "{error:?}");
}

/// Cancelling aborts the HTTP exchange, which the server sees as a
/// disconnect (Go's request context).
#[tokio::test]
async fn cancellation_aborts_the_request() {
    let (gone_tx, mut gone_rx) = mpsc::unbounded_channel();
    let received = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = std::sync::Arc::clone(&received);
    let server = Server::start(move |_request, gone| {
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let gone_tx = gone_tx.clone();
        async move {
            gone.cancelled().await;
            let _ = gone_tx.send(());
            Response::status(204)
        }
    })
    .await;
    let client = ProviderClient::new(&server.url);
    let cancel = CancellationToken::new();
    let canceller = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        canceller.cancel();
    });
    let started = Instant::now();
    let result = client
        .set_register(
            &cancel,
            "temp",
            json!(1),
            Metadata::new(),
            Duration::from_secs(10),
        )
        .await;
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert!(started.elapsed() < Duration::from_secs(2));
    timeout(PATIENCE, gone_rx.recv())
        .await
        .expect("server did not see the abort");

    // An already cancelled token sends nothing.
    let result = client
        .get_change_requests(&cancel, ["temp"], Duration::from_secs(30))
        .await;
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(received.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// There is no client-side request timeout: a long poll lasts as long as the
/// Registry holds it.
#[tokio::test]
async fn long_poll_is_not_cut_short() {
    let server = Server::start(|_request, _gone| async {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        Response::requests(&[("temp", json!(1))])
    })
    .await;
    let client = ProviderClient::new(&server.url);
    let cancel = CancellationToken::new();
    let requests = client
        .get_change_requests(&cancel, ["temp"], Duration::from_secs(30))
        .await
        .unwrap();
    assert_eq!(requests.get("temp"), Some(&json!(1)));
}

/// Go trims one trailing slash and appends `/provider` to any path prefix.
#[tokio::test]
async fn base_url_path_prefix_is_kept() {
    let (server, mut requests) = recording_server(|request| match request.method.as_str() {
        "PUT" => Response::status(204),
        _ => Response::requests(&[]),
    })
    .await;
    let client = ProviderClient::new(&format!("{}/api/v1/", server.url));
    let cancel = CancellationToken::new();
    client
        .set_registers(&cancel, BTreeMap::new())
        .await
        .unwrap();
    let request = next(&mut requests).await;
    assert_eq!(
        (request.target.as_str(), request.body_text()),
        ("/api/v1/provider", r#"{"registers":{}}"#)
    );
    client
        .get_change_requests(&cancel, ["a b"], Duration::from_millis(1500))
        .await
        .unwrap();
    assert_eq!(
        next(&mut requests).await.target,
        "/api/v1/provider?name=a+b&wait=1.5s"
    );
}
