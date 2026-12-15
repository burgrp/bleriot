//! `Client` end to end over HTTP: ports of reg v1.0.15
//! `pkg/client/rest/provider_test.go` and `provider_batch_test.go`, plus
//! long-poll delivery, a slow Registry, retries and cancellation.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bleriot_registry::{Client, Error, Metadata, Value};
use serde_json::json;
use tokio::sync::{Notify, mpsc};
use tokio::time::{Instant, sleep, timeout};
use tokio_util::sync::CancellationToken;

use crate::server::{FakeRegistry, PATIENCE, Response, Server};

fn metadata(value: Value) -> Metadata {
    let Value::Object(map) = value else {
        panic!("not an object")
    };
    map
}

async fn recv(requests: &mut mpsc::Receiver<Value>) -> Option<Value> {
    timeout(PATIENCE, requests.recv())
        .await
        .expect("receiver neither yielded nor closed")
}

/// Port of `TestClient_Provide_InitialValue`: the initial PUT is complete
/// when `provide` returns, then the long poll starts.
#[tokio::test]
async fn initial_publication_and_first_long_poll() {
    let mut registry = FakeRegistry::start().await;
    let client = Client::new(&registry.url).unwrap();
    let cancel = CancellationToken::new();
    let unit = metadata(json!({"unit": "C"}));
    let (_updates, _requests) = client
        .provide(
            cancel.clone(),
            "temp",
            json!(25.5),
            unit,
            Duration::from_secs(10),
        )
        .await
        .unwrap();
    let put = registry.next_put().await;
    assert_eq!(
        (put.method.as_str(), put.target.as_str()),
        ("PUT", "/provider")
    );
    assert_eq!(put.header("content-type"), Some("application/json"));
    assert_eq!(
        put.body_text(),
        r#"{"registers":{"temp":{"value":25.5,"metadata":{"unit":"C"},"ttl":"10s"}}}"#
    );
    let get = registry.next_get().await;
    assert_eq!(
        (get.method.as_str(), get.target.as_str()),
        ("GET", "/provider?name=temp&wait=30s")
    );
    cancel.cancel();
}

/// Port of `TestClient_Provide_Updates`.
#[tokio::test]
async fn updates_are_published() {
    let mut registry = FakeRegistry::start().await;
    let client = Client::new(&registry.url).unwrap();
    let cancel = CancellationToken::new();
    let (updates, _requests) = client
        .provide(
            cancel.clone(),
            "temp",
            json!(25.5),
            Metadata::new(),
            Duration::from_secs(10),
        )
        .await
        .unwrap();
    registry.next_put().await;
    updates.send(json!(26.0)).await.unwrap();
    assert_eq!(
        registry.next_put().await.body_text(),
        r#"{"registers":{"temp":{"value":26,"ttl":"10s"}}}"#
    );
    updates.send(Value::Null).await.unwrap();
    assert_eq!(
        registry.next_put().await.body_text(),
        r#"{"registers":{"temp":{"value":null,"ttl":"10s"}}}"#
    );
    cancel.cancel();
}

/// A consumer change request ends the pending long poll at once and reaches
/// the provider's receiver.
#[tokio::test]
async fn change_requests_arrive_through_the_long_poll() {
    let mut registry = FakeRegistry::start().await;
    let client = Client::new(&registry.url).unwrap();
    let cancel = CancellationToken::new();
    let (_updates, mut requests) = client
        .provide(
            cancel.clone(),
            "temp",
            json!(25.5),
            Metadata::new(),
            Duration::from_secs(10),
        )
        .await
        .unwrap();
    registry.next_get().await;
    let started = Instant::now();
    registry.request_change("temp", json!(30.0));
    assert_eq!(recv(&mut requests).await, Some(json!(30.0)));
    registry.request_change("temp", Value::Null);
    assert_eq!(recv(&mut requests).await, Some(Value::Null));
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "requests waited for the poll timeout"
    );
    cancel.cancel();
}

/// Port of `TestClient_Provide_ChangeRequests` (a server answering every
/// poll at once with a request).
#[tokio::test]
async fn change_request_from_immediate_answer() {
    let server = Server::start(|request, _gone| async move {
        match request.method.as_str() {
            "PUT" => Response::status(204),
            _ => Response::requests(&[("temp", json!(30.0))]),
        }
    })
    .await;
    let client = Client::new(&server.url).unwrap();
    let cancel = CancellationToken::new();
    let (_updates, mut requests) = client
        .provide(
            cancel.clone(),
            "temp",
            json!(25.5),
            Metadata::new(),
            Duration::from_secs(10),
        )
        .await
        .unwrap();
    assert_eq!(recv(&mut requests).await, Some(json!(30.0)));
    cancel.cancel();
}

/// Port of `TestClient_Provide_TTLRefreshUsesCurrentValue`, scaled down:
/// refreshes every TTL/2 carry the latest value.
#[tokio::test]
async fn refresh_republishes_latest_value() {
    let mut registry = FakeRegistry::start().await;
    let client = Client::new(&registry.url).unwrap();
    let cancel = CancellationToken::new();
    let ttl = Duration::from_millis(400);
    let (updates, _requests) = client
        .provide(cancel.clone(), "temp", json!(25.5), Metadata::new(), ttl)
        .await
        .unwrap();
    let initial = registry.next_put().await;
    assert_eq!(initial.json()["registers"]["temp"]["ttl"], json!("400ms"));
    updates.send(json!(30.0)).await.unwrap();
    assert_eq!(
        registry.next_put().await.json()["registers"]["temp"]["value"],
        json!(30)
    );
    let first = registry.next_put().await;
    let second = registry.next_put().await;
    for refresh in [&first, &second] {
        assert_eq!(
            refresh.json()["registers"]["temp"]["value"],
            json!(30),
            "refresh must use the current value"
        );
    }
    let since_initial = first.at - initial.at;
    let period = second.at - first.at;
    assert!(
        since_initial >= Duration::from_millis(150) && since_initial < Duration::from_millis(400),
        "{since_initial:?}"
    );
    assert!(
        period >= Duration::from_millis(100) && period < Duration::from_millis(350),
        "{period:?}"
    );
    cancel.cancel();
}

/// Port of `TestClient_Provide_ContextCancel`: the receiver closes, the long
/// poll is aborted and nothing more is published.
#[tokio::test]
async fn cancellation_closes_receiver_and_aborts_long_poll() {
    let mut registry = FakeRegistry::start().await;
    let client = Client::new(&registry.url).unwrap();
    let cancel = CancellationToken::new();
    let (updates, mut requests) = client
        .provide(
            cancel.clone(),
            "temp",
            json!(25.5),
            Metadata::new(),
            Duration::from_millis(200),
        )
        .await
        .unwrap();
    registry.next_put().await;
    registry.next_get().await;
    cancel.cancel();
    assert_eq!(recv(&mut requests).await, None);
    let aborted = registry.next_abort().await;
    assert_eq!(
        (aborted.method.as_str(), aborted.path.as_str()),
        ("GET", "/provider")
    );
    assert!(updates.send(json!(1)).await.is_err());
    registry.no_put_for(Duration::from_millis(400)).await;
}

/// Port of `TestClient_Provide_RejectsDuplicateNameAndInvalidTTL`.
#[tokio::test]
async fn rejects_duplicate_name_and_invalid_ttl() {
    let registry = FakeRegistry::start().await;
    let client = Client::new(&registry.url).unwrap();
    let cancel = CancellationToken::new();
    let provide = |name, ttl| client.provide(cancel.clone(), name, json!(1), Metadata::new(), ttl);
    let (_updates, _requests) = provide("temp", Duration::from_secs(1)).await.unwrap();
    assert!(matches!(
        provide("temp", Duration::from_secs(1)).await,
        Err(Error::DuplicateProvider(_))
    ));
    assert!(matches!(
        provide("other", Duration::ZERO).await,
        Err(Error::InvalidTtl)
    ));
    assert!(matches!(
        provide("tiny", Duration::from_nanos(1)).await,
        Err(Error::InvalidTtl)
    ));
    cancel.cancel();
}

/// Port of `TestClient_Provide_SerializesUpdatesAndRefreshes`: with a TTL of
/// 20 ms and a stalled PUT, no second PUT of the register runs concurrently;
/// cancelling aborts the stalled one.
#[tokio::test]
async fn writes_never_overlap() {
    let puts = Arc::new(AtomicUsize::new(0));
    let active = Arc::new(AtomicUsize::new(0));
    let maximum = Arc::new(AtomicUsize::new(0));
    let aborted = Arc::new(Notify::new());
    let server = Server::start({
        let (puts, active, maximum, aborted) = (
            puts.clone(),
            active.clone(),
            maximum.clone(),
            aborted.clone(),
        );
        move |request, gone| {
            let (puts, active, maximum, aborted) = (
                puts.clone(),
                active.clone(),
                maximum.clone(),
                aborted.clone(),
            );
            async move {
                if request.method != "PUT" {
                    return Response::requests(&[]);
                }
                let count = puts.fetch_add(1, Ordering::SeqCst) + 1;
                let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                maximum.fetch_max(current, Ordering::SeqCst);
                if count > 1 {
                    gone.cancelled().await;
                    aborted.notify_one();
                }
                active.fetch_sub(1, Ordering::SeqCst);
                Response::status(204)
            }
        }
    })
    .await;
    let client = Client::new(&server.url).unwrap();
    let cancel = CancellationToken::new();
    let (updates, _requests) = client
        .provide(
            cancel.clone(),
            "temp",
            json!(1),
            Metadata::new(),
            Duration::from_millis(20),
        )
        .await
        .unwrap();
    updates.send(json!(2)).await.unwrap();
    let deadline = Instant::now() + PATIENCE;
    while puts.load(Ordering::SeqCst) < 2 {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the update PUT"
        );
        sleep(Duration::from_millis(1)).await;
    }
    sleep(Duration::from_millis(40)).await;
    assert_eq!(
        maximum.load(Ordering::SeqCst),
        1,
        "PUTs of one register overlapped"
    );
    assert_eq!(puts.load(Ordering::SeqCst), 2);
    cancel.cancel();
    timeout(PATIENCE, aborted.notified())
        .await
        .expect("stalled PUT not aborted");
}

/// With a slow Registry each value is published in order; one more waits in
/// the channel and a further send blocks until the writer takes it.
#[tokio::test]
async fn slow_registry_backpressure_without_coalescing() {
    let mut registry = FakeRegistry::start().await;
    let client = Client::new(&registry.url).unwrap();
    let cancel = CancellationToken::new();
    let (updates, _requests) = client
        .provide(
            cancel.clone(),
            "temp",
            json!(0),
            Metadata::new(),
            Duration::from_secs(3600),
        )
        .await
        .unwrap();
    registry.next_put().await;
    let gate = registry.hold_puts();
    updates.send(json!(1)).await.unwrap();
    let value = |put: crate::server::Request| put.json()["registers"]["temp"]["value"].clone();
    assert_eq!(value(registry.next_put().await), json!(1));
    updates.try_send(json!(2)).expect("one value may wait");
    assert!(
        updates.try_send(json!(3)).is_err(),
        "a second waiting value must block"
    );
    let blocked = tokio::spawn({
        let updates = updates.clone();
        async move { updates.send(json!(3)).await }
    });
    sleep(Duration::from_millis(100)).await;
    assert!(!blocked.is_finished());
    gate.add_permits(1);
    assert_eq!(value(registry.next_put().await), json!(2));
    timeout(PATIENCE, blocked).await.unwrap().unwrap().unwrap();
    gate.add_permits(2);
    assert_eq!(value(registry.next_put().await), json!(3));
    cancel.cancel();
}

/// Port of `TestProviderBatchPolling`: one poll carries every provided name.
#[tokio::test]
async fn one_poll_carries_all_names() {
    let mut registry = FakeRegistry::start().await;
    let client = Client::new(&registry.url).unwrap();
    client.set_provider_poll_interval(Duration::from_millis(300));
    let cancel = CancellationToken::new();
    let ttl = Duration::from_secs(60);
    let (_t, mut temp) = client
        .provide(cancel.clone(), "temp", json!(25.5), Metadata::new(), ttl)
        .await
        .unwrap();
    let (_h, mut humidity) = client
        .provide(
            cancel.clone(),
            "humidity",
            json!(60.0),
            Metadata::new(),
            ttl,
        )
        .await
        .unwrap();
    let (_p, _pressure) = client
        .provide(
            cancel.clone(),
            "pressure",
            json!(1013.0),
            Metadata::new(),
            ttl,
        )
        .await
        .unwrap();
    loop {
        let get = registry.next_get().await;
        assert_eq!(get.query_all("wait"), ["300ms"]);
        if get.query_all("name").len() == 3 {
            assert_eq!(
                get.target,
                "/provider?name=humidity&name=pressure&name=temp&wait=300ms"
            );
            break;
        }
    }
    registry.request_change("temp", json!(30.0));
    registry.request_change("humidity", json!(70.0));
    assert_eq!(recv(&mut temp).await, Some(json!(30.0)));
    assert_eq!(recv(&mut humidity).await, Some(json!(70.0)));
    cancel.cancel();
}

/// Port of `TestProviderBatchPolling_DynamicProviders`.
#[tokio::test]
async fn cancelled_provider_leaves_the_poll() {
    let mut registry = FakeRegistry::start().await;
    let client = Client::new(&registry.url).unwrap();
    client.set_provider_poll_interval(Duration::from_millis(200));
    let (first, second) = (CancellationToken::new(), CancellationToken::new());
    let ttl = Duration::from_secs(60);
    let (_t, mut temp) = client
        .provide(first.clone(), "temp", json!(25.5), Metadata::new(), ttl)
        .await
        .unwrap();
    let (_h, mut humidity) = client
        .provide(
            second.clone(),
            "humidity",
            json!(60.0),
            Metadata::new(),
            ttl,
        )
        .await
        .unwrap();
    while registry.next_get().await.query_all("name").len() < 2 {}

    first.cancel();
    assert_eq!(recv(&mut temp).await, None);
    while registry.next_get().await.query_all("name") != ["humidity"] {}
    registry.request_change("humidity", json!(70.0));
    assert_eq!(recv(&mut humidity).await, Some(json!(70.0)));
    second.cancel();
    assert_eq!(recv(&mut humidity).await, None);
}

/// After an HTTP error the poller retries one second later.
#[tokio::test]
async fn failed_poll_is_retried_after_one_second() {
    let mut registry = FakeRegistry::start().await;
    registry.fail_gets(1);
    let client = Client::new(&registry.url).unwrap();
    let cancel = CancellationToken::new();
    let (_updates, mut requests) = client
        .provide(
            cancel.clone(),
            "temp",
            json!(1),
            Metadata::new(),
            Duration::from_secs(60),
        )
        .await
        .unwrap();
    let failed = registry.next_get().await;
    let retry = registry.next_get().await;
    let pause = retry.at - failed.at;
    assert!(
        pause >= Duration::from_millis(900) && pause < Duration::from_millis(2500),
        "{pause:?}"
    );
    assert_eq!(retry.target, "/provider?name=temp&wait=30s");
    registry.request_change("temp", json!(5));
    assert_eq!(recv(&mut requests).await, Some(json!(5)));
    cancel.cancel();
}

/// Go ignores a failed initial publication: `provide` still succeeds and the
/// provider stays alive until cancelled.
#[tokio::test]
async fn unreachable_registry_does_not_fail_provide() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    drop(listener);
    let client = Client::new(&url).unwrap();
    let cancel = CancellationToken::new();
    let (updates, mut requests) = client
        .provide(
            cancel.clone(),
            "temp",
            json!(1),
            Metadata::new(),
            Duration::from_millis(100),
        )
        .await
        .unwrap();
    updates.send(json!(2)).await.unwrap();
    sleep(Duration::from_millis(150)).await;
    assert!(requests.try_recv().is_err());
    cancel.cancel();
    assert_eq!(recv(&mut requests).await, None);
}

/// The hub spawns tasks around these types and futures.
#[test]
fn public_types_and_futures_are_thread_safe() {
    fn assert_send<T: Send>(_: &T) {}
    fn assert_shareable<T: Clone + Send + Sync + 'static>() {}
    assert_shareable::<Client>();
    assert_shareable::<bleriot_registry::ProviderClient>();
    fn assert_error<T: std::error::Error + Send + Sync + 'static>() {}
    assert_error::<Error>();

    let client = Client::new("http://localhost:1").unwrap();
    let wire = bleriot_registry::ProviderClient::new("http://localhost:1");
    let cancel = CancellationToken::new();
    let ttl = Duration::from_secs(1);
    assert_send(&client.provide(cancel.clone(), "a", Value::Null, Metadata::new(), ttl));
    assert_send(&wire.set_registers(&cancel, std::collections::BTreeMap::new()));
    assert_send(&wire.get_change_requests(&cancel, ["a"], Duration::ZERO));
}
