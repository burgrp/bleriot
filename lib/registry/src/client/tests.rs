//! Provider behaviour against an in-memory transport on a paused clock, so
//! every timing assertion is exact.

use super::*;
use reqwest::StatusCode;
use serde_json::json;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// The error of a fake transport whose test no longer answers.
fn test_gone() -> Error {
    Error::Status(StatusCode::SERVICE_UNAVAILABLE)
}

/// A publication seen by the fake transport; the test answers it.
struct PublishCall {
    name: String,
    value: Value,
    metadata: Metadata,
    ttl: Duration,
    at: Instant,
    reply: oneshot::Sender<Result<(), Error>>,
}

impl PublishCall {
    fn succeed(self) {
        let _ = self.reply.send(Ok(()));
    }
}

/// A change-request poll seen by the fake transport; the test answers it.
struct PollCall {
    names: Vec<String>,
    wait: Duration,
    at: Instant,
    reply: oneshot::Sender<Result<BTreeMap<String, Value>, Error>>,
}

impl PollCall {
    fn answer(self, requests: &[(&str, Value)]) {
        let requests = requests
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.clone()));
        let _ = self.reply.send(Ok(requests.collect()));
    }
}

/// Forwards each call when its future is first polled, as an HTTP request is
/// sent; dropping the future drops the reply channel. An unanswered call fails
/// as cancelled.
struct FakeTransport {
    publishes: mpsc::UnboundedSender<PublishCall>,
    polls: mpsc::UnboundedSender<PollCall>,
}

impl Transport for FakeTransport {
    fn publish<'a>(
        &'a self,
        name: &'a str,
        value: &'a Value,
        metadata: &'a Metadata,
        ttl: Duration,
    ) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async move {
            let (reply, response) = oneshot::channel();
            let call = PublishCall {
                name: name.to_owned(),
                value: value.clone(),
                metadata: metadata.clone(),
                ttl,
                at: Instant::now(),
                reply,
            };
            self.publishes.send(call).map_err(|_| test_gone())?;
            response.await.unwrap_or(Err(test_gone()))
        })
    }

    fn poll<'a>(
        &'a self,
        names: &'a [String],
        wait: Duration,
    ) -> BoxFuture<'a, Result<BTreeMap<String, Value>, Error>> {
        Box::pin(async move {
            let (reply, response) = oneshot::channel();
            let call = PollCall {
                names: names.to_vec(),
                wait,
                at: Instant::now(),
                reply,
            };
            self.polls.send(call).map_err(|_| test_gone())?;
            response.await.unwrap_or(Err(test_gone()))
        })
    }
}

struct Harness {
    client: Client,
    publishes: mpsc::UnboundedReceiver<PublishCall>,
    polls: mpsc::UnboundedReceiver<PollCall>,
}

/// Generous bound for waiting on the (virtual) clock.
const PATIENCE: Duration = Duration::from_secs(24 * 3600);

fn harness() -> Harness {
    let (publish_tx, publishes) = mpsc::unbounded_channel();
    let (poll_tx, polls) = mpsc::unbounded_channel();
    let client = Client::with_transport(FakeTransport {
        publishes: publish_tx,
        polls: poll_tx,
    });
    Harness {
        client,
        publishes,
        polls,
    }
}

type Channels = (mpsc::Sender<Value>, mpsc::Receiver<Value>);

impl Harness {
    async fn next_publish(&mut self) -> PublishCall {
        time::timeout(PATIENCE, self.publishes.recv())
            .await
            .expect("no publication")
            .expect("transport gone")
    }

    async fn next_poll(&mut self) -> PollCall {
        time::timeout(PATIENCE, self.polls.recv())
            .await
            .expect("no poll")
            .expect("transport gone")
    }

    /// Asserts that no publication starts within `period`.
    async fn no_publish_for(&mut self, period: Duration) {
        if let Ok(call) = time::timeout(period, self.publishes.recv()).await {
            let call = call.expect("transport gone");
            panic!("unexpected publication of {} = {}", call.name, call.value);
        }
    }

    fn spawn_provide(
        &self,
        cancel: &CancellationToken,
        name: &str,
        value: Value,
        metadata: Metadata,
        ttl: Duration,
    ) -> JoinHandle<Result<Channels, Error>> {
        let (client, cancel, name) = (self.client.clone(), cancel.clone(), name.to_owned());
        tokio::spawn(async move { client.provide(cancel, &name, value, metadata, ttl).await })
    }

    /// Provides `name`, answering its initial publication with success.
    async fn provide(
        &mut self,
        cancel: &CancellationToken,
        name: &str,
        value: Value,
        ttl: Duration,
    ) -> Channels {
        let task = self.spawn_provide(cancel, name, value.clone(), Metadata::new(), ttl);
        let initial = self.next_publish().await;
        assert_eq!((initial.name.as_str(), &initial.value), (name, &value));
        initial.succeed();
        task.await.unwrap().expect("provide failed")
    }
}

async fn closed(requests: &mut mpsc::Receiver<Value>) {
    let received = time::timeout(PATIENCE, requests.recv())
        .await
        .expect("receiver still open");
    assert_eq!(received, None, "unexpected change request");
}

fn metadata(value: Value) -> Metadata {
    let Value::Object(map) = value else {
        panic!("not an object")
    };
    map
}

/// The initial publication completes before `provide` returns, and its
/// failure does not fail `provide`.
#[tokio::test(start_paused = true)]
async fn initial_publication_completes_before_provide_returns() {
    let mut h = harness();
    let cancel = CancellationToken::new();
    let unit = metadata(json!({"unit": "C"}));
    let task = h.spawn_provide(
        &cancel,
        "temp",
        json!(25.5),
        unit.clone(),
        Duration::from_secs(10),
    );
    let initial = h.next_publish().await;
    assert_eq!(initial.name, "temp");
    assert_eq!(initial.value, json!(25.5));
    assert_eq!(initial.metadata, unit);
    assert_eq!(initial.ttl, Duration::from_secs(10));

    time::sleep(Duration::from_secs(1)).await;
    assert!(
        !task.is_finished(),
        "provide returned before its initial publication"
    );
    assert!(
        h.polls.try_recv().is_err(),
        "poller started before the initial publication"
    );

    let _ = initial
        .reply
        .send(Err(Error::Status(StatusCode::INTERNAL_SERVER_ERROR)));
    let (_updates, _requests) = task
        .await
        .unwrap()
        .expect("initial failure must be ignored");
    assert_eq!(h.next_poll().await.names, ["temp"]);
}

/// Rejects a TTL whose refresh interval is zero, a TTL longer than the
/// Registry accepts, and a name that is provided already.
#[tokio::test(start_paused = true)]
async fn rejects_invalid_ttl_and_duplicate_names() {
    let mut h = harness();
    let cancel = CancellationToken::new();
    let (_updates, mut requests) = h
        .provide(&cancel, "temp", json!(1), Duration::from_secs(1))
        .await;
    let client = h.client.clone();
    let provide = |name: &'static str, ttl| {
        client.provide(cancel.clone(), name, json!(2), Metadata::new(), ttl)
    };

    let duplicate = provide("temp", Duration::from_secs(1)).await;
    assert!(matches!(duplicate, Err(Error::DuplicateProvider(name)) if name == "temp"));
    assert!(matches!(
        provide("other", Duration::ZERO).await,
        Err(Error::InvalidTtl)
    ));
    assert!(matches!(
        provide("tiny", Duration::from_nanos(1)).await,
        Err(Error::InvalidTtl)
    ));
    for ttl in [MAX_DURATION + Duration::from_nanos(1), Duration::MAX] {
        assert!(matches!(
            provide("huge", ttl).await,
            Err(Error::TtlTooLarge(rejected)) if rejected == ttl
        ));
    }
    assert!(
        h.publishes.try_recv().is_err(),
        "a rejected provider published"
    );

    // The name is free again once the cancelled provider has closed.
    cancel.cancel();
    closed(&mut requests).await;
    let again = CancellationToken::new();
    let (_updates, _requests) = h
        .provide(&again, "temp", json!(3), Duration::from_nanos(2))
        .await;
    again.cancel();
}

/// The longest TTL the Registry accepts is accepted; its first refresh lies
/// 146 years out.
#[tokio::test(start_paused = true)]
async fn longest_ttl_is_accepted() {
    let mut h = harness();
    let cancel = CancellationToken::new();
    let ttl = MAX_DURATION;
    let (_updates, _requests) = h.provide(&cancel, "max", json!(1), ttl).await;
    h.no_publish_for(Duration::from_secs(365 * 86_400)).await;
    cancel.cancel();
}

/// Updates are published with the initial metadata and TTL.
#[tokio::test(start_paused = true)]
async fn updates_publish_with_initial_metadata_and_ttl() {
    let mut h = harness();
    let cancel = CancellationToken::new();
    let unit = metadata(json!({"unit": "C"}));
    let task = h.spawn_provide(
        &cancel,
        "temp",
        json!(25.5),
        unit.clone(),
        Duration::from_secs(10),
    );
    h.next_publish().await.succeed();
    let (updates, _requests) = task.await.unwrap().unwrap();

    updates.send(json!(26.0)).await.unwrap();
    let update = h.next_publish().await;
    assert_eq!(
        (update.name.as_str(), &update.value),
        ("temp", &json!(26.0))
    );
    assert_eq!(
        (&update.metadata, update.ttl),
        (&unit, Duration::from_secs(10))
    );
    update.succeed();
    updates.send(Value::Null).await.unwrap();
    assert_eq!(h.next_publish().await.value, Value::Null);
}

/// A slow publication delays refreshes instead of overlapping with them.
#[tokio::test(start_paused = true)]
async fn publications_never_overlap() {
    let mut h = harness();
    let cancel = CancellationToken::new();
    let (updates, _requests) = h
        .provide(&cancel, "temp", json!(1), Duration::from_millis(20))
        .await;
    let start = Instant::now();
    updates.send(json!(2)).await.unwrap();
    let slow = h.next_publish().await;
    assert_eq!(slow.value, json!(2));
    h.no_publish_for(Duration::from_millis(40)).await;
    slow.succeed();

    // The ticks missed meanwhile collapse into one immediate refresh, and the
    // next one keeps the original 10 ms grid.
    let refresh = h.next_publish().await;
    assert_eq!(
        (refresh.value.clone(), refresh.at - start),
        (json!(2), Duration::from_millis(40))
    );
    refresh.succeed();
    let refresh = h.next_publish().await;
    assert_eq!(refresh.at - start, Duration::from_millis(50));
}

/// The update channel holds exactly one value: nothing is coalesced, and a
/// further send waits for the writer.
#[tokio::test(start_paused = true)]
async fn update_channel_holds_one_value_without_coalescing() {
    let mut h = harness();
    let cancel = CancellationToken::new();
    let (updates, _requests) = h
        .provide(&cancel, "temp", json!(0), Duration::from_secs(3600))
        .await;

    updates.try_send(json!(1)).unwrap();
    let first = h.next_publish().await;
    assert_eq!(first.value, json!(1));
    updates
        .try_send(json!(2))
        .expect("the queue slot is free during a publication");
    assert!(matches!(
        updates.try_send(json!(3)),
        Err(TrySendError::Full(_))
    ));
    let blocked = tokio::spawn({
        let updates = updates.clone();
        async move { updates.send(json!(3)).await }
    });
    time::sleep(Duration::from_secs(5)).await;
    assert!(!blocked.is_finished(), "a second queued value must wait");

    first.succeed();
    let second = h.next_publish().await;
    assert_eq!(second.value, json!(2));
    blocked.await.unwrap().unwrap();
    second.succeed();
    assert_eq!(h.next_publish().await.value, json!(3));
}

/// Refreshes come every TTL/2 with the latest value, on a grid that updates
/// do not reset.
#[tokio::test(start_paused = true)]
async fn refreshes_every_half_ttl_with_latest_value() {
    let mut h = harness();
    let cancel = CancellationToken::new();
    let (updates, _requests) = h
        .provide(&cancel, "temp", json!(25.5), Duration::from_secs(10))
        .await;
    let start = Instant::now();

    time::sleep(Duration::from_secs(2)).await;
    updates.send(json!(30.0)).await.unwrap();
    let update = h.next_publish().await;
    assert_eq!(
        (update.value.clone(), update.at - start),
        (json!(30.0), Duration::from_secs(2))
    );
    update.succeed();

    for expected in [5, 10, 15] {
        let refresh = h.next_publish().await;
        assert_eq!(
            refresh.value,
            json!(30.0),
            "refresh must use the current value"
        );
        assert_eq!(refresh.at - start, Duration::from_secs(expected));
        assert_eq!(refresh.ttl, Duration::from_secs(10));
        refresh.succeed();
    }
}

#[tokio::test(start_paused = true)]
async fn slow_refresh_collapses_missed_ticks() {
    let mut h = harness();
    let cancel = CancellationToken::new();
    let (_updates, _requests) = h
        .provide(&cancel, "temp", json!(1), Duration::from_secs(10))
        .await;
    let start = Instant::now();
    let slow = h.next_publish().await;
    assert_eq!(slow.at - start, Duration::from_secs(5));
    time::sleep_until(start + Duration::from_secs(17)).await;
    slow.succeed();
    for expected in [17, 20, 25] {
        let refresh = h.next_publish().await;
        assert_eq!(refresh.at - start, Duration::from_secs(expected));
        refresh.succeed();
    }
}

/// Dropping the sender keeps the register alive with its last value.
#[tokio::test(start_paused = true)]
async fn refresh_continues_after_sender_is_dropped() {
    let mut h = harness();
    let cancel = CancellationToken::new();
    let (updates, _requests) = h
        .provide(&cancel, "temp", json!(1), Duration::from_secs(10))
        .await;
    let start = Instant::now();
    updates.send(json!(2)).await.unwrap();
    h.next_publish().await.succeed();
    drop(updates);
    for expected in [5, 10] {
        let refresh = h.next_publish().await;
        assert_eq!(refresh.value, json!(2));
        assert_eq!(refresh.at - start, Duration::from_secs(expected));
        refresh.succeed();
    }
}

/// One long poll covers every provider; requests reach their own receivers.
#[tokio::test(start_paused = true)]
async fn one_poll_covers_all_providers() {
    let mut h = harness();
    let cancel = CancellationToken::new();
    let ttl = Duration::from_secs(60);
    let (_t, mut temp) = h.provide(&cancel, "temp", json!(25.5), ttl).await;
    let first = h.next_poll().await;
    assert_eq!(first.names, ["temp"]);
    assert_eq!(first.wait, Duration::from_secs(30));
    let (_h, mut humidity) = h.provide(&cancel, "humidity", json!(60.0), ttl).await;
    let (_p, _pressure) = h.provide(&cancel, "pressure", json!(1013.0), ttl).await;

    // The joined providers get one new poll after the debounce. The outdated
    // poll stays in flight: aborting it could lose a request.
    let batch = h.next_poll().await;
    assert_eq!(batch.names, ["humidity", "pressure", "temp"]);
    assert_eq!(batch.at - first.at, NAMES_DEBOUNCE);
    assert!(!first.reply.is_closed(), "the outdated poll was cancelled");
    assert!(
        h.polls.try_recv().is_err(),
        "a burst started more than one poll"
    );

    // The outdated poll still delivers. Requests for registers this client does
    // not provide are ignored.
    first.answer(&[("temp", json!(30.0)), ("unknown", json!(1))]);
    assert_eq!(temp.recv().await, Some(json!(30.0)));
    batch.answer(&[("humidity", json!(70.0)), ("temp", json!(31.0))]);
    assert_eq!(humidity.recv().await, Some(json!(70.0)));
    assert_eq!(temp.recv().await, Some(json!(31.0)));

    h.client
        .set_provider_poll_interval(Duration::from_millis(500));
    let in_flight = h.next_poll().await;
    assert_eq!(
        in_flight.wait,
        Duration::from_secs(30),
        "the poll in flight keeps its wait"
    );
    in_flight.answer(&[]);
    let next = h.next_poll().await;
    assert_eq!(next.wait, Duration::from_millis(500));
    h.client.set_provider_poll_interval(Duration::ZERO);
    next.answer(&[]);
    assert_eq!(h.next_poll().await.wait, Duration::ZERO);
}

/// Requests are delivered without blocking into a one-slot channel: while a
/// request is unread, newer ones are dropped and polling goes on.
#[tokio::test(start_paused = true)]
async fn unread_request_drops_newer_ones() {
    let mut h = harness();
    let cancel = CancellationToken::new();
    let (_updates, mut requests) = h
        .provide(&cancel, "temp", json!(0), Duration::from_secs(60))
        .await;
    h.next_poll().await.answer(&[("temp", json!(1))]);
    h.next_poll().await.answer(&[("temp", json!(2))]);
    let third = h.next_poll().await;
    assert_eq!(requests.recv().await, Some(json!(1)));
    assert!(
        requests.try_recv().is_err(),
        "the newer request should have been dropped"
    );
    third.answer(&[("temp", Value::Null)]);
    assert_eq!(requests.recv().await, Some(Value::Null));
}

/// After a failed poll the poller sleeps one second; successful polls follow
/// each other immediately.
#[tokio::test(start_paused = true)]
async fn failed_poll_is_retried_after_one_second() {
    let mut h = harness();
    let cancel = CancellationToken::new();
    let (_updates, _requests) = h
        .provide(&cancel, "temp", json!(0), Duration::from_secs(3600))
        .await;
    let failed = h.next_poll().await;
    let failed_at = failed.at;
    let _ = failed
        .reply
        .send(Err(Error::Status(StatusCode::INTERNAL_SERVER_ERROR)));
    let retry = h.next_poll().await;
    assert_eq!(retry.at - failed_at, POLL_RETRY_DELAY);
    drop(retry); // an aborted exchange is a failure too
    let retry = h.next_poll().await;
    assert_eq!(retry.at - failed_at, 2 * POLL_RETRY_DELAY);
    retry.answer(&[]);
    assert_eq!(h.next_poll().await.at - failed_at, 2 * POLL_RETRY_DELAY);
}

/// Cancellation closes the receiver, aborts the publication in flight, and
/// stops the refreshes and the poller.
#[tokio::test(start_paused = true)]
async fn cancellation_stops_everything() {
    let mut h = harness();
    let cancel = CancellationToken::new();
    let (updates, mut requests) = h
        .provide(&cancel, "temp", json!(25.5), Duration::from_secs(10))
        .await;
    let mut poll = h.next_poll().await;
    updates.send(json!(26.0)).await.unwrap();
    let mut in_flight = h.next_publish().await;

    cancel.cancel();
    closed(&mut requests).await;
    time::timeout(PATIENCE, in_flight.reply.closed())
        .await
        .expect("publication not aborted");
    time::timeout(PATIENCE, poll.reply.closed())
        .await
        .expect("poll not aborted");
    assert!(
        updates.send(json!(27.0)).await.is_err(),
        "the writer must be gone"
    );
    h.no_publish_for(Duration::from_secs(60)).await;
    assert!(h.polls.try_recv().is_err());
    assert!(h.client.shared.lock().poller.is_none());
}

/// Cancelling one provider leaves the poll in flight alone and drops its name
/// afterwards.
#[tokio::test(start_paused = true)]
async fn poller_outlives_cancelled_providers() {
    let mut h = harness();
    let temp_cancel = CancellationToken::new();
    let humidity_cancel = CancellationToken::new();
    let ttl = Duration::from_secs(60);
    let (_t, mut temp) = h.provide(&temp_cancel, "temp", json!(25.5), ttl).await;
    let first = h.next_poll().await;
    let (_h, mut humidity) = h
        .provide(&humidity_cancel, "humidity", json!(60.0), ttl)
        .await;
    first.answer(&[]);
    let mut poll = h.next_poll().await;
    assert_eq!(poll.names, ["humidity", "temp"]);

    temp_cancel.cancel();
    closed(&mut temp).await;
    assert!(!poll.reply.is_closed(), "the poll in flight must continue");
    poll.answer(&[("temp", json!(30.0)), ("humidity", json!(70.0))]);
    assert_eq!(humidity.recv().await, Some(json!(70.0)));
    poll = h.next_poll().await;
    assert_eq!(poll.names, ["humidity"]);

    humidity_cancel.cancel();
    closed(&mut humidity).await;
    time::timeout(PATIENCE, poll.reply.closed())
        .await
        .expect("poll not aborted");
}

/// A provider added after the last one was cancelled gets a fresh poller.
#[tokio::test(start_paused = true)]
async fn poller_restarts_for_new_provider() {
    let mut h = harness();
    for round in 0..3 {
        let cancel = CancellationToken::new();
        let name = format!("r{round}");
        let (_updates, mut requests) = h
            .provide(&cancel, &name, json!(round), Duration::from_secs(60))
            .await;
        let mut poll = h.next_poll().await;
        assert_eq!(poll.names, std::slice::from_ref(&name));
        cancel.cancel();
        closed(&mut requests).await;
        time::timeout(PATIENCE, poll.reply.closed()).await.unwrap();
    }
}

/// Cancellation aborts the initial publication; `provide` still returns the
/// channels, which close soon.
#[tokio::test(start_paused = true)]
async fn cancellation_during_initial_publication() {
    let mut h = harness();
    let cancel = CancellationToken::new();
    let task = h.spawn_provide(
        &cancel,
        "temp",
        json!(1),
        Metadata::new(),
        Duration::from_secs(10),
    );
    let mut initial = h.next_publish().await;
    cancel.cancel();
    time::timeout(PATIENCE, initial.reply.closed())
        .await
        .expect("initial publication not aborted");
    let (updates, mut requests) = task.await.unwrap().expect("provide still succeeds");
    closed(&mut requests).await;
    assert!(updates.send(json!(2)).await.is_err());
    h.no_publish_for(Duration::from_secs(60)).await;
}

#[tokio::test(start_paused = true)]
async fn cancelled_token_publishes_nothing() {
    let mut h = harness();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let ttl = Duration::from_secs(10);
    let (_updates, mut requests) = h
        .client
        .provide(cancel, "temp", json!(1), Metadata::new(), ttl)
        .await
        .unwrap();
    closed(&mut requests).await;
    h.no_publish_for(Duration::from_secs(60)).await;
}

/// Concurrent `provide` calls publish their initial values one after another.
#[tokio::test(start_paused = true)]
async fn concurrent_provides_publish_one_at_a_time() {
    let mut h = harness();
    let cancel = CancellationToken::new();
    let ttl = Duration::from_secs(60);
    let first = h.spawn_provide(&cancel, "a", json!(1), Metadata::new(), ttl);
    let initial = h.next_publish().await;
    let second = h.spawn_provide(&cancel, "b", json!(2), Metadata::new(), ttl);
    h.no_publish_for(Duration::from_secs(5)).await;
    initial.succeed();
    first.await.unwrap().unwrap();
    let initial = h.next_publish().await;
    assert_eq!(initial.name, "b");
    initial.succeed();
    second.await.unwrap().unwrap();
}

/// Dropping a pending `provide` future releases the register name.
#[tokio::test(start_paused = true)]
async fn abandoned_provide_releases_name() {
    let mut h = harness();
    let cancel = CancellationToken::new();
    let task = h.spawn_provide(
        &cancel,
        "temp",
        json!(1),
        Metadata::new(),
        Duration::from_secs(10),
    );
    let mut initial = h.next_publish().await;
    task.abort();
    time::timeout(PATIENCE, initial.reply.closed())
        .await
        .unwrap();
    let (_updates, _requests) = h
        .provide(&cancel, "temp", json!(2), Duration::from_secs(10))
        .await;
}

/// `Client::new` accepts absolute `http` and `https` URLs only.
#[test]
fn new_accepts_only_http_and_https_urls() {
    for url in [
        "http://localhost:8080",
        "HTTP://Localhost:8080/",
        "http://127.0.0.1:8080/api/v1",
        "http://[::1]:8080",
    ] {
        Client::new(url).unwrap_or_else(|error| panic!("{url}: {error}"));
    }
    for url in [
        "https://registry.example.com",
        "https://registry.example.com/api/v1",
    ] {
        let result = Client::new(url);
        if cfg!(feature = "rustls") {
            result.unwrap();
        } else {
            assert!(matches!(result, Err(Error::TlsUnavailable)), "{url}");
        }
    }
    for url in ["", "not a valid url", "127.0.0.1:8080", "/registry"] {
        assert!(
            matches!(Client::new(url), Err(Error::MissingScheme)),
            "{url:?}"
        );
    }
    // A URL parser reads "localhost" as the scheme of "localhost:8080".
    let localhost = Client::new("localhost:8080");
    assert!(matches!(localhost, Err(Error::UnsupportedScheme(scheme)) if scheme == "localhost"));
    for url in [
        "grpc://localhost:8080",
        "ws://localhost:8080",
        "ftp://localhost:8080",
    ] {
        let scheme = url.split(':').next().unwrap();
        match Client::new(url) {
            Err(error @ Error::UnsupportedScheme(_)) => assert_eq!(
                error.to_string(),
                format!("unsupported URL scheme: {scheme} (supported: http, https)")
            ),
            other => panic!("{url}: {other:?}"),
        }
    }
    let cases = [
        ("http://host:port", url::ParseError::InvalidPort),
        ("http://", url::ParseError::EmptyHost),
        ("http://[::1", url::ParseError::InvalidIpv6Address),
    ];
    for (url, expected) in cases {
        match Client::new(url) {
            Err(error @ Error::InvalidUrl(source)) => {
                assert_eq!(source, expected, "{url}");
                assert_eq!(error.to_string(), "invalid registry URL");
                let cause = std::error::Error::source(&error).map(ToString::to_string);
                assert_eq!(cause, Some(expected.to_string()));
            }
            other => panic!("{url}: {other:?}"),
        }
    }
}
