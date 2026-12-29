//! Files Aster downloads itself: one queue for every feature that needs one, over HTTP or BitTorrent.
//!
//! A transfer reports to whoever started it and leaves its part on disk when paused, so the same request goes
//! on from there. What a finished file is for is not known here.
mod download;
mod journal;
mod plan;
mod queue;
mod torrent;
mod worker;

#[cfg(test)]
mod tests;

use std::{path::{Path, PathBuf}, sync::{Arc, Mutex, atomic::{AtomicU8, AtomicUsize, Ordering}}};

use reqwest::{header::HeaderMap, Url};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};
use tokio::sync::{watch, Notify};

pub(crate) use download::Finished;
pub(crate) use torrent::Seed;
use crate::failure::{Code, Failure};
use queue::Queue;

const SETTINGS_FILE: &str = "transfers.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum State { Pending, Downloading, Verifying }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Signal { Run, Pause, Cancel }

/// How the player stops a transfer. The first word counts, except that a pause can become a cancel.
pub(crate) struct Control(watch::Sender<Signal>);

impl Control {
    pub(crate) fn new() -> Self { Self(watch::channel(Signal::Run).0) }
    pub(crate) fn signal(&self) -> Signal { *self.0.borrow() }
    pub(crate) fn send(&self, signal: Signal) {
        self.0.send_if_modified(|now| {
            let changes = *now == Signal::Run || signal == Signal::Cancel;
            if changes { *now = signal; }
            changes
        });
    }
    /// Resolves once the player paused or cancelled.
    pub(crate) async fn stopped(&self) {
        let _ = self.0.subscribe().wait_for(|signal| *signal != Signal::Run).await;
    }
}

pub(crate) struct Request {
    /// The id shown in Activities, e.g. `opencat:<item>`.
    pub id: String,
    /// Mirrors of the same bytes, best first. Magnet links and `.torrent` files are tried after the others.
    pub sources: Vec<Url>,
    /// Working folder, on the target drive.
    pub folder: PathBuf,
    pub sha256: Option<String>,
    pub size: Option<u64>,
    /// Sent to the first host only.
    pub headers: HeaderMap,
}

pub(crate) struct Tick { pub state: State, pub done: u64, pub total: u64, pub queue_position: usize }

pub(crate) enum Outcome {
    /// The file, and the torrent to give back once the file is no longer needed.
    Done(Finished, Option<Seed>),
    Paused,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TransferSettings {
    /// Connections for one file.
    pub connections: u8,
    /// Files at the same time.
    pub parallel: u8,
    pub limit_bytes_per_second: Option<u64>,
    /// How much of a torrent is given back: 1 is as much as was downloaded, 0 stops at once.
    pub seed_ratio: f32,
}

impl Default for TransferSettings {
    fn default() -> Self { Self { connections: 16, parallel: 3, limit_bytes_per_second: None, seed_ratio: 1.0 } }
}

impl TransferSettings {
    fn checked(mut self) -> Self {
        self.connections = self.connections.clamp(1, 32);
        self.parallel = self.parallel.clamp(1, 10);
        self.limit_bytes_per_second = self.limit_bytes_per_second.filter(|limit| *limit > 0).map(|limit| limit.max(16 * 1024));
        self.seed_ratio = if self.seed_ratio.is_finite() { self.seed_ratio.clamp(0.0, 10.0) } else { 1.0 };
        self
    }

    fn read(folder: &Path) -> Self {
        std::fs::read(folder.join(SETTINGS_FILE)).ok().and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok()).unwrap_or_default().checked()
    }

    fn apply(&self) {
        CONNECTIONS.store(self.connections, Ordering::Relaxed);
        PARALLEL.store(self.parallel.into(), Ordering::Relaxed);
        worker::pace::set(self.limit_bytes_per_second);
        // A raised limit lets a waiting transfer start now.
        CHANGED.notify_waiters();
    }
}

static CONNECTIONS: AtomicU8 = AtomicU8::new(16);
static PARALLEL: AtomicUsize = AtomicUsize::new(3);
static QUEUE: Mutex<Queue<Arc<Control>>> = Mutex::new(Queue::new());
static CHANGED: Notify = Notify::const_new();

fn queue() -> std::sync::MutexGuard<'static, Queue<Arc<Control>>> { QUEUE.lock().unwrap_or_else(|error| error.into_inner()) }

/// Takes the transfer out of the queue however it ends.
struct Place(String);
impl Drop for Place {
    fn drop(&mut self) {
        queue().remove(&self.0);
        CHANGED.notify_waiters();
    }
}

/// Waits for a place among the running transfers. False when stopped meanwhile.
async fn turn(id: &str, control: &Control, waiting: impl Fn(usize)) -> bool {
    let mut shown = 0;
    loop {
        // Registered before the queue is looked at, so a change in between is not missed.
        let changed = CHANGED.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        match queue().turn(id, PARALLEL.load(Ordering::Relaxed)) {
            Ok(()) => return control.signal() == Signal::Run,
            Err(place) if place != shown => { shown = place; waiting(place); }
            Err(_) => {}
        }
        tokio::select! {
            biased;
            _ = control.stopped() => return false,
            _ = changed => {}
        }
    }
}

/// Resolves when the transfer ends. `progress` hears of every step until then.
pub(crate) async fn run(app: &AppHandle, request: Request, control: Arc<Control>, progress: impl Fn(Tick) + Send + Sync) -> Result<Outcome, Failure> {
    let settings = TransferSettings::read(app.state::<crate::store::AppState>().dir());
    settings.apply();
    transfer(request, settings.seed_ratio, control, progress).await
}

async fn transfer(request: Request, seed_ratio: f32, control: Arc<Control>, progress: impl Fn(Tick) + Send + Sync) -> Result<Outcome, Failure> {
    if !queue().add(&request.id, control.clone()) {
        return Err(Failure::fixed(Code::StoreGameBusy, crate::install::TRANSFER_BUSY));
    }
    let _place = Place(request.id.clone());
    let report = |state, done, total| progress(Tick { state, done, total, queue_position: 0 });
    let stopped = || match control.signal() { Signal::Pause => Outcome::Paused, _ => Outcome::Cancelled };
    if !turn(&request.id, &control, |place| progress(Tick { state: State::Pending, done: 0, total: request.size.unwrap_or(0), queue_position: place })).await {
        return Ok(stopped());
    }
    let (torrents, files): (Vec<Url>, Vec<Url>) = request.sources.iter().cloned().partition(torrent::is_torrent);
    let order = download::Order { sources: &files, folder: &request.folder, sha256: request.sha256.as_deref(), size: request.size,
        headers: &request.headers, connections: CONNECTIONS.load(Ordering::Relaxed).into(), control: &control,
        free_space: &crate::emulators::emulation_textures::free_space, progress: &report };
    let mut result = download::file(&order).await;
    // A full or read-only drive is no better for the torrent.
    let hopeless = |failure: &Failure| matches!(failure.code, Code::TransferNoSpace | Code::TransferWriteFailed);
    for source in &torrents {
        if !result.as_ref().is_err_and(|failure| !hopeless(failure)) { break; }
        match torrent::file(&order, source, seed_ratio).await {
            Ok(Some((finished, seed))) => return Ok(Outcome::Done(finished, seed)),
            Ok(None) => return Ok(stopped()),
            Err(failure) => {
                crate::failure::warn(failure.code, &format!("transfer: torrent of {}: {failure}", request.id));
                result = Err(failure);
            }
        }
    }
    Ok(match result? { Some(finished) => Outcome::Done(finished, None), None => stopped() })
}

#[tauri::command(async)]
pub fn transfer_pause(id: String) -> Result<(), String> {
    let queue = queue();
    queue.get(&id).ok_or("This download can't be paused now")?.handle.send(Signal::Pause);
    Ok(())
}

#[tauri::command(async)]
pub fn transfer_resume(app: AppHandle, id: String) -> Result<(), String> { crate::managed_games::resume(&app, &id) }

/// Puts a waiting transfer before another one, or last.
#[tauri::command(async)]
pub fn transfer_reorder(id: String, before: Option<String>) -> Result<(), String> {
    if !queue().reorder(&id, before.as_deref()) { return Err("This download is not waiting any more".into()); }
    CHANGED.notify_waiters();
    Ok(())
}

/// The settings now, after saving the new ones when there are any.
#[tauri::command(async)]
pub fn transfer_settings(app: AppHandle, settings: Option<TransferSettings>) -> Result<TransferSettings, String> {
    let state = app.state::<crate::store::AppState>();
    let Some(settings) = settings else { return Ok(TransferSettings::read(state.dir())) };
    let settings = settings.checked();
    let bytes = serde_json::to_vec(&settings).map_err(|error| error.to_string())?;
    crate::store::write_whole(&state.dir().join(SETTINGS_FILE), &bytes).map_err(|_| "Could not save changes")?;
    settings.apply();
    Ok(settings)
}

/// Bytes of an unfinished download already in `folder`.
pub(crate) fn kept(folder: &Path) -> u64 {
    journal::Journal::load(&folder.join(download::PART)).map_or(0, |journal| plan::written(&journal.segments))
}
