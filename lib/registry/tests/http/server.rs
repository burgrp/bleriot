//! A minimal HTTP/1.1 server and a fake Registry for the integration tests.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, Semaphore, mpsc};
use tokio::time::{Instant, timeout};
use tokio_util::sync::CancellationToken;

/// How long tests wait for an expected event.
pub const PATIENCE: Duration = Duration::from_secs(5);

/// A request received by the server.
#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    /// The request target as sent, e.g. `/provider?name=a`.
    pub target: String,
    pub path: String,
    /// Decoded query pairs in order.
    pub query: Vec<(String, String)>,
    /// Header names in lower case.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub at: Instant,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.as_str())
    }

    pub fn query_all(&self, key: &str) -> Vec<&str> {
        self.query
            .iter()
            .filter(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
            .collect()
    }

    pub fn body_text(&self) -> &str {
        std::str::from_utf8(&self.body).expect("UTF-8 body")
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("JSON body")
    }
}

pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

impl Response {
    pub fn status(status: u16) -> Response {
        Response {
            status,
            body: Vec::new(),
        }
    }

    /// A JSON body as Go's `json.Encoder` writes it (with a trailing newline).
    pub fn json(value: &Value) -> Response {
        let mut body = serde_json::to_vec(value).unwrap();
        body.push(b'\n');
        Response { status: 200, body }
    }

    /// A change-request response (`GET /provider`).
    pub fn requests(requests: &[(&str, Value)]) -> Response {
        let registers: serde_json::Map<String, Value> = requests
            .iter()
            .map(|(name, value)| ((*name).to_owned(), json!({"value": value})))
            .collect();
        Response::json(&json!({"registers": registers}))
    }
}

type Handler = Arc<
    dyn Fn(Request, CancellationToken) -> Pin<Box<dyn Future<Output = Response> + Send>>
        + Send
        + Sync,
>;

/// HTTP/1.1 server on a loopback port; each request goes to the handler with
/// a token that is cancelled when the client disconnects before the response.
pub struct Server {
    pub url: String,
    stop: CancellationToken,
}

impl Server {
    pub async fn start<H, F>(handler: H) -> Server
    where
        H: Fn(Request, CancellationToken) -> F + Send + Sync + 'static,
        F: Future<Output = Response> + Send + 'static,
    {
        let handler: Handler = Arc::new(move |request, gone| Box::pin(handler(request, gone)));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let stop = CancellationToken::new();
        let accept_stop = stop.clone();
        tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    () = accept_stop.cancelled() => return,
                    accepted = listener.accept() => accepted,
                };
                if let Ok((stream, _)) = accepted {
                    tokio::spawn(serve_connection(
                        stream,
                        Arc::clone(&handler),
                        accept_stop.clone(),
                    ));
                }
            }
        });
        Server { url, stop }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

async fn serve_connection(mut stream: TcpStream, handler: Handler, stop: CancellationToken) {
    let mut buffer = Vec::new();
    loop {
        let request = tokio::select! {
            () = stop.cancelled() => return,
            request = read_request(&mut stream, &mut buffer) => match request {
                Some(request) => request,
                None => return,
            },
        };
        let gone = CancellationToken::new();
        let handling = handler(request, gone.clone());
        tokio::pin!(handling);
        let mut chunk = [0u8; 1024];
        let response = loop {
            tokio::select! {
                () = stop.cancelled() => return,
                response = &mut handling => break response,
                read = stream.read(&mut chunk), if !gone.is_cancelled() => match read {
                    Ok(0) | Err(_) => gone.cancel(),
                    Ok(count) => buffer.extend_from_slice(&chunk[..count]),
                },
            }
        };
        if gone.is_cancelled() || write_response(&mut stream, &response).await.is_err() {
            return;
        }
    }
}

async fn read_request(stream: &mut TcpStream, buffer: &mut Vec<u8>) -> Option<Request> {
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(index) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break index;
        }
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return None,
            Ok(count) => buffer.extend_from_slice(&chunk[..count]),
        }
    };
    let head = String::from_utf8(buffer[..head_end].to_vec()).ok()?;
    let mut lines = head.split("\r\n");
    let mut request_line = lines.next()?.split(' ');
    let method = request_line.next()?.to_owned();
    let target = request_line.next()?.to_owned();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    let length: usize = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .map_or(0, |(_, value)| value.parse().unwrap());
    let body_start = head_end + 4;
    while buffer.len() < body_start + length {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return None,
            Ok(count) => buffer.extend_from_slice(&chunk[..count]),
        }
    }
    let body = buffer[body_start..body_start + length].to_vec();
    buffer.drain(..body_start + length);
    let parsed = reqwest::Url::parse(&format!("http://server{target}")).ok()?;
    let query = parsed
        .query_pairs()
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    Some(Request {
        method,
        path: parsed.path().to_owned(),
        target,
        query,
        headers,
        body,
        at: Instant::now(),
    })
}

async fn write_response(stream: &mut TcpStream, response: &Response) -> std::io::Result<()> {
    let reason = match response.status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        500 => "Internal Server Error",
        _ => "Other",
    };
    let mut head = format!("HTTP/1.1 {} {reason}\r\n", response.status);
    if response.status != 204 {
        head.push_str(&format!("Content-Length: {}\r\n", response.body.len()));
        if !response.body.is_empty() {
            head.push_str("Content-Type: application/json\r\n");
        }
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(&response.body).await?;
    stream.flush().await
}

/// Parses the Go duration texts the client sends as `wait`.
pub fn parse_go_duration(text: &str) -> Duration {
    let mut rest = text;
    let mut nanos = 0.0;
    while !rest.is_empty() {
        let number_end = rest
            .find(|ch: char| !(ch.is_ascii_digit() || ch == '.'))
            .unwrap();
        let number: f64 = rest[..number_end].parse().unwrap();
        rest = &rest[number_end..];
        let unit_end = rest
            .find(|ch: char| ch.is_ascii_digit())
            .unwrap_or(rest.len());
        let scale = match &rest[..unit_end] {
            "ns" => 1.0,
            "µs" | "us" => 1e3,
            "ms" => 1e6,
            "s" => 1e9,
            "m" => 60e9,
            "h" => 3600e9,
            unit => panic!("unknown duration unit {unit:?} in {text:?}"),
        };
        nanos += number * scale;
        rest = &rest[unit_end..];
    }
    Duration::from_nanos(nanos as u64)
}

/// A fake Registry with the provider semantics of reg v1.0.15's server:
/// `PUT /provider` stores values and answers 204, `GET /provider` takes the
/// pending change requests of the named registers and long-polls up to `wait`.
pub struct FakeRegistry {
    pub url: String,
    state: Arc<RegistryState>,
    puts: mpsc::UnboundedReceiver<Request>,
    gets: mpsc::UnboundedReceiver<Request>,
    aborts: mpsc::UnboundedReceiver<Request>,
    _server: Server,
}

#[derive(Default)]
struct RegistryState {
    inner: Mutex<RegistryInner>,
    changed: Notify,
}

#[derive(Default)]
struct RegistryInner {
    pending: BTreeMap<String, Value>,
    put_gate: Option<Arc<Semaphore>>,
    failing_gets: usize,
}

struct Events {
    puts: mpsc::UnboundedSender<Request>,
    gets: mpsc::UnboundedSender<Request>,
    aborts: mpsc::UnboundedSender<Request>,
}

impl FakeRegistry {
    pub async fn start() -> FakeRegistry {
        let state = Arc::new(RegistryState::default());
        let (puts_tx, puts) = mpsc::unbounded_channel();
        let (gets_tx, gets) = mpsc::unbounded_channel();
        let (aborts_tx, aborts) = mpsc::unbounded_channel();
        let events = Arc::new(Events {
            puts: puts_tx,
            gets: gets_tx,
            aborts: aborts_tx,
        });
        let handler_state = Arc::clone(&state);
        let server = Server::start(move |request, gone| {
            let (state, events) = (Arc::clone(&handler_state), Arc::clone(&events));
            async move { handle(&state, &events, request, gone).await }
        })
        .await;
        FakeRegistry {
            url: server.url.clone(),
            state,
            puts,
            gets,
            aborts,
            _server: server,
        }
    }

    pub async fn next_put(&mut self) -> Request {
        timeout(PATIENCE, self.puts.recv())
            .await
            .expect("no PUT")
            .unwrap()
    }

    pub async fn next_get(&mut self) -> Request {
        timeout(PATIENCE, self.gets.recv())
            .await
            .expect("no GET")
            .unwrap()
    }

    pub async fn next_abort(&mut self) -> Request {
        timeout(PATIENCE, self.aborts.recv())
            .await
            .expect("no aborted request")
            .unwrap()
    }

    /// Asserts that no PUT arrives within `period`.
    pub async fn no_put_for(&mut self, period: Duration) {
        if let Ok(Some(put)) = timeout(period, self.puts.recv()).await {
            panic!("unexpected PUT {}", put.body_text());
        }
    }

    /// Queues a consumer change request (like `PUT /consumer`).
    pub fn request_change(&self, name: &str, value: Value) {
        self.state
            .inner
            .lock()
            .unwrap()
            .pending
            .insert(name.to_owned(), value);
        self.state.changed.notify_waiters();
    }

    /// Makes every following PUT wait for a permit of the returned semaphore.
    pub fn hold_puts(&self) -> Arc<Semaphore> {
        let gate = Arc::new(Semaphore::new(0));
        self.state.inner.lock().unwrap().put_gate = Some(Arc::clone(&gate));
        gate
    }

    /// Answers the next `count` GETs with 500 Internal Server Error.
    pub fn fail_gets(&self, count: usize) {
        self.state.inner.lock().unwrap().failing_gets = count;
    }
}

async fn handle(
    state: &RegistryState,
    events: &Events,
    request: Request,
    gone: CancellationToken,
) -> Response {
    match (request.method.as_str(), request.path.as_str()) {
        ("PUT", "/provider") => {
            let _ = events.puts.send(request.clone());
            let Ok(Value::Object(body)) = serde_json::from_slice::<Value>(&request.body) else {
                return Response::status(400);
            };
            let Some(Value::Object(registers)) = body.get("registers") else {
                return Response::status(400);
            };
            if registers
                .values()
                .any(|register| register.get("value").is_none())
            {
                return Response::status(400);
            }
            let gate = state.inner.lock().unwrap().put_gate.clone();
            if let Some(gate) = gate {
                tokio::select! {
                    permit = gate.acquire() => permit.unwrap().forget(),
                    () = gone.cancelled() => {
                        let _ = events.aborts.send(request);
                        return Response::status(204);
                    }
                }
            }
            Response::status(204)
        }
        ("GET", "/provider") => {
            let _ = events.gets.send(request.clone());
            {
                let mut inner = state.inner.lock().unwrap();
                if inner.failing_gets > 0 {
                    inner.failing_gets -= 1;
                    return Response::status(500);
                }
            }
            let names: Vec<String> = request
                .query_all("name")
                .into_iter()
                .map(str::to_owned)
                .collect();
            let wait = request
                .query_all("wait")
                .first()
                .map_or(Duration::ZERO, |wait| parse_go_duration(wait));
            let deadline = Instant::now() + wait;
            loop {
                let changed = state.changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                let taken = take_pending(state, &names);
                if !taken.is_empty() || Instant::now() >= deadline {
                    return Response::requests(
                        &taken
                            .iter()
                            .map(|(n, v)| (n.as_str(), v.clone()))
                            .collect::<Vec<_>>(),
                    );
                }
                tokio::select! {
                    () = changed => {}
                    () = tokio::time::sleep_until(deadline) => {}
                    () = gone.cancelled() => {
                        let _ = events.aborts.send(request);
                        return Response::status(200);
                    }
                }
            }
        }
        _ => Response::status(405),
    }
}

fn take_pending(state: &RegistryState, names: &[String]) -> Vec<(String, Value)> {
    let mut inner = state.inner.lock().unwrap();
    if names.is_empty() {
        return std::mem::take(&mut inner.pending).into_iter().collect();
    }
    names
        .iter()
        .filter_map(|name| inner.pending.remove_entry(name))
        .collect()
}
