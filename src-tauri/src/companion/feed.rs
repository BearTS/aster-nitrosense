//! Live progress for paired phones over a WebSocket.

use super::desk::{Desk, PhoneInstall, Transfer};
use super::server::Shared;
use axum::extract::ws::{Message, WebSocket};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::broadcast::error::RecvError;

/// Four messages a second for each install at most.
const STEP: Duration = Duration::from_millis(250);
const HELLO_WITHIN: Duration = Duration::from_secs(3);
const PING_EVERY: Duration = Duration::from_secs(20);
/// Three pings without any answer: the phone is gone.
const SILENT_FOR: Duration = Duration::from_secs(65);
const SEND_WITHIN: Duration = Duration::from_secs(10);
const LIBRARY_STEP: Duration = Duration::from_secs(2);

/// What goes out to every connection. A slow one loses the oldest and starts again from a snapshot.
#[derive(Clone)]
pub(crate) enum Feed {
    Progress(Transfer),
    Library,
    /// A phone was removed: only its own connections end.
    Revoked(String),
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum FromPhone { Hello { token: String }, Snapshot }

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum ToPhone<'a> {
    Snapshot { installs: &'a [PhoneInstall] },
    Progress { install: &'a PhoneInstall },
    Library,
    Bye { reason: &'static str },
}

async fn send(socket: &mut WebSocket, message: ToPhone<'_>) -> Result<(), ()> {
    let text = serde_json::to_string(&message).map_err(|_| ())?;
    give(socket, Message::Text(text.into())).await
}

/// A phone that stops reading must not hold its connection here for ever.
async fn give(socket: &mut WebSocket, message: Message) -> Result<(), ()> {
    tokio::time::timeout(SEND_WITHIN, socket.send(message)).await.map_err(|_| ())?.map_err(|_| ())
}

/// Spaces out one install's rows. Only the newest one waits, so the last state always arrives.
#[derive(Default)]
struct Pace { sent: HashMap<String, Instant>, held: HashMap<String, PhoneInstall> }

impl Pace {
    fn offer(&mut self, row: PhoneInstall, now: Instant) -> Option<PhoneInstall> {
        if self.sent.get(&row.id).is_some_and(|at| now.duration_since(*at) < STEP) {
            self.held.insert(row.id.clone(), row);
            return None;
        }
        self.held.remove(&row.id);
        self.sent.insert(row.id.clone(), now);
        Some(row)
    }

    fn due(&mut self, now: Instant) -> Vec<PhoneInstall> {
        self.sent.retain(|id, at| self.held.contains_key(id) || now.duration_since(*at) < STEP);
        let ready: Vec<String> = self.held.keys().filter(|id| self.sent.get(*id).is_none_or(|at| now.duration_since(*at) >= STEP)).cloned().collect();
        ready.into_iter().filter_map(|id| self.held.remove(&id).and_then(|row| self.offer(row, now))).collect()
    }
}

/// The token comes in the first message: a browser can't put it in a WebSocket's headers, and an address is no place for it.
async fn hello<D: Desk>(socket: &mut WebSocket, shared: &Shared<D>) -> Option<String> {
    let first = tokio::time::timeout(HELLO_WITHIN, socket.recv()).await.ok()??.ok()?;
    let Message::Text(text) = first else { return None };
    let FromPhone::Hello { token } = serde_json::from_str(&text).ok()? else { return None };
    shared.owner(&token)
}

pub(super) async fn serve<D: Desk>(mut socket: WebSocket, shared: Arc<Shared<D>>) {
    let mut stop = shared.stop.clone();
    let device = tokio::select! {
        device = hello(&mut socket, &shared) => device,
        _ = stop.changed() => None,
    };
    if let Some(device) = device {
        if let Some(_seat) = shared.sit(&device) {
            let reason = tokio::select! {
                reason = follow(&mut socket, &shared, &device) => reason,
                // The server going away ends every wait, a slow send included.
                _ = async { while !*stop.borrow_and_update() { if stop.changed().await.is_err() { break; } } } => Some("stopping"),
            };
            if let Some(reason) = reason { let _ = send(&mut socket, ToPhone::Bye { reason }).await; }
        }
    }
    let _ = give(&mut socket, Message::Close(None)).await;
}

/// Until the phone leaves (None) or has to go (why).
async fn follow<D: Desk>(socket: &mut WebSocket, shared: &Shared<D>, device: &str) -> Option<&'static str> {
    // Listening comes before the snapshot, so nothing falls between the two.
    let mut feed = shared.feed.subscribe();
    if !shared.gate.settings.paired(device) { return Some("revoked"); }
    snapshot(socket, shared).await.ok()?;
    let mut pace = Pace::default();
    let mut beat = tokio::time::interval(STEP);
    beat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let (mut heard, mut pinged) = (Instant::now(), Instant::now());
    let (mut library, mut library_sent) = (false, None::<Instant>);
    loop {
        tokio::select! {
            event = feed.recv() => match event {
                Ok(Feed::Progress(transfer)) => {
                    let Some(row) = shared.desk.row(transfer).await else { continue };
                    if let Some(row) = pace.offer(row, Instant::now()) { send(socket, ToPhone::Progress { install: &row }).await.ok()?; }
                }
                Ok(Feed::Library) => library = true,
                Ok(Feed::Revoked(id)) => if id == device { return Some("revoked"); },
                Err(RecvError::Lagged(_)) => {
                    // The removal of this very phone may be among what was lost.
                    if !shared.gate.settings.paired(device) { return Some("revoked"); }
                    pace = Pace::default();
                    library = true;
                    snapshot(socket, shared).await.ok()?;
                }
                Err(RecvError::Closed) => return Some("stopping"),
            },
            message = socket.recv() => {
                let message = message?.ok()?;
                heard = Instant::now();
                match message {
                    Message::Close(_) => return None,
                    Message::Text(text) if matches!(serde_json::from_str(&text), Ok(FromPhone::Snapshot)) && shared.device_may(device) => {
                        pace = Pace::default();
                        snapshot(socket, shared).await.ok()?;
                    }
                    _ => {}
                }
            }
            _ = beat.tick() => {
                let now = Instant::now();
                for row in pace.due(now) { send(socket, ToPhone::Progress { install: &row }).await.ok()?; }
                if library && library_sent.is_none_or(|at| now.duration_since(at) >= LIBRARY_STEP) {
                    (library, library_sent) = (false, Some(now));
                    send(socket, ToPhone::Library).await.ok()?;
                }
                if now.duration_since(heard) >= SILENT_FOR { return None; }
                if now.duration_since(pinged) >= PING_EVERY {
                    pinged = now;
                    give(socket, Message::Ping(Default::default())).await.ok()?;
                }
            }
        }
    }
}

async fn snapshot<D: Desk>(socket: &mut WebSocket, shared: &Shared<D>) -> Result<(), ()> {
    let installs = shared.desk.installs().await;
    send(socket, ToPhone::Snapshot { installs: &installs }).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, percent: f32) -> PhoneInstall {
        PhoneInstall { id: id.into(), name: None, state: "downloading".into(), percent, downloaded: 0, total: 0, update: false,
            queue_position: None, phase: None, error_code: None, can_pause: false, can_resume: false, can_cancel: false }
    }

    #[test]
    fn an_install_reports_four_times_a_second_and_never_loses_the_last_row() {
        let (mut pace, start) = (Pace::default(), Instant::now());
        let mut sent = Vec::new();
        for step in 0..100_u32 {
            let now = start + Duration::from_millis(u64::from(step) * 10);
            sent.extend(pace.offer(row("a", step as f32), now));
            sent.extend(pace.due(now));
        }
        assert!(sent.len() <= 4, "{}", sent.len());
        sent.extend(pace.due(start + Duration::from_secs(2)));
        assert_eq!(sent.last().unwrap().percent, 99.0);
        assert!(pace.due(start + Duration::from_secs(3)).is_empty());
        assert!(pace.sent.is_empty() && pace.held.is_empty());
    }

    #[test]
    fn installs_do_not_wait_for_each_other() {
        let (mut pace, now) = (Pace::default(), Instant::now());
        assert!(pace.offer(row("a", 1.0), now).is_some());
        assert!(pace.offer(row("b", 1.0), now).is_some());
        assert!(pace.offer(row("a", 2.0), now).is_none());
    }
}
