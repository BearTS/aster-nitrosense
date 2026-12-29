//! The open catalog: PC games whose licence or publisher lets anyone share them.
//!
//! The list is one index reviewed in public and signed by its maintainers (index.rs). Its address and public key
//! are compiled in, from `ASTER_OPEN_CATALOG_URL` and `ASTER_OPEN_CATALOG_KEY`; without both the tab stays away.
//! The signature is read from the same address with `.minisig` at the end.
//!
//! A game is downloaded, checked against the index's SHA-256, unpacked beside its final place and moved there in
//! one step: `<game folder>\open\<id>` (folder.rs). It then joins the library as a local game.

mod folder;
mod index;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use reqwest::Url;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::custom_store::{body, client, fetch, now, read_json, write_json, Download};
use crate::failure::Code;
use crate::install::{publish, Progress};
use crate::model::{Game, Launch};
use crate::store::{AppState, CustomGame};
use crate::store_game_operations::InstallOptions;
use folder::{Managed, DISK, IN_USE, NOT_OURS};
use index::{Index, Item};

pub(crate) const ID_PREFIX: &str = "opencat:";
const INDEX_URL: Option<&str> = option_env!("ASTER_OPEN_CATALOG_URL");
const INDEX_KEY: Option<&str> = option_env!("ASTER_OPEN_CATALOG_KEY");
const STALE: u64 = 12 * 60 * 60;
const INDEX_LIMIT: u64 = 16 * 1024 * 1024;
const SIGNATURE_LIMIT: u64 = 4 * 1024;

const UNREACHABLE: &str = "Couldn't reach the game list";
const NOT_FOUND: &str = "Game not found";
const CHOOSE_PROGRAM: &str = "Choose the game's program to finish the installation";

/// Held while the list of installed games is read and written back.
static FILES: Mutex<()> = Mutex::new(());
static JOBS: LazyLock<Mutex<HashMap<String, Arc<AtomicBool>>>> = LazyLock::new(Default::default);
static DOWNLOADS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

/// The index as it was signed, so the saved copy is checked again each time it is read.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Saved {
    fetched_at: u64,
    etag: Option<String>,
    index: String,
    signature: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogAnswer {
    games: Vec<Game>,
    /// Catalog id → the library game it was installed as.
    installed: BTreeMap<String, String>,
    /// Installed games the catalog has another version of.
    updates: Vec<String>,
    fetched_at: u64,
    /// Set when the saved copy is shown because the list could not be asked for.
    error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogStatus {
    /// False in a build without the index's address and key.
    available: bool,
    installed: BTreeMap<String, String>,
    updates: Vec<String>,
    /// Downloaded, with the program still to choose.
    waiting: Vec<String>,
}

fn source() -> Option<(Url, &'static str)> {
    Some((Url::parse(INDEX_URL?).ok().filter(|url| url.scheme() == "https")?, INDEX_KEY.filter(|key| !key.is_empty())?))
}

fn data(state: &AppState) -> PathBuf { state.dir().join("open-catalog") }
fn index_file(state: &AppState) -> PathBuf { data(state).join("index.json") }
fn installed_file(state: &AppState) -> PathBuf { data(state).join("installed.json") }
fn game_id(item: &str) -> String { format!("{ID_PREFIX}{item}") }

/// A damaged or altered copy counts as none: it is fetched again.
fn saved(state: &AppState) -> Option<(Saved, Index)> {
    let (_, key) = source()?;
    let saved: Saved = read_json(&index_file(state)).ok().flatten()?;
    let index = index::open(saved.index.as_bytes(), &saved.signature, key).ok()?;
    Some((saved, index))
}

fn item(state: &AppState, id: &str) -> Result<Item, String> {
    let own = id.strip_prefix(ID_PREFIX).ok_or(NOT_FOUND)?;
    saved(state).and_then(|(_, index)| index.items.into_iter().find(|item| item.id == own)).ok_or_else(|| NOT_FOUND.into())
}

fn records(state: &AppState) -> Result<BTreeMap<String, Managed>, String> {
    let _files = FILES.lock().unwrap();
    Ok(read_json(&installed_file(state))?.unwrap_or_default())
}

fn change_records(state: &AppState, change: impl FnOnce(&mut BTreeMap<String, Managed>)) -> Result<(), String> {
    let _files = FILES.lock().unwrap();
    let mut list = read_json(&installed_file(state))?.unwrap_or_default();
    change(&mut list);
    write_json(&installed_file(state), &list)
}

/// The installed games still in the library, and which of them the catalog has another version of.
fn installed(state: &AppState, index: Option<&Index>) -> (BTreeMap<String, String>, Vec<String>) {
    let records = records(state).unwrap_or_default();
    let user = state.user.lock().unwrap();
    let present: HashSet<&str> = user.custom.iter().map(|game| game.id.as_str()).collect();
    let here: BTreeMap<_, _> = records.iter().filter_map(|(item, managed)| {
        let game = managed.game.as_deref().filter(|game| game.strip_prefix("custom:").is_some_and(|id| present.contains(id)))?;
        Some((game_id(item), game.to_owned()))
    }).collect();
    let updates = index.iter().flat_map(|index| &index.items)
        .filter(|item| here.contains_key(&game_id(&item.id)) && records[&item.id].version != item.release.version)
        .map(|item| game_id(&item.id)).collect();
    (here, updates)
}

fn catalog_game(item: &Item) -> Game {
    let mut game = Game::new("opencat", item.id.clone(), item.title.clone(), Launch::Uri { uri: String::new() });
    game.source = "custom".into();
    game.installed = false;
    // Its install asks where to go first, as the other installs Aster does itself.
    game.managed_install = true;
    game.tags = vec!["store".into()];
    game.genres = item.genres.clone();
    game.release_date = Some(item.release.date.clone());
    game.size_bytes = Some(item.release.size);
    game.steam_app_id = item.steam_app_id;
    if let Some(cover) = &item.cover {
        game.art.cover.push(cover.clone());
        game.art.hero.push(cover.clone());
    }
    if let Some(appid) = item.steam_app_id { game.art.extend(&crate::library::steam_cdn_art(appid)); }
    game
}

fn answer(state: &AppState, saved: &Saved, index: &Index, error: Option<String>) -> CatalogAnswer {
    let (installed, updates) = installed(state, Some(index));
    CatalogAnswer { games: index.items.iter().map(catalog_game).collect(), installed, updates, fetched_at: saved.fetched_at, error }
}

/// `None` when the saved copy is still the current one.
async fn fetch_index(url: &Url, key: &str, etag: Option<&str>) -> Result<Option<(Saved, Index)>, String> {
    let web = client()?;
    let mut request = web.get(url.clone());
    if let Some(etag) = etag { request = request.header(reqwest::header::IF_NONE_MATCH, etag); }
    let response = request.send().await.map_err(|_| UNREACHABLE)?;
    if response.status() == reqwest::StatusCode::NOT_MODIFIED { return Ok(None); }
    let response = response.error_for_status().map_err(|_| UNREACHABLE)?;
    let etag = response.headers().get(reqwest::header::ETAG).and_then(|value| value.to_str().ok()).map(str::to_owned);
    let bytes = body(response, INDEX_LIMIT).await.map_err(|_| UNREACHABLE)?;
    let mut beside = url.clone();
    beside.set_path(&format!("{}.minisig", url.path()));
    let response = web.get(beside).send().await.and_then(|response| response.error_for_status()).map_err(|_| UNREACHABLE)?;
    let signature = body(response, SIGNATURE_LIMIT).await.map_err(|_| UNREACHABLE)?;
    let signature = String::from_utf8(signature).map_err(|_| index::NOT_SIGNED)?;
    let index = index::open(&bytes, &signature, key)?;
    let text = String::from_utf8(bytes).map_err(|_| index::NOT_AN_INDEX)?;
    Ok(Some((Saved { fetched_at: now(), etag, index: text, signature }, index)))
}

#[tauri::command(async)]
pub fn open_catalog_status(state: State<'_, AppState>) -> CatalogStatus {
    let index = saved(&state).map(|(_, index)| index);
    let (installed, updates) = installed(&state, index.as_ref());
    let waiting = waiting_records(&state).keys().map(|item| game_id(item)).collect();
    CatalogStatus { available: source().is_some(), installed, updates, waiting }
}

#[tauri::command]
pub async fn open_catalog(app: AppHandle, reload: bool) -> Result<CatalogAnswer, String> {
    let state = app.state::<AppState>();
    let (url, key) = source().ok_or(UNREACHABLE)?;
    let kept = saved(&state);
    if let Some((saved, index)) = &kept {
        if !reload && now().saturating_sub(saved.fetched_at) < STALE { return Ok(answer(&state, saved, index, None)); }
    }
    let etag = kept.as_ref().and_then(|(saved, _)| saved.etag.clone());
    let (fresh, index) = match (fetch_index(&url, key, etag.as_deref()).await, kept) {
        // A signed list from the past could bring back a game taken out since: the newer one stays.
        (Ok(Some((fresh, index))), Some((saved, current))) if index.built_at < current.built_at => {
            crate::log::warn(&format!("open catalog: the list of {} is older than the saved one", index.built_at));
            (Saved { fetched_at: fresh.fetched_at, ..saved }, current)
        }
        (Ok(Some(new)), _) => new,
        (Ok(None), Some((saved, index))) => (Saved { fetched_at: now(), ..saved }, index),
        (Ok(None), None) => return Err(UNREACHABLE.into()),
        (Err(error), Some((saved, index))) => return Ok(answer(&state, &saved, &index, Some(error))),
        (Err(error), None) => return Err(error),
    };
    write_json(&index_file(&state), &fresh)?;
    Ok(answer(&state, &fresh, &index, None))
}

#[tauri::command(async)]
pub fn open_catalog_item(state: State<'_, AppState>, id: String) -> Result<Item, String> { item(&state, &id) }

/// What the install dialog offers: the folder last used, and the download's size.
pub(crate) fn options(app: &AppHandle, id: &str) -> Result<InstallOptions, String> {
    let item = item(&app.state::<AppState>(), id)?;
    Ok(InstallOptions::folder_only(crate::store_game_operations::default_root(app), item.release.size))
}

/// `<root>\open\<id>` → `<root>`.
fn root_of(folder: &Path) -> Option<PathBuf> { folder.parent()?.parent().map(Path::to_path_buf) }

fn is_running(state: &AppState, game: Option<&str>) -> bool {
    game.is_some_and(|game| state.running.lock().unwrap().iter().any(|running| running.id == game))
}

pub(crate) fn start(app: &AppHandle, id: &str, location: Option<String>) -> Result<(), String> {
    let state = app.state::<AppState>();
    let item = item(&state, id)?;
    let before = records(&state)?.remove(&item.id);
    if is_running(&state, before.as_ref().and_then(|managed| managed.game.as_deref())) { return Err(IN_USE.into()); }
    let whole = before.as_ref().filter(|managed| managed.owns_folder());
    // Already downloaded: only the player's choice of the program is missing.
    if whole.is_some_and(|managed| managed.program.is_none() && managed.version == item.release.version) {
        publish(app, waiting_row(id));
        return Ok(());
    }
    let root = match (whole.and_then(|managed| root_of(&managed.folder)), location) {
        (Some(root), _) => root,
        (None, Some(location)) => crate::store_game_operations::checked_root(&location)?,
        (None, None) => crate::store_game_operations::default_root(app),
    };
    let cancelled = {
        let mut jobs = JOBS.lock().unwrap();
        if jobs.contains_key(id) { return Ok(()); }
        let flag = Arc::new(AtomicBool::new(false));
        jobs.insert(id.to_owned(), flag.clone());
        flag
    };
    let (app, id) = (app.clone(), id.to_owned());
    tauri::async_runtime::spawn(async move {
        let result = install(&app, &id, item, root, before, &cancelled).await;
        JOBS.lock().unwrap().remove(&id);
        let mut end = Progress { id: id.clone(), ..Progress::default() };
        match result {
            Ok(Some(true)) => {
                crate::log::info(&format!("open catalog: {id} installed"));
                end.state = "done".into();
                end.percent = 100.0;
            }
            Ok(Some(false)) => end = waiting_row(&id),
            Ok(None) => end.state = "canceled".into(),
            Err(error) => {
                crate::log::warn(&format!("open catalog: {id}: {error}"));
                end.state = "error".into();
                end.error = Some(error);
            }
        }
        publish(&app, end);
    });
    Ok(())
}

/// Removes the download's own folder however the job ends.
struct Staging(PathBuf);
impl Drop for Staging { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

/// `false` when the player still has to choose the program, `None` when they stopped it.
async fn install(app: &AppHandle, id: &str, item: Item, root: PathBuf, before: Option<Managed>, cancelled: &AtomicBool) -> Result<Option<bool>, String> {
    let report = |state: &str, downloaded: u64, total: u64| publish(app, Progress {
        id: id.to_owned(), state: state.into(), downloaded, total,
        percent: if total > 0 { (downloaded as f64 / total as f64 * 100.0) as f32 } else { 0.0 },
        ..Progress::default()
    });
    report("pending", 0, item.release.size);
    let _turn = tokio::select! {
        biased;
        _ = crate::emulation_metadata::wait_for_cancellation(cancelled) => return Ok(None),
        turn = DOWNLOADS.acquire() => turn.map_err(|error| error.to_string())?,
    };
    let games = root.join("open");
    // On the same drive as the game's folder, so the finished files only change name.
    let stage = games.join(".aster-staging").join(&item.id);
    let _ = fs::remove_dir_all(&stage);
    fs::create_dir_all(&stage).map_err(|_| DISK)?;
    let staging = Staging(stage);

    let part = staging.0.join("download.part");
    let mut failure = UNREACHABLE.to_owned();
    let mut name = None;
    for link in &item.release.links {
        let download = Download { url: link.clone(), mirror: false, sha256: Some(item.release.sha256.clone()), size: Some(item.release.size) };
        match fetch(&download, &part, cancelled, &|done, total| report("downloading", done, total)).await {
            Ok(Some(file)) => { name = Some(file); break; }
            Ok(None) => return Ok(None),
            Err(error) => {
                crate::log::warn(&format!("open catalog: {id}: {link}: {error}"));
                failure = if error == crate::custom_store::DISK { DISK.into() } else { error };
            }
        }
    }
    let Some(name) = name else { return Err(failure) };
    report("installing", item.release.size, item.release.size);
    let files = staging.0.join("files");
    let (output, wanted) = (files.clone(), item.clone());
    let last = before.as_ref().and_then(|managed| managed.program.clone());
    let program = tauri::async_runtime::spawn_blocking(move || {
        folder::unpack(&part, &name, &output)?;
        folder::program(&wanted, &output, last.as_deref())
    }).await.map_err(|error| error.to_string())??;
    // From here on the game is put in place and registered as one step: a late Cancel changes nothing.
    if cancelled.load(Ordering::Acquire) { return Ok(None); }
    if is_running(&app.state::<AppState>(), before.as_ref().and_then(|managed| managed.game.as_deref())) { return Err(IN_USE.into()); }

    let mut random = [0u8; 16];
    getrandom::getrandom(&mut random).map_err(|error| error.to_string())?;
    let managed = Managed {
        game: None, folder: games.join(&item.id), program, version: item.release.version.clone(),
        marker: random.iter().map(|byte| format!("{byte:02x}")).collect(), installed_at: crate::model::now(),
    };
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        folder::place(&item, &files, &managed.folder, before.as_ref(), managed.marker.clone(), &staging.0.join("before"))?;
        finish(&app, &item, managed).map(Some)
    }).await.map_err(|error| error.to_string())?
}

/// Writes the record and, when its program is known, adds the game to the library.
fn finish(app: &AppHandle, item: &Item, mut managed: Managed) -> Result<bool, String> {
    let state = app.state::<AppState>();
    let save = |managed: &Managed| change_records(&state, |list| { list.insert(item.id.clone(), managed.clone()); });
    // Before the library: the folder is known as Aster's even if the next step fails.
    save(&managed)?;
    let Some(program) = &managed.program else { return Ok(false) };
    let game = add_to_library(app, item, &managed.folder.join(program))?;
    managed.game = Some(game.clone());
    save(&managed)?;
    let _ = app.emit("open-catalog-installed", serde_json::json!({ "id": game_id(&item.id), "game": game }));
    Ok(true)
}

fn add_to_library(app: &AppHandle, item: &Item, program: &Path) -> Result<String, String> {
    let state = app.state::<AppState>();
    let custom = CustomGame {
        id: format!("opencat-{}", item.id), name: item.title.clone(), path: crate::library::real_path(&program.to_string_lossy()),
        args: Vec::new(), rom_path: None, emulator_profile: None, target: None,
    };
    let game = crate::library::custom_game(&custom);
    let id = game.id.clone();
    // In this order everywhere: the library, then what the player set.
    let mut cache = state.cache.lock().unwrap();
    let mut user = state.user.lock().unwrap();
    let previous = (user.custom.clone(), user.meta.get(&id).cloned());
    user.custom.retain(|entry| entry.id != custom.id);
    user.custom.push(custom);
    let meta = user.meta.entry(id.clone()).or_default();
    if meta.added_at.is_none() { meta.added_at = Some(crate::model::now()); }
    if let Some(cover) = item.cover.as_ref().filter(|_| meta.art.cover.is_empty()) { meta.art.cover.push(cover.clone()); }
    if let Err(error) = state.save_user_checked(&user) {
        user.custom = previous.0;
        match previous.1 { Some(meta) => { user.meta.insert(id, meta); } None => { user.meta.remove(&id); } }
        return Err(error);
    }
    drop(user);
    let folder = game.install_dir.clone();
    cache.library.retain(|entry| entry.id != id);
    cache.library.push(game);
    cache.library.sort_by_cached_key(|game| crate::library::sort_key(&game.name));
    state.save_cache(&cache);
    drop(cache);
    if let Some(folder) = folder { crate::allow_assets(app, &[folder.into()]); }
    Ok(id)
}

fn waiting_row(id: &str) -> Progress {
    Progress { id: id.to_owned(), state: "paused".into(), percent: 100.0, error: Some(CHOOSE_PROGRAM.into()),
        error_code: Code::StoreProgramMissing.published(), ..Progress::default() }
}

fn waiting_records(state: &AppState) -> BTreeMap<String, Managed> {
    let mut list = records(state).unwrap_or_default();
    list.retain(|_, managed| managed.program.is_none() && managed.owns_folder());
    list
}

/// Downloads that wait for the player to choose the program, also after a restart.
pub(crate) fn waiting(app: &AppHandle) -> Vec<Progress> {
    waiting_records(&app.state::<AppState>()).keys().map(|item| waiting_row(&game_id(item))).collect()
}

pub(crate) fn waiting_folder(app: &AppHandle, id: &str) -> Option<String> {
    let managed = waiting_records(&app.state::<AppState>()).remove(id.strip_prefix(ID_PREFIX)?)?;
    Some(managed.folder.to_string_lossy().into_owned())
}

pub(crate) fn choose_program(app: &AppHandle, id: &str, program: &str) -> Result<(), String> {
    let state = app.state::<AppState>();
    let item = item(&state, id)?;
    let mut managed = waiting_records(&state).remove(&item.id).ok_or(NOT_FOUND)?;
    let chosen = crate::folder_import::validate(&crate::folder_import::root(&managed.folder.to_string_lossy())?, Path::new(program))?;
    managed.program = Some(folder::relative(&managed.folder, &chosen)?);
    finish(app, &item, managed)?;
    publish(app, Progress { id: id.to_owned(), state: "done".into(), percent: 100.0, ..Progress::default() });
    Ok(())
}

pub(crate) fn cancel(app: &AppHandle, id: &str) -> Result<(), String> {
    if let Some(flag) = JOBS.lock().unwrap().get(id) { flag.store(true, Ordering::Release); return Ok(()); }
    let state = app.state::<AppState>();
    let own = id.strip_prefix(ID_PREFIX).unwrap_or_default();
    // Canceled instead of choosing the program: the files go too.
    if let Some(managed) = waiting_records(&state).remove(own) {
        fs::remove_dir_all(set_aside(&managed.folder, own)?).map_err(|_| DISK)?;
        change_records(&state, |list| { list.remove(own); })?;
    }
    publish(app, Progress { id: id.to_owned(), state: "canceled".into(), ..Progress::default() });
    Ok(())
}

/// Renamed first: a folder with a program in use is refused whole, not half deleted.
fn set_aside(folder: &Path, item: &str) -> Result<PathBuf, String> {
    let aside = folder.parent().ok_or(DISK)?.join(".aster-staging").join(format!("{item}.removed"));
    let _ = fs::remove_dir_all(&aside);
    if let Some(parent) = aside.parent() { fs::create_dir_all(parent).map_err(|_| DISK)?; }
    fs::rename(folder, &aside).map_err(|_| IN_USE)?;
    Ok(aside)
}

fn record_of(state: &AppState, game: &str) -> Option<(String, Managed)> {
    records(state).ok()?.into_iter().find(|(_, managed)| managed.game.as_deref() == Some(game))
}

pub(crate) fn manages(state: &AppState, game: &str) -> bool { record_of(state, game).is_some() }

pub(crate) async fn uninstall(app: AppHandle, game: String) -> Result<(), String> {
    let (item, managed) = record_of(&app.state::<AppState>(), &game).ok_or(NOT_FOUND)?;
    if JOBS.lock().unwrap().contains_key(&game_id(&item)) { return Err("Wait for the update to finish, or cancel it".into()); }
    // Deleted by hand already: only the entry in the library is left.
    let there = fs::symlink_metadata(&managed.folder).is_ok();
    if there && !managed.owns_folder() { return Err(NOT_OURS.into()); }
    let aside = if there { Some(set_aside(&managed.folder, &item)?) } else { None };
    if let Err(error) = crate::remove_library_entry_and_snapshot(app.clone(), game.clone(), "custom:").await {
        if let Some(aside) = &aside { let _ = fs::rename(aside, &managed.folder); }
        return Err(error);
    }
    change_records(&app.state::<AppState>(), |list| { list.remove(&item); })?;
    if let Some(aside) = aside {
        let _ = tauri::async_runtime::spawn_blocking(move || fs::remove_dir_all(aside)).await;
    }
    let _ = app.emit("game-uninstalled", &game);
    Ok(())
}
