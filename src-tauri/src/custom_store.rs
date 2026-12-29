//! Stores the player adds by the address of a `catalog.json`.
//!
//! The catalog is `{ "builtAt", "count", "items": [...] }`, the shape switch-store publishes. Of each item
//! Aster reads `id`, `title`, `cover`, `date`, `version`, `formats` and `links`; three optional extras are
//! understood too: `platform` (a console id, Switch when absent) on the item, `sha256` and `size` on a link.
//! Only direct links are used: a file host's page is a web page, not a game.
//!
//! A catalog is kept on disk and read from there; it is asked for again only when the player reloads it or
//! after `STALE`. A download is checked (container, size, checksum when given), unpacked when it is an
//! archive, put in the emulator's own ROM folder under the catalog's title and imported like any other ROM.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::install::{publish, Progress};
use crate::model::{Game, Launch};
use crate::store::AppState;

pub(crate) const ID_PREFIX: &str = "romstore:";
const STALE: u64 = 12 * 60 * 60;
const CATALOG_LIMIT: u64 = 64 * 1024 * 1024;
const COVER_LIMIT: u64 = 6 * 1024 * 1024;
const MAX_ITEMS: usize = 20_000;
const MAX_STORES: usize = 24;
/// Names looked up in Aster's own console catalog when the store gives no cover.
const MAX_LOOKUPS: usize = 300;
pub(crate) const UNPACKED_LIMIT: u64 = 128 * 1024 * 1024 * 1024;

const NOT_A_CATALOG: &str = "This address does not lead to a game catalog";
const UNREACHABLE: &str = "Couldn't reach the store";
const BAD_ADDRESS: &str = "Enter the https address of a catalog.json";
const NO_DOWNLOAD: &str = "This store has no direct download for this game";
const WEB_PAGE: &str = "The download link opens a web page, not a file";
const INTERRUPTED: &str = "The download was interrupted";
const NOT_A_GAME: &str = "The downloaded file is not a game this emulator can open";
pub(crate) const DAMAGED: &str = "The downloaded file is incomplete or damaged";
pub(crate) const NO_SPACE: &str = "Not enough free space for this game";
const NO_EMULATOR: &str = "Set up an emulator and choose its ROM folder first.";
pub(crate) const DISK: &str = "Could not write to the ROM folder";

/// Held while the list of stores or the installed list is read and written back.
static FILES: Mutex<()> = Mutex::new(());
static JOBS: LazyLock<Mutex<HashMap<String, Arc<AtomicBool>>>> = LazyLock::new(Default::default);
static DOWNLOADS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedStore {
    id: String,
    name: String,
    url: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct CachedCatalog {
    fetched_at: u64,
    etag: Option<String>,
    items: Vec<Item>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Item {
    id: String,
    title: String,
    cover: Option<String>,
    date: Option<String>,
    version: Option<String>,
    formats: Vec<String>,
    platform: String,
    downloads: Vec<Download>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct Download {
    pub url: String,
    pub mirror: bool,
    pub sha256: Option<String>,
    pub size: Option<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StoreCatalog {
    id: String,
    name: String,
    url: String,
    fetched_at: u64,
    games: Vec<Game>,
    /// The ids of the games that have something to download.
    downloadable: Vec<String>,
    /// Store game id → the library game it was installed as.
    installed: BTreeMap<String, String>,
    /// Set when the saved copy is shown because the store could not be asked.
    error: Option<String>,
}

pub(crate) fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs()
}

fn hash(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))[..16].to_owned()
}

fn folder(state: &AppState) -> PathBuf { state.dir().join("custom-stores") }
fn stores_file(state: &AppState) -> PathBuf { folder(state).join("stores.json") }
fn installed_file(state: &AppState) -> PathBuf { folder(state).join("installed.json") }
fn catalog_file(state: &AppState, id: &str) -> PathBuf { folder(state).join(format!("catalog-{id}.json")) }

/// `None` when the file is not there; an unreadable file is an error, so it is never replaced by an empty one.
pub(crate) fn read_json<T: serde::de::DeserializeOwned>(file: &Path) -> Result<Option<T>, String> {
    match fs::read(file) {
        Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|_| "Could not read your stores".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err("Could not read your stores".into()),
    }
}

pub(crate) fn write_json<T: Serialize>(file: &Path, value: &T) -> Result<(), String> {
    let failed = |_| "Could not save changes".to_owned();
    if let Some(parent) = file.parent() { fs::create_dir_all(parent).map_err(failed)?; }
    crate::store::write_whole(file, &serde_json::to_vec(value).map_err(|error| error.to_string())?).map_err(failed)
}

fn saved_stores(state: &AppState) -> Result<Vec<SavedStore>, String> {
    Ok(read_json(&stores_file(state))?.unwrap_or_default())
}

/// Plain http is for a catalog in the player's own network or on this PC; everything else must be https.
pub(crate) fn allowed(url: &Url) -> bool {
    match url.scheme() {
        "https" => url.host_str().is_some(),
        "http" => url.host_str().is_some_and(|host| {
            let host = host.trim_start_matches('[').trim_end_matches(']');
            host.eq_ignore_ascii_case("localhost") || match host.parse::<std::net::IpAddr>() {
                Ok(std::net::IpAddr::V4(ip)) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
                Ok(std::net::IpAddr::V6(ip)) => ip.is_loopback() || ip.is_unique_local(),
                Err(_) => false,
            }
        }),
        _ => false,
    }
}

pub(crate) fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::custom(|redirect| {
            if redirect.previous().len() >= 10 || !allowed(redirect.url()) { redirect.error("Unexpected redirect") } else { redirect.follow() }
        }))
        .user_agent(concat!("Aster/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(12))
        .read_timeout(Duration::from_secs(45))
        .build().map_err(|error| error.to_string())
}

/// Where the catalog can be for what the player typed: the file itself, or the page or repository it belongs to.
fn catalog_addresses(typed: &str) -> Result<Vec<Url>, String> {
    let typed = typed.trim();
    if typed.is_empty() || typed.len() > 2048 { return Err(BAD_ADDRESS.into()); }
    let text = if typed.contains("://") { typed.to_owned() } else { format!("https://{typed}") };
    let mut url = Url::parse(&text).map_err(|_| BAD_ADDRESS)?;
    if !allowed(&url) || !url.username().is_empty() || url.password().is_some() { return Err(BAD_ADDRESS.into()); }
    url.set_fragment(None);
    if url.host_str() == Some("github.com") {
        let parts: Vec<String> = url.path_segments().into_iter().flatten().filter(|part| !part.is_empty()).map(str::to_owned).collect();
        let raw = |rest: &str| Url::parse(&format!("https://raw.githubusercontent.com/{}/{}/{rest}", parts[0], parts[1].trim_end_matches(".git")));
        if parts.len() > 4 && matches!(parts[2].as_str(), "blob" | "raw") {
            return raw(&parts[3..].join("/")).map(|url| vec![url]).map_err(|_| BAD_ADDRESS.into());
        }
        if parts.len() == 2 {
            return Ok(["catalog.json", "public/catalog.json", "data/catalog.json", "docs/catalog.json"].iter()
                .filter_map(|file| raw(&format!("HEAD/{file}")).ok()).collect());
        }
    }
    let mut addresses = vec![url.clone()];
    if !url.path().to_ascii_lowercase().ends_with(".json") {
        let mut site = url;
        site.set_query(None);
        if !site.path().ends_with('/') { site.set_path(&format!("{}/", site.path())); }
        if let Ok(inside) = site.join("catalog.json") { addresses.push(inside); }
    }
    Ok(addresses)
}

fn text(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) => Some(text.trim().to_owned()).filter(|text| !text.is_empty()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// The entities a title taken from a web page carries (`&amp;`, `&#8217;`).
fn plain_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let decoded = rest.find(';').filter(|end| *end <= 10).and_then(|end| {
            let name = &rest[1..end];
            let character = match name {
                "amp" => '&', "lt" => '<', "gt" => '>', "quot" => '"', "apos" => '\'', "nbsp" => ' ',
                _ => {
                    let number = name.strip_prefix('#')?;
                    let code = match number.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                        None => number.parse().ok()?,
                    };
                    char::from_u32(code)?
                }
            };
            Some((character, end))
        });
        match decoded {
            Some((character, end)) => { out.push(character); rest = &rest[end + 1..]; }
            None => { out.push('&'); rest = &rest[1..]; }
        }
    }
    out.push_str(rest);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The game's name alone: «Some Game [0100…000][v0] (NSP, XCI) Switch» → «Some Game».
fn store_title(raw: &str) -> String {
    let title = plain_text(raw);
    // The words of the listing can stand after the tags as well as before them.
    let name = without_listing_words(&crate::emulators::store_title(&without_listing_words(&title)));
    if name.is_empty() { title } else { name }
}

fn without_listing_words(title: &str) -> String {
    let mut words: Vec<&str> = title.split(' ').collect();
    let noise = |word: &str| {
        let word = word.trim_matches(|c: char| !c.is_alphanumeric()).to_ascii_lowercase();
        word.is_empty() || matches!(word.as_str(), "nsp" | "xci" | "nsz" | "xcz" | "nup" | "nro")
    };
    let mut dropped = false;
    while words.len() > 1 && noise(words[words.len() - 1]) { dropped |= words.pop().is_some_and(|word| word.chars().any(char::is_alphanumeric)); }
    // «Switch» is part of the listing only beside a format: «Nintendo Switch Sports» and «Kill Switch» keep it.
    if dropped && words.len() > 1 && words[words.len() - 1].eq_ignore_ascii_case("switch") {
        words.pop();
        if words.len() > 1 && words[words.len() - 1].eq_ignore_ascii_case("nintendo") { words.pop(); }
    }
    words.join(" ").trim_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '–' | '|' | ',')).to_owned()
}

fn read_catalog(bytes: &[u8], base: &Url) -> Result<(Option<String>, Vec<Item>), String> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let value: Value = serde_json::from_slice(bytes).map_err(|_| NOT_A_CATALOG)?;
    let name = text(value.get("name")).map(|name| plain_text(&name).chars().take(80).collect());
    let list = value.as_array().or_else(|| value.get("items").and_then(Value::as_array)).ok_or(NOT_A_CATALOG)?;
    let mut seen = HashSet::new();
    let items: Vec<Item> = list.iter().take(MAX_ITEMS).filter_map(|entry| read_item(entry, base))
        .filter(|item| seen.insert(item.id.clone())).collect();
    if items.is_empty() && !list.is_empty() { return Err(NOT_A_CATALOG.into()); }
    Ok((name, items))
}

fn read_item(entry: &Value, base: &Url) -> Option<Item> {
    let title: String = store_title(&text(entry.get("title")).or_else(|| text(entry.get("name")))?)
        .chars().filter(|c| !c.is_control()).take(180).collect();
    if title.is_empty() { return None; }
    let own = text(entry.get("id")).or_else(|| text(entry.get("wpId"))).or_else(|| text(entry.get("slug"))).unwrap_or_else(|| title.clone());
    let id = if own.len() <= 80 && own.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')) { own } else { hash(&own) };
    let link = |value: Option<&Value>| base.join(&text(value)?).ok().filter(allowed).map(String::from);
    let platform = match text(entry.get("platform")) {
        None => "switch",
        Some(name) => {
            let name = name.to_ascii_lowercase();
            crate::emulation_catalog::console_by_id(&name).or_else(|| crate::emulation_catalog::console_by_alias(&name))?.id
        }
    };
    let mut downloads: Vec<Download> = entry.get("links").and_then(Value::as_array).into_iter().flatten().filter_map(|entry| {
        if text(entry.get("kind")).is_some_and(|kind| !kind.eq_ignore_ascii_case("game")) { return None; }
        if text(entry.get("host")).is_some_and(|host| !host.eq_ignore_ascii_case("direct")) { return None; }
        Some(Download {
            url: link(entry.get("url"))?,
            mirror: entry.get("mirror").and_then(Value::as_bool).unwrap_or(false),
            sha256: text(entry.get("sha256")).map(|sum| sum.to_ascii_lowercase())
                .filter(|sum| sum.len() == 64 && sum.bytes().all(|b| b.is_ascii_hexdigit())),
            size: entry.get("size").and_then(Value::as_u64).filter(|size| *size > 0),
        })
    }).collect();
    downloads.sort_by_key(|download| download.mirror);
    Some(Item {
        id, title, downloads, platform: platform.to_owned(),
        cover: link(entry.get("cover")),
        date: text(entry.get("date")).map(|date| date.chars().take(10).collect::<String>())
            .filter(|date| date.len() >= 4 && date.bytes().all(|b| b.is_ascii_digit() || b == b'-')),
        version: text(entry.get("version")).map(|version| version.chars().take(40).collect()),
        formats: entry.get("formats").and_then(Value::as_array).into_iter().flatten()
            .filter_map(|format| text(Some(format))).take(8).collect(),
    })
}

pub(crate) async fn body(mut response: reqwest::Response, limit: u64) -> Result<Vec<u8>, String> {
    if response.content_length().is_some_and(|length| length > limit) { return Err(NOT_A_CATALOG.into()); }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| UNREACHABLE)? {
        if (bytes.len() + chunk.len()) as u64 > limit { return Err(NOT_A_CATALOG.into()); }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

enum Answer { Same, New { name: Option<String>, catalog: CachedCatalog } }

async fn fetch_catalog(url: &Url, etag: Option<&str>) -> Result<Answer, String> {
    let mut request = client()?.get(url.clone()).header(reqwest::header::ACCEPT, "application/json, */*;q=0.5");
    if let Some(etag) = etag { request = request.header(reqwest::header::IF_NONE_MATCH, etag); }
    let response = request.send().await.map_err(|_| UNREACHABLE)?;
    if response.status() == reqwest::StatusCode::NOT_MODIFIED { return Ok(Answer::Same); }
    if response.status() == reqwest::StatusCode::NOT_FOUND { return Err(NOT_A_CATALOG.into()); }
    if !response.status().is_success() { return Err(UNREACHABLE.into()); }
    let base = response.url().clone();
    let etag = response.headers().get(reqwest::header::ETAG).and_then(|value| value.to_str().ok()).map(str::to_owned);
    let bytes = body(response, CATALOG_LIMIT).await?;
    let (name, items) = tauri::async_runtime::spawn_blocking(move || read_catalog(&bytes, &base))
        .await.map_err(|error| error.to_string())??;
    Ok(Answer::New { name, catalog: CachedCatalog { fetched_at: now(), etag, items } })
}

/// Pictures for what the catalog leaves out: the cover Aster's own console catalog has for exactly that name,
/// and a local copy of covers served over plain http, which the interface does not load.
async fn complete_covers(app: &AppHandle, items: &mut [Item]) {
    let art = app.state::<AppState>().art_dir();
    let mut lookups = 0;
    let until = Instant::now() + Duration::from_secs(40);
    let web = client().ok();
    for item in items.iter_mut() {
        if Instant::now() > until { return; }
        match item.cover.as_deref() {
            Some(cover) if cover.starts_with("http://") => {
                let saved = match &web { Some(web) => local_cover(web, cover, &art).await, None => None };
                item.cover = saved;
            }
            None if lookups < MAX_LOOKUPS => {
                lookups += 1;
                let search = crate::emulation_metadata::emulation_metadata_search(item.platform.clone(), item.title.clone());
                match tokio::time::timeout(Duration::from_secs(25), search).await {
                    Ok(Ok(found)) => item.cover = found.iter().find_map(|result| result.exact_cover(&item.title)),
                    // No catalog on this PC, or a slow line: the next reload tries again.
                    _ => lookups = MAX_LOOKUPS,
                }
            }
            _ => {}
        }
    }
}

async fn local_cover(web: &reqwest::Client, address: &str, art: &Path) -> Option<String> {
    let folder = art.join("custom-stores");
    let known = ["png", "jpg", "webp"].iter().map(|ext| folder.join(format!("{}.{ext}", hash(address)))).find(|file| file.is_file());
    if let Some(file) = known { return Some(file.to_string_lossy().into_owned()); }
    let response = web.get(address).timeout(Duration::from_secs(10)).send().await.ok()?.error_for_status().ok()?;
    let bytes = body(response, COVER_LIMIT).await.ok()?;
    let ext = if bytes.starts_with(b"\x89PNG") { "png" } else if bytes.starts_with(b"\xff\xd8\xff") { "jpg" }
        else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") { "webp" } else { return None };
    fs::create_dir_all(&folder).ok()?;
    let file = folder.join(format!("{}.{ext}", hash(address)));
    crate::store::write_whole(&file, &bytes).ok()?;
    Some(file.to_string_lossy().into_owned())
}

fn game_id(store: &str, item: &str) -> String { format!("{ID_PREFIX}{store}:{item}") }

fn store_game(store: &str, item: &Item) -> Game {
    let mut game = Game::new("romstore", format!("{store}:{}", item.id), item.title.clone(), Launch::Uri { uri: String::new() });
    game.source = "custom".into();
    game.installed = false;
    game.tags = vec!["store".into()];
    game.emulation_platform = Some(item.platform.clone());
    game.release_date = item.date.clone();
    game.genres = item.formats.iter().cloned().take(1).collect();
    if let Some(cover) = &item.cover {
        game.art.cover.push(cover.clone());
        game.art.hero.push(cover.clone());
    }
    game
}

/// The installed list without the games that have left the library since.
fn installed(state: &AppState) -> BTreeMap<String, String> {
    let _files = FILES.lock().unwrap();
    let mut list: BTreeMap<String, String> = read_json(&installed_file(state)).ok().flatten().unwrap_or_default();
    let user = state.user.lock().unwrap();
    let present: HashSet<&str> = user.custom.iter().map(|game| game.id.as_str()).collect();
    list.retain(|_, game| game.strip_prefix("custom:").is_some_and(|id| present.contains(id)));
    list
}

fn answer(state: &AppState, store: SavedStore, catalog: CachedCatalog, error: Option<String>) -> StoreCatalog {
    let prefix = game_id(&store.id, "");
    StoreCatalog {
        games: catalog.items.iter().map(|item| store_game(&store.id, item)).collect(),
        downloadable: catalog.items.iter().filter(|item| !item.downloads.is_empty()).map(|item| game_id(&store.id, &item.id)).collect(),
        installed: installed(state).into_iter().filter(|(id, _)| id.starts_with(&prefix)).collect(),
        fetched_at: catalog.fetched_at, id: store.id, name: store.name, url: store.url, error,
    }
}

#[tauri::command(async)]
pub fn custom_stores(state: State<'_, AppState>) -> Result<Vec<SavedStore>, String> {
    let _files = FILES.lock().unwrap();
    saved_stores(&state)
}

#[tauri::command]
pub async fn custom_store_add(app: AppHandle, url: String) -> Result<Vec<SavedStore>, String> {
    let state = app.state::<AppState>();
    let mut failure = NOT_A_CATALOG.to_owned();
    for address in catalog_addresses(&url)? {
        match fetch_catalog(&address, None).await {
            Ok(Answer::New { name, mut catalog }) => {
                let id = hash(address.as_str());
                {
                    let stores = { let _files = FILES.lock().unwrap(); saved_stores(&state)? };
                    if stores.iter().any(|store| store.id == id) { return Err("This store is already in Aster".into()); }
                    if stores.len() >= MAX_STORES { return Err("Remove a store before adding another".into()); }
                }
                complete_covers(&app, &mut catalog.items).await;
                let host = address.host_str().unwrap_or_default();
                let name = name.unwrap_or_else(|| match (host, address.path_segments().and_then(|mut parts| parts.nth(1))) {
                    ("raw.githubusercontent.com", Some(repository)) => repository.to_owned(),
                    _ => host.trim_start_matches("www.").to_owned(),
                });
                let _files = FILES.lock().unwrap();
                write_json(&catalog_file(&state, &id), &catalog)?;
                let mut stores = saved_stores(&state)?;
                if !stores.iter().any(|store| store.id == id) { stores.push(SavedStore { id, name, url: address.into() }); }
                write_json(&stores_file(&state), &stores)?;
                return Ok(stores);
            }
            Ok(Answer::Same) => {}
            Err(error) => failure = error,
        }
    }
    Err(failure)
}

/// The store leaves Aster; the games installed from it stay in the library.
#[tauri::command(async)]
pub fn custom_store_remove(state: State<'_, AppState>, id: String) -> Result<Vec<SavedStore>, String> {
    let _files = FILES.lock().unwrap();
    let mut stores = saved_stores(&state)?;
    let before = stores.len();
    stores.retain(|store| store.id != id);
    if stores.len() == before { return Ok(stores); }
    write_json(&stores_file(&state), &stores)?;
    let _ = fs::remove_file(catalog_file(&state, &id));
    Ok(stores)
}

#[tauri::command]
pub async fn custom_store_catalog(app: AppHandle, id: String, reload: bool) -> Result<StoreCatalog, String> {
    let state = app.state::<AppState>();
    let (store, cached) = {
        let _files = FILES.lock().unwrap();
        let store = saved_stores(&state)?.into_iter().find(|store| store.id == id).ok_or("This store is no longer in Aster")?;
        // A damaged cache is only a cache: it is fetched again.
        (store, read_json::<CachedCatalog>(&catalog_file(&state, &id)).ok().flatten())
    };
    if let Some(cached) = &cached {
        if !reload && now().saturating_sub(cached.fetched_at) < STALE { return Ok(answer(&state, store, cached.clone(), None)); }
    }
    let address = Url::parse(&store.url).ok().filter(allowed).ok_or(BAD_ADDRESS)?;
    let fresh = match fetch_catalog(&address, cached.as_ref().and_then(|cached| cached.etag.as_deref())).await {
        Ok(Answer::New { mut catalog, .. }) => {
            // Covers already found stay: only what is new is looked up.
            let known: HashMap<_, _> = cached.iter().flat_map(|cached| &cached.items)
                .filter_map(|item| Some((item.id.as_str(), (item.title.as_str(), item.cover.as_ref()?)))).collect();
            for item in catalog.items.iter_mut().filter(|item| item.cover.is_none()) {
                item.cover = known.get(item.id.as_str()).filter(|(title, _)| *title == item.title).map(|(_, cover)| (*cover).clone());
            }
            complete_covers(&app, &mut catalog.items).await;
            catalog
        }
        Ok(Answer::Same) => CachedCatalog { fetched_at: now(), ..cached.unwrap_or_default() },
        Err(error) => return match cached {
            Some(cached) => Ok(answer(&state, store, cached, Some(error))),
            None => Err(error),
        },
    };
    {
        let _files = FILES.lock().unwrap();
        // Removed while it was being read: its cache must not come back.
        if saved_stores(&state)?.iter().any(|saved| saved.id == store.id) { write_json(&catalog_file(&state, &store.id), &fresh)?; }
    }
    Ok(answer(&state, store, fresh, None))
}

/// The folder a console's downloads go to when no emulator has one yet: the one in the player's emulation
/// folder, or a new one beside Aster's own emulators.
#[tauri::command(async)]
pub fn custom_store_rom_folder(state: State<'_, AppState>, platform: String) -> Result<String, String> {
    let console = crate::emulation_catalog::console_by_id(&platform).ok_or("Unknown emulation console")?;
    let roots: Vec<PathBuf> = {
        let user = state.user.lock().unwrap();
        user.settings.aster.as_ref().and_then(|aster| aster.get("emulation")).and_then(|emulation| emulation.get("roots"))
            .and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(PathBuf::from).collect()
    };
    let found = roots.iter().filter(|root| root.is_absolute())
        .flat_map(|root| [root.join("roms").join(console.id), root.join(console.id)]).find(|folder| folder.is_dir());
    let folder = found.unwrap_or_else(|| {
        let paths = crate::paths::get();
        paths.root().unwrap_or_else(|| paths.data()).join("Emulation").join("roms").join(console.id)
    });
    fs::create_dir_all(&folder).map_err(|_| DISK)?;
    Ok(folder.to_string_lossy().into_owned())
}

pub(crate) fn start(app: &AppHandle, id: &str) -> Result<(), String> {
    let (store, item) = id.strip_prefix(ID_PREFIX).and_then(|rest| rest.split_once(':')).ok_or("Game not found")?;
    let state = app.state::<AppState>();
    let item = {
        let _files = FILES.lock().unwrap();
        if !saved_stores(&state)?.iter().any(|saved| saved.id == store) { return Err("This store is no longer in Aster".into()); }
        read_json::<CachedCatalog>(&catalog_file(&state, store))?.unwrap_or_default().items.into_iter()
            .find(|entry| entry.id == item).ok_or("Game not found")?
    };
    if item.downloads.is_empty() { return Err(NO_DOWNLOAD.into()); }
    let cancelled = {
        let mut jobs = JOBS.lock().unwrap();
        if jobs.contains_key(id) { return Ok(()); }
        let flag = Arc::new(AtomicBool::new(false));
        jobs.insert(id.to_owned(), flag.clone());
        flag
    };
    let (app, id) = (app.clone(), id.to_owned());
    tauri::async_runtime::spawn(async move {
        let result = install(&app, &id, &item, &cancelled).await;
        JOBS.lock().unwrap().remove(&id);
        let mut end = Progress { id: id.clone(), ..Progress::default() };
        match result {
            Ok(Some((game, format))) => {
                crate::log::info(&format!("custom store: {id} installed as {game}"));
                let _ = app.emit("custom-store-installed", serde_json::json!({ "id": id, "game": game, "format": format }));
                end.state = "done".into();
                end.percent = 100.0;
            }
            Ok(None) => end.state = "canceled".into(),
            Err(error) => {
                crate::log::warn(&format!("custom store: {id}: {error}"));
                end.state = "error".into();
                end.error = Some(error);
            }
        }
        publish(&app, end);
    });
    Ok(())
}

pub(crate) fn cancel(app: &AppHandle, id: &str) {
    match JOBS.lock().unwrap().get(id) {
        Some(flag) => flag.store(true, Ordering::Release),
        // Stopped while its emulator was still being set up: there is no job yet, only the row in the interface.
        None => publish(app, Progress { id: id.to_owned(), state: "canceled".into(), ..Progress::default() }),
    }
}

/// Removes the download's own folder however the job ends.
struct Staging(PathBuf);
impl Drop for Staging { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

async fn install(app: &AppHandle, id: &str, item: &Item, cancelled: &Arc<AtomicBool>) -> Result<Option<(String, String)>, String> {
    let report = |state: &str, downloaded: u64, total: u64| publish(app, Progress {
        id: id.to_owned(), state: state.into(), downloaded, total,
        percent: if total > 0 { (downloaded as f64 / total as f64 * 100.0) as f32 } else { 0.0 },
        ..Progress::default()
    });
    report("pending", 0, 0);
    let _turn = tokio::select! {
        biased;
        _ = crate::emulation_metadata::wait_for_cancellation(cancelled) => return Ok(None),
        turn = DOWNLOADS.acquire() => turn.map_err(|error| error.to_string())?,
    };
    let settings = app.state::<AppState>().user.lock().unwrap().settings.clone();
    let platform = item.platform.clone();
    let target = tauri::async_runtime::spawn_blocking(move || crate::emulators::store_target(&settings, &platform))
        .await.map_err(|error| error.to_string())?.ok_or(NO_EMULATOR)?;
    // Beside the ROM folder, on the same drive: the finished game only changes name, and no scan sees half of one.
    let beside = target.folder().parent().filter(|parent| parent.parent().is_some()).unwrap_or(target.folder());
    let stage = beside.join(".aster-store").join(hash(id));
    let _ = fs::remove_dir_all(&stage);
    fs::create_dir_all(&stage).map_err(|_| DISK)?;
    let staging = Staging(stage);

    let mut failure = NO_DOWNLOAD.to_owned();
    let mut ready = None;
    for (index, download) in item.downloads.iter().enumerate() {
        let part = staging.0.join(format!("{index}.part"));
        let result = async {
            let Some(name) = fetch(download, &part, cancelled, &|done, total| report("downloading", done, total)).await? else { return Ok(None) };
            let size = fs::metadata(&part).map_err(|_| DISK)?.len();
            report("installing", size, size);
            let (part, output, flag, target) = (part.clone(), staging.0.join(format!("{index}")), cancelled.clone(), target.clone());
            let formats = item.formats.clone();
            tauri::async_runtime::spawn_blocking(move || unpack_game(&part, &name, &output, &formats, &target, &flag))
                .await.map_err(|error| error.to_string())?
        }.await;
        match result {
            Ok(Some(found)) => { ready = Some(found); break; }
            Ok(None) => return Ok(None),
            Err(error) => {
                crate::log::warn(&format!("custom store: {id}: link {}: {error}", index + 1));
                failure = error;
                let _ = fs::remove_file(&part);
            }
        }
    }
    let Some(found) = ready else { return Err(failure) };
    // From here on the game is put in place and registered as one step: a late Cancel changes nothing.
    if cancelled.load(Ordering::Acquire) { return Ok(None); }
    let (title, place, format) = (item.title.clone(), target.clone(), found.format.clone());
    let path = tauri::async_runtime::spawn_blocking(move || put_in_place(&found, &title, place.folder()))
        .await.map_err(|error| error.to_string())??;
    drop(staging);
    let game = crate::emulators::store_import(app, &target, &path, &item.title, item.cover.as_deref()).await?;
    let state = app.state::<AppState>();
    let _files = FILES.lock().unwrap();
    let mut list: BTreeMap<String, String> = read_json(&installed_file(&state)).ok().flatten().unwrap_or_default();
    list.insert(id.to_owned(), game.clone());
    if let Err(error) = write_json(&installed_file(&state), &list) { crate::log::warn(&format!("custom store: {error}")); }
    Ok(Some((game, format)))
}

/// The name the server gives the file, or the address's own.
pub(crate) fn file_name(response: &reqwest::Response) -> String {
    let header = response.headers().get(reqwest::header::CONTENT_DISPOSITION).and_then(|value| value.to_str().ok()).unwrap_or_default();
    let decode = |text: &str| percent_encoding::percent_decode_str(text).decode_utf8_lossy().into_owned();
    let extended = header.split(';').map(str::trim).find_map(|part| part.strip_prefix("filename*="))
        .and_then(|value| value.rsplit('\'').next()).map(decode);
    let plain = header.split(';').map(str::trim).find_map(|part| part.strip_prefix("filename=")).map(|value| value.trim_matches('"').to_owned());
    let name = extended.or(plain).filter(|name| !name.is_empty())
        .unwrap_or_else(|| decode(response.url().path_segments().and_then(|mut parts| parts.next_back()).unwrap_or_default()));
    name.rsplit(['/', '\\']).next().unwrap_or_default().to_owned()
}

/// Downloads `download` into `part` and returns the file's name; `None` when the player stopped it. A dropped
/// line goes on from where it was, when the server says the file is still the same one.
pub(crate) async fn fetch(download: &Download, part: &Path, cancelled: &AtomicBool, progress: &(dyn Fn(u64, u64) + Sync)) -> Result<Option<String>, String> {
    use reqwest::header::{ACCEPT_ENCODING, CONTENT_RANGE, CONTENT_TYPE, ETAG, IF_RANGE, LAST_MODIFIED, RANGE};
    use tokio::io::AsyncWriteExt;
    let address = Url::parse(&download.url).ok().filter(allowed).ok_or(NO_DOWNLOAD)?;
    let web = client()?;
    let mut version: Option<String> = None;
    let mut name = String::new();
    let mut total = download.size.unwrap_or(0);
    let mut received = 0u64;
    let mut file = tokio::fs::File::create(part).await.map_err(|_| DISK)?;
    let mut waits = [1u64, 3, 8, 15].iter();
    loop {
        let attempt: Result<bool, bool> = async {
            let mut request = web.get(address.clone()).header(ACCEPT_ENCODING, "identity");
            if received > 0 {
                if let Some(version) = &version { request = request.header(RANGE, format!("bytes={received}-")).header(IF_RANGE, version.as_str()); }
            }
            // `true` as error: worth another try.
            let mut response = request.send().await.map_err(|error| !error.is_redirect())?;
            let status = response.status();
            if !status.is_success() { return Err(status.is_server_error() || matches!(status.as_u16(), 408 | 429)); }
            let resumed = status == reqwest::StatusCode::PARTIAL_CONTENT && response.headers().get(CONTENT_RANGE)
                .and_then(|value| value.to_str().ok()).is_some_and(|range| range.starts_with(&format!("bytes {received}-")));
            if received > 0 && !resumed {
                file.set_len(0).await.map_err(|_| false)?;
                tokio::io::AsyncSeekExt::seek(&mut file, SeekFrom::Start(0)).await.map_err(|_| false)?;
                received = 0;
            }
            let header = |name| response.headers().get(name).and_then(|value| value.to_str().ok()).map(str::to_owned);
            if header(CONTENT_TYPE).is_some_and(|kind| kind.to_ascii_lowercase().starts_with("text/html")) {
                name = String::from("\0");
                return Err(false);
            }
            // A weak tag does not promise the same bytes.
            version = header(ETAG).filter(|tag| !tag.starts_with("W/")).or_else(|| header(LAST_MODIFIED));
            name = file_name(&response);
            if let Some(length) = response.content_length() { total = received + length; }
            if total > 0 && part.parent().and_then(crate::emulators::emulation_textures::free_space).is_some_and(|free| free < total - received.min(total) + 256 * 1024 * 1024) {
                name = String::from("\u{1}");
                return Err(false);
            }
            progress(received, total);
            let mut told = Instant::now();
            loop {
                let chunk = tokio::select! {
                    biased;
                    _ = crate::emulation_metadata::wait_for_cancellation(cancelled) => return Ok(false),
                    chunk = response.chunk() => chunk.map_err(|_| true)?,
                };
                let Some(chunk) = chunk else { break };
                file.write_all(&chunk).await.map_err(|_| { name = String::from("\u{2}"); false })?;
                received += chunk.len() as u64;
                if told.elapsed() >= Duration::from_millis(200) { progress(received, total); told = Instant::now(); }
            }
            if total > 0 && received < total { return Err(true); }
            Ok(true)
        }.await;
        match attempt {
            Ok(true) => break,
            Ok(false) => return Ok(None),
            Err(again) => {
                match name.as_str() { "\0" => return Err(WEB_PAGE.into()), "\u{1}" => return Err(NO_SPACE.into()), "\u{2}" => return Err(DISK.into()), _ => {} }
                let Some(wait) = waits.next().filter(|_| again) else { return Err(INTERRUPTED.into()) };
                tokio::select! {
                    biased;
                    _ = crate::emulation_metadata::wait_for_cancellation(cancelled) => return Ok(None),
                    _ = tokio::time::sleep(Duration::from_secs(*wait)) => {}
                }
            }
        }
    }
    file.flush().await.map_err(|_| DISK)?;
    file.sync_all().await.map_err(|_| DISK)?;
    drop(file);
    progress(received, received);
    if let Some(expected) = download.sha256.clone() {
        let part = part.to_path_buf();
        let actual = tauri::async_runtime::spawn_blocking(move || -> io::Result<String> {
            let mut file = fs::File::open(part)?;
            let mut digest = Sha256::new();
            io::copy(&mut file, &mut digest)?;
            Ok(format!("{:x}", digest.finalize()))
        }).await.map_err(|error| error.to_string())?.map_err(|_| DISK)?;
        if actual != expected { return Err(DAMAGED.into()); }
    }
    Ok(Some(name))
}

#[derive(Debug, PartialEq)]
pub(crate) enum Content { Game(String), Archive(&'static str), Damaged, Other }

fn extension(name: &str) -> String {
    Path::new(name).extension().and_then(|ext| ext.to_str()).unwrap_or_default().to_ascii_lowercase()
}

/// What a file is by its own bytes; its name only tells apart containers that begin alike.
pub(crate) fn content(path: &Path, name: &str) -> io::Result<Content> {
    let mut file = fs::File::open(path)?;
    let length = file.metadata()?.len();
    let mut head = vec![0; length.min(0x200) as usize];
    file.read_exact(&mut head)?;
    let named = extension(name);
    let word = |at: usize| head.get(at..at + 4).map_or(0, |bytes| u32::from_le_bytes(bytes.try_into().unwrap()) as u64);
    if head.starts_with(b"PFS0") {
        let (count, names) = (word(4), word(8));
        if count == 0 || count > 4096 || names > 1024 * 1024 { return Ok(Content::Damaged); }
        let mut table = vec![0; (count * 24 + names) as usize];
        file.seek(SeekFrom::Start(16))?;
        if file.read_exact(&mut table).is_err() { return Ok(Content::Damaged); }
        let data = 16 + table.len() as u64;
        let complete = table[..count as usize * 24].chunks_exact(24).all(|entry| {
            let number = |at: usize| u64::from_le_bytes(entry[at..at + 8].try_into().unwrap());
            number(0).checked_add(number(8)).and_then(|end| end.checked_add(data)).is_some_and(|end| end <= length)
        });
        if !complete { return Ok(Content::Damaged); }
        let compressed = table[count as usize * 24..].windows(4).any(|part| part == b".ncz");
        return Ok(Content::Game(if compressed { "nsz" } else { "nsp" }.into()));
    }
    if head.get(0x100..0x104) == Some(b"HEAD") { return Ok(Content::Game(if named == "xcz" { "xcz" } else { "xci" }.into())); }
    if head.get(0x10..0x14) == Some(b"NRO0") {
        return Ok(if word(0x18) <= length { Content::Game("nro".into()) } else { Content::Damaged });
    }
    if head.starts_with(b"PK\x03\x04") { return Ok(Content::Archive("zip")); }
    if head.starts_with(b"7z\xbc\xaf\x27\x1c") { return Ok(Content::Archive("7z")); }
    if head.starts_with(b"Rar!\x1a\x07") { return Ok(Content::Archive("rar")); }
    Ok(Content::Other)
}

/// The 16-digit title id a dump's name carries in brackets.
fn title_id(name: &str) -> Option<&str> {
    name.split(['[', ']', '(', ')']).map(str::trim).find(|part| part.len() == 16 && part.starts_with("0") && part.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// An update or an add-on, by the names dumps use: they are installed inside the emulator, not played.
fn is_extra(name: &str) -> bool {
    if title_id(name).is_some_and(|id| !id.ends_with("000")) { return true; }
    name.to_ascii_lowercase().split(|c: char| !c.is_alphanumeric()).any(|word| matches!(word, "update" | "upd" | "dlc" | "patch"))
}

/// The game among the files of an archive: never an update when the game itself is there, then the largest.
fn unpack_game(part: &Path, name: &str, output: &Path, formats: &[String], target: &crate::emulators::StoreTarget, cancelled: &AtomicBool) -> Result<Option<Found>, String> {
    // Another console's files have no mark of their own: those are known by a name its emulator opens.
    let game = |path: &Path, name: &str| -> Result<Option<String>, &'static str> {
        match content(path, name).map_err(|_| DAMAGED)? {
            Content::Game(format) => Ok(Some(format).filter(|format| target.reads(format))),
            Content::Damaged => Err(DAMAGED),
            Content::Archive(_) if target.platform() == "switch" => Ok(None),
            _ if target.platform() == "switch" => Ok(None),
            _ => Ok(Some(extension(name)).filter(|format| target.reads(format))),
        }
    };
    if let Some(format) = game(part, name)? { return Ok(Some(Found { path: part.to_path_buf(), name: name.to_owned(), format })); }
    let Content::Archive(kind) = content(part, name).map_err(|_| DAMAGED)? else {
        crate::log::info(&format!("custom store: {name} is none of {formats:?}"));
        return Err(NOT_A_GAME.into());
    };
    let archive = part.with_extension(kind);
    fs::rename(part, &archive).map_err(|_| DISK)?;
    fs::create_dir_all(output).map_err(|_| DISK)?;
    let mut budget = UNPACKED_LIMIT.min(crate::emulators::emulation_textures::free_space(output).unwrap_or(UNPACKED_LIMIT));
    match kind {
        "zip" => crate::bios_folder::unpack_zip(&archive, output, &mut budget),
        "7z" => crate::bios_folder::unpack_7z(&archive, output, &mut budget),
        _ => crate::bios_folder::unpack_with_windows(&archive, output),
    }.map_err(|error| if error == "the archive is too large" { NO_SPACE.to_owned() } else {
        crate::log::warn(&format!("custom store: archive: {error}"));
        DAMAGED.to_owned()
    })?;
    if cancelled.load(Ordering::Acquire) { return Ok(None); }
    let mut candidates = Vec::new();
    let mut damaged = false;
    let mut pending = vec![(output.to_path_buf(), 0)];
    while let Some((dir, depth)) = pending.pop() {
        for entry in fs::read_dir(&dir).map_err(|_| DISK)?.flatten() {
            let Ok(metadata) = entry.metadata() else { continue };
            if crate::replaced_media::reparse_point(&metadata) { continue; }
            let path = entry.path();
            if metadata.is_dir() { if depth < 4 { pending.push((path, depth + 1)); } continue; }
            let name = entry.file_name().to_string_lossy().into_owned();
            match game(&path, &name) {
                Ok(Some(format)) => candidates.push((is_extra(&name), std::cmp::Reverse(metadata.len()), Found { path, name, format })),
                Ok(None) => {}
                Err(_) => damaged = true,
            }
        }
    }
    candidates.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
    match candidates.into_iter().next() {
        Some((_, _, found)) => Ok(Some(found)),
        None => Err(if damaged { DAMAGED } else { NOT_A_GAME }.into()),
    }
}

#[derive(Debug)]
struct Found { path: PathBuf, name: String, format: String }

/// A title as a file name: what Windows does not take is left out.
pub(crate) fn safe_file_name(title: &str) -> String {
    let name: String = title.chars().map(|c| match c {
        ':' => '-',
        '<' | '>' | '"' | '/' | '\\' | '|' | '?' | '*' => ' ',
        c if c.is_control() => ' ',
        c => c,
    }).collect();
    let name: String = name.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(120).collect();
    let name = name.trim_matches(|c| c == '.' || c == ' ').to_owned();
    let device = name.split('.').next().unwrap_or_default().to_ascii_lowercase();
    let reserved = matches!(device.as_str(), "con" | "prn" | "aux" | "nul")
        || (device.len() == 4 && (device.starts_with("com") || device.starts_with("lpt")) && device.ends_with(|c: char| c.is_ascii_digit()));
    if name.is_empty() || reserved { format!("Game {name}").trim().to_owned() } else { name }
}

fn put_in_place(found: &Found, title: &str, folder: &Path) -> Result<PathBuf, String> {
    let id = title_id(&found.name).map(|id| format!(" [{}]", id.to_ascii_uppercase())).unwrap_or_default();
    let stem = format!("{}{id}", safe_file_name(title));
    let size = fs::metadata(&found.path).map_err(|_| DISK)?.len();
    for copy in 1..100 {
        let name = if copy == 1 { format!("{stem}.{}", found.format) } else { format!("{stem} ({copy}).{}", found.format) };
        let path = folder.join(name);
        match fs::symlink_metadata(&path) {
            // The same game downloaded again: the one that is there stays.
            Ok(there) if there.is_file() && there.len() == size && same_content(&path, &found.path) => return Ok(path),
            Ok(_) => continue,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err(DISK.into()),
        }
        return fs::rename(&found.path, &path).map(|()| path).map_err(|_| DISK.into());
    }
    Err(DISK.into())
}

fn same_content(a: &Path, b: &Path) -> bool {
    let digest = |path: &Path| -> io::Result<_> {
        let mut digest = Sha256::new();
        io::copy(&mut fs::File::open(path)?, &mut digest)?;
        Ok(digest.finalize())
    };
    matches!((digest(a), digest(b)), (Ok(a), Ok(b)) if a == b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Url { Url::parse("https://games.example/store/catalog.json").unwrap() }

    struct Folder(PathBuf);
    impl Folder {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("aster-custom-store-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Folder(path)
        }
    }
    impl Drop for Folder { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

    fn nsp(names: &[&str], data: usize) -> Vec<u8> {
        let table: String = names.iter().map(|name| format!("{name}\0")).collect();
        let mut bytes = b"PFS0".to_vec();
        bytes.extend((names.len() as u32).to_le_bytes());
        bytes.extend((table.len() as u32).to_le_bytes());
        bytes.extend([0; 4]);
        for _ in names {
            bytes.extend(0u64.to_le_bytes());
            bytes.extend((data as u64).to_le_bytes());
            bytes.extend([0; 8]);
        }
        bytes.extend(table.as_bytes());
        bytes.extend(vec![7; data]);
        bytes
    }

    #[test]
    fn reads_a_switch_store_catalog() {
        let json = br#"{"builtAt":"2026-12-01","count":3,"items":[
            {"id":12,"wpId":12,"slug":"a-game","title":"A Game &#8211; Deluxe &amp; More NSP XCI","url":"https://x/","date":"2026-11-02T10:00:00","cover":"covers/a.jpg",
             "formats":["NSP"],"version":"1.0.2","links":[
               {"url":"https://m.example/a.nsp","label":"Mirror","host":"direct","kind":"game","mirror":true},
               {"url":"files/a.nsp","label":"Game","host":"direct","kind":"game","mirror":false},
               {"url":"https://m.example/up.nsp","host":"direct","kind":"update","mirror":false},
               {"url":"https://locker.example/x","host":"locker","kind":"game","mirror":false}]},
            {"id":"b","title":"No links","links":null},
            {"id":"b","title":"Repeated id","links":[]}]}"#;
        let (_, items) = read_catalog(json, &base()).unwrap();
        assert_eq!(items.len(), 2);
        let game = &items[0];
        assert_eq!((game.id.as_str(), game.title.as_str(), game.platform.as_str()), ("12", "A Game – Deluxe & More", "switch"));
        assert_eq!(game.cover.as_deref(), Some("https://games.example/store/covers/a.jpg"));
        assert_eq!(game.date.as_deref(), Some("2026-11-02"));
        let urls: Vec<_> = game.downloads.iter().map(|download| download.url.as_str()).collect();
        assert_eq!(urls, ["https://games.example/store/files/a.nsp", "https://m.example/a.nsp"]);
        assert!(items[1].downloads.is_empty());
        assert!(read_catalog(b"<html></html>", &base()).is_err());
        assert!(read_catalog(br#"{"hello":1}"#, &base()).is_err());
    }

    #[test]
    fn a_title_loses_only_the_listing_words() {
        assert_eq!(store_title("Some Game [0100ABCD12340000][v0] Switch NSP"), "Some Game");
        assert_eq!(store_title("Some Game (NSP, XCI) [0100ABCD12340000]"), "Some Game");
        assert_eq!(store_title("NSP"), "NSP");
        assert_eq!(store_title("Nintendo Switch Sports"), "Nintendo Switch Sports");
        assert_eq!(store_title("Kill Switch"), "Kill Switch");
        assert_eq!(store_title("Tom & Jerry"), "Tom & Jerry");
    }

    #[test]
    fn plain_http_is_only_for_the_players_own_network() {
        for (address, expected) in [("https://a.example/c.json", true), ("http://a.example/c.json", false), ("http://192.168.1.20:8080/c.json", true),
            ("http://localhost/c.json", true), ("http://[::1]/c.json", true), ("http://8.8.8.8/c.json", false), ("file:///c:/c.json", false)] {
            assert_eq!(allowed(&Url::parse(address).unwrap()), expected, "{address}");
        }
    }

    #[test]
    fn finds_the_catalog_of_a_repository_or_a_site() {
        let first = |typed: &str| catalog_addresses(typed).unwrap()[0].to_string();
        assert_eq!(first("https://github.com/me/games"), "https://raw.githubusercontent.com/me/games/HEAD/catalog.json");
        assert_eq!(first("https://github.com/me/games/blob/main/a/catalog.json"), "https://raw.githubusercontent.com/me/games/main/a/catalog.json");
        assert_eq!(catalog_addresses("me.example/store").unwrap()[1].as_str(), "https://me.example/store/catalog.json");
        assert!(catalog_addresses("http://me.example/catalog.json").is_err());
        assert!(catalog_addresses("https://user:pass@me.example/catalog.json").is_err());
    }

    #[test]
    fn knows_a_game_by_its_bytes_and_a_cut_one_too() {
        let folder = Folder::new("content");
        let check = |bytes: &[u8], name: &str| { let file = folder.0.join("file"); fs::write(&file, bytes).unwrap(); content(&file, name).unwrap() };
        let whole = nsp(&["a.nca"], 600);
        assert_eq!(check(&whole, "wrong.bin"), Content::Game("nsp".into()));
        assert_eq!(check(&whole[..whole.len() - 1], "a.nsp"), Content::Damaged);
        assert_eq!(check(&nsp(&["a.ncz"], 600), "a.nsp"), Content::Game("nsz".into()));
        let mut xci = vec![0; 0x200];
        xci[0x100..0x104].copy_from_slice(b"HEAD");
        assert_eq!(check(&xci, "a.xci"), Content::Game("xci".into()));
        let mut nro = vec![0; 0x100];
        nro[0x10..0x14].copy_from_slice(b"NRO0");
        nro[0x18..0x1c].copy_from_slice(&0x100u32.to_le_bytes());
        assert_eq!(check(&nro, "app"), Content::Game("nro".into()));
        assert_eq!(check(b"PK\x03\x04rest", "a.nsp"), Content::Archive("zip"));
        assert_eq!(check(b"<html>", "a.nsp"), Content::Other);
    }

    /// A web server of this PC: answers with what `answer` gives for a path and its headers, then hangs up.
    fn serve(answer: impl Fn(&str, &str) -> Vec<u8> + Send + 'static) -> Url {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = Url::parse(&format!("http://{}/catalog.json", listener.local_addr().unwrap())).unwrap();
        std::thread::spawn(move || for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut request = Vec::new();
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") && stream.read(&mut byte).is_ok_and(|read| read == 1) { request.push(byte[0]); }
            let request = String::from_utf8_lossy(&request).to_ascii_lowercase();
            let path = request.split(' ').nth(1).unwrap_or_default().to_owned();
            let _ = stream.write_all(&answer(&path, &request));
        });
        address
    }

    fn reply(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
        let mut bytes = format!("HTTP/1.1 {status}\r\nConnection: close\r\n{headers}\r\n").into_bytes();
        bytes.extend(body);
        bytes
    }

    #[test]
    fn a_homebrew_store_installs_its_games_from_catalog_to_rom_folder() {
        use std::io::Write;
        let folder = Folder::new("whole");
        let roms = folder.0.join("roms");
        fs::create_dir_all(&roms).unwrap();
        let emulator = folder.0.join("eden.exe");
        fs::write(&emulator, b"MZ").unwrap();
        let mut nro = vec![5; 200_000];
        nro[0x10..0x14].copy_from_slice(b"NRO0");
        nro[0x18..0x1c].copy_from_slice(&200_000u32.to_le_bytes());
        let mut zip = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("Port/readme.txt", options).unwrap();
        zip.write_all(b"hello").unwrap();
        zip.start_file("Port/port [0500abcd12340000].nsp", options).unwrap();
        zip.write_all(&nsp(&["a.nca"], 900)).unwrap();
        let zip = zip.finish().unwrap().into_inner();
        let sum = format!("{:x}", Sha256::digest(&nro));
        let catalog = format!(r#"{{"name":"My homebrew","items":[
            {{"id":1,"title":"Space Game [0500ABCD00010000] NRO","cover":"art/1.png","links":[{{"url":"files/broken.nro"}},{{"url":"files/space.nro","sha256":"{sum}","mirror":true}}]}},
            {{"id":2,"title":"A Port (NSP)","links":[{{"url":"files/port.zip"}}]}},
            {{"id":3,"title":"A page","links":[{{"url":"files/page"}}]}}]}}"#);
        let file = nro.clone();
        let address = serve(move |path, request| match path {
            "/catalog.json" if request.contains("if-none-match: \"one\"") => reply("304 Not Modified", "", b""),
            "/catalog.json" => reply("200 OK", &format!("ETag: \"one\"\r\nContent-Length: {}\r\n", catalog.len()), catalog.as_bytes()),
            // The line drops halfway; asked for the rest, the server goes on from there.
            "/files/space.nro" => match request.split("range: bytes=").nth(1).and_then(|rest| rest.split('-').next()).and_then(|from| from.parse::<usize>().ok()) {
                Some(from) => reply("206 Partial Content", &format!("ETag: \"f\"\r\nContent-Range: bytes {from}-{}/{}\r\nContent-Length: {}\r\n", file.len() - 1, file.len(), file.len() - from), &file[from..]),
                None => reply("200 OK", &format!("ETag: \"f\"\r\nContent-Length: {}\r\n", file.len()), &file[..file.len() / 2]),
            },
            "/files/port.zip" => reply("200 OK", &format!("Content-Length: {}\r\n", zip.len()), &zip),
            "/files/page" => reply("200 OK", "Content-Type: text/html\r\nContent-Length: 6\r\n", b"<html>"),
            _ => reply("404 Not Found", "Content-Length: 0\r\n", b""),
        });
        let settings = crate::store::Settings { aster: Some(serde_json::json!({ "emulatorProfiles": [{
            "id": "eden", "name": "Eden", "executable": emulator, "folder": roms, "platform": "switch", "preset": "eden",
            "kind": "files", "extensions": ["nsp", "xci", "nro"], "arguments": ["{rom}"],
        }] })), ..Default::default() };
        let target = crate::emulators::store_target(&settings, "switch").unwrap();
        assert!(crate::emulators::store_target(&settings, "ps2").is_none());

        tauri::async_runtime::block_on(async {
            let Answer::New { name, catalog } = fetch_catalog(&address, None).await.unwrap() else { panic!("a first answer is new") };
            assert_eq!(name.as_deref(), Some("My homebrew"));
            assert_eq!(catalog.items.iter().map(|item| item.title.as_str()).collect::<Vec<_>>(), ["Space Game", "A Port", "A page"]);
            assert!(catalog.items[0].cover.as_deref().unwrap().ends_with("/art/1.png"));
            assert!(matches!(fetch_catalog(&address, catalog.etag.as_deref()).await, Ok(Answer::Same)));

            let running = AtomicBool::new(false);
            let get = async |item: usize, link: usize| {
                let (item, part) = (&catalog.items[item], folder.0.join("a.part"));
                let name = fetch(&item.downloads[link], &part, &running, &|_, _| {}).await?.unwrap();
                let found = unpack_game(&part, &name, &folder.0.join("out"), &item.formats, &target, &running)?.unwrap();
                put_in_place(&found, &item.title, target.folder())
            };
            // Its first link leads nowhere, the second one is whole after the dropped line.
            assert_eq!(get(0, 0).await.unwrap_err(), INTERRUPTED);
            let space = get(0, 1).await.unwrap();
            assert_eq!(space.file_name().unwrap(), "Space Game.nro");
            assert_eq!(fs::read(space).unwrap(), nro);
            assert_eq!(get(1, 0).await.unwrap().file_name().unwrap(), "A Port [0500ABCD12340000].nsp");
            assert_eq!(get(2, 0).await.unwrap_err(), WEB_PAGE);
            assert_eq!(fs::read_dir(target.folder()).unwrap().count(), 2);
            let stopped = AtomicBool::new(true);
            assert!(fetch(&catalog.items[1].downloads[0], &folder.0.join("b.part"), &stopped, &|_, _| {}).await.unwrap().is_none());
        });
    }

    #[test]
    fn updates_are_told_from_the_game() {
        assert!(!is_extra("Some Game [0100ABCD12340000][v0].nsp"));
        assert!(is_extra("Some Game [0100ABCD12340800][v65536].nsp"));
        assert!(is_extra("Some Game (DLC).nsp"));
        assert!(!is_extra("Updated Classics.nsp"));
    }

    #[test]
    fn a_game_is_placed_under_its_title_without_replacing_another() {
        let folder = Folder::new("place");
        let found = |bytes: &[u8]| {
            let path = folder.0.join("x.part");
            fs::write(&path, bytes).unwrap();
            Found { path, name: "raw [0100abcd12340000].nsp".into(), format: "nsp".into() }
        };
        let first = put_in_place(&found(b"one"), "Who? Me: Again", &folder.0).unwrap();
        assert_eq!(first.file_name().unwrap(), "Who Me- Again [0100ABCD12340000].nsp");
        assert_eq!(put_in_place(&found(b"one"), "Who? Me: Again", &folder.0).unwrap(), first);
        let other = put_in_place(&found(b"two"), "Who? Me: Again", &folder.0).unwrap();
        assert_ne!(other, first);
        assert_eq!(fs::read(&first).unwrap(), b"one");
        assert_eq!(safe_file_name("CON"), "Game CON");
    }
}
