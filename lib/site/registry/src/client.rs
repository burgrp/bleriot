//! Channel-based provider client (Go `pkg/client/rest` and `pkg/client/factory`).

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::mpsc::{self, error::TrySendError};
use tokio::time::{self, Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use crate::{Error, Metadata, ProviderClient, Value, goduration, gourl};

/// Default long-poll wait of the change-request poller.
const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(30);
/// Pause after a failed change-request poll.
const POLL_RETRY_DELAY: Duration = Duration::from_secs(1);
/// Pause before a poll starts for new providers, so that one poll covers a
/// burst of registrations.
const NAMES_DEBOUNCE: Duration = Duration::from_millis(50);

pub(crate) type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
type PollFuture = BoxFuture<'static, Result<BTreeMap<String, Value>, Error>>;

/// Wire operations behind [`Client`]; dropping a returned future aborts it.
pub(crate) trait Transport: Send + Sync + 'static {
    /// Publishes one register (`PUT /provider`).
    fn publish<'a>(
        &'a self,
        name: &'a str,
        value: &'a Value,
        metadata: &'a Metadata,
        ttl: Duration,
    ) -> BoxFuture<'a, Result<(), Error>>;

    /// Long-polls the change requests of `names` (`GET /provider`).
    fn poll<'a>(
        &'a self,
        names: &'a [String],
        wait: Duration,
    ) -> BoxFuture<'a, Result<BTreeMap<String, Value>, Error>>;
}

/// Registry client (Go `client.Client` from `clientfactory.NewClient`).
///
/// Clones share their providers. All providers of a client share one
/// change-request poller, which long-polls the Registry for every provided
/// register with a single request at a time.
#[derive(Clone)]
pub struct Client {
    shared: Arc<Shared>,
}

struct Shared {
    transport: Box<dyn Transport>,
    state: Mutex<State>,
    /// Serializes `provide` calls across their initial publication, as Go
    /// holds its client mutex during it.
    provide_gate: tokio::sync::Mutex<()>,
    /// Long-poll wait in nanoseconds; zero selects the default.
    poll_interval: AtomicU64,
    /// Signals the poller that a provider joined while a poll was in flight.
    names_changed: tokio::sync::Notify,
}

#[derive(Default)]
struct State {
    providers: HashMap<String, Provider>,
    poller: Option<Poller>,
    next_id: u64,
}

/// A provided register as seen by the poller.
struct Provider {
    id: u64,
    requests: mpsc::Sender<Value>,
}

/// The running change-request poller.
struct Poller {
    id: u64,
    stop: CancellationToken,
}

impl Client {
    /// Creates a client for the Registry at `url` (Go `clientfactory.NewClient`).
    ///
    /// `url` is validated like Go's `url.Parse` and must use `http` or
    /// `https`; `https` requires the `rustls` feature. Requests go to
    /// `<url>/provider` with one trailing slash of `url` trimmed.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidUrl`], [`Error::MissingScheme`],
    /// [`Error::UnsupportedScheme`], or [`Error::TlsUnavailable`].
    pub fn new(url: &str) -> Result<Client, Error> {
        let scheme = gourl::parse_scheme(url).map_err(Error::InvalidUrl)?;
        match scheme.as_str() {
            "https" if !cfg!(feature = "rustls") => return Err(Error::TlsUnavailable),
            "http" | "https" => {}
            "" => return Err(Error::MissingScheme),
            _ => return Err(Error::UnsupportedScheme(scheme)),
        }
        let wire = ProviderClient::new(url);
        wire.check_http()?;
        Ok(Client::with_transport(wire))
    }

    pub(crate) fn with_transport(transport: impl Transport) -> Client {
        Client {
            shared: Arc::new(Shared {
                transport: Box::new(transport),
                state: Mutex::default(),
                provide_gate: tokio::sync::Mutex::new(()),
                poll_interval: AtomicU64::new(0),
                names_changed: tokio::sync::Notify::new(),
            }),
        }
    }

    /// Sets how long each change-request poll waits on the Registry (Go
    /// `Client.ProviderPollInterval`). Zero restores the default of 30 s. The
    /// value applies from the next poll.
    pub fn set_provider_poll_interval(&self, interval: Duration) {
        let nanos = u64::try_from(interval.as_nanos()).unwrap_or(u64::MAX);
        self.shared.poll_interval.store(nanos, Ordering::Relaxed);
    }

    /// Provides register `name` (Go `Client.Provide`).
    ///
    /// Publishes `value`, `metadata` and `ttl` before returning; like in Go, a
    /// failed initial publication is ignored and concurrent calls publish one
    /// at a time. A background task then publishes each value received through
    /// the returned sender and refreshes the register every `ttl / 2` with the
    /// latest value (metadata and TTL never change). Publications of a
    /// register never overlap; failed ones are not retried. Consumer change
    /// requests arrive on the returned receiver.
    ///
    /// Both channels hold one value, like Go's buffered channels. A send waits
    /// while a value is already queued behind an in-flight publication (the
    /// client coalesces nothing), and a change request is dropped while the
    /// previous one is unread. Dropping the sender keeps refreshing the last
    /// value.
    ///
    /// Cancelling `cancel` aborts any in-flight publication and stops the
    /// task; the receiver then closes after queued requests, at which point
    /// `name` may be provided again. The shared poller stops with the last
    /// provider.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidTtl`] when `ttl / 2` is zero, [`Error::TtlTooLarge`]
    /// beyond Go's maximum duration, and [`Error::DuplicateProvider`] while
    /// this client already provides `name`.
    pub async fn provide(
        &self,
        cancel: CancellationToken,
        name: &str,
        value: Value,
        metadata: Metadata,
        ttl: Duration,
    ) -> Result<(mpsc::Sender<Value>, mpsc::Receiver<Value>), Error> {
        if (ttl / 2).is_zero() {
            return Err(Error::InvalidTtl);
        }
        if goduration::nanos(ttl).is_none() {
            return Err(Error::TtlTooLarge(ttl));
        }
        let _serial = self.shared.provide_gate.lock().await;
        let (updates, updates_rx) = mpsc::channel(1);
        let (requests_tx, requests) = mpsc::channel(1);
        let registration = Registration::new(&self.shared, name, requests_tx)?;
        publish(
            &*self.shared.transport,
            &cancel,
            name,
            &value,
            &metadata,
            ttl,
        )
        .await;
        self.shared.start_poller();
        tokio::spawn(serve_provider(
            registration,
            cancel,
            value,
            metadata,
            ttl,
            updates_rx,
        ));
        Ok((updates, requests))
    }
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client").finish_non_exhaustive()
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn poll_interval(&self) -> Duration {
        match self.poll_interval.load(Ordering::Relaxed) {
            0 => DEFAULT_POLL_INTERVAL,
            nanos => Duration::from_nanos(nanos),
        }
    }

    /// Starts the change-request poller, or tells the running one that a
    /// provider joined.
    fn start_poller(self: &Arc<Self>) {
        let mut state = self.lock();
        if state.poller.is_some() {
            drop(state);
            self.names_changed.notify_one();
            return;
        }
        state.next_id += 1;
        let id = state.next_id;
        let stop = CancellationToken::new();
        state.poller = Some(Poller {
            id,
            stop: stop.clone(),
        });
        drop(state);
        tokio::spawn(poll_change_requests(Arc::clone(self), id, stop));
    }

    /// Sorted names of all providers; `None`, after retiring `poller`, when
    /// there are none.
    fn poll_names(&self, poller: u64) -> Option<Vec<String>> {
        let mut state = self.lock();
        if state.providers.is_empty() {
            // Retire here too, so a new provider always starts a new poller.
            if state
                .poller
                .as_ref()
                .is_some_and(|current| current.id == poller)
            {
                state.poller = None;
            }
            return None;
        }
        let mut names: Vec<String> = state.providers.keys().cloned().collect();
        names.sort_unstable();
        Some(names)
    }

    /// Hands polled change requests to their providers without blocking.
    fn deliver(&self, requests: BTreeMap<String, Value>) {
        let state = self.lock();
        for (name, request) in requests {
            let Some(provider) = state.providers.get(&name) else {
                continue;
            };
            if let Err(TrySendError::Full(request)) = provider.requests.try_send(request) {
                tracing::debug!(register = %name, %request, "change request dropped: previous one unread");
            }
        }
    }
}

/// Membership of one provider in the shared state. Dropping it removes the
/// provider, which closes its change-request channel, and stops the poller
/// when no provider is left.
struct Registration {
    shared: Arc<Shared>,
    name: String,
    id: u64,
}

impl Registration {
    fn new(
        shared: &Arc<Shared>,
        name: &str,
        requests: mpsc::Sender<Value>,
    ) -> Result<Registration, Error> {
        let mut state = shared.lock();
        if state.providers.contains_key(name) {
            return Err(Error::DuplicateProvider(name.to_owned()));
        }
        state.next_id += 1;
        let id = state.next_id;
        state
            .providers
            .insert(name.to_owned(), Provider { id, requests });
        Ok(Registration {
            shared: Arc::clone(shared),
            name: name.to_owned(),
            id,
        })
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        let removed = match state.providers.get(&self.name) {
            Some(provider) if provider.id == self.id => state.providers.remove(&self.name),
            _ => None,
        };
        if state.providers.is_empty()
            && let Some(poller) = state.poller.take()
        {
            poller.stop.cancel();
        }
        drop(state);
        drop(removed);
    }
}

/// Publishes value updates and TTL refreshes of one provider, one at a time,
/// until `cancel` fires (Go `handleProviderWrites` plus its cleanup).
async fn serve_provider(
    registration: Registration,
    cancel: CancellationToken,
    mut value: Value,
    metadata: Metadata,
    ttl: Duration,
    mut updates: mpsc::Receiver<Value>,
) {
    let transport = &*registration.shared.transport;
    let name = registration.name.as_str();
    let period = ttl / 2;
    // Like a Go ticker: first tick one period after the initial publication;
    // ticks missed during a slow publication collapse into one.
    let mut refresh = time::interval_at(Instant::now() + period, period);
    refresh.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut updates_open = true;
    while !cancel.is_cancelled() {
        tokio::select! {
            () = cancel.cancelled() => break,
            update = updates.recv(), if updates_open => match update {
                Some(update) => {
                    value = update;
                    publish(transport, &cancel, name, &value, &metadata, ttl).await;
                }
                // A dropped sender leaves the last value refreshed.
                None => updates_open = false,
            },
            _ = refresh.tick() => publish(transport, &cancel, name, &value, &metadata, ttl).await,
        }
    }
    drop(updates);
    drop(registration);
}

/// Publishes one register unless `cancel` fires first, which aborts the
/// request. Failures are only logged; the next update or refresh publishes
/// again.
async fn publish(
    transport: &dyn Transport,
    cancel: &CancellationToken,
    name: &str,
    value: &Value,
    metadata: &Metadata,
    ttl: Duration,
) {
    tokio::select! {
        biased;
        () = cancel.cancelled() => {}
        result = transport.publish(name, value, metadata, ttl) => {
            if let Err(error) = result {
                tracing::debug!(register = name, %error, "registry publication failed");
            }
        }
    }
}

/// The shared change-request poller (Go `providerBatchPoller`): one long poll
/// for all providers at a time, retried one second after any failure.
///
/// A provider that joins while a poll is in flight starts a new poll for all
/// names after [`NAMES_DEBOUNCE`]. The outdated poll is not cancelled: the
/// Registry removes a request from its queue when it answers, so an aborted
/// answer would lose the request. The outdated poll finishes in the background
/// and delivers what it receives.
async fn poll_change_requests(shared: Arc<Shared>, id: u64, stop: CancellationToken) {
    while !stop.is_cancelled() {
        let Some(mut names) = shared.poll_names(id) else {
            return;
        };
        let mut poll = poll_once(&shared, names.clone());
        let result = loop {
            tokio::select! {
                biased;
                () = stop.cancelled() => return,
                result = &mut poll => break result,
                () = shared.names_changed.notified() => {
                    tokio::select! {
                        biased;
                        () = stop.cancelled() => return,
                        () = time::sleep(NAMES_DEBOUNCE) => {}
                    }
                    let Some(current) = shared.poll_names(id) else {
                        return;
                    };
                    if current != names {
                        let outdated = std::mem::replace(&mut poll, poll_once(&shared, current.clone()));
                        names = current;
                        tokio::spawn(finish_outdated(Arc::clone(&shared), outdated, stop.clone()));
                    }
                }
            }
        };
        match result {
            Ok(requests) => shared.deliver(requests),
            Err(error) => {
                tracing::debug!(%error, "registry change-request poll failed; retrying in 1s");
                tokio::select! {
                    biased;
                    () = stop.cancelled() => return,
                    () = time::sleep(POLL_RETRY_DELAY) => {}
                }
            }
        }
    }
}

/// Starts one long poll for `names` with the current poll interval.
fn poll_once(shared: &Arc<Shared>, names: Vec<String>) -> PollFuture {
    let shared = Arc::clone(shared);
    let wait = shared.poll_interval();
    Box::pin(async move { shared.transport.poll(&names, wait).await })
}

/// Lets an outdated poll complete and delivers its requests.
async fn finish_outdated(shared: Arc<Shared>, poll: PollFuture, stop: CancellationToken) {
    tokio::select! {
        biased;
        () = stop.cancelled() => {}
        result = poll => {
            if let Ok(requests) = result {
                shared.deliver(requests);
            }
        }
    }
}

#[cfg(test)]
mod tests;
