//! Trainers for games played alone: FLiNG's, found by the game's title, or a program the player already has.
//!
//! Aster asks FLiNG's site only when the player opens the panel, and downloads only the one the player picks. A
//! trainer is a program nobody signed: it stays off until the player turns it on, is started only while its bytes are
//! the ones the player accepted, runs with the player's own rights, and is never hidden from the antivirus.
use std::{collections::BTreeMap, path::{Path, PathBuf}, sync::Mutex, time::Duration};

use reqwest::Url;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

use crate::{art_match::{detail_search_title, score, search_title}, failure::{Code, Failure}, game_guard::{self, Guard}, model::Game, store::AppState};

const HOST: &str = "flingtrainer.com";
/// The site's own search interface. Its search page is closed to programs (robots.txt).
const SEARCH: &str = "https://flingtrainer.com/wp-json/wp/v2/search";
const PAGE_LIMIT: usize = 8 * 1024 * 1024;
const FILE_LIMIT: usize = 256 * 1024 * 1024;
const PATIENCE: Duration = Duration::from_secs(6);

const NOT_FOUND: &str = "Game not found — refresh the library";
const NOT_ALLOWED: &str = "Trainers are only for games without an anti-cheat";
const NOT_A_PROGRAM: &str = "Choose the trainer's .exe file";
const CHANGED: &str = "The trainer's file has changed. Choose it again to confirm it";
const NONE_SET: &str = "Choose a trainer first";
const NOT_KEPT: &str = "Could not save changes";
const UNREACHABLE: Failure = Failure::fixed(Code::TrainerUnavailable, "Couldn't reach FLiNG's site");
const NO_FILE: Failure = Failure::fixed(Code::TrainerUnavailable, "FLiNG's site has no download for this trainer");
const DAMAGED: Failure = Failure::fixed(Code::TrainerUnavailable, "The trainer could not be opened. Your antivirus may have blocked it");

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Trainer {
    pub path: PathBuf,
    /// What the player accepted.
    pub sha256: String,
    pub game_version: Option<String>,
    pub enabled: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Chosen {
    path: String,
    name: String,
    enabled: bool,
    /// Not the file the player accepted, or no longer there.
    changed: bool,
    game_version: Option<String>,
    /// The file's name has the game's title in it.
    fits: bool,
}

#[derive(Debug, Serialize)]
pub(crate) struct TrainerStatus {
    allowed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
    trainer: Option<Chosen>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct TrainerMatch { title: String, url: String, exact: bool }

type Book = BTreeMap<String, Trainer>;

/// With whether it may be written: a list that could not be read is never replaced.
static BOOK: Mutex<Option<(Book, bool)>> = Mutex::new(None);

fn book<T>(app: &AppHandle, act: impl FnOnce(&mut Book) -> T) -> Result<T, String> {
    let path = app.state::<AppState>().dir().join("trainers.json");
    let mut held = BOOK.lock().unwrap_or_else(|error| error.into_inner());
    let (known, safe) = held.get_or_insert_with(|| crate::store::read_json(&path, Duration::from_millis(500)));
    let mut next = known.clone();
    let answer = act(&mut next);
    if next != *known {
        if !*safe { return Err(NOT_KEPT.into()); }
        crate::store::write_whole(&path, &serde_json::to_vec(&next).map_err(|_| NOT_KEPT)?).map_err(|_| NOT_KEPT)?;
        *known = next;
    }
    Ok(answer)
}

fn find(app: &AppHandle, id: &str) -> Result<Game, String> {
    crate::find_game(&app.state::<AppState>(), id)
        .filter(|game| game.installed && !game.is_app() && game.site.is_none() && game.emulation_platform.is_none() && !game.source_id.starts_with("emu-"))
        .ok_or_else(|| NOT_FOUND.to_owned())
}

fn allowed(app: &AppHandle, game: &Game) -> Result<(), String> {
    if game_guard::check(app, game, PATIENCE).allows_trainer() { Ok(()) } else { Err(NOT_ALLOWED.into()) }
}

/// The accepted file, byte for byte.
fn same(trainer: &Trainer) -> bool { crate::optiscaler::hash(&trainer.path).is_ok_and(|now| now == trainer.sha256) }

/// A file that changed turns its switch off, until the player confirms the new one.
fn checked(trainer: &mut Trainer) -> bool {
    let same = same(trainer);
    if !same { trainer.enabled = false; }
    same
}

fn squeezed(text: &str) -> String { search_title(text).split(' ').collect() }

/// «Elden.Ring.v1.02-v1.16.1.Plus.35.Trainer-FLiNG» is for Elden Ring.
fn fits(file: &str, title: &str) -> bool {
    let title = squeezed(&detail_search_title(title));
    title.len() >= 3 && squeezed(file).contains(&title)
}

/// The versions of the game a file's name gives.
fn version_in(file: &str) -> Option<String> {
    let lower = file.to_ascii_lowercase();
    let start = lower.match_indices('v').map(|(at, _)| at)
        .find(|&at| (at == 0 || !lower.as_bytes()[at - 1].is_ascii_alphanumeric()) && lower.as_bytes().get(at + 1).is_some_and(u8::is_ascii_digit))?;
    let rest = &file[start..];
    let end = rest.to_ascii_lowercase().find(".plus").or_else(|| rest.find(' ')).unwrap_or(rest.len());
    let version = rest[..end].trim_end_matches(['.', '-', '_']);
    (version.len() <= 40).then(|| version.to_owned())
}

fn status(app: &AppHandle, id: &str) -> Result<TrainerStatus, String> {
    let game = find(app, id)?;
    let guard = game_guard::check(app, &game, PATIENCE);
    let trainer = book(app, |book| book.get(id).cloned())?;
    let trainer = match trainer {
        None => None,
        Some(mut trainer) => {
            let (was, unchanged) = (trainer.enabled, checked(&mut trainer));
            if was != trainer.enabled { book(app, |book| if let Some(known) = book.get_mut(id) { known.enabled = false; })?; }
            let name = trainer.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            Some(Chosen { fits: fits(&name, &game.name), path: trainer.path.to_string_lossy().into_owned(), name, enabled: trainer.enabled,
                changed: !unchanged, game_version: trainer.game_version })
        }
    };
    let reason = match guard { Guard::Clear => None, Guard::AntiCheat => Some("antiCheat"), Guard::Unknown => Some("unknown") };
    Ok(TrainerStatus { allowed: guard.allows_trainer(), reason, trainer })
}

#[tauri::command(async)]
pub(crate) fn trainer_status(app: AppHandle, id: String) -> Result<TrainerStatus, String> { status(&app, &id) }

fn is_program(path: &Path) -> bool {
    use std::io::Read;
    let mut start = [0u8; 2];
    path.is_absolute() && path.extension().is_some_and(|kind| kind.eq_ignore_ascii_case("exe"))
        && std::fs::File::open(path).and_then(|mut file| file.read_exact(&mut start)).is_ok() && &start == b"MZ"
}

fn accept(app: &AppHandle, id: &str, path: PathBuf, game_version: Option<String>) -> Result<(), String> {
    if !is_program(&path) { return Err(NOT_A_PROGRAM.into()); }
    let sha256 = crate::optiscaler::hash(&path).map_err(|_| DAMAGED)?;
    let game_version = game_version.or_else(|| version_in(&path.file_stem()?.to_string_lossy()));
    // Off until the player turns it on, also when it takes the place of another.
    book(app, |book| { book.insert(id.to_owned(), Trainer { path, sha256, game_version, enabled: false }); })
}

/// Chooses a program, or confirms the same one after it changed. None: no trainer for this game any more.
#[tauri::command(async)]
pub(crate) fn trainer_set(app: AppHandle, id: String, path: Option<String>) -> Result<TrainerStatus, String> {
    let game = find(&app, &id)?;
    match path {
        Some(path) => { allowed(&app, &game)?; accept(&app, &id, PathBuf::from(path), None)?; }
        None => {
            book(&app, |book| { book.remove(&id); })?;
            let _ = std::fs::remove_dir_all(own_folder(&app, &id));
        }
    }
    status(&app, &id)
}

#[tauri::command(async)]
pub(crate) fn trainer_enable(app: AppHandle, id: String, on: bool) -> Result<TrainerStatus, String> {
    if on {
        allowed(&app, &find(&app, &id)?)?;
        let trainer = book(&app, |book| book.get(&id).cloned())?.ok_or(NONE_SET)?;
        if !same(&trainer) { return Err(CHANGED.into()); }
    }
    book(&app, |book| if let Some(trainer) = book.get_mut(&id) { trainer.enabled = on; })?;
    status(&app, &id)
}

// ---- FLiNG's site.

fn on_the_site(url: &Url) -> bool {
    url.scheme() == "https" && url.port().is_none() && url.username().is_empty() && matches!(url.host_str(), Some(HOST | "www.flingtrainer.com"))
}

fn client() -> Result<reqwest::Client, Failure> {
    let site = reqwest::redirect::Policy::custom(|next| if on_the_site(next.url()) && next.previous().len() < 5 { next.follow() } else { next.stop() });
    reqwest::Client::builder().user_agent(concat!("Aster/", env!("CARGO_PKG_VERSION"))).redirect(site)
        .connect_timeout(Duration::from_secs(15)).read_timeout(Duration::from_secs(45)).build().map_err(|_| UNREACHABLE)
}

async fn get(client: &reqwest::Client, url: Url, limit: usize) -> Result<Vec<u8>, Failure> {
    let mut answer = client.get(url).send().await.map_err(|_| UNREACHABLE)?;
    if !answer.status().is_success() { return Err(UNREACHABLE.with_http(answer.status().as_u16())); }
    let mut bytes = Vec::new();
    while let Some(chunk) = answer.chunk().await.map_err(|_| UNREACHABLE)? {
        if bytes.len() + chunk.len() > limit { return Err(UNREACHABLE); }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// The trainers among the site's answers that may be for this game: the exact title first, then the ones alike.
fn matches(title: &str, answer: &serde_json::Value) -> Vec<TrainerMatch> {
    let (wanted, base) = (search_title(title), detail_search_title(title));
    let mut found: Vec<TrainerMatch> = answer.as_array().into_iter().flatten().filter_map(|row| {
        let url = Url::parse(row.get("url")?.as_str()?).ok().filter(|url| on_the_site(url) && url.path().starts_with("/trainer/"))?;
        // Titles come as the site writes them in a page.
        let shown = dom_query::Document::from(row.get("title")?.as_str()?).text().trim().to_owned();
        let name = search_title(&shown);
        let name = name.strip_suffix(" trainer").unwrap_or(&name);
        let begins = |long: &str, short: &str| !short.is_empty() && long.strip_prefix(short).is_some_and(|rest| rest.is_empty() || rest.starts_with(' '));
        let exact = name == wanted;
        (exact || begins(name, &base) || begins(&wanted, name) || score(title, name) > 0).then(|| TrainerMatch { title: shown, url: url.into(), exact })
    }).collect();
    found.sort_by_key(|one| !one.exact);
    found.truncate(8);
    found
}

#[tauri::command]
pub(crate) async fn trainer_search(app: AppHandle, id: String) -> Result<Vec<TrainerMatch>, String> {
    let game = find(&app, &id)?;
    let client = client()?;
    let mut words = vec![search_title(&game.name), detail_search_title(&game.name)];
    words.dedup();
    for words in words.iter().filter(|words| !words.is_empty()) {
        let address = Url::parse_with_params(SEARCH, [("search", words.as_str()), ("per_page", "30"), ("_fields", "title,url")]).map_err(|_| UNREACHABLE)?;
        let answer = serde_json::from_slice(&get(&client, address, PAGE_LIMIT).await?).map_err(|_| UNREACHABLE)?;
        let found = matches(&game.name, &answer);
        if !found.is_empty() { return Ok(found); }
    }
    Ok(Vec::new())
}

/// The newest file a trainer's page offers: the first of its list.
fn newest(page: &str) -> Option<(Url, String)> {
    let page = dom_query::Document::from(page);
    let link = page.select(".download-attachments a.attachment-link[href]").first();
    let url = Url::parse(&link.attr("href")?).ok().filter(|url| on_the_site(url) && url.path().starts_with("/downloads/"))?;
    let name = link.attr("title").map(|title| title.to_string()).filter(|title| !title.trim().is_empty()).unwrap_or_else(|| link.text().to_string());
    Some((url, name.trim().to_owned()))
}

fn own_folder(app: &AppHandle, id: &str) -> PathBuf {
    let name: String = id.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).take(60).collect();
    app.state::<AppState>().dir().join("trainers").join(name)
}

/// `name` as a file of Windows.
fn file_name(name: &str) -> String {
    let plain: String = name.chars().map(|c| if c.is_control() || r#"\/:*?"<>|"#.contains(c) { '-' } else { c }).take(120).collect();
    let plain = plain.trim_matches([' ', '.']);
    if plain.is_empty() { "Trainer".into() } else { plain.to_owned() }
}

/// The trainer in a download: the program itself, or the one in its archive.
fn unpack(bytes: &[u8], name: &str, folder: &Path) -> Result<PathBuf, Failure> {
    let _ = std::fs::remove_dir_all(folder);
    std::fs::create_dir_all(folder).map_err(|_| NOT_KEPT)?;
    let name = file_name(name);
    if bytes.starts_with(b"MZ") {
        let path = folder.join(if name.to_ascii_lowercase().ends_with(".exe") { name } else { name + ".exe" });
        std::fs::write(&path, bytes).map_err(|_| DAMAGED)?;
        return Ok(path);
    }
    let (archive, files) = (folder.join("download.part"), folder.join("files"));
    std::fs::create_dir_all(&files).and_then(|()| std::fs::write(&archive, bytes)).map_err(|_| NOT_KEPT)?;
    let mut budget = 1024 * 1024 * 1024;
    let done = if bytes.starts_with(b"PK\x03\x04") { crate::bios_folder::unpack_zip(&archive, &files, &mut budget) }
        else if bytes.starts_with(b"7z\xBC\xAF\x27\x1C") { crate::bios_folder::unpack_7z(&archive, &files, &mut budget) }
        else if bytes.starts_with(b"Rar!\x1a\x07") { crate::emulators::emulation_textures::unpack_rar(&archive, &files) }
        else { Err("not an archive".into()) };
    let _ = std::fs::remove_file(&archive);
    done.map_err(|_| DAMAGED)?;
    let mut programs: Vec<_> = std::fs::read_dir(&files).map_err(|_| DAMAGED)?.flatten().map(|entry| entry.path()).filter(|path| is_program(path)).collect();
    programs.sort_by_key(|path| (!path.to_string_lossy().to_ascii_lowercase().contains("trainer"), path.clone()));
    programs.into_iter().next().ok_or(DAMAGED)
}

/// Windows is told where it came from, as a browser does, so its own protections look at it.
fn from_the_internet(path: &Path) {
    #[cfg(windows)]
    {
        let mut zone = path.as_os_str().to_owned();
        zone.push(":Zone.Identifier");
        let _ = std::fs::write(zone, "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://flingtrainer.com/\r\n");
    }
    #[cfg(not(windows))]
    let _ = path;
}

/// Downloads the newest file of a page `trainer_search` found. It is chosen for the game, and still off.
#[tauri::command]
pub(crate) async fn trainer_download(app: AppHandle, id: String, url: String) -> Result<TrainerStatus, String> {
    let page = Url::parse(&url).ok().filter(|url| on_the_site(url) && url.path().starts_with("/trainer/")).ok_or(NO_FILE)?;
    {
        let (app, id) = (app.clone(), id.clone());
        tauri::async_runtime::spawn_blocking(move || allowed(&app, &find(&app, &id)?)).await.map_err(|error| error.to_string())??;
    }
    let client = client()?;
    let text = String::from_utf8_lossy(&get(&client, page, PAGE_LIMIT).await?).into_owned();
    let (link, name) = newest(&text).ok_or(NO_FILE)?;
    let bytes = get(&client, link, FILE_LIMIT).await?;
    tauri::async_runtime::spawn_blocking(move || {
        let path = unpack(&bytes, &name, &own_folder(&app, &id)).inspect_err(|error| crate::failure::warn(error.code, &format!("trainer for {id}: {error}")))?;
        from_the_internet(&path);
        accept(&app, &id, path, version_in(&name))?;
        crate::log::info(&format!("trainer: {name} downloaded for {id}"));
        status(&app, &id)
    }).await.map_err(|error| error.to_string())?
}

// ---- Beside the game.

/// The process of a game started from Aster is there. Everything is looked at again: the game may have been updated.
pub(crate) fn game_started(app: &AppHandle, id: &str) {
    if !book(app, |book| book.get(id).is_some_and(|trainer| trainer.enabled)).unwrap_or(false) { return; }
    let (app, id) = (app.clone(), id.to_owned());
    std::thread::spawn(move || {
        let not = |why: &str| crate::failure::warn(Code::TrainerStartFailed, &format!("trainer for {id} not started: {why}"));
        let Ok(game) = find(&app, &id) else { return not("the game is not in the library") };
        if !game_guard::check(&app, &game, PATIENCE).allows_trainer() { return not("the game may have an anti-cheat"); }
        let Ok(Some(mut trainer)) = book(&app, |book| book.get(&id).cloned()) else { return };
        if !checked(&mut trainer) {
            let _ = book(&app, |book| if let Some(known) = book.get_mut(&id) { known.enabled = false; });
            return not("its file has changed");
        }
        let running = app.state::<AppState>().running.lock().unwrap_or_else(|error| error.into_inner()).iter().any(|game| game.id == id);
        if !trainer.enabled || !running { return; }
        #[cfg(windows)]
        {
            // What Aster starts has Aster's rights: more than the player's own are never passed on.
            if crate::app_controller::process_elevated(std::process::id()) { return not("Aster runs as administrator"); }
            match crate::launcher::open_startup_program(&trainer.path.to_string_lossy()) {
                Ok(()) => crate::log::info(&format!("trainer: started beside {id}")),
                Err(error) => not(&error),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, bytes: &[u8]) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("aster-trainer-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("Trainer.exe");
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn a_changed_or_missing_file_turns_the_trainer_off() {
        let path = file("changed", b"MZ one");
        let mut trainer = Trainer { sha256: crate::optiscaler::hash(&path).unwrap(), path: path.clone(), game_version: None, enabled: true };
        assert!(checked(&mut trainer) && trainer.enabled);
        std::fs::write(&path, b"MZ two").unwrap();
        assert!(!checked(&mut trainer) && !trainer.enabled);
        // The old bytes back do not turn it on again by themselves.
        std::fs::write(&path, b"MZ one").unwrap();
        assert!(checked(&mut trainer) && !trainer.enabled);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        trainer.enabled = true;
        assert!(!checked(&mut trainer) && !trainer.enabled);
    }

    #[test]
    fn only_a_program_can_be_a_trainer() {
        let path = file("program", b"MZ");
        assert!(is_program(&path));
        std::fs::write(&path, b"PK").unwrap();
        assert!(!is_program(&path) && !is_program(Path::new("Trainer.exe")) && !is_program(path.parent().unwrap()));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_files_name_tells_its_game_and_versions() {
        let name = "Elden.Ring.v1.02-v1.16.1.Plus.35.Trainer-FLiNG";
        assert!(fits(name, "ELDEN RING™") && !fits(name, "Hades") && !fits(name, "™"));
        assert_eq!(version_in(name).as_deref(), Some("v1.02-v1.16.1"));
        assert_eq!(version_in("Vampire Trainer"), None);
    }

    #[test]
    fn the_exact_title_comes_first_and_other_games_not_at_all() {
        let row = |title: &str, url: &str| serde_json::json!({ "title": title, "url": url });
        let answer = serde_json::json!([row("Hades II Trainer", "https://flingtrainer.com/trainer/hades-ii-trainer/"),
            row("Hades Trainer", "https://flingtrainer.com/trainer/hades-trainer/"), row("Shadows Trainer", "https://flingtrainer.com/trainer/shadows/"),
            row("Hades Trainer", "https://evil.example/trainer/hades-trainer/"), row("My Trainers Archive", "https://flingtrainer.com/uncategorized/x/")]);
        let found = matches("Hades", &answer);
        assert_eq!(found.iter().map(|one| (one.title.as_str(), one.exact)).collect::<Vec<_>>(), [("Hades Trainer", true), ("Hades II Trainer", false)]);
        let quoted = serde_json::json!([row("Marvel&#8217;s Spider-Man Remastered Trainer", "https://flingtrainer.com/trainer/s/")]);
        assert!(matches("Marvel’s Spider-Man Remastered", &quoted)[0].exact);
    }

    #[test]
    fn the_newest_file_is_the_first_of_the_page_and_never_from_elsewhere() {
        let page = |host: &str| format!(r#"<div class="download-attachments"><table><tr><td><a class="attachment-link" href="https://{host}/downloads/new,," title="A.v2.Trainer-FLiNG">x</a></td></tr>
            <tr><td><a class="attachment-link" href="https://{host}/downloads/old">A.v1</a></td></tr></table></div>"#);
        let (url, name) = newest(&page("flingtrainer.com")).unwrap();
        assert_eq!((url.as_str(), name.as_str()), ("https://flingtrainer.com/downloads/new,,", "A.v2.Trainer-FLiNG"));
        assert!(newest(&page("evil.example")).is_none() && newest("<p>nothing</p>").is_none());
    }

    #[test]
    fn a_name_from_the_site_is_only_a_name() {
        assert_eq!(file_name(r"..\..\x/y:z.exe"), "-..-x-y-z.exe");
        assert_eq!(file_name(" .. "), "Trainer");
    }
}
