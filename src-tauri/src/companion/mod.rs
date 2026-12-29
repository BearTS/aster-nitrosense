//! The phone companion: a small page Aster serves on the home network, for paired phones to see the library
//! and to start, pause and cancel installs. Off until the player turns it on.
//!
//! What a phone can ask is the `Desk` trait (desk.rs), and nothing else. The traffic is plain HTTP: Settings says so.

mod desk;
mod feed;
mod firewall;
mod library;
mod pairing;
mod server;
mod settings;

pub(crate) use desk::Transfer;
use feed::Feed;
use firewall::{Change, Reach};
use library::AppDesk;
use pairing::Pairing;
use serde::Serialize;
use server::{Gate, Shared, PORT};
use settings::Settings;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Listener, Manager};
use tokio::sync::{broadcast, watch};

/// The phone's page (src/companion), built by `npm run build`.
static PAGE: include_dir::Dir<'static> = include_dir::include_dir!("$CARGO_MANIFEST_DIR/../dist-companion");
/// How soon a network Windows now calls public closes the server.
const LOOK_EVERY: Duration = Duration::from_secs(5);
/// Rows a slow phone may fall behind before it starts again from a snapshot.
const BACKLOG: usize = 256;

pub(crate) struct Companion {
    running: Mutex<Option<Running>>,
    feed: broadcast::Sender<Feed>,
    gate: Arc<Gate>,
    desk: AppDesk,
    problem: Mutex<Option<Problem>>,
    /// Turning it on, off and the regular look at the network take turns.
    turn: tokio::sync::Mutex<()>,
}

struct Running { address: Ipv4Addr, stop: watch::Sender<bool>, task: tauri::async_runtime::JoinHandle<()> }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Problem {
    PublicNetwork,
    /// On: Windows Firewall keeps phones out. Off: the rule is still there.
    Firewall,
    PortInUse,
    /// The chosen address is not on this PC now.
    NoAddress,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanionStatus {
    on: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    address: Option<Ipv4Addr>,
    addresses: Vec<Ipv4Addr>,
    devices: Vec<PairedPhone>,
    #[serde(skip_serializing_if = "Option::is_none")]
    problem: Option<Problem>,
}

/// A device without its token's hash.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PairedPhone { id: String, name: String, paired_at: i64, seen_at: i64 }

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingOffer { url: String, code: String, seconds: u64 }

type Found = Vec<(Ipv4Addr, Option<&'static str>)>;

/// The address to listen on, or why there is none now.
fn decide(chosen: Option<Ipv4Addr>, found: &Found) -> Result<Ipv4Addr, Problem> {
    let address = chosen.filter(|address| server::private(*address)).ok_or(Problem::NoAddress)?;
    let (_, category) = found.iter().find(|(ip, _)| *ip == address).ok_or(Problem::NoAddress)?;
    match category {
        Some("public") => Err(Problem::PublicNetwork),
        // Windows does not file every VPN adapter as a network. A home network it can't name is not trusted.
        None if !server::vpn(address) => Err(Problem::PublicNetwork),
        _ => Ok(address),
    }
}

async fn addresses() -> Found {
    let mut found = tauri::async_runtime::spawn_blocking(crate::network::home_addresses).await.unwrap_or_default();
    found.retain(|(ip, _)| server::private(*ip));
    found
}

async fn firewall_open(address: Ipv4Addr) -> bool {
    tauri::async_runtime::spawn_blocking(move || firewall::open(Reach::of(address))).await.unwrap_or(false)
}

fn asset(path: &str) -> Option<(&'static [u8], &'static str)> {
    let name = match path { "/" => "index.html", _ => path.strip_prefix('/').filter(|name| name.starts_with("assets/"))? };
    let kind = match name.rsplit_once('.')?.1 {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "woff2" => "font/woff2",
        _ => return None,
    };
    Some((PAGE.get_file(name)?.contents(), kind))
}

/// The settings page reads the status again.
fn tell(app: &AppHandle) { let _ = app.emit_to("main", "companion-changed", ()); }

impl Companion {
    fn address(&self) -> Option<Ipv4Addr> { self.running.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|running| running.address) }

    async fn close(&self) {
        let running = self.running.lock().unwrap_or_else(|e| e.into_inner()).take();
        self.gate.pairing.lock().unwrap_or_else(|e| e.into_inner()).withdraw();
        if let Some(running) = running {
            let _ = running.stop.send(true);
            let _ = running.task.await;
            crate::log::info("companion: stopped");
        }
    }

    async fn listen(&self, address: Ipv4Addr) -> Result<(), Problem> {
        // Listening without a rule would have Windows offer one for the whole program, on every network.
        if !firewall_open(address).await { return Err(Problem::Firewall); }
        let bound = SocketAddr::from((address, PORT));
        let listener = tokio::net::TcpListener::bind(bound).await.map_err(|error| {
            crate::log::warn(&format!("companion: port not opened: {error}"));
            if error.kind() == std::io::ErrorKind::AddrNotAvailable { Problem::NoAddress } else { Problem::PortInUse }
        })?;
        let (stop, stopped) = watch::channel(false);
        let shared = Shared::new(self.desk.clone(), self.gate.clone(), self.feed.clone(), stopped, bound, asset);
        let task = tauri::async_runtime::spawn(server::run(listener, shared));
        *self.running.lock().unwrap_or_else(|e| e.into_inner()) = Some(Running { address, stop, task });
        crate::log::info("companion: listening");
        Ok(())
    }

    /// Brings the server in line with the settings and the network. The caller holds `turn`.
    async fn settle(&self, app: &AppHandle) {
        let Ok(saved) = self.gate.settings.get() else { return };
        let before = (self.address(), *self.problem.lock().unwrap_or_else(|e| e.into_inner()));
        let mut problem = None;
        if saved.on {
            match decide(saved.address, &addresses().await) {
                Ok(address) if self.address() == Some(address) => {}
                Ok(address) => {
                    self.close().await;
                    problem = self.listen(address).await.err();
                }
                Err(why) => {
                    self.close().await;
                    problem = Some(why);
                }
            }
        } else if self.address().is_some() { self.close().await; }
        *self.problem.lock().unwrap_or_else(|e| e.into_inner()) = problem;
        if before != (self.address(), problem) { tell(app); }
    }

    async fn status(&self) -> Result<CompanionStatus, String> {
        let saved = self.gate.settings.get()?;
        let found = addresses().await;
        let mut problem = *self.problem.lock().unwrap_or_else(|e| e.into_inner());
        if !saved.on { problem = tauri::async_runtime::spawn_blocking(firewall::present).await.unwrap_or(false).then_some(Problem::Firewall); }
        Ok(CompanionStatus {
            on: saved.on, url: self.address().map(|address| format!("http://{address}:{PORT}/")), address: saved.address,
            addresses: found.into_iter().map(|(ip, _)| ip).collect(), problem,
            devices: saved.devices.into_iter().map(|device| PairedPhone { id: device.id, name: device.name, paired_at: device.paired_at, seen_at: device.seen_at }).collect(),
        })
    }

    fn library_changed(&self) {
        self.desk.changed();
        let _ = self.feed.send(Feed::Library);
    }
}

/// Called once at startup. `live` is false in an isolated copy, which never listens by itself.
pub(crate) fn start(app: &AppHandle, live: bool) {
    let file = app.state::<crate::store::AppState>().dir().join(settings::FILE);
    app.manage(Companion {
        running: Mutex::default(), feed: broadcast::channel(BACKLOG).0, desk: AppDesk::new(app.clone()), problem: Mutex::default(), turn: Default::default(),
        gate: Arc::new(Gate { settings: Settings::new(file), pairing: Mutex::new(Pairing::new(Instant::now())) }),
    });
    if !live { return; }
    for event in ["linked-library-refreshed", "game-uninstalled", "custom-store-installed"] {
        let handle = app.clone();
        app.listen_any(event, move |_| handle.state::<Companion>().library_changed());
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            let companion = app.state::<Companion>();
            {
                let _turn = companion.turn.lock().await;
                companion.settle(&app).await;
            }
            tokio::time::sleep(LOOK_EVERY).await;
        }
    });
}

/// Aster is closing: phones are told, and nobody waits for them.
pub(crate) fn stop(app: &AppHandle) {
    let Some(companion) = app.try_state::<Companion>() else { return };
    let running = companion.running.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(running) = running { let _ = running.stop.send(true); }
}

/// Every transfer row passes here (install.rs) with its locks held: this only hands it on.
pub(crate) fn progress(app: &AppHandle, event: &crate::install::ProgressEvent) {
    let Some(companion) = app.try_state::<Companion>() else { return };
    if companion.feed.receiver_count() == 0 { return; }
    let transfer = event.for_phone();
    let done = transfer.state == "done";
    let _ = companion.feed.send(Feed::Progress(transfer));
    if done { companion.library_changed(); }
}

pub(crate) fn firewall_from_command_line() { firewall::from_command_line(); }

pub(crate) fn leave() { firewall::leave(); }

#[tauri::command]
pub async fn companion_status(app: AppHandle) -> Result<CompanionStatus, String> { app.state::<Companion>().status().await }

#[tauri::command]
pub async fn companion_enable(app: AppHandle, on: bool, address: Option<String>) -> Result<CompanionStatus, String> {
    let companion = app.state::<Companion>();
    let _turn = companion.turn.lock().await;
    if on {
        let found = addresses().await;
        let saved = companion.gate.settings.get()?;
        let asked = address.map(|address| address.parse::<Ipv4Addr>()).transpose().map_err(|_| "This address is not on this PC")?;
        let known = |address: &Ipv4Addr| found.iter().any(|(ip, _)| ip == address);
        let chosen = match asked {
            Some(address) => Some(address).filter(known).ok_or("This address is not on this PC")?,
            None => saved.address.filter(known).or_else(|| found.iter().find(|(ip, _)| decide(Some(*ip), &found).is_ok()).or(found.first()).map(|(ip, _)| *ip))
                .ok_or("Connect this PC to your home network first")?,
        };
        companion.gate.settings.switch(true, Some(chosen))?;
        if decide(Some(chosen), &found).is_ok() && !firewall_open(chosen).await {
            // Declined: it stays on and says what is missing.
            let opened = tauri::async_runtime::spawn_blocking(move || firewall::change(Change::Open(Reach::of(chosen)))).await;
            if let Ok(Err(error)) = opened { crate::log::warn(&format!("companion: firewall rule not added: {error}")); }
        }
        companion.settle(&app).await;
    } else {
        companion.gate.settings.switch(false, None)?;
        companion.settle(&app).await;
        let closed = tauri::async_runtime::spawn_blocking(|| if firewall::present() { firewall::change(Change::Close) } else { Ok(()) }).await;
        if let Ok(Err(error)) = closed { crate::log::warn(&format!("companion: firewall rule not removed: {error}")); }
    }
    companion.status().await
}

/// A new QR code and six digits; the ones before stop working.
#[tauri::command(async)]
pub fn companion_pair(app: AppHandle) -> Result<PairingOffer, String> {
    let companion = app.state::<Companion>();
    let address = companion.address().ok_or("Turn on the phone companion first")?;
    if companion.gate.settings.full()? { return Err("Remove a phone before pairing another one".into()); }
    let shown = companion.gate.pairing.lock().unwrap_or_else(|e| e.into_inner()).offer(Instant::now())?;
    // After the #, the secret stays in the phone's browser until the page sends it.
    Ok(PairingOffer { url: format!("http://{address}:{PORT}/#pair={}", shown.secret), code: shown.code, seconds: pairing::OFFER_LASTS.as_secs() })
}

/// The dialog closed: its code stops working at once.
#[tauri::command(async)]
pub fn companion_pair_end(app: AppHandle) {
    app.state::<Companion>().gate.pairing.lock().unwrap_or_else(|e| e.into_inner()).withdraw();
}

#[tauri::command]
pub async fn companion_revoke(app: AppHandle, device: String) -> Result<CompanionStatus, String> {
    let companion = app.state::<Companion>();
    companion.gate.settings.revoke(&device)?;
    let _ = companion.feed.send(Feed::Revoked(device));
    companion.status().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_listens_only_on_a_chosen_address_of_a_private_network() {
        let ip = |text: &str| text.parse::<Ipv4Addr>().unwrap();
        let found: Found = vec![(ip("192.168.1.5"), Some("private")), (ip("10.0.0.5"), Some("public")), (ip("172.16.0.5"), None), (ip("100.64.0.5"), None), (ip("8.8.8.8"), Some("private"))];
        assert_eq!(decide(Some(ip("192.168.1.5")), &found), Ok(ip("192.168.1.5")));
        assert_eq!(decide(Some(ip("100.64.0.5")), &found), Ok(ip("100.64.0.5")));
        assert_eq!(decide(Some(ip("10.0.0.5")), &found), Err(Problem::PublicNetwork));
        assert_eq!(decide(Some(ip("172.16.0.5")), &found), Err(Problem::PublicNetwork));
        for missing in [None, Some(ip("192.168.1.6")), Some(ip("0.0.0.0")), Some(ip("8.8.8.8"))] { assert_eq!(decide(missing, &found), Err(Problem::NoAddress)); }
    }

    #[test]
    fn the_page_serves_its_own_files_only() {
        assert!(asset("/").is_some());
        for path in ["", "/index.html", "/assets/", "/assets/../index.html", "/../Cargo.toml", "/assets/nothing.js"] { assert!(asset(path).is_none(), "{path}"); }
    }
}
