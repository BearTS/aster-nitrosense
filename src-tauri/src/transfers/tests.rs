//! Whole downloads against a small server on this PC that can misbehave.
use super::*;
use super::{download::{file, Order}, plan::Segment};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, sync::atomic::AtomicBool, time::Duration};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::{TcpListener, TcpStream}};

const MIB: usize = 1024 * 1024;

fn bytes(size: usize, seed: u8) -> Vec<u8> { (0..size).map(|at| (at / 7) as u8 ^ (at >> 11) as u8 ^ seed).collect() }
fn sha(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }

#[derive(Default)]
struct Behaviour {
    body: Mutex<Vec<u8>>,
    etag: Mutex<String>,
    no_ranges: bool,
    html: bool,
    /// Every connection is cut after this many bytes, while there are cuts left.
    cut_after: usize,
    cuts: AtomicUsize,
    /// Connections above this many at once get a 429.
    most: usize,
    /// Another file from this many bytes on.
    change_after: usize,
    /// The first path answers with a redirect to this address.
    redirect: Mutex<Option<String>>,
    /// Pause between pieces, so a test has time to act.
    slow: bool,
    open: AtomicUsize,
    peak: AtomicUsize,
    sent: AtomicUsize,
    refused: AtomicUsize,
    changed: AtomicBool,
    secrets: Mutex<BTreeSet<String>>,
    /// Where each range asked for begins, without the probes.
    starts: Mutex<Vec<usize>>,
}

struct Server { behaviour: Arc<Behaviour>, address: String, task: tokio::task::JoinHandle<()> }
impl Drop for Server { fn drop(&mut self) { self.task.abort(); } }

impl Server {
    async fn start(body: Vec<u8>, change: impl FnOnce(&mut Behaviour)) -> Self {
        let mut behaviour = Behaviour { body: Mutex::new(body), etag: Mutex::new("\"one\"".into()), most: usize::MAX, change_after: usize::MAX, ..Default::default() };
        change(&mut behaviour);
        let behaviour = Arc::new(behaviour);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let shared = behaviour.clone();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve(shared.clone(), stream));
            }
        });
        Self { behaviour, address, task }
    }
    fn url(&self, path: &str) -> Url { Url::parse(&format!("{}/{path}", self.address)).unwrap() }
}

struct Open<'a>(&'a Behaviour);
impl Drop for Open<'_> { fn drop(&mut self) { self.0.open.fetch_sub(1, Ordering::SeqCst); } }

async fn serve(behaviour: Arc<Behaviour>, mut stream: TcpStream) {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        if stream.read_exact(&mut byte).await.is_err() { return; }
        head.push(byte[0]);
    }
    let head = String::from_utf8(head).unwrap();
    let header = |name: &str| head.lines().find_map(|line| line.split_once(": ").filter(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.to_owned()));
    if let Some(secret) = header("x-secret") { behaviour.secrets.lock().unwrap().insert(format!("{} {secret}", head.split(' ').nth(1).unwrap())); }
    let respond = |status: &str, extra: String| format!("HTTP/1.1 {status}\r\nConnection: close\r\n{extra}\r\n");
    let redirect = behaviour.redirect.lock().unwrap().clone().filter(|_| head.starts_with("GET /first"));
    if let Some(to) = redirect {
        let _ = stream.write_all(respond("302 Found", format!("Location: {to}\r\nContent-Length: 0\r\n")).as_bytes()).await;
        return;
    }
    let probe = header("range").as_deref() == Some("bytes=0-0");
    let _open = (!probe).then(|| { behaviour.open.fetch_add(1, Ordering::SeqCst); Open(&behaviour) });
    let mut open = behaviour.open.load(Ordering::SeqCst);
    if !probe && open > behaviour.most {
        behaviour.refused.fetch_add(1, Ordering::SeqCst);
        let _ = stream.write_all(respond("429 Too Many Requests", "Retry-After: 0\r\nContent-Length: 0\r\n".into()).as_bytes()).await;
        return;
    }
    if !probe {
        // A line the client just closed is only noticed at its next write.
        if behaviour.slow && behaviour.most == usize::MAX {
            tokio::time::sleep(Duration::from_millis(100)).await;
            open = behaviour.open.load(Ordering::SeqCst);
        }
        behaviour.peak.fetch_max(open, Ordering::SeqCst);
    }
    let (body, etag) = (behaviour.body.lock().unwrap().clone(), behaviour.etag.lock().unwrap().clone());
    let fresh = header("if-range").is_none_or(|tag| tag == etag);
    let range = header("range").filter(|_| fresh && !behaviour.no_ranges).and_then(|range| {
        let (first, last) = range.strip_prefix("bytes=")?.split_once('-')?;
        Some((first.parse::<usize>().ok()?, last.parse::<usize>().ok()?.min(body.len() - 1)))
    });
    if !probe { behaviour.starts.lock().unwrap().push(range.map_or(0, |(first, _)| first)); }
    let kind = if behaviour.html { "text/html; charset=utf-8" } else { "application/octet-stream" };
    let common = format!("Content-Type: {kind}\r\nETag: {etag}\r\nContent-Disposition: attachment; filename=\"game.zip\"\r\n");
    let (status, part) = match range {
        Some((first, last)) => (respond("206 Partial Content", format!("{common}Content-Range: bytes {first}-{last}/{}\r\nContent-Length: {}\r\n", body.len(), last + 1 - first)), &body[first..=last]),
        None => (respond("200 OK", format!("{common}Content-Length: {}\r\n", body.len())), &body[..]),
    };
    if stream.write_all(status.as_bytes()).await.is_err() { return; }
    let mut here = 0;
    for piece in part.chunks(64 * 1024) {
        if !probe && behaviour.cut_after > 0 && here >= behaviour.cut_after
            && behaviour.cuts.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| left.checked_sub(1)).is_ok() { return; }
        if behaviour.slow { tokio::time::sleep(Duration::from_millis(15)).await; }
        if stream.write_all(piece).await.is_err() { return; }
        here += piece.len();
        let sent = behaviour.sent.fetch_add(piece.len(), Ordering::SeqCst) + piece.len();
        if sent >= behaviour.change_after && !behaviour.changed.swap(true, Ordering::SeqCst) {
            let size = body.len();
            *behaviour.body.lock().unwrap() = bytes(size, 99);
            *behaviour.etag.lock().unwrap() = "\"two\"".into();
            return;
        }
    }
    let _ = stream.shutdown().await;
}

struct Folder(PathBuf);
impl Folder {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("aster-transfer-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Self(dir)
    }
    fn names(&self) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(&self.0).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }
}
impl Drop for Folder { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); } }

struct Job<'a> { sources: Vec<Url>, folder: &'a Folder, sha256: Option<String>, size: Option<u64>, connections: usize, free: u64, headers: HeaderMap }

impl<'a> Job<'a> {
    fn new(server: &Server, folder: &'a Folder) -> Self {
        Self { sources: vec![server.url("game.zip")], folder, sha256: None, size: None, connections: 4, free: u64::MAX, headers: HeaderMap::new() }
    }
    async fn run(&self, control: &Control, progress: &(dyn Fn(State, u64, u64) + Sync)) -> Result<Option<Finished>, Failure> {
        let order = Order { sources: &self.sources, folder: &self.folder.0, sha256: self.sha256.as_deref(), size: self.size, headers: &self.headers,
            connections: self.connections, control, free_space: &|_| Some(self.free), progress };
        tokio::time::timeout(Duration::from_secs(60), file(&order)).await.expect("the download never ended")
    }
    async fn done(&self) -> Result<Finished, Failure> { self.run(&Control::new(), &|_, _, _| {}).await.map(|done| done.expect("nobody stopped it")) }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_large_file_comes_over_several_connections() {
    let body = bytes(40 * MIB + 123, 0);
    let (server, folder) = (Server::start(body.clone(), |server| server.slow = true).await, Folder::new("parallel"));
    let job = Job { sha256: Some(sha(&body)), size: Some(body.len() as u64), ..Job::new(&server, &folder) };
    let seen = Mutex::new((0, false));
    let done = job.run(&Control::new(), &|state, done, _| {
        let mut seen = seen.lock().unwrap();
        if state == State::Downloading { assert!(done >= seen.0); seen.0 = done; } else { seen.1 = true; }
    }).await.unwrap().unwrap();
    assert_eq!((done.name.as_str(), done.bytes), ("game.zip", body.len() as u64));
    assert_eq!(std::fs::read(done.path).unwrap(), body);
    assert_eq!(server.behaviour.peak.load(Ordering::SeqCst), 4);
    assert_eq!(*seen.lock().unwrap(), (body.len() as u64, true));
    assert_eq!(folder.names(), ["game.zip"], "no working files stay");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_without_ranges_gets_one_connection() {
    let body = bytes(20 * MIB, 1);
    let (server, folder) = (Server::start(body.clone(), |server| server.no_ranges = true).await, Folder::new("plain"));
    let done = Job::new(&server, &folder).done().await.unwrap();
    assert_eq!(std::fs::read(done.path).unwrap(), body);
    assert_eq!(server.behaviour.peak.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_weak_tag_does_not_allow_parts() {
    let body = bytes(20 * MIB, 1);
    let (server, folder) = (Server::start(body.clone(), |server| server.etag = Mutex::new("W/\"one\"".into())).await, Folder::new("weak"));
    assert_eq!(std::fs::read(Job::new(&server, &folder).done().await.unwrap().path).unwrap(), body);
    assert_eq!(server.behaviour.peak.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn dropped_lines_go_on_where_they_were() {
    let body = bytes(24 * MIB, 2);
    let (server, folder) = (Server::start(body.clone(), |server| { server.cut_after = 3 * MIB; server.cuts = AtomicUsize::new(4); }).await, Folder::new("drops"));
    let done = Job { sha256: Some(sha(&body)), connections: 2, ..Job::new(&server, &folder) }.done().await.unwrap();
    assert_eq!(std::fs::read(done.path).unwrap(), body);
    let sent = server.behaviour.sent.load(Ordering::SeqCst);
    assert!(sent < body.len() + 12 * MIB, "{sent} bytes for {}", body.len());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_that_says_429_gets_fewer_connections() {
    let body = bytes(64 * MIB, 3);
    let (server, folder) = (Server::start(body.clone(), |server| { server.most = 2; server.slow = true; }).await, Folder::new("throttle"));
    let done = Job { connections: 8, ..Job::new(&server, &folder) }.done().await.unwrap();
    assert_eq!(std::fs::read(done.path).unwrap(), body);
    let refused = server.behaviour.refused.load(Ordering::SeqCst);
    assert!((1..=20).contains(&refused), "{refused} refusals");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_changes_is_started_again_once() {
    let body = bytes(32 * MIB, 4);
    let (server, folder) = (Server::start(body, |server| server.change_after = 8 * MIB).await, Folder::new("changes"));
    let done = Job::new(&server, &folder).done().await.unwrap();
    assert!(std::fs::read(done.path).unwrap() == bytes(32 * MIB, 99), "only bytes of the new file");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_web_page_is_refused() {
    let (server, folder) = (Server::start(b"<!doctype html>".to_vec(), |server| server.html = true).await, Folder::new("html"));
    assert!(Job::new(&server, &folder).done().await.unwrap_err().is(Code::TransferWebPage));
    assert!(folder.names().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_damaged_mirror_gives_way_to_the_next() {
    let good = bytes(9 * MIB, 5);
    let (bad, server, folder) = (Server::start(bytes(9 * MIB, 6), |_| {}).await, Server::start(good.clone(), |_| {}).await, Folder::new("mirror"));
    let mut job = Job { sha256: Some(sha(&good)), ..Job::new(&bad, &folder) };
    assert!(job.done().await.unwrap_err().is(Code::TransferChecksum));
    assert!(folder.names().is_empty(), "a damaged file is not kept");
    job.sources.push(server.url("game.zip"));
    assert_eq!(std::fs::read(job.done().await.unwrap().path).unwrap(), good);
}

#[tokio::test(flavor = "multi_thread")]
async fn another_size_than_promised_and_a_full_drive_stop_before_the_first_byte() {
    let (server, folder) = (Server::start(bytes(9 * MIB, 5), |_| {}).await, Folder::new("room"));
    assert!(Job { size: Some(5), ..Job::new(&server, &folder) }.done().await.unwrap_err().is(Code::TransferChecksum));
    let short = 9 * MIB as u64 + 256 * MIB as u64 - 1;
    assert!(Job { free: short, ..Job::new(&server, &folder) }.done().await.unwrap_err().is(Code::TransferNoSpace));
    assert!(Job { free: short + 1, ..Job::new(&server, &folder) }.done().await.is_ok());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pause_keeps_the_part_and_goes_on_from_it() {
    let body = bytes(32 * MIB, 7);
    let (server, folder) = (Server::start(body.clone(), |server| server.slow = true).await, Folder::new("pause"));
    let job = Job { sha256: Some(sha(&body)), ..Job::new(&server, &folder) };
    let control = Control::new();
    let stopped = job.run(&control, &|_, done, _| if done > 8 * MIB as u64 { control.send(Signal::Pause) }).await.unwrap();
    assert!(stopped.is_none() && control.signal() == Signal::Pause);
    let had = kept(&folder.0) as usize;
    assert!(had > 8 * MIB && had < body.len(), "{had}");
    let before = server.behaviour.sent.load(Ordering::SeqCst);
    assert_eq!(std::fs::read(job.done().await.unwrap().path).unwrap(), body);
    let again = server.behaviour.sent.load(Ordering::SeqCst) - before;
    assert!(again <= body.len() - had + 2 * MIB, "{again} bytes for the {} left", body.len() - had);
}

/// After a crash the journal is behind the file: what it does not claim is downloaded again, wrong bytes and all.
#[tokio::test(flavor = "multi_thread")]
async fn bytes_the_journal_does_not_claim_are_not_trusted() {
    let body = bytes(20 * MIB, 8);
    let (server, folder) = (Server::start(body.clone(), |_| {}).await, Folder::new("crash"));
    let job = Job::new(&server, &folder);
    std::fs::create_dir_all(&folder.0).unwrap();
    let part = folder.0.join(download::PART);
    let mut half = body.clone();
    half[6 * MIB..].fill(0xee);
    std::fs::write(&part, half).unwrap();
    let segments = vec![Segment { start: 0, end: 12 * MIB as u64, written: 6 * MIB as u64 }, Segment { start: 12 * MIB as u64, end: 20 * MIB as u64, written: 0 }];
    journal::Journal::new(job.sources[0].as_str(), "\"one\"", body.len() as u64, segments).save(&part).unwrap();
    assert_eq!(std::fs::read(job.done().await.unwrap().path).unwrap(), body);
    let starts = server.behaviour.starts.lock().unwrap().clone();
    assert!(starts.contains(&(6 * MIB)) && starts.iter().all(|start| *start >= 6 * MIB), "the first part was not asked for again: {starts:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finished_file_is_used_again_when_its_checksum_fits() {
    let body = bytes(9 * MIB, 9);
    let (server, folder) = (Server::start(body.clone(), |_| {}).await, Folder::new("again"));
    let job = Job { sha256: Some(sha(&body)), size: Some(body.len() as u64), ..Job::new(&server, &folder) };
    job.done().await.unwrap();
    let before = server.behaviour.sent.load(Ordering::SeqCst);
    job.done().await.unwrap();
    assert_eq!(server.behaviour.sent.load(Ordering::SeqCst), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn headers_stay_with_the_first_host_and_redirects_are_checked() {
    let body = bytes(MIB, 10);
    let (cdn, folder) = (Server::start(body.clone(), |_| {}).await, Folder::new("redirect"));
    let first = Server::start(Vec::new(), |server| server.redirect = Mutex::new(Some(cdn.url("file").into()))).await;
    let headers = HeaderMap::from_iter([(reqwest::header::HeaderName::from_static("x-secret"), "token".parse().unwrap())]);
    let job = Job { sources: vec![first.url("first")], headers, ..Job::new(&first, &folder) };
    assert_eq!(std::fs::read(job.done().await.unwrap().path).unwrap(), body);
    assert_eq!(first.behaviour.secrets.lock().unwrap().len(), 1);
    assert!(cdn.behaviour.secrets.lock().unwrap().is_empty());

    let other = Folder::new("downgrade");
    *first.behaviour.redirect.lock().unwrap() = Some("http://example.org/file".into());
    assert!(Job { sources: vec![first.url("first")], ..Job::new(&first, &other) }.done().await.unwrap_err().is(Code::TransferNetwork));
}

#[tokio::test(flavor = "multi_thread")]
async fn transfers_wait_for_a_place_and_can_be_cancelled_there() {
    let body = bytes(MIB, 11);
    let server = Server::start(body, |server| server.slow = true).await;
    PARALLEL.store(1, Ordering::Relaxed);
    let folders = [Folder::new("first-in-line"), Folder::new("second-in-line")];
    let controls = [Arc::new(Control::new()), Arc::new(Control::new())];
    let place = AtomicUsize::new(0);
    let request = |index: usize| Request { id: format!("test:{index}"), sources: vec![server.url("game.zip")], folder: folders[index].0.clone(),
        sha256: None, size: None, headers: HeaderMap::new() };
    let first = transfer(request(0), 0.0, controls[0].clone(), |_| {});
    let second = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        transfer(request(1), 0.0, controls[1].clone(), |tick| {
            place.store(tick.queue_position, Ordering::SeqCst);
            controls[1].send(Signal::Cancel);
        }).await
    };
    let (first, second) = tokio::join!(first, second);
    assert!(matches!(first.unwrap(), Outcome::Done(..)));
    assert!(matches!(second.unwrap(), Outcome::Cancelled) && place.load(Ordering::SeqCst) == 1 && !folders[1].0.exists());
    assert!(queue().get("test:0").is_none() && queue().get("test:1").is_none());
    PARALLEL.store(3, Ordering::Relaxed);
}

#[test]
fn settings_stay_within_their_limits() {
    let settings = TransferSettings { connections: 0, parallel: 200, limit_bytes_per_second: Some(1), seed_ratio: f32::NAN }.checked();
    assert_eq!(settings, TransferSettings { connections: 1, parallel: 10, limit_bytes_per_second: Some(16 * 1024), seed_ratio: 1.0 });
    assert_eq!(TransferSettings { connections: 99, limit_bytes_per_second: Some(0), ..Default::default() }.checked(), TransferSettings { connections: 32, ..Default::default() });
}

#[test]
fn a_pause_can_become_a_cancel_but_not_the_reverse() {
    let control = Control::new();
    control.send(Signal::Pause);
    control.send(Signal::Cancel);
    control.send(Signal::Pause);
    assert_eq!(control.signal(), Signal::Cancel);
}
