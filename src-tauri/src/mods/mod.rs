//! Mods for a game: browsed on Nexus Mods or taken from an archive the player has, put in the game's folder and
//! taken out again without a trace (deploy.rs).
//!
//! Each game with mods has a folder in Aster's data, with its list and the unpacked mods. The list is saved before the
//! game's folder changes, so a change cut in the middle ends as the player asked at the next launch. While a store
//! moves, updates or checks a game its mods are out, and they come back afterwards.
use std::{collections::{BTreeMap, BTreeSet}, io::Read, path::{Component, Path, PathBuf}, sync::{Mutex, MutexGuard}, time::{Duration, Instant}};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, Manager, Webview};

use crate::{failure::{Code, Failure}, game_guard::{self, Guard}, model::Game, store::AppState};

mod deploy;
mod games;
mod layout;
mod nexus;
pub(crate) mod nexus_page;

use nexus::{Grant, ModFile, ModList, ModPage, NexusUser};

const NOT_FOUND: &str = "Game not found — refresh the library";
const IN_USE: &str = "Close the game first";
const GUARDED: &str = "This game has an anti-cheat: Aster leaves its files alone";
const UNSURE: &str = "Aster can't tell whether this game has an anti-cheat";
const NO_SOURCE: &str = "Nexus Mods has no mods for this game";
const NOT_READ: &str = "The list of this game's mods could not be read";
const NOT_KEPT: &str = "Could not save changes";
const REFUSED: &str = "Windows did not let Aster change this game's folder.";
const NO_SPACE: &str = "Not enough free space for this game";
const GONE: &str = "This mod is no longer in the list";
const BUSY: &str = "This mod is already being installed";
const OWN_INSTALLER: Failure = Failure::fixed(Code::ModsUnpackFailed, "This mod has an installer of its own. Follow the instructions on its page");
const EXTENDER: Failure = Failure::fixed(Code::ModsUnpackFailed, "Script extenders can't be installed from Aster. Follow the instructions on the mod's page");
const DAMAGED: Failure = Failure::fixed(Code::ModsUnpackFailed, "The mod's archive could not be opened");
const INTERRUPTED: Failure = Failure::fixed(Code::ModsNetwork, "The download was interrupted");

/// How long Steam may take to say whether a game has VAC.
const PATIENCE: Duration = Duration::from_secs(6);
const DOWNLOAD_LIMIT: u64 = 64 * 1024 * 1024 * 1024;
const UNPACKED_LIMIT: u64 = 128 * 1024 * 1024 * 1024;
const MOST_FILES: usize = 100_000;
/// Left free on a drive.
const MARGIN: u64 = 256 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InstalledMod {
    /// `nexus:<domain>:<mod>:<file>` or `local:<hash>`.
    pub key: String,
    pub name: String,
    pub version: Option<String>,
    pub enabled: bool,
    /// The later one wins.
    pub order: u32,
    /// From the game's folder.
    pub target: PathBuf,
    pub installed_at: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Kept {
    #[serde(flatten)]
    shown: InstalledMod,
    /// The folder of the archive whose content is deployed.
    strip: PathBuf,
    /// Its place in the game was not confirmed yet.
    waiting: bool,
}

/// The mods of one game.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Shelf {
    id: String,
    /// Where the game was when its files last changed.
    root: PathBuf,
    /// Out of the game while its store changes it.
    parked: bool,
    mods: Vec<Kept>,
}

impl Shelf {
    fn shown(&self) -> Vec<InstalledMod> {
        let mut mods: Vec<_> = self.mods.iter().filter(|one| !one.waiting).map(|one| one.shown.clone()).collect();
        mods.sort_by_key(|one| one.order);
        mods
    }

    fn change(&mut self, change: &ModChange) -> Result<(), &'static str> {
        let one = |mods: &mut Vec<Kept>, key: &str| mods.iter().position(|one| one.shown.key == key).ok_or(GONE);
        match change {
            ModChange::Enable { key } => { let at = one(&mut self.mods, key)?; if self.mods[at].waiting { return Err(GONE); } self.mods[at].shown.enabled = true; }
            ModChange::Disable { key } => { let at = one(&mut self.mods, key)?; self.mods[at].shown.enabled = false; }
            ModChange::Remove { key } => { let at = one(&mut self.mods, key)?; self.mods.remove(at); }
            ModChange::Order { keys } => {
                // Whatever the caller did not name keeps its place after the others.
                let place = |key: &str| keys.iter().position(|known| known == key).unwrap_or(usize::MAX);
                self.mods.sort_by_key(|one| (place(&one.shown.key), one.shown.order));
                for (order, one) in self.mods.iter_mut().enumerate() { one.shown.order = order as u32; }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum ModChange { Enable { key: String }, Disable { key: String }, Remove { key: String }, Order { keys: Vec<String> } }

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum ModInstall {
    Started,
    OpenPage { url: String },
    /// The folders of the game it may belong in, best first. An empty one is the game's own folder.
    ChooseTarget { key: String, name: String, roots: Vec<String> },
}

#[derive(Debug, Serialize)]
pub(crate) struct ModSource {
    provider: &'static str,
    domain: String,
    url: String,
    blocked: Option<&'static str>,
    warn: bool,
    /// Games with a similar name, when none is certain.
    ask: Vec<games::Candidate>,
}

/// One change to a game's folder at a time.
static FILES: Mutex<()> = Mutex::new(());
static JOBS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

fn files() -> MutexGuard<'static, ()> { FILES.lock().unwrap_or_else(|error| error.into_inner()) }

struct Job(String);
impl Job {
    fn start(game: &str, key: &str) -> Result<Self, String> {
        let name = format!("{game}\n{key}");
        if JOBS.lock().unwrap_or_else(|error| error.into_inner()).insert(name.clone()) { Ok(Self(name)) } else { Err(BUSY.into()) }
    }
}
impl Drop for Job { fn drop(&mut self) { JOBS.lock().unwrap_or_else(|error| error.into_inner()).remove(&self.0); } }

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work).await.map_err(|error| error.to_string())?
}

// ---- The list on disk.

fn short(text: &str) -> String { format!("{:x}", Sha256::digest(text.as_bytes()))[..12].to_owned() }

/// A folder's name for anything, still readable.
fn folder_name(text: &str) -> String {
    let plain: String = text.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).take(40).collect();
    format!("{plain}-{}", short(text))
}

fn shelves(data: &Path) -> PathBuf { data.join("mods") }
fn data(app: &AppHandle) -> PathBuf { app.state::<AppState>().dir().to_path_buf() }
fn shelf_of(app: &AppHandle, id: &str) -> PathBuf { shelves(&data(app)).join(folder_name(id)) }

/// An unreadable list is an error: replaced by an empty one, its mods would stay in the game for good.
fn load(dir: &Path) -> Result<Shelf, String> {
    match std::fs::read(dir.join("mods.json")) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| NOT_READ.to_owned()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Shelf::default()),
        Err(_) => Err(NOT_READ.into()),
    }
}

fn save(dir: &Path, shelf: &Shelf) -> Result<(), String> {
    let bytes = serde_json::to_vec(shelf).map_err(|_| NOT_KEPT)?;
    std::fs::create_dir_all(dir).and_then(|()| crate::store::write_whole(&dir.join("mods.json"), &bytes)).map_err(|_| NOT_KEPT.to_owned())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Packed { path: PathBuf, sha256: String }

/// Where a mod is unpacked, with the list of its files.
fn staging(dir: &Path, key: &str) -> PathBuf { dir.join(folder_name(key)) }

fn listed(folder: &Path) -> std::io::Result<Vec<Packed>> {
    let (mut list, mut folders) = (Vec::new(), vec![folder.to_path_buf()]);
    while let Some(next) = folders.pop() {
        for entry in std::fs::read_dir(next)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if crate::optiscaler::link(&entry.path()) { return Err(std::io::ErrorKind::InvalidData.into()); }
            if kind.is_dir() { folders.push(entry.path()); }
            else if kind.is_file() {
                let path = entry.path().strip_prefix(folder).map_err(std::io::Error::other)?.to_path_buf();
                if !deploy::plain(&path) || list.len() >= MOST_FILES { return Err(std::io::ErrorKind::InvalidData.into()); }
                list.push(Packed { sha256: crate::optiscaler::hash(&entry.path())?, path });
            }
        }
    }
    list.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(list)
}

fn packed(dir: &Path, key: &str) -> std::io::Result<Vec<Packed>> { Ok(serde_json::from_slice(&std::fs::read(staging(dir, key).join("index.json"))?)?) }

/// The enabled mods as deploy.rs wants them, the later one last.
fn staged(dir: &Path, shelf: &Shelf) -> std::io::Result<Vec<deploy::StagedMod>> {
    let mut on: Vec<&Kept> = shelf.mods.iter().filter(|one| one.shown.enabled && !one.waiting).collect();
    on.sort_by_key(|one| one.shown.order);
    on.into_iter().map(|one| {
        let root = staging(dir, &one.shown.key).join("files");
        let files = packed(dir, &one.shown.key)?.into_iter().filter_map(|file| {
            let inside = file.path.strip_prefix(&one.strip).ok()?;
            Some(deploy::StagedFile { path: one.shown.target.join(inside), source: root.join(&file.path), sha256: file.sha256 })
        }).collect();
        Ok(deploy::StagedMod { key: one.shown.key.clone(), files })
    }).collect()
}

#[derive(Default)]
struct Told { conflicts: Vec<deploy::Conflict>, changed: Vec<PathBuf> }

/// Makes the game's folder what the list says. After a failure no mod is in it.
fn settle(dir: &Path, shelf: &Shelf, root: &Path) -> Result<Told, Failure> {
    let refused = |error: std::io::Error| {
        crate::failure::warn(Code::ModsDeployFailed, &format!("mods: {} not changed ({:?} {:?})", shelf.id, error.kind(), error.raw_os_error()));
        Failure::fixed(Code::ModsDeployFailed, REFUSED)
    };
    let record = match deploy::read(root).map_err(refused)? {
        Some(record) if record.complete => record,
        Some(_) => { deploy::undo(root).map_err(refused)?; deploy::Record::default() }
        None => deploy::Record::default(),
    };
    let mods = if shelf.parked { Vec::new() } else { staged(dir, shelf).map_err(refused)? };
    let mut plan = deploy::plan(&record, &mods, root).map_err(refused)?;
    let needed = plan.bytes(root);
    if needed > 0 && crate::store_game_operations::free_bytes(root).is_some_and(|free| free < needed + MARGIN) {
        return Err(Failure::fixed(Code::ModsDeployFailed, NO_SPACE));
    }
    let told = Told { conflicts: std::mem::take(&mut plan.conflicts), changed: std::mem::take(&mut plan.changed) };
    deploy::apply(plan, root)?;
    Ok(told)
}

// ---- The game.

fn find(app: &AppHandle, id: &str) -> Option<Game> { crate::find_game(&app.state::<AppState>(), id) }

/// The folder of a game mods can go in. Emulated games, apps and what Windows keeps to itself have none.
fn folder_of(game: &Game) -> Option<PathBuf> {
    if game.is_app() || game.site.is_some() || !game.installed || game.emulation_platform.is_some() || game.source_id.starts_with("emu-") { return None; }
    let root = PathBuf::from(game.install_dir.as_deref()?);
    root.parent()?;
    let sealed = root.components().any(|part| part.as_os_str().eq_ignore_ascii_case("WindowsApps"));
    (!sealed && root.is_absolute()).then_some(root)
}

fn located(app: &AppHandle, id: &str) -> Result<(Game, PathBuf), String> {
    let game = find(app, id).ok_or(NOT_FOUND)?;
    let root = folder_of(&game).filter(|root| root.is_dir()).ok_or(NOT_FOUND)?;
    Ok((game, root))
}

fn running(app: &AppHandle, id: &str) -> bool {
    app.state::<AppState>().running.lock().unwrap_or_else(|error| error.into_inner()).iter().any(|game| game.id == id)
}

fn store_at_work(id: &str) -> bool { crate::library::moving::is_moving(id) || crate::install::updating(id) }

fn free(app: &AppHandle, id: &str) -> Result<(), String> {
    if running(app, id) { return Err(IN_USE.into()); }
    if store_at_work(id) { return Err(crate::install::TRANSFER_BUSY.into()); }
    Ok(())
}

/// `accepted`: the player read the warning for a game nothing certain is known of.
fn permitted(app: &AppHandle, game: &Game, accepted: bool) -> Result<(), String> {
    let guard = game_guard::check(app, game, PATIENCE);
    if guard.allows_mods(accepted) { return Ok(()); }
    Err(if guard == Guard::AntiCheat { GUARDED } else { UNSURE }.into())
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Notice { id: String, conflicts: Vec<String>, changed: Vec<String> }

fn tell(app: &AppHandle, id: &str, told: Told) {
    let show = |path: &Path| path.to_string_lossy().into_owned();
    let notice = Notice { id: id.to_owned(), conflicts: told.conflicts.iter().map(|one| show(&one.path)).collect(), changed: told.changed.iter().map(|path| show(path)).collect() };
    for one in &told.conflicts { crate::log::info(&format!("mods: {id} {} from {}, over {}", show(&one.path), one.winner, one.losers.join(", "))); }
    if !notice.conflicts.is_empty() || !notice.changed.is_empty() { let _ = app.emit("aster-mods-notice", notice); }
}

/// Saves the list and then makes the folder follow it. What does not work is taken back, list and folder.
fn change(app: &AppHandle, id: &str, root: &Path, dir: &Path, before: &Shelf, mut next: Shelf) -> Result<Vec<InstalledMod>, String> {
    next.id = id.to_owned();
    next.root = root.to_path_buf();
    next.parked = false;
    save(dir, &next)?;
    match settle(dir, &next, root) {
        Ok(told) => {
            for gone in before.mods.iter().filter(|one| !next.mods.iter().any(|kept| kept.shown.key == one.shown.key)) {
                let _ = std::fs::remove_dir_all(staging(dir, &gone.shown.key));
            }
            tell(app, id, told);
            Ok(next.shown())
        }
        Err(error) => {
            let mut back = Shelf { id: id.to_owned(), root: root.to_path_buf(), parked: false, ..before.clone() };
            if settle(dir, &back, root).is_err() { for one in &mut back.mods { one.shown.enabled = false; } }
            save(dir, &back)?;
            Err(error.into())
        }
    }
}

// ---- What the page asks.

type Choices = BTreeMap<String, String>;

fn choices(app: &AppHandle) -> (Choices, bool) { crate::store::read_json(&shelves(&data(app)).join("games.json"), Duration::from_millis(500)) }

async fn matched(app: &AppHandle, game: &Game) -> Result<games::Match, String> {
    // Not «no mods»: that answer is kept for a day.
    let list = games::list().await.ok_or(nexus::UNREACHABLE)?;
    let saved = choices(app).0.remove(&game.id);
    // Elsewhere than on Steam the number is itself a match by name.
    Ok(games::resolve(saved.as_deref(), game.steam_app_id.filter(|_| game.source == "steam"), &game.name, &list))
}

async fn domain(app: &AppHandle, id: &str) -> Result<String, String> {
    let game = find(app, id).ok_or(NOT_FOUND)?;
    match matched(app, &game).await? { games::Match::Found(found) => Ok(found.domain), _ => Err(NO_SOURCE.into()) }
}

/// None: no Mods button for this game.
#[tauri::command]
pub(crate) async fn mods_available(app: AppHandle, id: String) -> Result<Option<ModSource>, String> {
    let game = find(&app, &id).ok_or(NOT_FOUND)?;
    if folder_of(&game).is_none() { return Ok(None); }
    let (domain, ask) = match matched(&app, &game).await? {
        games::Match::Found(found) if found.mods > 0 => (found.domain, Vec::new()),
        games::Match::Ask(near) => (String::new(), near),
        _ => return Ok(None),
    };
    let guard = blocking(move || Ok(game_guard::check(&app, &game, PATIENCE))).await?;
    Ok(Some(ModSource {
        provider: "nexus", url: format!("https://www.nexusmods.com/{domain}"), domain, ask,
        blocked: (guard == Guard::AntiCheat).then_some("antiCheat"), warn: guard == Guard::Unknown,
    }))
}

/// The player's answer to «which game is it?». None: none of them.
#[tauri::command]
pub(crate) async fn mods_match(app: AppHandle, id: String, domain: Option<String>) -> Result<(), String> {
    let domain = domain.unwrap_or_default();
    if !domain.is_empty() && !(games::valid(&domain) && games::list().await.is_some_and(|list| list.iter().any(|game| game.domain == domain))) { return Err(NO_SOURCE.into()); }
    find(&app, &id).ok_or(NOT_FOUND)?;
    blocking(move || {
        let _one = files();
        let (mut known, safe) = choices(&app);
        if !safe { return Err(NOT_KEPT.into()); }
        known.insert(id, domain);
        let folder = shelves(&data(&app));
        std::fs::create_dir_all(&folder).map_err(|_| NOT_KEPT)?;
        crate::store::write_whole(&folder.join("games.json"), &serde_json::to_vec(&known).map_err(|_| NOT_KEPT)?).map_err(|_| NOT_KEPT.to_owned())
    }).await
}

#[tauri::command]
pub(crate) async fn mods_browse(app: AppHandle, id: String, list: ModList, page: u32) -> Result<ModPage, String> {
    let domain = domain(&app, &id).await?;
    Ok(nexus::browse(&app, &domain, list, page.min(500)).await?)
}

#[tauri::command]
pub(crate) async fn mod_files(app: AppHandle, id: String, mod_id: u64) -> Result<Vec<ModFile>, String> {
    let domain = domain(&app, &id).await?;
    Ok(nexus::files(&app, &domain, mod_id).await?)
}

#[tauri::command(async)]
pub(crate) fn mods_installed(app: AppHandle, id: String) -> Result<Vec<InstalledMod>, String> { Ok(load(&shelf_of(&app, &id))?.shown()) }

#[tauri::command]
pub(crate) async fn mods_apply(app: AppHandle, id: String, changes: Vec<ModChange>, accept_risk: Option<bool>) -> Result<Vec<InstalledMod>, String> {
    blocking(move || {
        let (game, root) = located(&app, &id)?;
        // Taking mods out is always allowed.
        if changes.iter().any(|change| matches!(change, ModChange::Enable { .. })) { permitted(&app, &game, accept_risk.unwrap_or(false))?; }
        let _one = files();
        free(&app, &id)?;
        let dir = shelf_of(&app, &id);
        let before = load(&dir)?;
        let mut next = before.clone();
        for one in &changes { next.change(one)?; }
        change(&app, &id, &root, &dir, &before, next)
    }).await
}

// ---- Installing.

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Progress<'a> {
    id: &'a str,
    key: &'a str,
    name: &'a str,
    /// downloading, unpacking, choose, error.
    state: &'static str,
    percent: f64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    roots: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn progress(app: &AppHandle, id: &str, key: &str, name: &str, state: &'static str, percent: f64) {
    let _ = app.emit("aster-mods-progress", Progress { id, key, name, state, percent, roots: Vec::new(), error: None });
}

/// Starts at once with Premium. Without it Nexus Mods wants its own page shown, and `nexus_open_page` goes on from there.
#[tauri::command]
pub(crate) async fn mod_install(app: AppHandle, id: String, mod_id: u64, file_id: u64, accept_risk: Option<bool>) -> Result<ModInstall, String> {
    let domain = ready(&app, &id, accept_risk).await?;
    if nexus::user(&app).ok_or(nexus::SIGN_IN_FIRST)?.premium {
        begin(&app, id, domain, mod_id, file_id, None)?;
        return Ok(ModInstall::Started);
    }
    Ok(ModInstall::OpenPage { url: file_page(&domain, mod_id, file_id) })
}

/// The game may be changed, and Nexus Mods knows it.
async fn ready(app: &AppHandle, id: &str, accept_risk: Option<bool>) -> Result<String, String> {
    {
        let (app, id) = (app.clone(), id.to_owned());
        blocking(move || permitted(&app, &located(&app, &id)?.0, accept_risk.unwrap_or(false))).await?;
    }
    domain(app, id).await
}

fn file_page(domain: &str, mod_id: u64, file_id: u64) -> String { format!("{}?tab=files&file_id={file_id}&nmm=1", nexus::page_of(domain, mod_id)) }

/// Shows a file's page. True once the player pressed the download button there and the download goes on in Aster.
#[tauri::command]
pub(crate) async fn nexus_open_page(app: AppHandle, caller: Webview, request: String, id: String, mod_id: u64, file_id: u64, accept_risk: Option<bool>) -> Result<bool, String> {
    if caller.label() != "main" { return Err(NOT_FOUND.into()); }
    let domain = ready(&app, &id, accept_risk).await?;
    let page = tauri::Url::parse(&file_page(&domain, mod_id, file_id)).map_err(|error| error.to_string())?;
    let wanted = nexus_page::Wanted { domain: domain.clone(), mod_id, file_id };
    let Some(grant) = nexus_page::show(&app, request, page, Some(wanted)).await? else { return Ok(false) };
    begin(&app, id, domain, mod_id, file_id, Some(grant))?;
    Ok(true)
}

#[tauri::command]
pub(crate) fn nexus_close_page(caller: Webview, request: String) {
    if caller.label() == "main" && request.len() <= 64 { nexus_page::close(request); }
}

fn begin(app: &AppHandle, id: String, domain: String, mod_id: u64, file_id: u64, grant: Option<Grant>) -> Result<(), String> {
    let key = format!("nexus:{domain}:{mod_id}:{file_id}");
    let job = Job::start(&id, &key)?;
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let _job = job;
        let mut name = String::new();
        let done = fetch(&app, &id, &key, &domain, mod_id, file_id, grant.as_ref(), &mut name).await;
        let (state, roots, error) = match done {
            Ok(roots) => ("choose", roots, None),
            Err(error) => {
                crate::failure::warn(error.code.or(Code::ModsNetwork), &format!("mods: {key} not installed: {error}"));
                ("error", Vec::new(), Some(error.into_message()))
            }
        };
        let _ = app.emit("aster-mods-progress", Progress { id: &id, key: &key, name: &name, state, percent: 100.0, roots, error });
    });
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn fetch(app: &AppHandle, id: &str, key: &str, domain: &str, mod_id: u64, file_id: u64, grant: Option<&Grant>, name: &mut String) -> Result<Vec<String>, Failure> {
    let page = nexus::details(app, domain, mod_id).await?;
    let file = nexus::files(app, domain, mod_id).await?.into_iter().find(|file| file.id == file_id).ok_or(DAMAGED)?;
    *name = page.name;
    progress(app, id, key, name, "downloading", 0.0);
    let link = nexus::link(app, domain, mod_id, file_id, grant).await?;
    let dir = shelf_of(app, id);
    let archive = dir.join(format!("{}.download", folder_name(key)));
    tokio::fs::create_dir_all(&dir).await.map_err(|_| NOT_KEPT)?;
    let received = download(link, &archive, file.size_bytes, |percent| progress(app, id, key, name, "downloading", percent)).await;
    if let Err(error) = received { let _ = tokio::fs::remove_file(&archive).await; return Err(error); }
    progress(app, id, key, name, "unpacking", 100.0);
    let (app, id, key, name, version) = (app.clone(), id.to_owned(), key.to_owned(), name.clone(), file.version.or(page.version));
    tauri::async_runtime::spawn_blocking(move || {
        let done = stage(&app, &id, &key, &name, version, &archive);
        let _ = std::fs::remove_file(&archive);
        done
    }).await.map_err(|_| DAMAGED)?
}

/// `size`: what the page said, 0 when it did not. Sizes in kilobytes are rounded, so only a clear difference counts.
async fn download(link: reqwest::Url, target: &Path, size: u64, said: impl Fn(f64)) -> Result<(), Failure> {
    use tokio::io::AsyncWriteExt;
    let space = |needed: u64| target.parent().and_then(crate::store_game_operations::free_bytes).is_none_or(|free| free > needed.saturating_add(MARGIN));
    if !space(size) { return Err(NO_SPACE.into()); }
    let https = reqwest::redirect::Policy::custom(|next| if next.url().scheme() == "https" && next.previous().len() < 5 { next.follow() } else { next.stop() });
    let client = reqwest::Client::builder().user_agent(concat!("Aster/", env!("CARGO_PKG_VERSION"))).redirect(https)
        .connect_timeout(Duration::from_secs(20)).read_timeout(Duration::from_secs(45)).build().map_err(|_| INTERRUPTED)?;
    let mut answer = client.get(link).send().await.and_then(|answer| answer.error_for_status()).map_err(|_| INTERRUPTED)?;
    let total = answer.content_length();
    if total.is_some_and(|total| total > DOWNLOAD_LIMIT || !space(total)) { return Err(NO_SPACE.into()); }
    let mut file = tokio::fs::File::create(target).await.map_err(|_| NOT_KEPT)?;
    let (mut received, mut shown) = (0u64, Instant::now());
    while let Some(bytes) = answer.chunk().await.map_err(|_| INTERRUPTED)? {
        received += bytes.len() as u64;
        if received > DOWNLOAD_LIMIT { return Err(NO_SPACE.into()); }
        file.write_all(&bytes).await.map_err(|_| NOT_KEPT)?;
        let all = total.unwrap_or(size);
        if all > 0 && shown.elapsed() > Duration::from_millis(400) {
            shown = Instant::now();
            said((100.0 * received as f64 / all as f64).min(100.0));
        }
    }
    file.sync_all().await.map_err(|_| NOT_KEPT)?;
    let short_of = |all: u64| received + 64 * 1024 < all;
    if received == 0 || total.is_some_and(|total| received != total) || short_of(size) { return Err(INTERRUPTED); }
    Ok(())
}

/// By its first bytes: the name says nothing certain.
fn unpack(archive: &Path, output: &Path) -> Result<(), Failure> {
    let mut start = [0u8; 8];
    let count = std::fs::File::open(archive).and_then(|mut file| file.read(&mut start)).map_err(|_| DAMAGED)?;
    let start = &start[..count];
    let mut budget = UNPACKED_LIMIT;
    if let Some(free) = crate::store_game_operations::free_bytes(output) { budget = budget.min(free.saturating_sub(MARGIN)); }
    let done = if start.starts_with(b"PK\x03\x04") { crate::bios_folder::unpack_zip(archive, output, &mut budget) }
        else if start.starts_with(b"7z\xBC\xAF\x27\x1C") { crate::bios_folder::unpack_7z(archive, output, &mut budget) }
        else if start.starts_with(b"Rar!\x1a\x07") { crate::emulators::emulation_textures::unpack_rar(archive, output) }
        else { return Err(DAMAGED); };
    done.map_err(|error| {
        crate::failure::warn(Code::ModsUnpackFailed, &format!("mods: archive not unpacked: {error}"));
        DAMAGED
    })
}

/// Unpacks an archive into the game's shelf, where it waits for the player to confirm its place.
fn stage(app: &AppHandle, id: &str, key: &str, name: &str, version: Option<String>, archive: &Path) -> Result<Vec<String>, Failure> {
    let (_, root) = located(app, id)?;
    let dir = shelf_of(app, id);
    let (home, fresh) = (staging(&dir, key), dir.join("unpacking").join(folder_name(key)));
    let _ = std::fs::remove_dir_all(&fresh);
    std::fs::create_dir_all(fresh.join("files")).map_err(|_| NOT_KEPT)?;
    let done = (|| {
        unpack(archive, &fresh.join("files"))?;
        let list = listed(&fresh.join("files")).map_err(|_| DAMAGED)?;
        let roots = roots(&list, &root)?;
        std::fs::write(fresh.join("index.json"), serde_json::to_vec(&list).map_err(|_| DAMAGED)?).map_err(|_| NOT_KEPT)?;
        let _one = files();
        let mut shelf = load(&dir)?;
        // The same file again: the one in the game stays until this one has its place, and is the same.
        if shelf.mods.iter().any(|one| one.shown.key == key && !one.waiting) { return Ok(roots); }
        if home.exists() { std::fs::remove_dir_all(&home).map_err(|_| NOT_KEPT)?; }
        // An antivirus may still be reading the new files.
        let moved = (0..10).any(|_| std::fs::rename(&fresh, &home).is_ok() || { std::thread::sleep(Duration::from_millis(300)); false });
        if !moved { return Err(NOT_KEPT.into()); }
        shelf.id = id.to_owned();
        shelf.mods.retain(|one| one.shown.key != key);
        let order = shelf.mods.iter().map(|one| one.shown.order + 1).max().unwrap_or(0);
        shelf.mods.push(Kept { strip: PathBuf::new(), waiting: true, shown: InstalledMod {
            key: key.to_owned(), name: name.to_owned(), version, enabled: false, order, target: PathBuf::new(), installed_at: crate::model::now() } });
        save(&dir, &shelf)?;
        Ok(roots)
    })();
    let _ = std::fs::remove_dir_all(dir.join("unpacking").join(folder_name(key)));
    done
}

fn shown_root(root: &Path) -> String { root.to_string_lossy().replace('\\', "/") }

fn found_roots(list: &[Packed], game: &Path) -> Result<Vec<layout::Root>, Failure> {
    let paths: Vec<_> = list.iter().map(|file| file.path.clone()).collect();
    match layout::read(&paths, &layout::Folders::of(game)) {
        layout::Shape::Roots(roots) => Ok(roots),
        layout::Shape::Installer => Err(OWN_INSTALLER),
        layout::Shape::ScriptExtender => Err(EXTENDER),
        layout::Shape::Empty => Err(DAMAGED),
    }
}

fn roots(list: &[Packed], game: &Path) -> Result<Vec<String>, Failure> {
    Ok(found_roots(list, game)?.iter().map(|root| shown_root(&root.target)).collect())
}

/// An archive the player has.
#[tauri::command]
pub(crate) async fn mod_install_local(app: AppHandle, id: String, path: String, accept_risk: Option<bool>) -> Result<ModInstall, String> {
    blocking(move || {
        permitted(&app, &located(&app, &id)?.0, accept_risk.unwrap_or(false))?;
        let archive = PathBuf::from(path);
        if !archive.is_absolute() || !archive.is_file() { return Err(DAMAGED.into()); }
        let hash = crate::optiscaler::hash(&archive).map_err(|_| DAMAGED)?;
        let key = format!("local:{}", &hash[..16]);
        let _job = Job::start(&id, &key)?;
        let name = archive.file_stem().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        let roots = stage(&app, &id, &key, &name, None, &archive)?;
        Ok(ModInstall::ChooseTarget { key, name, roots })
    }).await
}

/// The player confirmed where an unpacked mod goes: it is put there and turned on.
#[tauri::command]
pub(crate) async fn mod_place(app: AppHandle, id: String, key: String, target: String, accept_risk: Option<bool>) -> Result<Vec<InstalledMod>, String> {
    blocking(move || {
        let (game, root) = located(&app, &id)?;
        permitted(&app, &game, accept_risk.unwrap_or(false))?;
        let _one = files();
        free(&app, &id)?;
        let dir = shelf_of(&app, &id);
        let before = load(&dir)?;
        let list = packed(&dir, &key).map_err(|_| GONE)?;
        let chosen = found_roots(&list, &root)?.into_iter().find(|root| shown_root(&root.target) == target).ok_or(GONE)?;
        let mut next = before.clone();
        let one = next.mods.iter_mut().find(|one| one.shown.key == key).ok_or(GONE)?;
        one.strip = chosen.strip;
        one.shown.target = chosen.target;
        one.shown.enabled = true;
        one.waiting = false;
        change(&app, &id, &root, &dir, &before, next)
    }).await
}

// ---- The account.

#[tauri::command(async)]
pub(crate) fn nexus_account(app: AppHandle) -> Option<NexusUser> { nexus::user(&app) }

/// `request`: the panel, for `nexus_close_page`.
#[tauri::command]
pub(crate) async fn nexus_sign_in(app: AppHandle, caller: Webview, request: String) -> Result<NexusUser, String> {
    if caller.label() != "main" { return Err(NOT_FOUND.into()); }
    Ok(nexus::sign_in(&app, request).await?)
}

#[tauri::command(async)]
pub(crate) fn nexus_sign_out(app: AppHandle) -> Result<(), String> {
    nexus::sign_out(&app)?;
    nexus_page::forget();
    Ok(())
}

// ---- Around everything else that touches a game's files.

/// The list of a game that has mods, held until the change is over. Most have none, and cost one look at a file.
fn with_mods(app: &AppHandle, id: &str) -> Option<(MutexGuard<'static, ()>, PathBuf, Shelf)> {
    let dir = shelf_of(app, id);
    if !dir.join("mods.json").is_file() { return None; }
    let one = files();
    let shelf = load(&dir).map_err(|error| crate::log::warn(&format!("mods: {id}: {error}"))).ok()?;
    (!shelf.mods.is_empty()).then_some((one, dir, shelf))
}

/// Just before a game starts: a change cut in the middle is finished, and mods taken out for an update come back.
pub(crate) fn before_launch(app: &AppHandle, id: &str) {
    let Some((_one, dir, mut shelf)) = with_mods(app, id) else { return };
    if store_at_work(id) || app.state::<AppState>().running.lock().unwrap_or_else(|error| error.into_inner()).iter().any(|game| game.id == id && game.detected) { return; }
    let Ok((game, root)) = located(app, id) else { return };
    // An update may have brought an anti-cheat since they were put there.
    let guarded = game_guard::seen(app, id) || crate::in_game::has_guard(app, &game);
    if guarded && shelf.mods.iter().any(|one| one.shown.enabled) {
        for one in &mut shelf.mods { one.shown.enabled = false; }
        crate::log::info(&format!("mods: {id} has an anti-cheat now, its mods are out"));
    } else if !shelf.parked {
        // Nothing to do: the files are there, or there are none to put.
        match deploy::read(&root) {
            Ok(Some(record)) if record.complete && shelf.root == root => return,
            Ok(None) if !shelf.mods.iter().any(|one| one.shown.enabled) => return,
            _ => {}
        }
    }
    bring_back(app, id, &dir, shelf, &root);
}

/// The folder follows the list again. A failure leaves the game without mods, and it is tried again another time.
fn bring_back(app: &AppHandle, id: &str, dir: &Path, mut shelf: Shelf, root: &Path) {
    let was = shelf.clone();
    shelf.parked = false;
    shelf.root = root.to_path_buf();
    match settle(dir, &shelf, root) {
        Ok(told) => {
            tell(app, id, told);
            if shelf != was { let _ = save(dir, &shelf); }
            crate::log::info(&format!("mods: {id} settled, {} on", shelf.mods.iter().filter(|one| one.shown.enabled).count()));
        }
        Err(error) => crate::failure::warn(error.code, &format!("mods: {id} starts without its mods: {error}")),
    }
}

/// Before a store moves, updates or checks a game: its mods are out, so the store finds its own files.
pub(crate) fn park(app: &AppHandle, id: &str) {
    let Some((_one, dir, mut shelf)) = with_mods(app, id) else { return };
    if running(app, id) { return; }
    let Some(root) = find(app, id).as_ref().and_then(folder_of) else { return };
    shelf.parked = true;
    shelf.root = root.clone();
    if save(&dir, &shelf).is_err() { return; }
    let done = deploy::undo(&root);
    crate::log::info(&format!("mods: {id} is being changed by its store, taken out={}", done.is_ok()));
    if let Ok(changed) = done { tell(app, id, Told { changed, ..Default::default() }); }
}

/// Once the store is done with it. Aster closed meanwhile, or a failure: they come back at the next launch.
pub(crate) fn put_back(app: &AppHandle, id: &str) {
    if with_mods(app, id).is_none_or(|(_, _, shelf)| !shelf.parked) { return; }
    let (app, id) = (app.clone(), id.to_owned());
    std::thread::spawn(move || {
        // The store may take a moment to begin, and a move ends with a look at the library.
        let mut quiet = 0;
        for _ in 0..24 * 60 * 12 {
            std::thread::sleep(Duration::from_secs(5));
            quiet = if store_at_work(&id) { 0 } else { quiet + 1 };
            if quiet >= 3 { break; }
        }
        let (Some((_one, dir, shelf)), Ok((_, root))) = (with_mods(&app, &id), located(&app, &id)) else { return };
        if quiet < 3 || running(&app, &id) || store_at_work(&id) { return; }
        if shelf.parked { bring_back(&app, &id, &dir, shelf, &root); }
    });
}

/// `park` and `put_back` around work that is waited for.
pub(crate) async fn around<T>(app: &AppHandle, id: &str, work: impl std::future::Future<Output = T>) -> T {
    let (parked, own) = (app.clone(), id.to_owned());
    let _ = tauri::async_runtime::spawn_blocking(move || park(&parked, &own)).await;
    let answer = work.await;
    put_back(app, id);
    answer
}

/// Before a game is uninstalled: its store removes only the files it knows. The mods stay in the list, turned off.
pub(crate) fn leave(app: &AppHandle, id: &str) {
    let Some((_one, dir, mut shelf)) = with_mods(app, id) else { return };
    let root = find(app, id).as_ref().and_then(folder_of).unwrap_or_else(|| shelf.root.clone());
    let done = deploy::undo(&root).is_ok();
    crate::log::info(&format!("mods: {id} is being uninstalled, taken out={done}"));
    for one in &mut shelf.mods { one.shown.enabled = false; }
    let _ = save(&dir, &shelf);
}

/// Aster is being uninstalled: its mods leave every game. What could not be taken out is given back, to be named.
pub(crate) fn leave_all(data: &Path) -> Vec<PathBuf> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Entry { id: String, #[serde(default)] install_dir: Option<PathBuf> }
    #[derive(Deserialize)]
    struct Library { library: Vec<Entry> }
    let library: Option<Library> = std::fs::read(data.join("cache.json")).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let now: BTreeMap<String, PathBuf> = library.into_iter().flat_map(|library| library.library).filter_map(|game| Some((game.id, game.install_dir?))).collect();
    let mut left = Vec::new();
    for entry in std::fs::read_dir(shelves(data)).into_iter().flatten().flatten().filter(|entry| entry.path().is_dir()) {
        let Ok(shelf) = load(&entry.path()) else { left.push(entry.path()); continue };
        // Where the game is now, and where it was when its mods went in.
        for root in now.get(&shelf.id).filter(|root| **root != shelf.root).into_iter().chain([&shelf.root]) {
            if root.as_os_str().is_empty() || !root.components().any(|part| matches!(part, Component::Normal(_))) { continue; }
            // The game may have been closed a moment ago.
            let out = (0..3).find_map(|attempt| {
                if attempt > 0 { std::thread::sleep(Duration::from_secs(1)); }
                deploy::undo(root).ok()
            });
            match out {
                Some(changed) => left.extend(changed.into_iter().map(|path| root.join(path))),
                None => left.push(root.join(deploy::FOLDER)),
            }
        }
    }
    left
}

/// At Aster's start: a change that was cut, or a store that finished while Aster was closed.
pub(crate) fn start(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        for entry in std::fs::read_dir(shelves(&data(&app))).into_iter().flatten().flatten().filter(|entry| entry.path().is_dir()) {
            let dir = entry.path();
            let _ = std::fs::remove_dir_all(dir.join("unpacking"));
            let parked = {
                let _one = files();
                let Ok(mut shelf) = load(&dir) else { continue };
                // What was never given a place is not kept from one start to the next.
                if shelf.mods.iter().any(|one| one.waiting) {
                    for one in shelf.mods.iter().filter(|one| one.waiting) { let _ = std::fs::remove_dir_all(staging(&dir, &one.shown.key)); }
                    shelf.mods.retain(|one| !one.waiting);
                    let _ = save(&dir, &shelf);
                }
                let cut = !shelf.parked && shelf.root.is_dir() && matches!(deploy::read(&shelf.root), Ok(Some(record)) if !record.complete);
                let (id, root) = (shelf.id.clone(), shelf.root.clone());
                if cut && !running(&app, &id) && !store_at_work(&id) { bring_back(&app, &id, &dir, shelf, &root); continue; }
                shelf.parked.then_some(id)
            };
            if let Some(id) = parked { put_back(&app, &id); }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(key: &str, order: u32) -> Kept {
        Kept { strip: PathBuf::new(), waiting: false, shown: InstalledMod { key: key.into(), name: key.into(), version: None, enabled: false, order,
            target: PathBuf::new(), installed_at: 0 } }
    }
    fn keys(shelf: &Shelf) -> Vec<String> { shelf.shown().into_iter().map(|one| one.key).collect() }

    #[test]
    fn the_list_follows_the_players_changes() {
        let mut shelf = Shelf { mods: vec![kept("a", 0), kept("b", 1), kept("c", 2)], ..Default::default() };
        shelf.change(&ModChange::Enable { key: "b".into() }).unwrap();
        shelf.change(&ModChange::Order { keys: vec!["c".into(), "a".into()] }).unwrap();
        assert_eq!(keys(&shelf), ["c", "a", "b"]);
        shelf.change(&ModChange::Remove { key: "a".into() }).unwrap();
        assert_eq!(keys(&shelf), ["c", "b"]);
        assert!(shelf.mods.iter().any(|one| one.shown.key == "b" && one.shown.enabled));
        assert_eq!(shelf.change(&ModChange::Disable { key: "a".into() }), Err(GONE));
    }

    #[test]
    fn a_mod_without_a_place_is_not_shown_nor_turned_on() {
        let mut shelf = Shelf { mods: vec![Kept { waiting: true, ..kept("a", 0) }], ..Default::default() };
        assert!(shelf.shown().is_empty() && shelf.change(&ModChange::Enable { key: "a".into() }).is_err());
    }

    #[test]
    fn a_list_goes_to_disk_and_back_and_a_damaged_one_is_not_empty() {
        let dir = std::env::temp_dir().join(format!("aster-mods-shelf-{}", std::process::id()));
        let shelf = Shelf { id: "steam:1".into(), root: "game".into(), parked: true, mods: vec![kept("a", 0)] };
        save(&dir, &shelf).unwrap();
        assert_eq!(load(&dir).unwrap(), shelf);
        std::fs::write(dir.join("mods.json"), "{").unwrap();
        assert!(load(&dir).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(load(&dir).unwrap(), Shelf::default());
    }

    #[test]
    fn two_games_never_share_a_folder() {
        assert_ne!(folder_name("steam:1/2"), folder_name("steam:1-2"));
        assert!(deploy::plain(Path::new(&folder_name("local:../..\\x"))));
    }
}
