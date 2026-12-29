//! The phone companion's HTTP server. Everything on the home network counts as hostile until it shows a paired phone's token.

use super::desk::{Desk, PhoneGame, PhoneInstall, Refused, Step};
use super::feed::{self, Feed};
use super::pairing::{self, Bucket, Pairing, Proof, Refusal};
use super::settings::Settings;
use axum::body::Body;
use axum::extract::connect_info::Connected;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, Request, State, WebSocketUpgrade};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::serve::{IncomingStream, Listener};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, watch};

pub(super) const PORT: u16 = 47820;
const BODY_LIMIT: usize = 64 * 1024;
const PAGE: usize = 60;
const QUERY_CHARS: usize = 100;
/// Requests at once, then per second: a page of covers fits, a flood does not.
const DEVICE_RATE: (f64, f64) = (150.0, 20.0);
const PEER_RATE: (f64, f64) = (300.0, 40.0);
const BUCKETS: usize = 512;
const CONNECTIONS: usize = 128;
const CONNECTIONS_PER_PEER: usize = 24;
const FEEDS_PER_DEVICE: usize = 4;
/// A connection that says nothing for this long is closed. The feed's pings keep a live one going.
const IDLE: Duration = Duration::from_secs(75);

/// Home networks and Tailscale's own range; nothing that can come from the internet.
pub(super) fn private(ip: Ipv4Addr) -> bool { ip.is_private() || vpn(ip) }

/// 100.64.0.0/10, the addresses Tailscale gives out.
pub(super) fn vpn(ip: Ipv4Addr) -> bool { ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64 }

/// The settings and the pairing in progress. They outlive a stopped server.
pub(super) struct Gate { pub settings: Settings, pub pairing: Mutex<Pairing> }

type Asset = fn(&str) -> Option<(&'static [u8], &'static str)>;

pub(super) struct Shared<D> {
    pub desk: D,
    pub gate: Arc<Gate>,
    pub feed: broadcast::Sender<Feed>,
    pub stop: watch::Receiver<bool>,
    host: String,
    origin: String,
    policy: HeaderValue,
    asset: Asset,
    rates: Mutex<HashMap<String, Bucket>>,
    feeds: Arc<Mutex<HashMap<String, usize>>>,
}

impl<D: Desk> Shared<D> {
    pub fn new(desk: D, gate: Arc<Gate>, feed: broadcast::Sender<Feed>, stop: watch::Receiver<bool>, bound: SocketAddr, asset: Asset) -> Arc<Self> {
        let host = bound.to_string();
        // Covers are fetched with the token and shown from memory, hence blob:.
        let policy = format!("default-src 'self'; img-src 'self' blob:; connect-src 'self' ws://{host}; object-src 'none'; \
            base-uri 'none'; form-action 'none'; frame-ancestors 'none'");
        Arc::new(Self {
            desk, gate, feed, stop, origin: format!("http://{host}"), policy: HeaderValue::from_str(&policy).expect("policy"),
            host, asset, rates: Mutex::default(), feeds: Arc::default(),
        })
    }

    pub fn owner(&self, token: &str) -> Option<String> { self.gate.settings.owner(token, now_ms()) }

    fn may(&self, who: String, (burst, per_second): (f64, f64)) -> bool {
        let now = Instant::now();
        let mut rates = self.rates.lock().unwrap_or_else(|e| e.into_inner());
        if rates.len() >= BUCKETS && !rates.contains_key(&who) {
            rates.retain(|_, bucket| bucket.idle_for(now) < Duration::from_secs(15));
            if rates.len() >= BUCKETS { return false; }
        }
        rates.entry(who).or_insert_with(|| Bucket::full(burst, now)).take(burst, per_second, now)
    }

    pub fn device_may(&self, device: &str) -> bool { self.may(format!("device {device}"), DEVICE_RATE) }

    /// A place for one more feed of this phone, given back when it ends.
    pub fn sit(&self, device: &str) -> Option<Seat> {
        let mut feeds = self.feeds.lock().unwrap_or_else(|e| e.into_inner());
        let taken = feeds.entry(device.to_owned()).or_default();
        if *taken >= FEEDS_PER_DEVICE { return None; }
        *taken += 1;
        Some(Seat { of: device.to_owned(), all: self.feeds.clone() })
    }
}

/// One of a limited number of places, counted by name.
pub(super) struct Seat { of: String, all: Arc<Mutex<HashMap<String, usize>>> }

impl Drop for Seat {
    fn drop(&mut self) {
        let mut all = self.all.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(taken) = all.get_mut(&self.of) {
            *taken -= 1;
            if *taken == 0 { all.remove(&self.of); }
        }
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |passed| passed.as_millis() as i64)
}

fn refuse(status: StatusCode, error: &'static str) -> Response {
    (status, Json(serde_json::json!({ "error": error }))).into_response()
}

/// The one value of a header. Two of them, or none, is no answer.
fn only<'a>(headers: &'a HeaderMap, name: header::HeaderName) -> Option<&'a str> {
    let mut all = headers.get_all(name).iter();
    let first = all.next()?;
    if all.next().is_some() { return None; }
    first.to_str().ok()
}

const FEED: &str = "/api/feed";

/// Every request passes here first, also those for addresses that don't exist.
async fn guard<D: Desk>(State(shared): State<Arc<Shared<D>>>, ConnectInfo(Peer(peer)): ConnectInfo<Peer>, request: Request, next: Next) -> Response {
    let mut response = check(&shared, peer, request, next).await;
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_SECURITY_POLICY, shared.policy.clone());
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    headers.insert("cross-origin-resource-policy", HeaderValue::from_static("same-origin"));
    headers.entry(header::CACHE_CONTROL).or_insert(HeaderValue::from_static("no-store"));
    response
}

async fn check<D: Desk>(shared: &Arc<Shared<D>>, peer: Option<Ipv4Addr>, request: Request, next: Next) -> Response {
    let Some(peer) = peer else { return refuse(StatusCode::FORBIDDEN, "network") };
    // A page elsewhere whose name was pointed at this PC still sends its own name here.
    let (headers, uri) = (request.headers(), request.uri());
    let named = uri.authority().is_none_or(|authority| authority.as_str() == shared.host);
    if !named || only(headers, header::HOST) != Some(&shared.host) { return refuse(StatusCode::MISDIRECTED_REQUEST, "host"); }
    if !shared.may(format!("peer {peer}"), PEER_RATE) { return refuse(StatusCode::TOO_MANY_REQUESTS, "tooMany"); }

    let path = uri.path();
    let reads = matches!(*request.method(), Method::GET | Method::HEAD);
    let origin = headers.contains_key(header::ORIGIN);
    let ours = only(headers, header::ORIGIN) == Some(&shared.origin);
    if !ours && (origin || !reads || path == FEED) { return refuse(StatusCode::FORBIDDEN, "origin"); }

    // Without a token there is only the page itself, pairing, and the feed, which asks for the token in its first message.
    let open = (reads && (shared.asset)(path).is_some()) || (path == "/api/pair" && *request.method() == Method::POST) || (path == FEED && reads);
    if !open {
        let token = only(headers, header::AUTHORIZATION).and_then(|value| value.strip_prefix("Bearer "));
        let Some(device) = token.and_then(|token| shared.owner(token)) else { return refuse(StatusCode::UNAUTHORIZED, "token") };
        if !shared.device_may(&device) { return refuse(StatusCode::TOO_MANY_REQUESTS, "tooMany"); }
    }
    next.run(request).await
}

pub(super) fn router<D: Desk>(shared: Arc<Shared<D>>) -> Router {
    Router::new()
        .route("/api/pair", post(pair::<D>))
        .route("/api/library", get(library::<D>))
        .route("/api/catalog", get(catalog::<D>))
        .route("/api/games/{id}", get(game::<D>))
        .route("/api/art/{id}", get(art::<D>))
        .route("/api/installs", get(installs::<D>).post(install::<D>))
        .route("/api/installs/{id}/pause", post(pause::<D>))
        .route("/api/installs/{id}/resume", post(resume::<D>))
        .route("/api/installs/{id}/cancel", post(cancel::<D>))
        .route(FEED, get(live::<D>))
        .fallback(page::<D>)
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .layer(middleware::from_fn_with_state(shared.clone(), guard::<D>))
        .with_state(shared)
}

/// Runs until `stop` says so. Phones get a short while to hear it, then the port is free again.
pub(super) async fn run<D: Desk>(listener: TcpListener, shared: Arc<Shared<D>>) {
    let mut stop = shared.stop.clone();
    let mut late = shared.stop.clone();
    let service = router(shared).into_make_service_with_connect_info::<Peer>();
    let serving = axum::serve(Door { listener, peers: Arc::default() }, service)
        .with_graceful_shutdown(async move { let _ = stop.wait_for(|stop| *stop).await; });
    tokio::select! {
        _ = serving => {}
        _ = async { let _ = late.wait_for(|stop| *stop).await; tokio::time::sleep(Duration::from_secs(1)).await; } => {}
    }
}

// ---------------------------------------------------------------- the door

/// Where a request comes from. None: not an address a phone at home can have.
#[derive(Clone, Copy)]
pub(super) struct Peer(Option<Ipv4Addr>);

/// Closes on anyone from outside the home network before reading a byte, and never lets one address take every place.
struct Door { listener: TcpListener, peers: Arc<Mutex<HashMap<String, usize>>> }

fn at_home(address: SocketAddr) -> Option<Ipv4Addr> {
    match address.ip() {
        IpAddr::V4(ip) if private(ip) || ip.is_loopback() => Some(ip),
        _ => None,
    }
}

impl Door {
    fn admit(&self, ip: Ipv4Addr) -> Option<Seat> {
        let mut peers = self.peers.lock().unwrap_or_else(|e| e.into_inner());
        if peers.values().sum::<usize>() >= CONNECTIONS { return None; }
        let taken = peers.entry(ip.to_string()).or_default();
        if *taken >= CONNECTIONS_PER_PEER { return None; }
        *taken += 1;
        Some(Seat { of: ip.to_string(), all: self.peers.clone() })
    }
}

impl Listener for Door {
    type Io = Visit;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Visit, SocketAddr) {
        loop {
            let (stream, address) = match self.listener.accept().await {
                Ok(visitor) => visitor,
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
            };
            let Some(seat) = at_home(address).and_then(|ip| self.admit(ip)) else { continue };
            let _ = stream.set_nodelay(true);
            return (Visit { stream, idle: Box::pin(tokio::time::sleep(IDLE)), _seat: seat }, address);
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> { self.listener.local_addr() }
}

impl Connected<IncomingStream<'_, Door>> for Peer {
    fn connect_info(stream: IncomingStream<'_, Door>) -> Self { Self(at_home(*stream.remote_addr())) }
}

/// One connection. axum has no time limit of its own, and half a request must not hold a place for ever.
struct Visit { stream: TcpStream, idle: Pin<Box<tokio::time::Sleep>>, _seat: Seat }

impl Visit {
    fn moved(&mut self) { self.idle.as_mut().reset(tokio::time::Instant::now() + IDLE); }

    fn waited(&mut self, context: &mut Context<'_>) -> bool { self.idle.as_mut().poll(context).is_ready() }
}

impl AsyncRead for Visit {
    fn poll_read(mut self: Pin<&mut Self>, context: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let answer = Pin::new(&mut self.stream).poll_read(context, buffer);
        if answer.is_ready() { self.moved(); } else if self.waited(context) { return Poll::Ready(Err(io::ErrorKind::TimedOut.into())); }
        answer
    }
}

impl AsyncWrite for Visit {
    fn poll_write(mut self: Pin<&mut Self>, context: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        let answer = Pin::new(&mut self.stream).poll_write(context, bytes);
        if answer.is_ready() { self.moved(); } else if self.waited(context) { return Poll::Ready(Err(io::ErrorKind::TimedOut.into())); }
        answer
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> { Pin::new(&mut self.stream).poll_flush(context) }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> { Pin::new(&mut self.stream).poll_shutdown(context) }
}

// ---------------------------------------------------------------- the routes

#[derive(Deserialize)]
struct Hello {
    #[serde(flatten)]
    proof: Proof,
    #[serde(default)]
    name: String,
}

#[derive(Serialize)]
struct Welcome { token: String, device: Named }

#[derive(Serialize)]
struct Named { id: String, name: String }

async fn pair<D: Desk>(State(shared): State<Arc<Shared<D>>>, Json(hello): Json<Hello>) -> Response {
    let settings = &shared.gate.settings;
    // Looked at first, so a full list does not use up the code on show.
    match settings.full() {
        Ok(false) => {}
        Ok(true) => return refuse(StatusCode::CONFLICT, "full"),
        Err(_) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, "failed"),
    }
    let refusal = {
        let mut pairing = shared.gate.pairing.lock().unwrap_or_else(|e| e.into_inner());
        pairing.redeem(&hello.proof, Instant::now()).err().map(|refusal| {
            let code = (refusal == Refusal::Replaced).then(|| pairing.code().map(str::to_owned)).flatten();
            (refusal, code)
        })
    };
    if let Some((refusal, code)) = refusal {
        if code.is_some() { shared.desk.pairing_changed(code); }
        return match refusal {
            Refusal::Expired => refuse(StatusCode::GONE, "expired"),
            Refusal::Wrong => refuse(StatusCode::FORBIDDEN, "wrong"),
            Refusal::Replaced => refuse(StatusCode::FORBIDDEN, "replaced"),
            Refusal::TooMany => refuse(StatusCode::TOO_MANY_REQUESTS, "tooMany"),
        };
    }
    let Ok((device, token)) = pairing::new_device(&hello.name, now_ms()) else { return refuse(StatusCode::INTERNAL_SERVER_ERROR, "failed") };
    let welcome = Welcome { token, device: Named { id: device.id.clone(), name: device.name.clone() } };
    match settings.add(device) {
        Ok(true) => {
            shared.desk.pairing_changed(None);
            Json(welcome).into_response()
        }
        Ok(false) => refuse(StatusCode::CONFLICT, "full"),
        Err(_) => refuse(StatusCode::INTERNAL_SERVER_ERROR, "failed"),
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Search { query: String, genre: Option<String>, page: usize }

/// One page of the games whose name has every word of the search.
fn page_of(games: &[PhoneGame], search: &Search) -> Vec<PhoneGame> {
    let query: String = search.query.chars().take(QUERY_CHARS).collect::<String>().to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    games.iter()
        .filter(|game| words.is_empty() || { let name = game.name.to_lowercase(); words.iter().all(|word| name.contains(word)) })
        .skip(search.page.saturating_mul(PAGE)).take(PAGE).cloned().collect()
}

async fn library<D: Desk>(State(shared): State<Arc<Shared<D>>>, Query(search): Query<Search>) -> Json<Vec<PhoneGame>> {
    Json(page_of(&shared.desk.library().await, &search))
}

async fn catalog<D: Desk>(State(shared): State<Arc<Shared<D>>>, Query(search): Query<Search>) -> Json<Vec<PhoneGame>> {
    Json(page_of(&shared.desk.catalog(search.genre.clone()).await, &search))
}

async fn game<D: Desk>(State(shared): State<Arc<Shared<D>>>, Path(id): Path<String>) -> Response {
    match shared.desk.game(id).await {
        Some(game) => Json(game).into_response(),
        None => refuse(StatusCode::NOT_FOUND, "missing"),
    }
}

async fn art<D: Desk>(State(shared): State<Arc<Shared<D>>>, Path(id): Path<String>) -> Response {
    match shared.desk.art(id).await {
        Some((bytes, kind)) => ([(header::CONTENT_TYPE, kind), (header::CACHE_CONTROL, "private, max-age=3600")], bytes).into_response(),
        None => refuse(StatusCode::NOT_FOUND, "missing"),
    }
}

async fn installs<D: Desk>(State(shared): State<Arc<Shared<D>>>) -> Json<Vec<PhoneInstall>> { Json(shared.desk.installs().await) }

/// Only the game: folder, language and everything else are the PC's defaults, and extra fields are an error.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wanted { id: String }

fn done(answer: Result<(), Refused>) -> Response {
    match answer {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(Refused::Missing) => refuse(StatusCode::NOT_FOUND, "missing"),
        Err(Refused::NotAllowed) => refuse(StatusCode::FORBIDDEN, "notAllowed"),
        Err(Refused::Failed) => refuse(StatusCode::CONFLICT, "failed"),
    }
}

async fn install<D: Desk>(State(shared): State<Arc<Shared<D>>>, Json(wanted): Json<Wanted>) -> Response { done(shared.desk.install(wanted.id).await) }

async fn pause<D: Desk>(State(shared): State<Arc<Shared<D>>>, Path(id): Path<String>) -> Response { done(shared.desk.step(id, Step::Pause).await) }

async fn resume<D: Desk>(State(shared): State<Arc<Shared<D>>>, Path(id): Path<String>) -> Response { done(shared.desk.step(id, Step::Resume).await) }

async fn cancel<D: Desk>(State(shared): State<Arc<Shared<D>>>, Path(id): Path<String>) -> Response { done(shared.desk.step(id, Step::Cancel).await) }

async fn live<D: Desk>(State(shared): State<Arc<Shared<D>>>, upgrade: WebSocketUpgrade) -> Response {
    upgrade.max_message_size(4096).max_frame_size(4096).on_upgrade(move |socket| feed::serve(socket, shared))
}

async fn page<D: Desk>(State(shared): State<Arc<Shared<D>>>, request: Request) -> Response {
    let reads = matches!(*request.method(), Method::GET | Method::HEAD);
    match (shared.asset)(request.uri().path()).filter(|_| reads) {
        Some((bytes, kind)) => ([(header::CONTENT_TYPE, kind)], Body::from(bytes)).into_response(),
        None => refuse(StatusCode::NOT_FOUND, "missing"),
    }
}

#[cfg(test)]
#[path = "server_tests.rs"]
mod tests;
