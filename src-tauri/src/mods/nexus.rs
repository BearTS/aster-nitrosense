//! Nexus Mods: the account, the lists of mods and the address of a file.
//!
//! The player's key comes from Nexus Mods' own sign-in, is sealed by Windows on disk, and goes nowhere but to
//! api.nexusmods.com. The interface only learns the name, whether it is Premium and how many requests are left.
use std::{path::{Path, PathBuf}, sync::Mutex, time::Duration};

use futures::{SinkExt, StreamExt};
use reqwest::{header::HeaderValue, RequestBuilder, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Manager};
use tokio_tungstenite::tungstenite::Message;

use crate::{failure::{Code, Failure}, store::AppState};

const API: &str = "https://api.nexusmods.com/v1";
const GRAPHQL: &str = "https://api.nexusmods.com/v2/graphql";
const SSO: &str = "wss://sso.nexusmods.com";
/// The name Nexus Mods gives a registered application, set when Aster is built. Only they can give one out.
const APPLICATION: Option<&str> = option_env!("ASTER_NEXUS_APPLICATION");
const ANSWER_LIMIT: usize = 16 * 1024 * 1024;
const PAGE: u32 = 20;
/// How long the player may take on the sign-in page.
const SIGN_IN: Duration = Duration::from_secs(10 * 60);

pub(super) const UNREACHABLE: Failure = Failure::fixed(Code::ModsNetwork, "Couldn't reach Nexus Mods");
pub(super) const SIGN_IN_FIRST: Failure = Failure::fixed(Code::ModsSignIn, "Sign in to Nexus Mods first");
const SIGN_IN_AGAIN: Failure = Failure::fixed(Code::ModsSignIn, "Sign in to Nexus Mods again");
const NOT_REGISTERED: Failure = Failure::fixed(Code::ModsSignIn, "This version of Aster can't sign in to Nexus Mods yet");
const NOT_SIGNED_IN: Failure = Failure::fixed(Code::ModsSignIn, "Nexus Mods didn't confirm the sign-in");
const LIMIT: Failure = Failure::fixed(Code::ModsLimit, "Nexus Mods allows no more requests for now. Try again later");
const NOT_KEPT: &str = "Could not save changes";

// ---- The account.

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Account {
    #[serde(with = "crate::store::secret")]
    key: String,
    name: String,
    premium: bool,
    /// What Nexus Mods said was left with its last answer.
    hourly: Option<u32>,
    daily: Option<u32>,
}

/// What the interface may know of the account. The key is not in it.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NexusUser { pub name: String, pub premium: bool, pub hourly_remaining: Option<u32>, pub daily_remaining: Option<u32> }

impl Account {
    fn user(&self) -> Option<NexusUser> {
        (!self.key.is_empty()).then(|| NexusUser { name: self.name.clone(), premium: self.premium, hourly_remaining: self.hourly, daily_remaining: self.daily })
    }
}

/// With whether the file may be written.
static ACCOUNT: Mutex<Option<(Account, bool)>> = Mutex::new(None);

fn file(app: &AppHandle) -> PathBuf { app.state::<AppState>().dir().join("nexus-mods.json") }

fn account<T>(app: &AppHandle, act: impl FnOnce(&mut Account) -> T) -> T {
    let mut held = ACCOUNT.lock().unwrap_or_else(|error| error.into_inner());
    act(&mut held.get_or_insert_with(|| crate::store::read_json(&file(app), Duration::from_millis(500))).0)
}

fn keep(path: &Path, account: &Account) -> Result<(), String> {
    let bytes = serde_json::to_vec(account).map_err(|_| NOT_KEPT)?;
    crate::store::write_whole(path, &bytes).map_err(|_| NOT_KEPT.to_owned())
}

pub(crate) fn user(app: &AppHandle) -> Option<NexusUser> { account(app, |account| account.user()) }

pub(super) fn sign_out(app: &AppHandle) -> Result<(), String> {
    let path = file(app);
    let mut held = ACCOUNT.lock().unwrap_or_else(|error| error.into_inner());
    match std::fs::remove_file(&path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(NOT_KEPT.into()),
        _ => {}
    }
    *held = Some((Account::default(), true));
    Ok(())
}

fn remaining(headers: &reqwest::header::HeaderMap, name: &str) -> Option<u32> { headers.get(name)?.to_str().ok()?.trim().parse().ok() }

// ---- Requests.

/// No redirects: the key must not follow one to another server.
pub(super) fn client() -> Result<reqwest::Client, Failure> {
    static ONE: std::sync::OnceLock<Option<reqwest::Client>> = std::sync::OnceLock::new();
    ONE.get_or_init(|| reqwest::Client::builder().user_agent(concat!("Aster/", env!("CARGO_PKG_VERSION")))
        .redirect(reqwest::redirect::Policy::none()).connect_timeout(Duration::from_secs(15)).timeout(Duration::from_secs(45)).build().ok())
        .clone().ok_or(UNREACHABLE)
}

fn named(request: RequestBuilder) -> RequestBuilder {
    request.header("Application-Name", "Aster").header("Application-Version", env!("CARGO_PKG_VERSION"))
}

/// The answer, unless it is longer than it could honestly be.
pub(super) async fn read(request: RequestBuilder, limit: usize) -> Option<Vec<u8>> {
    let mut answer = request.send().await.ok()?.error_for_status().ok()?;
    body(&mut answer, limit).await
}

async fn body(answer: &mut reqwest::Response, limit: usize) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = answer.chunk().await.ok()? {
        if bytes.len() + chunk.len() > limit { return None; }
        bytes.extend_from_slice(&chunk);
    }
    Some(bytes)
}

/// `path` is made here of numbers and of names games.rs checked.
async fn ask(app: &AppHandle, key: &str, path: &str, query: &[(&str, String)]) -> Result<Value, Failure> {
    let mut secret = HeaderValue::from_str(key).map_err(|_| SIGN_IN_AGAIN)?;
    secret.set_sensitive(true);
    let mut answer = named(client()?.get(format!("{API}{path}"))).header("APIKEY", secret).query(query)
        .send().await.map_err(|_| UNREACHABLE)?;
    let (hourly, daily) = (remaining(answer.headers(), "x-rl-hourly-remaining"), remaining(answer.headers(), "x-rl-daily-remaining"));
    account(app, |account| if account.key == key {
        account.hourly = hourly.or(account.hourly);
        account.daily = daily.or(account.daily);
    });
    match answer.status() {
        status if status.is_success() => {}
        StatusCode::UNAUTHORIZED => return Err(SIGN_IN_AGAIN),
        StatusCode::TOO_MANY_REQUESTS => return Err(LIMIT),
        status => return Err(UNREACHABLE.with_http(status.as_u16())),
    }
    let bytes = body(&mut answer, ANSWER_LIMIT).await.ok_or(UNREACHABLE)?;
    serde_json::from_slice(&bytes).map_err(|_| UNREACHABLE)
}

fn key(app: &AppHandle) -> Result<String, Failure> {
    account(app, |account| (!account.key.is_empty()).then(|| account.key.clone())).ok_or(SIGN_IN_FIRST)
}

// ---- The lists.

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ModList { Trending, Latest, Updated }

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ModSummary {
    pub id: u64, pub name: String, pub summary: String, pub author: String,
    pub version: Option<String>, pub picture: Option<String>, pub url: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct ModPage { pub mods: Vec<ModSummary>, pub more: bool }

pub(super) fn page_of(domain: &str, id: u64) -> String { format!("https://www.nexusmods.com/{domain}/mods/{id}") }

/// Summaries come with the site's own line breaks and entities.
fn plain_text(text: &str) -> String {
    let text = ["<br />", "<br/>", "<br>", "\r", "\n"].iter().fold(text.to_owned(), |text, tag| text.replace(tag, " "));
    let text = [("&quot;", "\""), ("&#39;", "'"), ("&lt;", "<"), ("&gt;", ">"), ("&amp;", "&")].iter().fold(text, |text, (from, to)| text.replace(from, to));
    text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(400).collect()
}

fn text(value: &Value, name: &str) -> Option<String> {
    value.get(name)?.as_str().map(plain_text).filter(|text| !text.is_empty())
}

/// One mod as either interface of Nexus Mods writes it. Mods for adults are left out, as the site does before a sign-in.
fn summary(row: &Value, domain: &str) -> Option<ModSummary> {
    let either = |a: &str, b: &str| text(row, a).or_else(|| text(row, b));
    let id = row.get("mod_id").or_else(|| row.get("modId"))?.as_u64()?;
    if row.get("contains_adult_content").or_else(|| row.get("adultContent")).and_then(Value::as_bool) == Some(true)
        || row.get("available").and_then(Value::as_bool) == Some(false) { return None; }
    Some(ModSummary {
        id, name: text(row, "name")?, summary: text(row, "summary").unwrap_or_default(),
        author: text(row, "author").or_else(|| text(row, "uploaded_by")).or_else(|| text(row.get("uploader")?, "name")).unwrap_or_default(),
        version: text(row, "version"), picture: either("picture_url", "pictureUrl").filter(|url| url.starts_with("https://")), url: page_of(domain, id),
    })
}

/// Signed in, the lists of the site itself; they have one page. Without an account the public search gives the same orders.
pub(super) async fn browse(app: &AppHandle, domain: &str, list: ModList, page: u32) -> Result<ModPage, Failure> {
    if let (Ok(key), 0) = (key(app), page) {
        let name = match list { ModList::Trending => "trending", ModList::Latest => "latest_added", ModList::Updated => "latest_updated" };
        match ask(app, &key, &format!("/games/{domain}/mods/{name}.json"), &[]).await {
            Ok(rows) => return Ok(ModPage {
                mods: rows.as_array().ok_or(UNREACHABLE)?.iter().filter_map(|row| summary(row, domain)).collect(), more: false }),
            Err(error) if error.is(Code::ModsSignIn) || error.is(Code::ModsLimit) => {}
            Err(error) => return Err(error),
        }
    }
    let rows = named(client()?.post(GRAPHQL)).json(&search(domain, list, page, crate::model::now()));
    let answer: Value = read(rows, ANSWER_LIMIT).await.and_then(|bytes| serde_json::from_slice(&bytes).ok()).ok_or(UNREACHABLE)?;
    let found = answer.pointer("/data/mods").filter(|found| found.is_object()).ok_or(UNREACHABLE)?;
    let total = found.get("totalCount").and_then(Value::as_u64).unwrap_or(0);
    let rows = found.get("nodes").and_then(Value::as_array).ok_or(UNREACHABLE)?;
    Ok(ModPage { mods: rows.iter().filter_map(|row| summary(row, domain)).collect(), more: u64::from(page + 1) * u64::from(PAGE) < total })
}

/// Trending without an account: the most downloaded mods of the last month.
fn search(domain: &str, list: ModList, page: u32, now: i64) -> Value {
    let mut filter = json!({ "gameDomainName": [{ "value": domain, "op": "EQUALS" }], "adultContent": [{ "value": false, "op": "EQUALS" }] });
    let sort = match list { ModList::Trending => "downloads", ModList::Latest => "createdAt", ModList::Updated => "updatedAt" };
    if list == ModList::Trending { filter["createdAt"] = json!([{ "value": (now - 30 * 24 * 3600).to_string(), "op": "GT" }]); }
    json!({
        "query": "query($filter: ModsFilter, $sort: [ModsSort!], $offset: Int, $count: Int) { mods(filter: $filter, sort: $sort, offset: $offset, count: $count) \
            { totalCount nodes { modId name summary author version pictureUrl adultContent uploader { name } } } }",
        "variables": { "filter": filter, "sort": [{ (sort): { "direction": "DESC" } }], "offset": page.saturating_mul(PAGE), "count": PAGE },
    })
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ModFile {
    pub id: u64, pub name: String, pub version: Option<String>, pub size_bytes: u64, pub main: bool,
}

/// The files still offered: the main ones first, then the newest.
fn files_in(answer: &Value) -> Vec<ModFile> {
    let mut files: Vec<(ModFile, i64)> = answer.get("files").and_then(Value::as_array).into_iter().flatten().filter_map(|row| {
        // Old versions, deleted and archived ones.
        if matches!(row.get("category_id").and_then(Value::as_u64), Some(4 | 6 | 7)) { return None; }
        let size = row.get("size_in_bytes").and_then(Value::as_u64)
            .or_else(|| row.get("size_kb").and_then(Value::as_u64).map(|size| size * 1024)).unwrap_or(0);
        Some((ModFile {
            id: row.get("file_id")?.as_u64()?, name: text(row, "name").or_else(|| text(row, "file_name"))?, version: text(row, "version"), size_bytes: size,
            main: row.get("category_id").and_then(Value::as_u64) == Some(1) || row.get("is_primary").and_then(Value::as_bool) == Some(true),
        }, row.get("uploaded_timestamp").and_then(Value::as_i64).unwrap_or(0)))
    }).collect();
    files.sort_by_key(|(file, at)| (!file.main, std::cmp::Reverse(*at)));
    files.into_iter().map(|(file, _)| file).collect()
}

pub(super) async fn files(app: &AppHandle, domain: &str, id: u64) -> Result<Vec<ModFile>, Failure> {
    Ok(files_in(&ask(app, &key(app)?, &format!("/games/{domain}/mods/{id}/files.json"), &[]).await?))
}

pub(super) async fn details(app: &AppHandle, domain: &str, id: u64) -> Result<ModSummary, Failure> {
    summary(&ask(app, &key(app)?, &format!("/games/{domain}/mods/{id}.json"), &[]).await?, domain).ok_or(UNREACHABLE)
}

/// What the site hands over when a player without Premium presses its download button.
#[derive(Clone, PartialEq)]
pub(super) struct Grant { pub key: String, pub expires: String }

pub(super) async fn link(app: &AppHandle, domain: &str, id: u64, file: u64, grant: Option<&Grant>) -> Result<Url, Failure> {
    let query = grant.map(|grant| vec![("key", grant.key.clone()), ("expires", grant.expires.clone())]).unwrap_or_default();
    let answer = ask(app, &key(app)?, &format!("/games/{domain}/mods/{id}/files/{file}/download_link.json"), &query).await?;
    answer.as_array().into_iter().flatten().filter_map(|server| Url::parse(server.get("URI")?.as_str()?).ok())
        .find(|url| url.scheme() == "https" && url.host_str().is_some()).ok_or(UNREACHABLE)
}

// ---- Signing in.

/// A random name for this one sign-in.
fn request_id() -> Result<String, Failure> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).map_err(|_| NOT_SIGNED_IN)?;
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]))
}

/// What one message of the sign-in says: None to go on waiting.
fn key_in(message: &str) -> Option<Result<String, Failure>> {
    let answer: Value = serde_json::from_str(message).ok()?;
    if answer.get("success").and_then(Value::as_bool) != Some(true) { return Some(Err(NOT_SIGNED_IN)); }
    let key = answer.pointer("/data/api_key")?.as_str()?.trim();
    Some(if key.is_empty() || key.len() > 4096 { Err(NOT_SIGNED_IN) } else { Ok(key.to_owned()) })
}

/// Nexus Mods' page is shown in Aster, and the key comes back on a line of its own.
pub(super) async fn sign_in(app: &AppHandle, panel: String) -> Result<NexusUser, Failure> {
    let slug = APPLICATION.filter(|slug| !slug.is_empty()).ok_or(NOT_REGISTERED)?;
    let id = request_id()?;
    let connecting = tokio_tungstenite::connect_async(SSO);
    let (mut line, _) = tokio::time::timeout(Duration::from_secs(20), connecting).await.map_err(|_| UNREACHABLE)?.map_err(|_| UNREACHABLE)?;
    let hello = json!({ "id": id, "token": null, "protocol": 2 }).to_string();
    line.send(Message::Text(hello.into())).await.map_err(|_| UNREACHABLE)?;
    let mut page = Url::parse("https://www.nexusmods.com/sso").map_err(|_| UNREACHABLE)?;
    page.query_pairs_mut().append_pair("id", &id).append_pair("application", slug);
    let waiting = async {
        let mut alive = tokio::time::interval(Duration::from_secs(30));
        loop {
            tokio::select! {
                _ = alive.tick() => line.send(Message::Ping(Default::default())).await.map_err(|_| UNREACHABLE)?,
                message = line.next() => match message {
                    Some(Ok(Message::Text(text))) => if let Some(key) = key_in(text.as_str()) { return key; },
                    Some(Ok(Message::Close(_)) | Err(_)) | None => return Err(NOT_SIGNED_IN),
                    Some(Ok(_)) => {}
                }
            }
        }
    };
    let shown = super::nexus_page::show(app, panel.clone(), page, None);
    tokio::pin!(shown);
    let key = tokio::select! {
        key = tokio::time::timeout(SIGN_IN, waiting) => {
            super::nexus_page::close(panel);
            let _ = shown.await;
            key.map_err(|_| NOT_SIGNED_IN)??
        }
        closed = &mut shown => { closed?; return Err(Failure::canceled()); }
    };
    let answer = ask(app, &key, "/users/validate.json", &[]).await?;
    let account = Account {
        key, name: text(&answer, "name").unwrap_or_default(), premium: answer.get("is_premium").and_then(Value::as_bool).unwrap_or(false),
        hourly: None, daily: None,
    };
    keep(&file(app), &account)?;
    let user = account.user().ok_or(NOT_SIGNED_IN)?;
    *ACCOUNT.lock().unwrap_or_else(|error| error.into_inner()) = Some((account, true));
    Ok(user)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_interfaces_give_the_same_mod() {
        let v1 = json!({ "mod_id": 7, "name": "A &amp; B", "summary": "One<br />two", "author": "Me", "version": "1.0", "available": true,
            "picture_url": "https://x/y.png", "contains_adult_content": false });
        let v2 = json!({ "modId": 7, "name": "A & B", "summary": "One\ntwo", "author": "Me", "version": "1.0", "pictureUrl": "https://x/y.png", "adultContent": false });
        assert_eq!(summary(&v1, "skyrim"), summary(&v2, "skyrim"));
        assert_eq!(summary(&v1, "skyrim").unwrap().url, "https://www.nexusmods.com/skyrim/mods/7");
        assert!(summary(&json!({ "mod_id": 7, "name": "A", "contains_adult_content": true }), "skyrim").is_none());
    }

    #[test]
    fn old_and_deleted_files_are_not_offered() {
        let row = |id: u64, category: u64, at: i64| json!({ "file_id": id, "name": "f", "category_id": category, "size_kb": 2, "uploaded_timestamp": at });
        let files = files_in(&json!({ "files": [row(1, 4, 9), row(2, 3, 9), row(3, 1, 1), row(4, 1, 5), row(5, 6, 9), row(6, 7, 9)] }));
        assert_eq!(files.iter().map(|file| file.id).collect::<Vec<_>>(), [4, 3, 2]);
        assert_eq!(files[0].size_bytes, 2048);
    }

    #[test]
    fn the_sign_in_waits_for_the_key_and_stops_at_a_refusal() {
        assert!(key_in(r#"{"success":true,"data":{"connection_token":"t"},"error":null}"#).is_none());
        assert_eq!(key_in(r#"{"success":true,"data":{"api_key":"k"},"error":null}"#).unwrap().unwrap(), "k");
        assert!(key_in(r#"{"success":false,"data":null,"error":"no"}"#).unwrap().is_err());
        assert_ne!(request_id().unwrap(), request_id().unwrap());
        assert_eq!(request_id().unwrap().len(), 36);
    }

    #[test]
    fn the_interface_never_gets_the_key() {
        let account = Account { key: "very secret".into(), name: "Me".into(), ..Default::default() };
        assert!(!serde_json::to_string(&account.user()).unwrap().contains("secret"));
        assert!(Account::default().user().is_none());
    }
}
