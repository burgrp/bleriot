//! `ProviderClient` against a real HTTP server, with exact request checks.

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

/// One PUT carries all registers; metadata and TTL appear only when set.
#[tokio::test]
async fn set_registers_sends_one_put() {
    let (server, mut requests) = recording_server(|_| Response::status(204)).await;
    let client = ProviderClient::new(&server.url).unwrap();
    let cancel = CancellationToken::new();
    let updates = BTreeMap::from([
        (
            "temp".to_owned(),
            RegisterUpdate {
                value: json!(25.5),
                metadata: metadata(json!({"unit": "celsius"})),
                ttl: Some(Duration::from_secs(10)),
            },
        ),
        (
            "diag.hub.main.process.heartbeat".to_owned(),
            RegisterUpdate {
                value: json!(1765800000),
                metadata: Metadata::new(),
                ttl: Some(Duration::from_millis(1500)),
            },
        ),
        ("bare".to_owned(), RegisterUpdate::default()),
    ]);
    client.set_registers(&cancel, updates).await.unwrap();

    let request = next(&mut requests).await;
    assert_eq!(
        (request.method.as_str(), request.target.as_str()),
        ("PUT", "/provider")
    );
    assert_eq!(request.header("content-type"), Some("application/json"));
    assert_eq!(
        request.json(),
        json!({"registers": {
            "bare": {"value": null},
            "diag.hub.main.process.heartbeat": {"value": 1765800000, "ttl": "1500ms"},
            "temp": {"value": 25.5, "metadata": {"unit": "celsius"}, "ttl": "10s"},
        }})
    );
}

#[tokio::test]
async fn set_register_sends_one_register() {
    let (server, mut requests) = recording_server(|_| Response::status(204)).await;
    let client = ProviderClient::new(&server.url).unwrap();
    let cancel = CancellationToken::new();
    let unit = metadata(json!({"unit": "C"}));
    let ttl = Some(Duration::from_secs(10));
    client
        .set_register(&cancel, "temp", json!(25.5), unit, ttl)
        .await
        .unwrap();
    assert_eq!(
        next(&mut requests).await.json(),
        json!({"registers": {"temp": {"value": 25.5, "metadata": {"unit": "C"}, "ttl": "10s"}}})
    );
}

/// Takes the requests of all or of the named registers, with or without a
/// long-poll wait.
#[tokio::test]
async fn take_change_requests_query_and_decoding() {
    let (server, mut requests) =
        recording_server(|_| Response::requests(&[("temp", json!(30.0)), ("humidity", json!(70))]))
            .await;
    let client = ProviderClient::new(&server.url).unwrap();
    let cancel = CancellationToken::new();

    let all = client
        .take_change_requests(&cancel, [] as [&str; 0], Duration::ZERO)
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
        .take_change_requests(&cancel, ["temp", "humidity"], Duration::ZERO)
        .await
        .unwrap();
    let request = next(&mut requests).await;
    assert_eq!(request.query_all("name"), ["temp", "humidity"]);
    assert!(request.query_all("wait").is_empty());

    client
        .take_change_requests(&cancel, ["temp"], Duration::from_secs(30))
        .await
        .unwrap();
    assert_eq!(
        next(&mut requests).await.target,
        "/provider?name=temp&wait=30s"
    );
    client
        .take_change_requests(&cancel, ["temp"], Duration::from_micros(250))
        .await
        .unwrap();
    assert_eq!(
        next(&mut requests).await.target,
        "/provider?name=temp&wait=250000ns"
    );
}

/// A `null` request stays distinguishable from none.
#[tokio::test]
async fn take_change_request_of_one_register() {
    let (server, _requests) = recording_server(|request| match request.query_all("name")[0] {
        "temp" => Response::requests(&[("temp", json!(30.0))]),
        "off" => Response::requests(&[("off", Value::Null)]),
        _ => Response::requests(&[]),
    })
    .await;
    let client = ProviderClient::new(&server.url).unwrap();
    let cancel = CancellationToken::new();
    let take = |name| client.take_change_request(&cancel, name, Duration::ZERO);
    assert_eq!(take("temp").await.unwrap(), Some(json!(30.0)));
    assert_eq!(take("off").await.unwrap(), Some(Value::Null));
    assert_eq!(take("missing").await.unwrap(), None);
}

/// Only 204 (PUT) and 200 (GET) succeed.
#[tokio::test]
async fn unexpected_statuses_are_errors() {
    let cancel = CancellationToken::new();
    for status in [500, 400, 200] {
        let (server, _requests) = recording_server(move |_| Response::status(status)).await;
        let client = ProviderClient::new(&server.url).unwrap();
        let result = client
            .set_register(&cancel, "temp", json!(25.5), Metadata::new(), None)
            .await;
        assert!(
            matches!(result, Err(Error::Status(code)) if code == status),
            "PUT {status}: {result:?}"
        );
    }
    for status in [500, 204] {
        let (server, _requests) = recording_server(move |_| Response::status(status)).await;
        let client = ProviderClient::new(&server.url).unwrap();
        let result = client
            .take_change_requests(&cancel, ["temp"], Duration::ZERO)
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
    let client = ProviderClient::new(&server.url).unwrap();
    let result = client
        .take_change_requests(&cancel, ["temp"], Duration::ZERO)
        .await;
    assert!(matches!(result, Err(Error::Decode(_))), "{result:?}");
}

/// A transport failure keeps the HTTP error, down to the refused
/// connection, as its source.
#[tokio::test]
async fn unreachable_registry_is_a_request_error() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let client = ProviderClient::new(&url).unwrap();
    let cancel = CancellationToken::new();
    let error = client
        .set_registers(&cancel, BTreeMap::new())
        .await
        .unwrap_err();
    assert!(
        matches!(&error, Error::Request(source) if source.is_connect()),
        "{error:?}"
    );
    assert_eq!(error.to_string(), "request failed");
    let refused = std::iter::successors(std::error::Error::source(&error), |cause| cause.source())
        .filter_map(|cause| cause.downcast_ref::<std::io::Error>())
        .any(|cause| cause.kind() == std::io::ErrorKind::ConnectionRefused);
    assert!(refused, "{error:?}");
    let error = client
        .take_change_requests(&cancel, ["a"], Duration::ZERO)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, Error::Request(source) if source.is_connect()),
        "{error:?}"
    );
}

#[test]
fn malformed_url_is_rejected() {
    let result = ProviderClient::new("http://exa mple.com");
    assert!(matches!(result, Err(Error::InvalidUrl(_))), "{result:?}");
}

/// Cancelling aborts the HTTP exchange, which the server sees as a
/// disconnect.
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
    let client = ProviderClient::new(&server.url).unwrap();
    let cancel = CancellationToken::new();
    let canceller = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        canceller.cancel();
    });
    let started = Instant::now();
    let result = client
        .set_register(&cancel, "temp", json!(1), Metadata::new(), None)
        .await;
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert!(started.elapsed() < Duration::from_secs(2));
    timeout(PATIENCE, gone_rx.recv())
        .await
        .expect("server did not see the abort");

    // An already cancelled token sends nothing.
    let result = client
        .take_change_requests(&cancel, ["temp"], Duration::from_secs(30))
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
    let client = ProviderClient::new(&server.url).unwrap();
    let cancel = CancellationToken::new();
    let requests = client
        .take_change_requests(&cancel, ["temp"], Duration::from_secs(30))
        .await
        .unwrap();
    assert_eq!(requests.get("temp"), Some(&json!(1)));
}

/// Requests go to the `provider` path below the path of the Registry URL.
#[tokio::test]
async fn base_url_path_prefix_is_kept() {
    let (server, mut requests) = recording_server(|request| match request.method.as_str() {
        "PUT" => Response::status(204),
        _ => Response::requests(&[]),
    })
    .await;
    let client = ProviderClient::new(&format!("{}/api/v1/", server.url)).unwrap();
    let cancel = CancellationToken::new();
    client
        .set_registers(&cancel, BTreeMap::new())
        .await
        .unwrap();
    let request = next(&mut requests).await;
    assert_eq!(
        (request.target.as_str(), request.json()),
        ("/api/v1/provider", json!({"registers": {}}))
    );
    client
        .take_change_requests(&cancel, ["a b"], Duration::from_millis(1500))
        .await
        .unwrap();
    assert_eq!(
        next(&mut requests).await.target,
        "/api/v1/provider?name=a+b&wait=1500ms"
    );
}
