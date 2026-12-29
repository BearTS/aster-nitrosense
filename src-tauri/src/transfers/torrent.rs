//! The same transfer over BitTorrent, for releases whose project publishes a magnet link or a `.torrent`.
//!
//! A torrent has to carry one file, the archive the request is about; it is checked like any other download.
use std::{path::{Path, PathBuf}, sync::Arc, time::Duration};

use librqbit::{limits::LimitsConfig, AddTorrent, AddTorrentOptions, AddTorrentResponse, ManagedTorrent, Session, SessionOptions};
use reqwest::{header::HeaderMap, Url};

use super::{download::{self, disk, network, Finished, Order}, State};
use crate::failure::Failure;

const MAX_METADATA: u64 = 16 * 1024 * 1024;
const RESOLVE_LIMIT: Duration = Duration::from_secs(120);
/// With nobody left to send to, a torrent is not kept open for ever.
const SEED_LIMIT: Duration = Duration::from_secs(12 * 60 * 60);
const MAX_TRACKERS: usize = 32;

pub(super) fn is_torrent(url: &Url) -> bool {
    url.scheme() == "magnet" || url.path().to_ascii_lowercase().ends_with(".torrent")
}

/// The link again with only its hash and the trackers that are public addresses.
fn clean_magnet(url: &Url) -> Option<String> {
    let hash = url.query_pairs().find_map(|(key, value)| (key == "xt").then(|| value.strip_prefix("urn:btih:").map(str::to_owned)).flatten())
        .filter(|hash| crate::cinema_torrent::valid_hash(hash))?;
    let mut magnet = Url::parse("magnet:?").ok()?;
    let trackers = url.query_pairs().filter(|(key, _)| key == "tr").filter_map(|(_, value)| crate::cinema_torrent::public_tracker(&value));
    magnet.query_pairs_mut().append_pair("xt", &format!("urn:btih:{}", hash.to_ascii_lowercase()))
        .extend_pairs(trackers.take(MAX_TRACKERS).map(|tracker| ("tr", tracker.to_string())));
    Some(magnet.into())
}

/// The one file to download: the only one, or the one of the expected size.
fn pick(files: &[(PathBuf, u64)], size: Option<u64>) -> Option<usize> {
    match files {
        [(_, length)] => size.is_none_or(|size| size == *length).then_some(0),
        files => {
            let mut fitting = files.iter().enumerate().filter(|(_, (_, length))| Some(*length) == size);
            fitting.next().filter(|_| fitting.next().is_none()).map(|(index, _)| index)
        }
    }
}

/// A finished torrent that goes on uploading.
pub(crate) struct Seed { session: Arc<Session>, torrent: Arc<ManagedTorrent>, ratio: f32 }

fn given_back(uploaded: u64, total: u64, ratio: f32) -> bool { uploaded as f64 >= total as f64 * f64::from(ratio) }

impl Seed {
    /// Uploads until the ratio is reached, then lets go of the file.
    pub(crate) async fn finish(self) {
        let until = tokio::time::Instant::now() + SEED_LIMIT;
        while tokio::time::Instant::now() < until {
            let stats = self.torrent.stats();
            if stats.error.is_some() || given_back(stats.uploaded_bytes, stats.progress_bytes, self.ratio) { break; }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
        self.session.stop().await;
    }
}

/// The bytes of a `.torrent`, or the magnet link itself.
async fn metadata(order: &Order<'_>, source: &Url) -> Result<Option<AddTorrent<'static>>, Failure> {
    if source.scheme() == "magnet" {
        return Ok(Some(AddTorrent::from_url(clean_magnet(source).ok_or_else(|| network(None))?)));
    }
    let folder = order.folder.join("torrent-file");
    let _ = std::fs::remove_dir_all(&folder);
    let small = Order { sources: std::slice::from_ref(source), folder: &folder, sha256: None, size: None, connections: 1,
        progress: &|_, _, _| {}, headers: &HeaderMap::new(), ..*order };
    let Some(file) = download::file(&small).await? else { return Ok(None) };
    let bytes = if file.bytes <= MAX_METADATA { std::fs::read(&file.path).map_err(disk)? } else { Vec::new() };
    let _ = std::fs::remove_dir_all(&folder);
    if bytes.is_empty() { return Err(download::checksum()); }
    Ok(Some(AddTorrent::from_bytes(bytes)))
}

/// Downloads the file of the torrent at `source`. `None` when the player stopped it.
pub(super) async fn file(order: &Order<'_>, source: &Url, ratio: f32) -> Result<Option<(Finished, Option<Seed>)>, Failure> {
    let folder = order.folder.join("torrent");
    std::fs::create_dir_all(&folder).map_err(disk)?;
    let Some(torrent) = metadata(order, source).await? else { return Ok(None) };
    let mut options = SessionOptions { disable_local_service_discovery: true, peer_limit: Some(128), ratelimits: LimitsConfig::default(), ..Default::default() };
    if let Some(dht) = &mut options.dht { dht.persistence = None; }
    let session = Session::new_with_opts(folder.clone(), options).await.map_err(|error| { failed(&error); network(None) })?;
    let result = tokio::select! {
        biased;
        _ = order.control.stopped() => Ok(None),
        result = fetch(order, &session, torrent, &folder) => result.map(Some),
    };
    match result {
        Ok(Some((finished, torrent))) => {
            let stats = torrent.stats();
            let seed = Seed { session, torrent, ratio };
            if given_back(stats.uploaded_bytes, stats.progress_bytes, ratio) { seed.session.stop().await; return Ok(Some((finished, None))); }
            Ok(Some((finished, Some(seed))))
        }
        other => { session.stop().await; other.map(|_| None) }
    }
}

fn failed(error: &dyn std::fmt::Display) { crate::log::warn(&format!("transfer: torrent: {error}")); }

async fn fetch(order: &Order<'_>, session: &Arc<Session>, torrent: AddTorrent<'static>, folder: &Path) -> Result<(Finished, Arc<ManagedTorrent>), Failure> {
    let unavailable = |error: &dyn std::fmt::Display| { failed(error); network(None) };
    let output = folder.to_str().ok_or_else(|| disk("folder name"))?.to_owned();
    let listed = tokio::time::timeout(RESOLVE_LIMIT, session.add_torrent(torrent, Some(AddTorrentOptions {
        list_only: true, output_folder: Some(output.clone()), ..Default::default()
    }))).await.map_err(|error| unavailable(&error))?.map_err(|error| unavailable(&error))?;
    let AddTorrentResponse::ListOnly(listed) = listed else { return Err(network(None)) };
    let files: Vec<(PathBuf, u64)> = listed.info.iter_file_details()
        // A name that leaves the folder refuses the torrent, as in an archive.
        .map(|file| Some((crate::unpack::inside(&file.filename.to_string())?, file.len)))
        .collect::<Option<_>>().ok_or_else(download::checksum)?;
    let index = pick(&files, order.size).ok_or_else(download::checksum)?;
    let (relative, total) = &files[index];
    let path = folder.join(relative);
    let here = std::fs::metadata(&path).map_or(0, |meta| meta.len());
    if (order.free_space)(folder).is_some_and(|free| free < (total - here.min(*total)).saturating_add(256 * 1024 * 1024)) { return Err(download::no_space()); }

    let handle = session.add_torrent(AddTorrent::from_bytes(listed.torrent_bytes), Some(AddTorrentOptions {
        output_folder: Some(output), overwrite: true, only_files: Some(vec![index]),
        initial_peers: (!listed.seen_peers.is_empty()).then_some(listed.seen_peers), ..Default::default()
    })).await.map_err(|error| unavailable(&error))?.into_handle().ok_or_else(|| network(None))?;
    loop {
        let stats = handle.stats();
        if let Some(error) = stats.error { return Err(unavailable(&error)); }
        (order.progress)(State::Downloading, stats.file_progress.get(index).copied().unwrap_or(0).min(*total), *total);
        if stats.finished { break; }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    if let Some(expected) = order.sha256 {
        (order.progress)(State::Verifying, 0, *total);
        // Stopped meanwhile: the caller's own wait ends this future first.
        let actual = download::digest(&path, order.control, &|done| (order.progress)(State::Verifying, done, *total)).await?;
        if actual.is_some_and(|actual| !actual.eq_ignore_ascii_case(expected)) { return Err(download::checksum()); }
    }
    let name = relative.file_name().unwrap_or_default().to_string_lossy().into_owned();
    Ok((Finished { path, name, bytes: *total }, handle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn torrents_are_known_by_their_address() {
        for (address, expected) in [("magnet:?xt=urn:btih:abc", true), ("https://example.org/Game.Torrent", true),
            ("https://example.org/game.torrent?x=1", true), ("https://example.org/game.zip", false), ("https://example.org/?f=game.torrent", false)] {
            assert_eq!(is_torrent(&Url::parse(address).unwrap()), expected, "{address}");
        }
    }

    #[test]
    fn a_magnet_link_keeps_its_hash_and_only_public_trackers() {
        let hash = "ABCDEF0123456789ABCDEF0123456789ABCDEF01";
        let magnet = Url::parse(&format!("magnet:?xt=urn:btih:{hash}&dn=Game&tr=udp://tracker.example.org:80&tr=http://192.168.1.1/x&x.pe=10.0.0.1:1")).unwrap();
        let clean = clean_magnet(&magnet).unwrap();
        assert!(clean.contains(&hash.to_ascii_lowercase()) && clean.contains("tracker.example.org"), "{clean}");
        assert!(!clean.contains("192.168") && !clean.contains("10.0.0.1") && !clean.contains("Game"), "{clean}");
        assert!(clean_magnet(&Url::parse("magnet:?xt=urn:btih:short").unwrap()).is_none());
        assert!(clean_magnet(&Url::parse("magnet:?dn=Game").unwrap()).is_none());
    }

    #[test]
    fn the_file_is_the_only_one_or_the_one_of_the_right_size() {
        let files = |sizes: &[u64]| sizes.iter().map(|size| (PathBuf::from("a"), *size)).collect::<Vec<_>>();
        assert_eq!(pick(&files(&[10]), None), Some(0));
        assert_eq!(pick(&files(&[10]), Some(11)), None);
        assert_eq!(pick(&files(&[1, 10, 2]), Some(10)), Some(1));
        assert_eq!(pick(&files(&[10, 10]), Some(10)), None);
        assert_eq!(pick(&files(&[1, 10]), None), None);
        assert_eq!(pick(&[], Some(1)), None);
    }

    #[test]
    fn seeding_ends_at_the_ratio() {
        assert!(given_back(0, 100, 0.0) && given_back(100, 100, 1.0) && given_back(50, 100, 0.5));
        assert!(!given_back(99, 100, 1.0) && !given_back(149, 100, 1.5));
    }
}
