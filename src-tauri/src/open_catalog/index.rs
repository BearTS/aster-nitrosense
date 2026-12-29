//! The curated index: its signature, its shape and what an entry must have to be offered.

use std::collections::HashSet;
use std::path::{Component, Path};

use minisign_verify::{PublicKey, Signature};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const VERSION: u64 = 1;
const MAX_ITEMS: usize = 5_000;
const MAX_LINKS: usize = 8;

pub(crate) const NOT_SIGNED: &str = "The game list isn't signed by the catalog's maintainers, so it wasn't used";
pub(crate) const NOT_AN_INDEX: &str = "The game list can't be read. Update Aster and try again";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Item {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub summary: String,
    pub licence: String,
    pub homepage: String,
    /// The project or publisher the download comes from, as checked by the index's reviewers.
    pub origin: String,
    #[serde(default)]
    pub genres: Vec<String>,
    #[serde(default)]
    pub cover: Option<String>,
    #[serde(default)]
    pub steam_app_id: Option<u32>,
    pub release: Release,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Release {
    pub version: String,
    pub date: String,
    pub kind: Kind,
    pub size: u64,
    pub sha256: String,
    /// The same file on one or more servers, best first.
    pub links: Vec<String>,
    /// The program that starts the game, inside the archive.
    #[serde(default)]
    pub program: Option<String>,
    /// Saves and settings an update carries over.
    #[serde(default)]
    pub keep: Vec<String>,
}

/// Installers need their publisher checked first, which Aster can't do yet: only archives are offered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Kind { Archive, Installer }

#[derive(Debug)]
pub(crate) struct Index {
    pub built_at: String,
    pub items: Vec<Item>,
}

/// Nothing of the index is looked at before its signature holds.
pub(crate) fn open(bytes: &[u8], signature: &str, key: &str) -> Result<Index, String> {
    let key = PublicKey::from_base64(key).map_err(|_| NOT_SIGNED)?;
    let signature = Signature::decode(signature).map_err(|_| NOT_SIGNED)?;
    key.verify(bytes, &signature, false).map_err(|_| NOT_SIGNED)?;
    read(bytes)
}

fn read(bytes: &[u8]) -> Result<Index, String> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| NOT_AN_INDEX)?;
    if value.get("version").and_then(Value::as_u64) != Some(VERSION) { return Err(NOT_AN_INDEX.into()); }
    let built_at = value.get("builtAt").and_then(Value::as_str).filter(|date| dated(date)).ok_or(NOT_AN_INDEX)?.to_owned();
    let list = value.get("items").and_then(Value::as_array).ok_or(NOT_AN_INDEX)?;
    let mut seen = HashSet::new();
    // One entry this version doesn't understand must not hide the others.
    let items = list.iter().take(MAX_ITEMS).filter_map(|entry| serde_json::from_value::<Item>(entry.clone()).ok())
        .filter(|item| usable(item) && seen.insert(item.id.clone())).collect();
    Ok(Index { built_at, items })
}

fn dated(date: &str) -> bool {
    date.len() == 10 && date.bytes().enumerate().all(|(at, byte)| if matches!(at, 4 | 7) { byte == b'-' } else { byte.is_ascii_digit() })
}

fn https(address: &str) -> bool {
    Url::parse(address).is_ok_and(|url| url.scheme() == "https" && url.host_str().is_some()
        && url.username().is_empty() && url.password().is_none())
}

/// A path that stays inside the game's folder.
pub(crate) fn inside(path: &str) -> bool {
    !path.is_empty() && !path.contains([':', '\\']) && Path::new(path).components().all(|part| matches!(part, Component::Normal(_)))
}

fn usable(item: &Item) -> bool {
    let release = &item.release;
    let id = !item.id.is_empty() && item.id.len() <= 80
        && item.id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        // The id names a folder, and Windows keeps a few names for itself.
        && crate::custom_store::safe_file_name(&item.id) == item.id;
    let words = [&item.title, &item.licence, &item.origin, &release.version].iter()
        .all(|text| !text.trim().is_empty() && text.chars().count() <= 180 && !text.chars().any(char::is_control));
    id && words && release.kind == Kind::Archive && release.size > 0 && dated(&release.date)
        && release.sha256.len() == 64 && release.sha256.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && https(&item.homepage) && item.cover.as_deref().is_none_or(https)
        && (1..=MAX_LINKS).contains(&release.links.len()) && release.links.iter().all(|link| https(link))
        && release.program.as_deref().is_none_or(inside) && release.keep.iter().all(|path| inside(path.trim_end_matches('/')))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Signed with a throwaway key made for this test.
    const KEY: &str = "RWQeN5Cl+EoOfkopO5fjkxWEirufGyFF0Ll6+uofjq+FRmteYo2r0n7t";
    const INDEX: &[u8] = include_bytes!("fixture.json");
    const SIGNATURE: &str = include_str!("fixture.json.minisig");

    fn entry() -> Value {
        serde_json::from_slice::<Value>(INDEX).unwrap()["items"][0].clone()
    }

    fn items(entries: Vec<Value>) -> Vec<Item> {
        read(serde_json::json!({ "version": 1, "builtAt": "2026-12-29", "items": entries }).to_string().as_bytes()).unwrap().items
    }

    #[test]
    fn only_the_maintainers_index_is_opened() {
        let index = open(INDEX, SIGNATURE, KEY).unwrap();
        assert_eq!((index.built_at.as_str(), index.items[0].id.as_str()), ("2026-12-29", "tux"));
        let changed = String::from_utf8(INDEX.to_vec()).unwrap().replace("tux.zip", "bad.zip");
        assert_eq!(open(changed.as_bytes(), SIGNATURE, KEY).unwrap_err(), NOT_SIGNED);
        let other = "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";
        assert_eq!(open(INDEX, SIGNATURE, other).unwrap_err(), NOT_SIGNED);
        assert_eq!(open(INDEX, "", KEY).unwrap_err(), NOT_SIGNED);
    }

    #[test]
    fn an_index_of_another_shape_is_refused() {
        for text in ["[]", "<html>", r#"{"version":2,"builtAt":"2026-12-29","items":[]}"#, r#"{"version":1,"items":[]}"#] {
            assert_eq!(read(text.as_bytes()).unwrap_err(), NOT_AN_INDEX, "{text}");
        }
    }

    #[test]
    fn a_bad_entry_is_left_out_and_the_rest_stay() {
        let with = |path: &str, value: Value| { let mut item = entry(); *item.pointer_mut(path).unwrap() = value; item };
        let refused = [
            with("/id", "../tux".into()), with("/id", "con".into()), with("/title", " ".into()), with("/licence", "".into()),
            with("/homepage", "http://tux.example/".into()), with("/release/sha256", "abc".into()), with("/release/size", 0.into()),
            with("/release/links", serde_json::json!([])), with("/release/links", serde_json::json!(["http://tux.example/a.zip"])),
            with("/release/links", serde_json::json!(["magnet:?xt=urn:btih:0"])), with("/release/kind", "installer".into()),
            with("/release/program", "../tux.exe".into()), with("/release/program", "C:/tux.exe".into()),
            with("/release/date", "soon".into()),
        ];
        for item in refused { assert!(items(vec![item.clone()]).is_empty(), "{item}"); }
        let kept = items(vec![with("/id", "../tux".into()), entry(), entry(), with("/id", "tux-2".into())]);
        assert_eq!(kept.iter().map(|item| item.id.as_str()).collect::<Vec<_>>(), ["tux", "tux-2"]);
    }
}
