//! One file over HTTP: asks what the server can do, keeps the connections busy, checks the result.
use std::{collections::HashMap, fs::{self, File, OpenOptions}, io, path::{Path, PathBuf}, sync::{Arc, LazyLock, Mutex}, time::{Duration, Instant}};

use futures::{stream::FuturesUnordered, StreamExt};
use reqwest::{header::{HeaderMap, ACCEPT_ENCODING, CONTENT_TYPE, ETAG, LAST_MODIFIED, LOCATION, RANGE}, StatusCode, Url};
use sha2::{Digest, Sha256};

use super::{journal::{self, Journal}, plan, worker::{content_range, retry_after, End, Job}, Control, State};
use crate::failure::{Code, Failure};

const NETWORK: &str = "The download was interrupted";
const NO_SPACE: &str = "Not enough free space for this game";
const WEB_PAGE: &str = "The download link opens a web page, not a file";
const CHANGED: &str = "The file changed on the server while it was being downloaded";
const CHECKSUM: &str = "The downloaded file is incomplete or damaged";
const WRITE_FAILED: &str = "Could not write to the game folder";

/// Left free on the drive beside the file itself.
const SPARE: u64 = 256 * 1024 * 1024;
pub(super) const PART: &str = "download.part";

pub(super) fn network(http: Option<u16>) -> Failure {
    let failure = Failure::fixed(Code::TransferNetwork, NETWORK);
    match http { Some(status) => failure.with_http(status), None => failure }
}
pub(super) fn no_space() -> Failure { Failure::fixed(Code::TransferNoSpace, NO_SPACE) }
pub(super) fn checksum() -> Failure { Failure::fixed(Code::TransferChecksum, CHECKSUM) }
pub(super) fn disk<E: std::fmt::Display>(error: E) -> Failure {
    crate::log::warn(&format!("transfer: could not write: {error}"));
    Failure::fixed(Code::TransferWriteFailed, WRITE_FAILED)
}

pub(super) struct Order<'a> {
    pub sources: &'a [Url],
    pub folder: &'a Path,
    pub sha256: Option<&'a str>,
    pub size: Option<u64>,
    pub headers: &'a HeaderMap,
    pub connections: usize,
    pub control: &'a Control,
    pub free_space: &'a (dyn Fn(&Path) -> Option<u64> + Sync),
    pub progress: &'a (dyn Fn(State, u64, u64) + Sync),
}

#[derive(Debug)]
pub(crate) struct Finished { pub path: PathBuf, pub name: String, pub bytes: u64 }

/// Connections a host accepts, for hosts that asked for fewer since Aster started.
static HOSTS: LazyLock<Mutex<HashMap<String, usize>>> = LazyLock::new(Default::default);

fn host(url: &Url) -> String { format!("{}:{}", url.host_str().unwrap_or_default(), url.port_or_known_default().unwrap_or(0)) }
fn host_limit(url: &Url) -> usize { HOSTS.lock().unwrap().get(&host(url)).copied().unwrap_or(usize::MAX) }
fn ask_less(url: &Url, used: usize) {
    let mut hosts = HOSTS.lock().unwrap();
    let limit = hosts.entry(host(url)).or_insert(used.max(1));
    *limit = (used.min(*limit) / 2).max(1);
}

fn client() -> Result<reqwest::Client, Failure> {
    reqwest::Client::builder()
        // Redirects are followed by `probe`, which checks each address and what is sent to it.
        .redirect(reqwest::redirect::Policy::none())
        // Over HTTP/2 every segment would share one connection.
        .http1_only()
        .user_agent(concat!("Aster/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(12))
        .read_timeout(Duration::from_secs(45))
        .build().map_err(|_| network(None))
}

/// What the server said about the file.
struct Probe {
    url: Url,
    headers: HeaderMap,
    size: Option<u64>,
    /// Present only when the file can be downloaded in parts.
    validator: Option<String>,
    name: String,
}

async fn probe(client: &reqwest::Client, source: &Url, headers: &HeaderMap) -> Result<Probe, Failure> {
    let mut waits = [1u64, 3, 8, 15].iter();
    'again: loop {
        let (mut url, mut headers) = (source.clone(), headers.clone());
        for _ in 0..10 {
            if !crate::custom_store::allowed(&url) { return Err(network(None)); }
            let answer = client.get(url.clone()).headers(headers.clone())
                .header(RANGE, "bytes=0-0").header(ACCEPT_ENCODING, "identity").send().await;
            let (status, wait) = match &answer {
                Ok(response) => (Some(response.status()), retry_after(response.headers())),
                Err(_) => (None, None),
            };
            let retry = status.is_none_or(|status| status.is_server_error() || matches!(status.as_u16(), 408 | 429));
            let Some(response) = answer.ok().filter(|_| !retry) else {
                let Some(next) = waits.next() else { return Err(network(status.map(|status| status.as_u16()))) };
                tokio::time::sleep(wait.unwrap_or(Duration::from_secs(*next))).await;
                continue 'again;
            };
            let header = |name| response.headers().get(name).and_then(|value| value.to_str().ok());
            if response.status().is_redirection() {
                let next = header(LOCATION).and_then(|to| url.join(to).ok()).ok_or_else(|| network(None))?;
                // What the first host asked for is nobody else's business.
                if (next.scheme(), host(&next)) != (url.scheme(), host(&url)) { headers.clear(); }
                url = next;
                continue;
            }
            if !response.status().is_success() { return Err(network(Some(response.status().as_u16()))); }
            if header(CONTENT_TYPE).is_some_and(|kind| kind.to_ascii_lowercase().starts_with("text/html")) {
                return Err(Failure::fixed(Code::TransferWebPage, WEB_PAGE));
            }
            // A weak tag does not promise the same bytes.
            let validator = header(ETAG).filter(|tag| !tag.starts_with("W/")).or_else(|| header(LAST_MODIFIED)).map(str::to_owned);
            let range = content_range(response.headers()).filter(|(first, ..)| *first == 0 && response.status() == StatusCode::PARTIAL_CONTENT);
            let name = crate::custom_store::file_name(&response);
            return Ok(match range {
                Some((_, _, size)) => Probe { url, headers, size: Some(size), validator, name },
                None => Probe { url, headers, size: response.content_length().filter(|_| response.status() == StatusCode::OK), validator: None, name },
            });
        }
        return Err(network(None));
    }
}

/// Without this NTFS fills everything before the first far write with zeros, which takes minutes on a large file.
#[cfg(windows)]
fn sparse(file: &File) {
    use std::os::windows::io::AsRawHandle;
    const FSCTL_SET_SPARSE: u32 = 0x0009_00c4;
    let mut returned = 0;
    unsafe {
        windows_sys::Win32::System::IO::DeviceIoControl(file.as_raw_handle(), FSCTL_SET_SPARSE, std::ptr::null(), 0,
            std::ptr::null_mut(), 0, &mut returned, std::ptr::null_mut());
    }
}
#[cfg(not(windows))]
fn sparse(_: &File) {}

fn open(part: &Path, size: u64, fresh: bool) -> io::Result<File> {
    if fresh { journal::remove(part); }
    let file = OpenOptions::new().read(true).write(true).create(fresh).open(part)?;
    if fresh {
        sparse(&file);
        file.set_len(size)?;
    }
    Ok(file)
}

enum Pass { Whole { name: String }, Restart, Stopped }

/// Downloads into `part` until every segment is there. `Restart`: the server's file changed.
async fn pass(order: &Order<'_>, client: &reqwest::Client, source: &Url, part: &Path) -> Result<Pass, Failure> {
    let ask = || async {
        tokio::select! {
            biased;
            _ = order.control.stopped() => Ok(None),
            answer = probe(client, source, order.headers) => answer.map(Some),
        }
    };
    let Some(mut found) = ask().await? else { return Ok(Pass::Stopped) };
    if let (Some(expected), Some(size)) = (order.size, found.size) {
        if expected != size { return Err(checksum()); }
    }
    let size = found.size.filter(|size| *size > 0).or(order.size);
    let kept = match (&found.validator, size) {
        (Some(validator), Some(size)) => Journal::load(part).filter(|journal| journal.continues(source.as_str(), validator, size)),
        _ => None,
    };
    let done = kept.as_ref().map_or(0, |journal| plan::written(&journal.segments));
    if let Some(size) = size {
        if (order.free_space)(order.folder).is_some_and(|free| free < (size - done.min(size)).saturating_add(SPARE)) { return Err(no_space()); }
    }
    let fresh = kept.is_none();
    let segments = match (kept, &found.validator, size) {
        (Some(journal), ..) => journal.segments,
        (None, Some(_), Some(size)) => plan::split(size, plan::connections(size, order.connections, host_limit(&found.url))),
        // One connection from the first byte to the last.
        _ => vec![plan::Segment { start: 0, end: size.unwrap_or(u64::MAX), written: 0 }],
    };
    let file = {
        let (part, length) = (part.to_owned(), found.validator.as_ref().and(size).unwrap_or(0));
        tauri::async_runtime::spawn_blocking(move || open(&part, length, fresh)).await.map_err(disk)?.map_err(disk)?
    };
    let mut job = Job { client: client.clone(), url: found.url.clone(), headers: found.headers.clone(), validator: found.validator.clone(),
        file: Arc::new(file), plan: Mutex::new(segments) };
    let mut renewals = 0;
    loop {
        match connect(order, &job, source, size, part).await? {
            Some(End::Done) => return Ok(Pass::Whole { name: found.name }),
            Some(End::Changed) => return Ok(Pass::Restart),
            Some(End::Expired) if renewals < 20 => {
                renewals += 1;
                let Some(again) = ask().await? else { return Ok(Pass::Stopped) };
                if job.validator.is_none() { job.plan.lock().unwrap()[0].written = 0; }
                else if again.validator != found.validator || again.size != found.size { return Ok(Pass::Restart); }
                // The same address refused again is not a link that ran out.
                if again.url == found.url && renewals > 3 { return Err(network(None)); }
                (job.url, job.headers) = (again.url.clone(), again.headers.clone());
                found = again;
            }
            Some(End::Disk) => return Err(disk("a segment")),
            Some(End::Network(status)) => return Err(network(status)),
            Some(End::Expired | End::Throttled(_)) => return Err(network(None)),
            None => return Ok(Pass::Stopped),
        }
    }
}

/// Keeps the connections busy until the file is whole, one of them ends for good, or the player stops (`None`).
async fn connect(order: &Order<'_>, job: &Job, source: &Url, size: Option<u64>, part: &Path) -> Result<Option<End>, Failure> {
    let save = |segments: Vec<plan::Segment>| {
        let journal = job.validator.as_ref().zip(size).map(|(validator, size)| Journal::new(source.as_str(), validator, size, segments));
        let (file, part) = (job.file.clone(), part.to_owned());
        async move {
            let Some(journal) = journal else { return Ok(()) };
            tauri::async_runtime::spawn_blocking(move || { file.sync_data()?; journal.save(&part) }).await.map_err(disk)?.map_err(disk)
        }
    };
    let segments = || job.plan.lock().unwrap().clone();
    let total = size.unwrap_or(0);
    let mut running = FuturesUnordered::new();
    let mut busy: Vec<usize> = Vec::new();
    let mut clock = journal::Clock::start();
    let mut quiet_until = Instant::now();
    let mut throttled = 0;
    let mut tick = tokio::time::interval(Duration::from_millis(200));
    // The journal has to exist before the first byte: a crash in the first second is a crash too.
    save(segments()).await?;
    let end = loop {
        if Instant::now() >= quiet_until {
            let allowed = if job.validator.is_some() { plan::connections(total, order.connections, host_limit(&job.url)) } else { 1 };
            while busy.len() < allowed {
                let next = {
                    let mut plan = job.plan.lock().unwrap();
                    let idle = (0..plan.len()).find(|index| plan[*index].left() > 0 && !busy.contains(index));
                    // Only a file in parts can be cut again.
                    idle.or_else(|| job.validator.as_ref().and_then(|_| plan::steal(&mut plan)))
                };
                let Some(index) = next else { break };
                busy.push(index);
                running.push(async move { (index, job.run(index).await) });
            }
        }
        if busy.is_empty() && segments().iter().all(|segment| segment.left() == 0) { break Some(End::Done); }
        tokio::select! {
            biased;
            _ = order.control.stopped() => break None,
            Some((index, end)) = running.next(), if !busy.is_empty() => {
                match end {
                    End::Done => throttled = 0,
                    End::Throttled(wait) => {
                        throttled += 1;
                        // Every connection of the same moment is refused at once: that is one refusal.
                        if Instant::now() >= quiet_until { ask_less(&job.url, busy.len()); }
                        quiet_until = quiet_until.max(Instant::now() + wait);
                        if throttled > 40 { break Some(End::Network(Some(429))); }
                    }
                    end => break Some(end),
                }
                busy.retain(|other| *other != index);
            }
            _ = tick.tick() => {
                (order.progress)(State::Downloading, plan::written(&segments()), total);
                if clock.due() { save(segments()).await?; }
            }
        }
    };
    drop(running);
    // A write already on its way ends by itself; it is only not counted.
    save(segments()).await?;
    (order.progress)(State::Downloading, plan::written(&segments()), total);
    Ok(end)
}

/// The SHA-256 of a file, or `None` when stopped.
pub(super) async fn digest(path: &Path, control: &Control, progress: &(dyn Fn(u64) + Sync)) -> Result<Option<String>, Failure> {
    let path = path.to_owned();
    let (sender, mut receiver) = tokio::sync::watch::channel(0u64);
    let mut work = tauri::async_runtime::spawn_blocking(move || -> io::Result<String> {
        let mut file = File::open(path)?;
        let mut digest = Sha256::new();
        let (mut buffer, mut done) = (vec![0; 1024 * 1024], 0);
        loop {
            let count = io::Read::read(&mut file, &mut buffer)?;
            if count == 0 { return Ok(format!("{:x}", digest.finalize())); }
            digest.update(&buffer[..count]);
            done += count as u64;
            // Nobody listens any more: the transfer was stopped.
            if sender.send(done).is_err() { return Err(io::ErrorKind::ConnectionAborted.into()); }
        }
    });
    loop {
        tokio::select! {
            biased;
            _ = control.stopped() => return Ok(None),
            result = &mut work => return result.map_err(disk)?.map(Some).map_err(disk),
            _ = tokio::time::sleep(Duration::from_millis(200)) => progress(*receiver.borrow_and_update()),
        }
    }
}

/// The name the file is kept under: the server's when it is harmless.
fn safe_name(name: &str) -> String {
    let single = crate::unpack::inside(name).filter(|path| path.components().count() == 1);
    // The working files of this module and hidden names are not for a server to choose.
    single.map(|path| path.to_string_lossy().into_owned()).filter(|name| !name.starts_with('.') && !name.starts_with(PART))
        .unwrap_or_else(|| "download.bin".into())
}

/// Checks the size and checksum of `path`. `Ok(None)` when stopped.
async fn verified(order: &Order<'_>, path: &Path) -> Result<Option<u64>, Failure> {
    let bytes = fs::metadata(path).map_err(disk)?.len();
    if order.size.is_some_and(|size| size != bytes) { return Err(checksum()); }
    if let Some(expected) = order.sha256 {
        (order.progress)(State::Verifying, 0, bytes);
        let Some(actual) = digest(path, order.control, &|done| (order.progress)(State::Verifying, done, bytes)).await? else { return Ok(None) };
        if !actual.eq_ignore_ascii_case(expected) { return Err(checksum()); }
    }
    Ok(Some(bytes))
}

/// A file downloaded whole by an earlier run that ended before it was used. Only a checksum can tell.
async fn already_here(order: &Order<'_>) -> Option<Finished> {
    order.sha256?;
    let size = order.size?;
    for entry in fs::read_dir(order.folder).ok()?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(PART) || !entry.metadata().is_ok_and(|meta| meta.is_file() && meta.len() == size) { continue; }
        if let Ok(Some(bytes)) = verified(order, &entry.path()).await { return Some(Finished { path: entry.path(), name, bytes }); }
    }
    None
}

async fn from(order: &Order<'_>, client: &reqwest::Client, source: &Url) -> Result<Option<Finished>, Failure> {
    let part = order.folder.join(PART);
    let mut changed = false;
    let name = loop {
        match pass(order, client, source, &part).await? {
            Pass::Whole { name } => break name,
            Pass::Stopped => return Ok(None),
            Pass::Restart if changed => return Err(Failure::fixed(Code::TransferChanged, CHANGED)),
            Pass::Restart => { changed = true; journal::remove(&part); }
        }
    };
    let bytes = match verified(order, &part).await {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Ok(None),
        // Kept, a damaged file would be found whole again at every try.
        Err(failure) => { journal::remove(&part); return Err(failure); }
    };
    let name = safe_name(&name);
    let path = order.folder.join(&name);
    fs::rename(&part, &path).map_err(disk)?;
    journal::remove(&part);
    Ok(Some(Finished { path, name, bytes }))
}

/// Downloads the file from the first source that has it whole. `None` when the player stopped it.
pub(super) async fn file(order: &Order<'_>) -> Result<Option<Finished>, Failure> {
    fs::create_dir_all(order.folder).map_err(disk)?;
    if let Some(finished) = already_here(order).await { return Ok(Some(finished)); }
    let client = client()?;
    let mut failure = network(None);
    for (index, source) in order.sources.iter().enumerate() {
        match from(order, &client, source).await {
            Err(error) if matches!(error.code, Code::TransferNoSpace | Code::TransferWriteFailed) => return Err(error),
            Err(error) => {
                crate::failure::warn(error.code, &format!("transfer: link {} of {}: {error} ({:?})", index + 1, order.sources.len(), error.http));
                failure = error;
            }
            done => return done,
        }
    }
    Err(failure)
}
