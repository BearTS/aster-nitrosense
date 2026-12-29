//! Games Aster downloads and unpacks itself, without a store: `opencat:<item>` while they are being installed,
//! a local game (`custom:open-<item>`) afterwards.
//!
//! Each lives in `<game folder>\open\<item>`. A record in Aster's data folder and a mark inside the game's own
//! folder carry the same random text, and nothing is ever deleted or replaced unless both agree.
use std::{collections::{BTreeMap, HashMap, HashSet}, fs, io, path::{Component, Path, PathBuf},
    sync::{atomic::{AtomicBool, Ordering}, Arc, LazyLock, Mutex, MutexGuard}};

use reqwest::Url;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};

use crate::{failure::{Code, Failure}, install::{self, Phase, Progress}, store::{AppState, CustomGame},
    store_game_operations::{retry, InstallChoice, PROGRAM_MISSING}, transfers::{self, Control, Outcome, Signal, State}, unpack};

pub(crate) const ID_PREFIX: &str = "opencat:";
const LIBRARY_PREFIX: &str = "open-";
const STORE_FOLDER: &str = "open";
const STAGING: &str = ".aster-staging";
const MARK: &str = ".aster-managed";
const OLD: &str = ".aster-old-";
const REMOVING: &str = ".aster-removing-";
const MAX_ENTRIES: usize = 1_000_000;
const SPARE: u64 = 256 * 1024 * 1024;

const NOT_FOUND: &str = "Game not found";
const DISK: &str = "Could not write to the game folder";
const IN_USE: &str = "Some game files are in use. Close the game and try again.";
const RUNNING: &str = "Close the game first";
const FOREIGN: &str = "The folder for this game already has other files in it";
const NOT_OURS: &str = "This folder no longer matches what Aster installed, so its files were left alone";
const NO_INSTALLER: &str = "This game comes with its own installer. Download it from the game's website";
const UNREADABLE: &str = "Could not read the list of installed games";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Item {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub cover: Option<String>,
    pub release: Release,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Release {
    pub version: String,
    pub kind: Kind,
    pub size: u64,
    pub sha256: String,
    pub links: Vec<String>,
    #[serde(default)]
    pub program: Option<String>,
    /// Saves and settings the game keeps in its own folder: they stay through an update.
    #[serde(default)]
    pub keep: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Kind { Archive, Installer }

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Managed {
    pub item: String,
    /// The library's id, `custom:<id>`.
    pub game: String,
    pub folder: PathBuf,
    /// Relative to `folder`.
    pub program: PathBuf,
    pub version: String,
    /// Random, also in `<folder>\.aster-managed`.
    pub marker: String,
    pub installed_at: i64,
}

/// An install that is not finished: enough to go on without the catalog.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pending {
    item: Item,
    root: PathBuf,
    /// Unpacked, and waiting for the player to say which program starts the game.
    #[serde(default)]
    choosing: bool,
    /// Installed; only the torrent's file is still there, to be given back.
    #[serde(default)]
    seeding: bool,
}

/// Held while a record is read and written back.
static FILES: Mutex<()> = Mutex::new(());
static JOBS: LazyLock<Mutex<HashMap<String, Arc<Control>>>> = LazyLock::new(Default::default);
/// The library ids with a record, so building the library asks nothing of the disk.
static KNOWN: Mutex<Option<HashSet<String>>> = Mutex::new(None);

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> { mutex.lock().unwrap_or_else(|error| error.into_inner()) }
fn write_failed<E>(_: E) -> Failure { Failure::fixed(Code::TransferWriteFailed, DISK) }

fn data_folder(data: &Path) -> PathBuf { data.join("open-games") }
fn installed_file(data: &Path) -> PathBuf { data_folder(data).join("installed.json") }
fn pending_file(data: &Path) -> PathBuf { data_folder(data).join("pending.json") }

/// Nothing when the file is not there; an unreadable one is an error, so it is never replaced by an empty one.
fn read<T: serde::de::DeserializeOwned + Default>(file: &Path) -> Result<T, String> {
    match fs::read(file) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| UNREADABLE.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(_) => Err(UNREADABLE.into()),
    }
}

fn write<T: Serialize>(file: &Path, value: &T) -> Result<(), String> {
    let failed = |_| "Could not save changes".to_owned();
    if let Some(parent) = file.parent() { fs::create_dir_all(parent).map_err(failed)?; }
    crate::store::write_whole(file, &serde_json::to_vec(value).map_err(|error| error.to_string())?).map_err(failed)
}

fn records(data: &Path) -> Result<Vec<Managed>, String> { read(&installed_file(data)) }

fn change_records(data: &Path, change: impl FnOnce(&mut Vec<Managed>)) -> Result<(), String> {
    let _files = locked(&FILES);
    let mut list = records(data)?;
    change(&mut list);
    write(&installed_file(data), &list)?;
    *locked(&KNOWN) = Some(list.into_iter().map(|record| record.game).collect());
    Ok(())
}

fn pending(data: &Path, item: &str) -> Result<Option<Pending>, String> {
    Ok(read::<BTreeMap<String, Pending>>(&pending_file(data))?.remove(item))
}

fn set_pending(data: &Path, item: &str, value: Option<Pending>) -> Result<(), String> {
    let _files = locked(&FILES);
    let mut list: BTreeMap<String, Pending> = read(&pending_file(data))?;
    match value { Some(value) => { list.insert(item.to_owned(), value); } None => { list.remove(item); } }
    write(&pending_file(data), &list)
}

/// Whether Aster installed the library game `id` this way.
pub(crate) fn is_managed(id: &str) -> bool {
    if !id.strip_prefix("custom:").is_some_and(|id| id.starts_with(LIBRARY_PREFIX)) { return false; }
    locked(&KNOWN).get_or_insert_with(|| records(crate::paths::get().data()).unwrap_or_default().into_iter().map(|record| record.game).collect())
        .contains(id)
}

/// Item ids become folder names.
fn valid_id(id: &str) -> bool {
    id.len() <= 80 && id.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_' | b'.'))
        && !id.starts_with('.') && unpack::inside(id).is_some()
}

fn staging(root: &Path, item: &str) -> PathBuf { root.join(STORE_FOLDER).join(STAGING).join(item) }
fn unpacked(root: &Path, item: &str) -> PathBuf { staging(root, item).join("files") }
fn place(root: &Path, item: &str) -> PathBuf { root.join(STORE_FOLDER).join(item) }

fn plain_folder(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir() && !crate::replaced_media::reparse_point(&meta))
}

/// Whether the record's folder is where Aster would have put it and carries its mark.
fn ours(record: &Managed) -> bool {
    let folder = &record.folder;
    let named = folder.file_name().is_some_and(|name| name == record.item.as_str())
        && folder.parent().and_then(Path::file_name).is_some_and(|name| name == STORE_FOLDER);
    valid_id(&record.item) && named && folder.is_absolute() && !folder.components().any(|part| part == Component::ParentDir)
        && folder.parent().is_some_and(plain_folder) && plain_folder(folder)
        && record.marker.len() == 32 && fs::read_to_string(folder.join(MARK)).is_ok_and(|mark| mark == record.marker)
}

fn random_mark() -> Result<String, Failure> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).map_err(write_failed)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Copies what an update keeps from the old folder over the new one. Links are not followed.
fn carry(old: &Path, new: &Path, keep: &[String]) -> io::Result<()> {
    fn copy(from: &Path, to: &Path) -> io::Result<()> {
        let meta = fs::symlink_metadata(from)?;
        if crate::replaced_media::reparse_point(&meta) { return Ok(()); }
        if !meta.is_dir() {
            if let Some(parent) = to.parent() { fs::create_dir_all(parent)?; }
            return fs::copy(from, to).map(|_| ());
        }
        fs::create_dir_all(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            copy(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    }
    for relative in keep.iter().filter_map(|name| unpack::inside(name)) {
        let from = old.join(&relative);
        if fs::symlink_metadata(&from).is_ok() { copy(&from, &new.join(relative))?; }
    }
    Ok(())
}

/// Puts `new` where the game belongs. An older copy is set aside first and given back for deletion; if the new
/// one can't take its place, the older one returns to it.
fn swap(new: &Path, target: &Path, previous: Option<&Managed>, keep: &[String]) -> Result<Option<PathBuf>, Failure> {
    let parent = target.parent().ok_or_else(|| write_failed(()))?;
    let old = parent.join(format!("{OLD}{}", target.file_name().unwrap_or_default().to_string_lossy()));
    // A swap cut in the middle: the old copy goes back before anything else.
    if fs::symlink_metadata(target).is_err() && plain_folder(&old) { fs::rename(&old, target).map_err(write_failed)?; }
    if fs::symlink_metadata(target).is_err() {
        retry(|| fs::rename(new, target)).map_err(write_failed)?;
        return Ok(None);
    }
    let previous = previous.filter(|record| record.folder == target && ours(record)).ok_or_else(|| Failure::fixed(Code::StoreInstallFailed, FOREIGN))?;
    if plain_folder(&old) {
        // Left by an update that ended before its last step.
        if fs::read_to_string(old.join(MARK)).ok().as_ref() != Some(&previous.marker) { return Err(Failure::fixed(Code::StoreInstallFailed, FOREIGN)); }
        retry(|| fs::remove_dir_all(&old)).map_err(write_failed)?;
    }
    carry(target, new, keep).map_err(write_failed)?;
    retry(|| fs::rename(target, &old)).map_err(|_| Failure::fixed(Code::StoreUpdateFailed, IN_USE))?;
    if retry(|| fs::rename(new, target)).is_err() {
        let _ = retry(|| fs::rename(&old, target));
        return Err(write_failed(()));
    }
    Ok(Some(old))
}

/// One program the player can choose from.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgramChoice { path: String, name: String, recommended: bool }

/// `program` as a path relative to `folder`, when it is a game program inside it.
fn program_in(folder: &Path, program: &Path) -> Result<PathBuf, String> {
    let root = crate::folder_import::root(&folder.to_string_lossy())?;
    let actual = crate::folder_import::validate(&root, &root.join(program))?;
    actual.strip_prefix(&root).map(Path::to_path_buf).map_err(|_| "Select a Windows game executable inside the chosen folder".into())
}

fn choices(folder: &Path) -> Result<Vec<ProgramChoice>, String> {
    let scan = crate::folder_import::scan(&folder.to_string_lossy(), &HashSet::new())?;
    Ok(scan.candidates.into_iter().filter_map(|candidate| Some(ProgramChoice {
        path: program_in(folder, Path::new(&candidate.path)).ok()?.to_string_lossy().into_owned(),
        name: candidate.name, recommended: candidate.recommended,
    })).collect())
}

/// The catalog's program, else the only one the scan recommends. `None`: the player has to say.
fn choose(folder: &Path, named: Option<&str>) -> Option<PathBuf> {
    if let Some(program) = named.and_then(unpack::inside).and_then(|program| program_in(folder, &program).ok()) { return Some(program); }
    let mut recommended = choices(folder).ok()?.into_iter().filter(|choice| choice.recommended);
    recommended.next().filter(|_| recommended.next().is_none()).map(|choice| PathBuf::from(choice.path))
}

/// Marks the unpacked files, moves them into place and writes the record.
fn put_in_place(data: &Path, root: &Path, item: &Item, program: &Path, now: i64) -> Result<(Managed, Option<PathBuf>), Failure> {
    let (new, target) = (unpacked(root, &item.id), place(root, &item.id));
    let previous = records(data)?.into_iter().find(|record| record.item == item.id);
    // The mark stays the same through updates: whichever copy a power cut leaves in place, the record fits it.
    let marker = match previous.as_ref().filter(|record| record.folder == target && record.marker.len() == 32) {
        Some(record) => record.marker.clone(),
        None => random_mark()?,
    };
    fs::write(new.join(MARK), &marker).map_err(write_failed)?;
    let old = swap(&new, &target, previous.as_ref(), &item.release.keep)?;
    let record = Managed { item: item.id.clone(), game: format!("custom:{LIBRARY_PREFIX}{}", item.id), folder: target, program: program.to_owned(),
        version: item.release.version.clone(), marker, installed_at: now };
    change_records(data, |list| {
        list.retain(|other| other.item != record.item);
        list.push(record.clone());
    })?;
    Ok((record, old))
}

/// Sets the game's folder aside under another name, which Windows refuses while a file in it is open, and
/// forgets the record. The folder that comes back is ready to be deleted.
fn take_away(data: &Path, game: &str) -> Result<PathBuf, String> {
    let record = records(data)?.into_iter().find(|record| record.game == game).ok_or(NOT_FOUND)?;
    if !ours(&record) { return Err(NOT_OURS.into()); }
    let doomed = record.folder.with_file_name(format!("{REMOVING}{}", record.item));
    if plain_folder(&doomed) { retry(|| fs::remove_dir_all(&doomed)).map_err(|_| IN_USE)?; }
    retry(|| fs::rename(&record.folder, &doomed)).map_err(|_| IN_USE)?;
    if let Err(error) = change_records(data, |list| list.retain(|other| other.game != game)) {
        let _ = retry(|| fs::rename(&doomed, &record.folder));
        return Err(error);
    }
    Ok(doomed)
}

fn now() -> i64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() as i64 }

fn data(app: &AppHandle) -> PathBuf { app.state::<AppState>().dir().to_owned() }

/// The catalog as open_catalog.rs saves it, after checking its signature. Nothing else writes this file.
fn catalog_item(data: &Path, id: &str) -> Result<Item, String> {
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Catalog { items: Vec<Item> }
    read::<Catalog>(&data.join("open-catalog").join("catalog.json"))?.items.into_iter().find(|item| item.id == id).ok_or(NOT_FOUND.into())
}

fn item_id(id: &str) -> Result<&str, String> { id.strip_prefix(ID_PREFIX).filter(|id| valid_id(id)).ok_or(NOT_FOUND.into()) }

/// Starts, resumes, or finishes with the chosen program: `install_game` for `opencat:` ids.
pub(crate) fn start(app: &AppHandle, id: &str, choice: Option<InstallChoice>) -> Result<(), String> {
    let (item, choice) = (item_id(id)?, choice.unwrap_or_default());
    if locked(&JOBS).contains_key(id) { return Ok(()); }
    let data = data(app);
    let unfinished = pending(&data, item)?.filter(|pending| !pending.seeding);
    if let Some(program) = choice.program { return finish_with(app, id, unfinished.ok_or(NOT_FOUND)?, PathBuf::from(program)); }
    let job = match unfinished {
        Some(pending) if pending.choosing => { ask_program(app, id); return Ok(()); }
        Some(pending) => pending,
        None => {
            let item = catalog_item(&data, item)?;
            if item.release.kind != Kind::Archive { return Err(NO_INSTALLER.into()); }
            // An update stays where the game is.
            let installed = records(&data)?.into_iter().find(|record| record.item == item.id && ours(record));
            let root = match installed.as_ref().and_then(|record| record.folder.parent()?.parent()) {
                Some(root) => root.to_owned(),
                None => match choice.location { Some(raw) => crate::store_game_operations::checked_root(&raw)?, None => crate::store_game_operations::default_root(app) },
            };
            let pending = Pending { item, root, choosing: false, seeding: false };
            set_pending(&data, &pending.item.id, Some(pending.clone()))?;
            pending
        }
    };
    spawn(app, id, move |app, id, control| async move { install(&app, &id, job, control).await })
}

pub(crate) fn resume(app: &AppHandle, id: &str) -> Result<(), String> { start(app, id, None) }

fn spawn<F>(app: &AppHandle, id: &str, work: impl FnOnce(AppHandle, String, Arc<Control>) -> F) -> Result<(), String>
where F: std::future::Future<Output = Result<Ended, Failure>> + Send + 'static {
    let control = Arc::new(Control::new());
    {
        let mut jobs = locked(&JOBS);
        if jobs.contains_key(id) { return Ok(()); }
        jobs.insert(id.to_owned(), control.clone());
    }
    let work = work(app.clone(), id.to_owned(), control);
    let (app, id) = (app.clone(), id.to_owned());
    tauri::async_runtime::spawn(async move {
        let result = work.await;
        locked(&JOBS).remove(&id);
        ended(&app, &id, result);
    });
    Ok(())
}

enum Ended { Installed(Managed), Paused, Canceled, Choosing }

/// A failure after which the part on disk is still good.
fn can_go_on(failure: &Failure) -> bool { matches!(failure.code, Code::TransferNetwork | Code::TransferNoSpace | Code::TransferWriteFailed) }

fn ended(app: &AppHandle, id: &str, result: Result<Ended, Failure>) {
    let mut last = Progress { id: id.to_owned(), ..Progress::default() };
    match result {
        Ok(Ended::Installed(record)) => {
            crate::log::info(&format!("open games: {id} {} installed", record.version));
            let _ = app.emit("managed-game-installed", serde_json::json!({ "id": id, "game": record.game }));
            last.state = "done".into();
            last.percent = 100.0;
        }
        Ok(Ended::Choosing) => return ask_program(app, id),
        Ok(Ended::Paused) => last = paused(&data(app), id).unwrap_or(last),
        Ok(Ended::Canceled) => { forget(app, id); last.state = "canceled".into(); }
        Err(failure) => {
            crate::failure::warn(failure.code, &format!("open games: {id}: {failure}"));
            if can_go_on(&failure) { last = paused(&data(app), id).unwrap_or(last); } else { forget(app, id); last.state = "error".into(); }
            last.error = Some(failure.to_string());
            last.error_code = failure.code.published();
        }
    }
    install::publish(app, last);
}

/// The row of an unfinished install that is not running.
fn paused(data: &Path, id: &str) -> Option<Progress> {
    let pending = pending(data, id.strip_prefix(ID_PREFIX)?).ok()??;
    let total = pending.item.release.size;
    let downloaded = if pending.choosing { total } else { transfers::kept(&staging(&pending.root, &pending.item.id)).min(total) };
    Some(Progress { id: id.to_owned(), state: "paused".into(), downloaded, total, percent: percent(downloaded, total),
        error: pending.choosing.then(|| PROGRAM_MISSING.to_string()), error_code: pending.choosing.then_some(PROGRAM_MISSING.code).and_then(Code::published) })
}

fn percent(done: u64, total: u64) -> f32 { if total > 0 { (done as f64 / total as f64 * 100.0) as f32 } else { 0.0 } }

/// The files are ready and only the program is missing: the row waits, and the window asks.
fn ask_program(app: &AppHandle, id: &str) {
    if let Some(progress) = paused(&data(app), id) { install::publish(app, progress); }
    let _ = app.emit("managed-game-choose-program", id);
}

fn forget(app: &AppHandle, id: &str) {
    let (data, Some(item)) = (data(app), id.strip_prefix(ID_PREFIX)) else { return };
    let Ok(Some(pending)) = pending(&data, item) else { return };
    let folder = staging(&pending.root, item);
    if folder.exists() && retry(|| fs::remove_dir_all(&folder)).is_err() {
        crate::log::warn(&format!("open games: {} could not be removed", folder.display()));
    }
    // Aster's own folders go too when nothing else is in them.
    for parent in folder.ancestors().skip(1).take(2) { let _ = fs::remove_dir(parent); }
    if let Err(error) = set_pending(&data, item, None) { crate::log::warn(&format!("open games: {error}")); }
}

pub(crate) fn cancel(app: &AppHandle, id: &str) {
    let job = locked(&JOBS).get(id).cloned();
    match job {
        Some(control) => control.send(Signal::Cancel),
        None => ended(app, id, Ok(Ended::Canceled)),
    }
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, Failure> {
    tauri::async_runtime::spawn_blocking(work).await.map_err(|error| error.to_string().into())
}

async fn install(app: &AppHandle, id: &str, job: Pending, control: Arc<Control>) -> Result<Ended, Failure> {
    let (item, root) = (job.item.clone(), job.root.clone());
    let folder = staging(&root, &item.id);
    let report = |state: &str, downloaded: u64, total: u64| install::publish(app, Progress {
        id: id.to_owned(), state: state.into(), downloaded, total, percent: percent(downloaded, total), ..Progress::default()
    });
    let request = transfers::Request {
        id: id.to_owned(), sources: item.release.links.iter().filter_map(|link| Url::parse(link).ok()).collect(), folder: folder.clone(),
        sha256: Some(item.release.sha256.clone()), size: Some(item.release.size), headers: Default::default(),
    };
    report("pending", 0, item.release.size);
    let outcome = transfers::run(app, request, control.clone(), |tick| match tick.state {
        State::Pending => install::queued(app, id, None, tick.queue_position),
        State::Downloading => report("downloading", tick.done, tick.total),
        State::Verifying => {
            report("downloading", tick.total, tick.total);
            install::show_phase(app, id, Some(Phase::Verifying));
        }
    }).await?;
    let (file, seed) = match outcome {
        Outcome::Done(file, seed) => (file, seed),
        Outcome::Paused => return Ok(Ended::Paused),
        Outcome::Cancelled => return Ok(Ended::Canceled),
    };

    report("installing", 0, 0);
    let stop = Arc::new(AtomicBool::new(false));
    let output = unpacked(&root, &item.id);
    let work = {
        let (app, id, stop, output, archive) = (app.clone(), id.to_owned(), stop.clone(), output.clone(), file.path.clone());
        blocking(move || {
            // Left by a run that was cut while it unpacked.
            if output.exists() { retry(|| fs::remove_dir_all(&output)).map_err(write_failed)?; }
            let free = crate::emulators::emulation_textures::free_space(output.parent().unwrap_or(&output)).unwrap_or(u64::MAX);
            let limits = unpack::Limits { bytes: free.saturating_sub(SPARE), entries: MAX_ENTRIES };
            let told = Mutex::new(std::time::Instant::now());
            unpack::unpack(&archive, &output, limits, &stop, &|done, total| {
                let mut told = locked(&told);
                if told.elapsed().as_millis() < 250 { return; }
                *told = std::time::Instant::now();
                install::publish(&app, Progress { id: id.clone(), state: "installing".into(), downloaded: done, total, percent: percent(done, total), ..Progress::default() });
            })
        })
    };
    tokio::pin!(work);
    let result = tokio::select! {
        biased;
        _ = control.stopped() => { stop.store(true, Ordering::Release); work.await? }
        result = &mut work => result?,
    };
    if control.signal() == Signal::Cancel { return Ok(Ended::Canceled); }
    result?;

    let named = item.release.program.clone();
    let program = { let output = output.clone(); blocking(move || choose(&output, named.as_deref())).await? };
    let Some(program) = program else {
        set_pending(&data(app), &item.id, Some(Pending { choosing: true, ..job }))?;
        // The torrent's file is not needed again, and giving it back can wait for nobody's answer.
        drop(seed);
        return Ok(Ended::Choosing);
    };
    // From here on it is one step: a late Cancel changes nothing.
    let record = place_game(app, &root, &item, program).await?;
    match seed {
        Some(seed) => {
            set_pending(&data(app), &item.id, Some(Pending { seeding: true, ..job }))?;
            let (app, id) = (app.clone(), id.to_owned());
            tauri::async_runtime::spawn(async move {
                seed.finish().await;
                // A new download of the same game may have taken the folder meanwhile.
                let still = pending(&data(&app), item_id(&id).unwrap_or_default()).ok().flatten().is_some_and(|pending| pending.seeding);
                if still { let _ = blocking(move || forget(&app, &id)).await; }
            });
        }
        None => { let (app, id) = (app.clone(), id.to_owned()); blocking(move || forget(&app, &id)).await?; }
    }
    Ok(Ended::Installed(record))
}

fn finish_with(app: &AppHandle, id: &str, pending: Pending, program: PathBuf) -> Result<(), String> {
    if !pending.choosing { return Err(NOT_FOUND.into()); }
    let program = program_in(&unpacked(&pending.root, &pending.item.id), &program)?;
    spawn(app, id, move |app, id, _| async move {
        // Kept for another try: only the last step failed.
        let record = place_game(&app, &pending.root, &pending.item, program).await
            .map_err(|failure| if can_go_on(&failure) { failure } else { Failure::new(Code::TransferWriteFailed, failure.into_message()) })?;
        blocking(move || forget(&app, &id)).await?;
        Ok(Ended::Installed(record))
    })
}

/// Puts the unpacked game in place and in the library.
async fn place_game(app: &AppHandle, root: &Path, item: &Item, program: PathBuf) -> Result<Managed, Failure> {
    let game = format!("custom:{LIBRARY_PREFIX}{}", item.id);
    if app.state::<AppState>().running.lock().unwrap().iter().any(|running| running.id == game) { return Err(Failure::fixed(Code::TransferWriteFailed, RUNNING)); }
    let (handle, root, item) = (app.clone(), root.to_owned(), item.clone());
    blocking(move || {
        let (record, old) = put_in_place(&data(&handle), &root, &item, &program, now())?;
        register(&handle, &record, &item)?;
        if let Some(old) = old {
            if retry(|| fs::remove_dir_all(&old)).is_err() { crate::failure::warn(Code::StoreRetiredCopyKept, &format!("open games: {} stays for now", old.display())); }
        }
        Ok(record)
    }).await?
}

fn register(app: &AppHandle, record: &Managed, item: &Item) -> Result<(), String> {
    let state = app.state::<AppState>();
    let path = crate::library::real_path(&record.folder.join(&record.program).to_string_lossy());
    let id = record.game.trim_start_matches("custom:").to_owned();
    let mut cache = state.cache.lock().unwrap();
    let mut user = state.user.lock().unwrap();
    let before = user.custom.clone();
    let new = match user.custom.iter_mut().find(|game| game.id == id) {
        // The player's own name and launch options stay through an update.
        Some(game) => { game.path = path; false }
        None => {
            user.custom.push(CustomGame { id: id.clone(), name: item.title.clone(), path, args: Vec::new(), rom_path: None, emulator_profile: None, target: None });
            true
        }
    };
    if new { user.meta.entry(record.game.clone()).or_default().added_at = Some(record.installed_at); }
    if let Err(error) = state.save_user_checked(&user) {
        user.custom = before;
        if new { user.meta.remove(&record.game); }
        return Err(error);
    }
    let Some(custom) = user.custom.iter().find(|game| game.id == id).cloned() else { return Err(NOT_FOUND.into()) };
    drop(user);
    let game = crate::library::custom_game(&custom);
    cache.library.retain(|other| other.id != game.id);
    cache.library.push(game);
    cache.library.sort_by_cached_key(|game| crate::library::sort_key(&game.name));
    state.save_cache(&cache);
    drop(cache);
    crate::allow_assets(app, std::slice::from_ref(&record.folder));
    Ok(())
}

/// Removes a game installed this way: its files, its record and its place in the library.
pub(crate) async fn uninstall(app: &AppHandle, id: &str) -> Result<(), String> {
    let (handle, game) = (app.clone(), id.to_owned());
    let doomed = tauri::async_runtime::spawn_blocking(move || take_away(&data(&handle), &game)).await.map_err(|error| error.to_string())??;
    crate::remove_library_entry_and_snapshot(app.clone(), id.to_owned(), "custom:").await?;
    tauri::async_runtime::spawn_blocking(move || {
        if retry(|| fs::remove_dir_all(&doomed)).is_err() { crate::failure::warn(Code::StoreRetiredCopyKept, &format!("open games: {} stays for now", doomed.display())); }
    }).await.map_err(|error| error.to_string())?;
    let _ = app.emit("game-uninstalled", id);
    Ok(())
}

/// Installs a restart interrupted, shown as paused. Files left for seeding only go now.
pub(crate) fn interrupted(app: &AppHandle) -> Vec<Progress> {
    static SWEPT: std::sync::Once = std::sync::Once::new();
    let data = data(app);
    let list = || read::<BTreeMap<String, Pending>>(&pending_file(&data)).unwrap_or_default();
    SWEPT.call_once(|| for (item, _) in list().into_iter().filter(|(_, pending)| pending.seeding) { forget(app, &format!("{ID_PREFIX}{item}")); });
    let running: HashSet<String> = locked(&JOBS).keys().cloned().collect();
    list().into_iter().filter(|(_, pending)| !pending.seeding).map(|(item, _)| format!("{ID_PREFIX}{item}"))
        .filter(|id| !running.contains(id)).filter_map(|id| paused(&data, &id)).collect()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedInstallOptions {
    title: String,
    version: String,
    location: String,
    /// Already installed: an update goes where the game is.
    location_locked: bool,
    free_bytes: Option<u64>,
    size_bytes: u64,
}

/// What the install dialog offers for a catalog game.
#[tauri::command(async)]
pub fn managed_install_options(app: AppHandle, id: String) -> Result<ManagedInstallOptions, String> {
    let data = data(&app);
    let item = catalog_item(&data, item_id(&id)?)?;
    let installed = records(&data)?.into_iter().find(|record| record.item == item.id && ours(record));
    let current = installed.as_ref().and_then(|record| record.folder.parent()?.parent()).map(Path::to_path_buf);
    let location_locked = current.is_some();
    let root = current.unwrap_or_else(|| crate::store_game_operations::default_root(&app));
    let free_bytes = root.ancestors().find(|folder| folder.is_dir()).and_then(crate::store_game_operations::free_bytes);
    Ok(ManagedInstallOptions { title: item.title, version: item.release.version, location: root.to_string_lossy().into_owned(), location_locked,
        free_bytes, size_bytes: item.release.size })
}

/// The programs of an install that waits for the player to choose one.
#[tauri::command(async)]
pub fn managed_program_choices(app: AppHandle, id: String) -> Result<Vec<ProgramChoice>, String> {
    let pending = pending(&data(&app), item_id(&id)?)?.filter(|pending| pending.choosing).ok_or(NOT_FOUND)?;
    choices(&unpacked(&pending.root, &pending.item.id))
}

/// Where the unpacked files wait while the player looks for the program.
pub(crate) fn pending_folder(app: &AppHandle, id: &str) -> Option<String> {
    let pending = pending(&data(app), item_id(id).ok()?).ok()?.filter(|pending| pending.choosing)?;
    Some(unpacked(&pending.root, &pending.item.id).to_string_lossy().into_owned())
}

/// The names of unfinished installs, for rows whose game is in no list yet.
#[tauri::command(async)]
pub fn managed_install_titles(app: AppHandle) -> Result<BTreeMap<String, String>, String> {
    Ok(read::<BTreeMap<String, Pending>>(&pending_file(&data(&app)))?.into_iter()
        .map(|(item, pending)| (format!("{ID_PREFIX}{item}"), pending.item.title)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);
    impl Folder {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("aster-managed-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("data")).unwrap();
            Self(fs::canonicalize(dir).unwrap())
        }
        fn data(&self) -> PathBuf { self.0.join("data") }
        fn root(&self) -> PathBuf { self.0.join("Games") }
        fn unpack(&self, files: &[(&str, &[u8])]) {
            for (name, bytes) in files {
                let path = unpacked(&self.root(), "supertux").join(name);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, bytes).unwrap();
            }
        }
        fn install(&self, version: &str, keep: &[&str]) -> Result<(Managed, Option<PathBuf>), Failure> {
            put_in_place(&self.data(), &self.root(), &item(version, keep), Path::new("game.exe"), 1)
        }
    }
    impl Drop for Folder { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

    fn item(version: &str, keep: &[&str]) -> Item {
        Item { id: "supertux".into(), title: "SuperTux".into(), cover: None, release: Release { version: version.into(), kind: Kind::Archive, size: 1,
            sha256: String::new(), links: Vec::new(), program: None, keep: keep.iter().map(|name| (*name).to_owned()).collect() } }
    }

    /// The least of a Windows program that folder_import accepts.
    fn program() -> Vec<u8> {
        let mut bytes = vec![0u8; 64 + 94];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[60] = 64;
        let mut word = |at: usize, value: u16| bytes[64 + at..66 + at].copy_from_slice(&value.to_le_bytes());
        word(0, u16::from_le_bytes(*b"PE"));
        word(4, 0x8664);
        word(20, 240);
        word(22, 0x0022);
        word(24, 0x020b);
        word(92, 2);
        bytes
    }

    #[test]
    fn only_harmless_ids_become_folders() {
        for id in ["supertux", "0ad", "open.ttd", "a-b_c"] { assert!(valid_id(id), "{id}"); }
        for id in ["", "..", ".hidden", "a/b", "a\\b", "CON", "nul", "Upper", "a b", "a:b", "x.", "é"] { assert!(!valid_id(id), "{id}"); }
        assert!(!valid_id(&"a".repeat(81)));
        assert!(item_id("opencat:supertux").is_ok() && item_id("romstore:supertux").is_err() && item_id("opencat:../x").is_err());
    }

    #[test]
    fn an_uninstall_needs_both_marks() {
        let folder = Folder::new("marks");
        folder.unpack(&[("game.exe", b"one")]);
        let (record, old) = folder.install("1", &[]).unwrap();
        assert!(old.is_none() && ours(&record));
        fs::write(record.folder.join(MARK), "0".repeat(32)).unwrap();
        assert_eq!(take_away(&folder.data(), &record.game).unwrap_err(), NOT_OURS);
        fs::remove_file(record.folder.join(MARK)).unwrap();
        assert_eq!(take_away(&folder.data(), &record.game).unwrap_err(), NOT_OURS);
        assert!(record.folder.join("game.exe").is_file(), "nothing was touched");
        assert_eq!(take_away(&folder.data(), "custom:open-other").unwrap_err(), NOT_FOUND);
        fs::write(record.folder.join(MARK), &record.marker).unwrap();
        let doomed = take_away(&folder.data(), &record.game).unwrap();
        assert!(!record.folder.exists() && doomed.join("game.exe").is_file() && records(&folder.data()).unwrap().is_empty());
    }

    #[test]
    fn a_record_that_points_elsewhere_deletes_nothing() {
        let folder = Folder::new("elsewhere");
        folder.unpack(&[("game.exe", b"one")]);
        let (record, _) = folder.install("1", &[]).unwrap();
        let victim = folder.0.join("documents");
        fs::create_dir_all(&victim).unwrap();
        fs::write(victim.join(MARK), &record.marker).unwrap();
        for path in [victim.clone(), folder.root().join("open").join("..").join("..").join("documents"), PathBuf::from("open/supertux")] {
            assert!(!ours(&Managed { folder: path.clone(), ..record.clone() }), "{}", path.display());
        }
        assert!(!ours(&Managed { marker: String::new(), ..record.clone() }));
        assert!(!ours(&Managed { item: "other".into(), ..record }));
    }

    #[test]
    fn an_update_keeps_the_saves_and_the_mark() {
        let folder = Folder::new("update");
        folder.unpack(&[("game.exe", b"one"), ("old.pak", b"old"), ("config.ini", b"default")]);
        let (first, _) = folder.install("1", &[]).unwrap();
        fs::create_dir_all(first.folder.join("saves/slot")).unwrap();
        fs::write(first.folder.join("saves/slot/1.sav"), b"progress").unwrap();
        fs::write(first.folder.join("config.ini"), b"mine").unwrap();
        folder.unpack(&[("game.exe", b"two"), ("config.ini", b"default 2")]);
        let (second, old) = folder.install("2", &["saves", "config.ini", "missing", "../outside"]).unwrap();
        assert_eq!((second.version.as_str(), &second.marker, &second.folder), ("2", &first.marker, &first.folder));
        assert_eq!(fs::read(second.folder.join("game.exe")).unwrap(), b"two");
        assert_eq!(fs::read(second.folder.join("saves/slot/1.sav")).unwrap(), b"progress");
        assert_eq!(fs::read(second.folder.join("config.ini")).unwrap(), b"mine");
        assert!(!second.folder.join("old.pak").exists() && old.unwrap().join("old.pak").is_file());
        assert_eq!(records(&folder.data()).unwrap(), [second]);
    }

    #[test]
    fn a_folder_aster_did_not_make_is_never_replaced() {
        let folder = Folder::new("foreign");
        let target = place(&folder.root(), "supertux");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("mine.txt"), b"mine").unwrap();
        folder.unpack(&[("game.exe", b"one")]);
        assert_eq!(folder.install("1", &[]).unwrap_err().message(), FOREIGN);
        assert!(target.join("mine.txt").is_file() && records(&folder.data()).unwrap().is_empty());
    }

    #[test]
    fn an_update_cut_between_the_two_renames_starts_from_the_old_copy() {
        let folder = Folder::new("cut");
        folder.unpack(&[("game.exe", b"one"), ("save.dat", b"progress")]);
        let (first, _) = folder.install("1", &[]).unwrap();
        fs::rename(&first.folder, first.folder.with_file_name(format!("{OLD}supertux"))).unwrap();
        folder.unpack(&[("game.exe", b"two")]);
        let (second, _) = folder.install("2", &["save.dat"]).unwrap();
        assert_eq!(fs::read(second.folder.join("save.dat")).unwrap(), b"progress");
        assert_eq!(fs::read(second.folder.join("game.exe")).unwrap(), b"two");
    }

    #[test]
    fn an_unreadable_list_is_an_error_and_stays() {
        let folder = Folder::new("unreadable");
        write(&installed_file(&folder.data()), &Vec::<Managed>::new()).unwrap();
        fs::write(installed_file(&folder.data()), b"[{").unwrap();
        folder.unpack(&[("game.exe", b"one")]);
        assert!(folder.install("1", &[]).is_err());
        assert!(change_records(&folder.data(), |_| {}).is_err());
        assert_eq!(fs::read(installed_file(&folder.data())).unwrap(), b"[{");
    }

    #[test]
    fn the_program_is_the_named_one_then_the_only_recommended_one() {
        let folder = Folder::new("program");
        let files = unpacked(&folder.root(), "supertux");
        folder.unpack(&[("bin/supertux2.exe", &program()), ("setup.exe", &program()), ("readme.txt", b"text")]);
        assert_eq!(choose(&files, Some("bin/supertux2.exe")), Some(Path::new("bin").join("supertux2.exe")));
        assert_eq!(choose(&files, Some("../../../evil.exe")), Some(Path::new("bin").join("supertux2.exe")), "ignored, then scanned");
        assert_eq!(choose(&files, None), Some(Path::new("bin").join("supertux2.exe")));
        folder.unpack(&[("editor.exe", &program())]);
        assert_eq!(choose(&files, None), None, "two different programs");
        let names: Vec<_> = choices(&files).unwrap().into_iter().map(|choice| choice.path.replace('\\', "/")).collect();
        assert_eq!(names, ["editor.exe", "bin/supertux2.exe"]);
        assert!(program_in(&files, Path::new("readme.txt")).is_err() && program_in(&files, Path::new("../../../data")).is_err());
    }

    #[test]
    fn a_catalog_item_reads_what_the_catalog_writes() {
        let folder = Folder::new("catalog");
        assert_eq!(catalog_item(&folder.data(), "supertux").unwrap_err(), NOT_FOUND);
        let file = folder.data().join("open-catalog").join("catalog.json");
        write(&file, &serde_json::json!({ "version": 1, "items": [{ "id": "supertux", "title": "SuperTux", "licence": "GPL-3.0-or-later",
            "release": { "version": "0.6.3", "date": "2021-12-23", "kind": "archive", "size": 5, "sha256": "ab", "links": ["https://example.org/a.zip"] } }] })).unwrap();
        let item = catalog_item(&folder.data(), "supertux").unwrap();
        assert_eq!((item.release.kind, item.release.version.as_str(), item.release.keep.len()), (Kind::Archive, "0.6.3", 0));
        assert!(catalog_item(&folder.data(), "other").is_err());
    }
}
