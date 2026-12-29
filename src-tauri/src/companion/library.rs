//! Aster's side of the desk: the library, covers and installs, through the same functions the window uses.

use super::desk::{Desk, PhoneGame, PhoneGamePage, PhoneInstall, Refused, Step, Transfer};
use crate::model::Game;
use crate::store::AppState;
use crate::{art_thumbs, install, steam_install, store_game_operations};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};

/// Reading the library copies it whole: requests close together share one copy.
const FRESH: Duration = Duration::from_secs(3);
const COVER_EDGE: u32 = 384;
const COVERS_TRIED: usize = 3;
/// Game pages can wait for a store's server.
const PAGE_WITHIN: Duration = Duration::from_secs(20);
const COVER_WITHIN: Duration = Duration::from_secs(45);

struct Known { game: PhoneGame, covers: Vec<String>, managed: bool }

struct Copy {
    taken: Instant,
    games: Arc<Vec<PhoneGame>>,
    known: HashMap<String, Known>,
    /// Hidden games stay hidden, their downloads included.
    hidden: Vec<String>,
}

#[derive(Clone)]
pub(super) struct AppDesk { app: AppHandle, copy: Arc<Mutex<Option<Arc<Copy>>>>, reading: Arc<tokio::sync::Mutex<()>> }

impl PhoneGame {
    fn of(game: &Game, can_install: bool) -> Self {
        Self {
            id: game.id.clone(), name: game.name.clone(), source: game.source.clone(), installed: game.installed,
            can_install: can_install && !game.installed, size_bytes: game.size_bytes, playtime_minutes: game.playtime_minutes,
        }
    }
}

/// Which stores Aster can install from by itself now. The others would open a program on the PC.
struct Ready { app: AppHandle, stores: HashMap<String, bool> }

impl Ready {
    fn installs(&mut self, game: &Game) -> bool {
        if game.installed { return false; }
        match game.source.as_str() {
            "steam" => !game.steam_license_revoked && *self.stores.entry("steam".into()).or_insert_with(steam_session),
            "epic" | "gog" | "amazon" | "ubisoft" => {
                let app = &self.app;
                let signed_in = *self.stores.entry(game.source.clone()).or_insert_with(|| store_game_operations::signed_in(app, game));
                signed_in && store_game_operations::installable_with(game, true)
            }
            _ => {
                let state = self.app.state::<AppState>();
                crate::store_product(&state, &game.id).is_some() && crate::partner_listing(&state, &game.id).is_none()
            }
        }
    }
}

#[cfg(windows)]
fn steam_session() -> bool { crate::aurelia_steam::linked() }
#[cfg(not(windows))]
fn steam_session() -> bool { false }

fn read(app: &AppHandle) -> Copy {
    let state = app.state::<AppState>();
    let mut ready = Ready { app: app.clone(), stores: HashMap::new() };
    let (mut games, mut known, mut hidden) = (Vec::new(), HashMap::new(), Vec::new());
    for game in crate::snapshot(&state) {
        if game.is_app() { continue; }
        if game.hidden { hidden.push(game.id); continue; }
        let seen = PhoneGame::of(&game, ready.installs(&game));
        games.push(seen.clone());
        known.insert(game.id, Known { game: seen, covers: [game.art.cover, game.art.square_cover].concat(), managed: game.managed_install });
    }
    Copy { taken: Instant::now(), games: Arc::new(games), known, hidden }
}

/// What a phone may do with a transfer, as the window's own Downloads list has it. Updates are only shown.
fn controls(source: &str, managed: bool, installed: bool, transfer: &Transfer) -> (bool, bool, bool) {
    if transfer.update || installed { return (false, false, false); }
    let state = transfer.state.as_str();
    let waiting = state == "pending" && transfer.queue_position.is_some();
    match source {
        "steam" => (transfer.steam_controls && state == "downloading", transfer.steam_controls && state == "paused", waiting || transfer.steam_cancelable),
        _ if managed || source == "xbox" => (false, managed && state == "paused", matches!(state, "pending" | "downloading" | "installing" | "paused")),
        _ => (false, false, false),
    }
}

impl AppDesk {
    pub fn new(app: AppHandle) -> Self { Self { app, copy: Arc::default(), reading: Arc::default() } }

    /// The next request reads the library again.
    pub fn changed(&self) { *self.copy.lock().unwrap_or_else(|e| e.into_inner()) = None; }

    fn held(&self) -> Option<Arc<Copy>> { self.copy.lock().unwrap_or_else(|e| e.into_inner()).clone() }

    async fn copy(&self) -> Arc<Copy> {
        let fresh = || self.held().filter(|copy| copy.taken.elapsed() < FRESH);
        if let Some(copy) = fresh() { return copy; }
        let _reading = self.reading.lock().await;
        if let Some(copy) = fresh() { return copy; }
        let app = self.app.clone();
        let copy = tauri::async_runtime::spawn_blocking(move || read(&app)).await.map(Arc::new).unwrap_or_else(|_| Arc::new(Copy {
            taken: Instant::now(), games: Arc::default(), known: HashMap::new(), hidden: Vec::new(),
        }));
        *self.copy.lock().unwrap_or_else(|e| e.into_inner()) = Some(copy.clone());
        copy
    }

    fn language(&self) -> String {
        let state = self.app.state::<AppState>();
        let language = state.user.lock().unwrap_or_else(|e| e.into_inner()).settings.language.clone();
        if language.is_empty() { "en".into() } else { language }
    }

    async fn picture(&self, address: &str) -> Option<(Vec<u8>, &'static str)> {
        let path = if address.starts_with("https://") { art_thumbs::remote_file(address).await.ok()? } else {
            let path = PathBuf::from(address);
            if !path.is_absolute() || art_thumbs::mime_for(&path).is_none() { return None; }
            if !art_thumbs::allowed(self.app.asset_protocol_scope(), path.clone()).await { return None; }
            path
        };
        let cache = crate::paths::get().cache().join("art-thumbs");
        let max = art_thumbs::clamp_edge(COVER_EDGE);
        let (kept_path, kept_cache) = (path.clone(), cache.clone());
        let kept = tauri::async_runtime::spawn_blocking(move || art_thumbs::cached(&kept_path, max, &kept_cache)).await.ok()?.ok()?;
        let thumb = match kept {
            Some(thumb) => thumb,
            None => {
                let _slot = art_thumbs::decode_slots().acquire_owned().await.ok()?;
                tauri::async_runtime::spawn_blocking(move || art_thumbs::load_or_make(&path, max, &cache)).await.ok()?.ok()?
            }
        };
        Some((thumb.bytes, thumb.mime))
    }

    fn describe(copy: &Copy, transfer: Transfer) -> Option<PhoneInstall> {
        if copy.hidden.contains(&transfer.id) { return None; }
        let known = copy.known.get(&transfer.id);
        let (can_pause, can_resume, can_cancel) = known.map_or((false, false, false),
            |known| controls(&known.game.source, known.managed, known.game.installed, &transfer));
        Some(PhoneInstall {
            name: known.map(|known| known.game.name.clone()), id: transfer.id, state: transfer.state, percent: transfer.percent,
            downloaded: transfer.downloaded, total: transfer.total, update: transfer.update, queue_position: transfer.queue_position,
            phase: transfer.phase, error_code: transfer.error_code, can_pause, can_resume, can_cancel,
        })
    }

    /// Folder and language as the window's install dialog would suggest them.
    async fn choice(&self, game: &Game) -> Result<Option<store_game_operations::InstallChoice>, String> {
        if !matches!(game.source.as_str(), "steam" | "epic" | "gog" | "amazon" | "ubisoft") { return Ok(None); }
        let options = store_game_operations::options(&self.app, game, &self.language()).await?;
        Ok(Some(store_game_operations::InstallChoice { location: Some(options.location), language: options.language, ..Default::default() }))
    }

    async fn begin(&self, id: &str) -> Result<(), Refused> {
        let failed = |error: String| { crate::log::warn(&format!("companion: {id} not installed: {error}")); Refused::Failed };
        let game = crate::find_game(&self.app.state::<AppState>(), id).ok_or(Refused::Missing)?;
        if let Some(product) = crate::store_product(&self.app.state::<AppState>(), id) {
            // Without a licence Windows would open the Store's own page on the PC.
            let owned = tauri::async_runtime::spawn_blocking(move || install::ownership(&[product]).values().any(|of| of.on_account())).await;
            if !owned.unwrap_or(false) { return Err(Refused::NotAllowed); }
        }
        let choice = self.choice(&game).await.map_err(failed)?;
        let (app, wanted) = (self.app.clone(), id.to_owned());
        tauri::async_runtime::spawn_blocking(move || crate::begin_install(&app, wanted, None, choice)).await
            .map_err(|error| error.to_string()).and_then(|started| started).map_err(failed)?;
        crate::log::info(&format!("companion: {id} installs, asked by a phone"));
        Ok(())
    }

    async fn cancel(&self, id: String, waiting: bool) -> Result<(), String> {
        let app = self.app.clone();
        if !id.starts_with(steam_install::ID_PREFIX) { return crate::cancel_install(app.clone(), app.state(), id).await; }
        // Steam has two ways out, and each is checked again the moment it is used.
        if waiting {
            let ticket = crate::steam_install_withdrawal(app.clone(), id.clone()).await.ok_or("no longer waiting")?;
            return crate::cancel_steam_install(app, id, true, Some(ticket)).await;
        }
        if !crate::steam_install_cancelable(app.clone(), id.clone()).await { return Err("not cancelable".into()); }
        crate::cancel_steam_install(app, id, false, None).await
    }
}

impl Desk for AppDesk {
    async fn library(&self) -> Arc<Vec<PhoneGame>> { self.copy().await.games.clone() }

    /// Empty until Aster has a catalog of its own to show.
    async fn catalog(&self, _genre: Option<String>) -> Arc<Vec<PhoneGame>> { Arc::default() }

    async fn game(&self, id: String) -> Option<PhoneGamePage> {
        let game = self.copy().await.known.get(&id)?.game.clone();
        let language = crate::steam_local_stats::steam_language(&self.language()).to_owned();
        let page = crate::details_page(self.app.clone(), self.app.state(), id, Some(language), Arc::new(|_| {}));
        let page = tokio::time::timeout(PAGE_WITHIN, page).await.ok().and_then(Result::ok).flatten();
        let description = page.as_ref().and_then(|page| crate::art::store_description([page.get("description").and_then(|text| text.as_str())]));
        Some(PhoneGamePage { game, description })
    }

    async fn art(&self, id: String) -> Option<(Vec<u8>, &'static str)> {
        let covers = self.copy().await.known.get(&id)?.covers.clone();
        let first = async {
            for address in covers.iter().take(COVERS_TRIED) {
                if let Some(picture) = self.picture(address).await { return Some(picture); }
            }
            None
        };
        tokio::time::timeout(COVER_WITHIN, first).await.ok().flatten()
    }

    async fn installs(&self) -> Vec<PhoneInstall> {
        let copy = self.copy().await;
        let rows = crate::installs(self.app.clone()).await.unwrap_or_default();
        rows.iter().filter_map(|event| Self::describe(&copy, event.for_phone())).collect()
    }

    async fn row(&self, transfer: Transfer) -> Option<PhoneInstall> {
        // Progress comes many times a second: any copy will do that knows the game.
        let copy = match self.held().filter(|copy| copy.known.contains_key(&transfer.id) || copy.hidden.contains(&transfer.id)) {
            Some(copy) => copy,
            None => self.copy().await,
        };
        Self::describe(&copy, transfer)
    }

    async fn install(&self, id: String) -> Result<(), Refused> {
        // What the phone was shown may be old: the library is read again before anything starts.
        self.changed();
        let allowed = self.copy().await.known.get(&id).ok_or(Refused::Missing)?.game.can_install;
        if !allowed { return Err(Refused::NotAllowed); }
        if self.installs().await.iter().any(|row| row.id == id && row.state != "paused") { return Ok(()); }
        self.begin(&id).await
    }

    async fn step(&self, id: String, step: Step) -> Result<(), Refused> {
        let row = self.installs().await.into_iter().find(|row| row.id == id).ok_or(Refused::Missing)?;
        let allowed = match step { Step::Pause => row.can_pause, Step::Resume => row.can_resume, Step::Cancel => row.can_cancel };
        if !allowed { return Err(Refused::NotAllowed); }
        let app = self.app.clone();
        let done = match step {
            // For Steam, stopping keeps what is downloaded: the window calls it a pause as well.
            Step::Pause => crate::cancel_install(app.clone(), app.state(), id.clone()).await,
            Step::Resume if id.starts_with(steam_install::ID_PREFIX) => crate::resume_steam_transfer(app.state(), id.clone()).await,
            Step::Resume => return self.install(id).await,
            Step::Cancel => self.cancel(id.clone(), row.state == "pending").await,
        };
        done.map_err(|error| { crate::log::warn(&format!("companion: {step:?} of {id}: {error}")); Refused::Failed })
    }

    fn pairing_changed(&self, code: Option<String>) {
        let _ = self.app.emit_to("main", "companion-pairing", serde_json::json!({ "code": code }));
        if code.is_none() { super::tell(&self.app); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_phone_never_sees_folders_or_commands() {
        let game: Game = serde_json::from_value(serde_json::json!({
            "id": "custom:1", "source": "custom", "sourceId": "1", "name": "Hades", "installDir": "C:\\Games\\Hades",
            "launch": { "kind": "exe", "path": "C:\\Games\\Hades\\Hades.exe", "args": ["--secret"], "cwd": "C:\\Games\\Hades" },
            "exeNames": ["Hades.exe"], "steamAppId": null, "lastPlayed": null, "addedAt": null, "sizeBytes": 7, "installed": true,
            "art": { "cover": ["C:\\Art\\cover.jpg"], "hero": [], "logo": [], "icon": [] }, "userTag": "mine",
        })).unwrap();
        let sent = serde_json::to_string(&PhoneGame::of(&game, true)).unwrap();
        assert_eq!(sent, r#"{"id":"custom:1","name":"Hades","source":"custom","installed":true,"canInstall":false,"sizeBytes":7,"playtimeMinutes":0}"#);
    }

    #[test]
    fn a_transfer_offers_only_what_its_store_can_do() {
        let row = |state: &str| Transfer { state: state.into(), ..Default::default() };
        let steam = |state: &str| Transfer { steam_controls: true, steam_cancelable: true, ..row(state) };
        assert_eq!(controls("steam", false, false, &steam("downloading")), (true, false, true));
        assert_eq!(controls("steam", false, false, &steam("paused")), (false, true, true));
        assert_eq!(controls("steam", false, false, &row("downloading")), (false, false, false));
        assert_eq!(controls("steam", false, false, &Transfer { queue_position: Some(1), ..row("pending") }), (false, false, true));
        assert_eq!(controls("epic", true, false, &row("downloading")), (false, false, true));
        assert_eq!(controls("epic", true, false, &row("paused")), (false, true, true));
        assert_eq!(controls("xbox", false, false, &row("downloading")), (false, false, true));
        assert_eq!(controls("ea", false, false, &row("client")), (false, false, false));
        // Updates and installed games: nothing.
        assert_eq!(controls("steam", false, false, &Transfer { update: true, ..steam("downloading") }), (false, false, false));
        assert_eq!(controls("epic", true, true, &row("downloading")), (false, false, false));
    }
}
