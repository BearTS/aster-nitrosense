//! The files of the mods inside a game's folder, and the way back.
//!
//! `aster-mods` in the game's folder keeps the record of what was put there and the game's own files that were
//! replaced. The record is written before the first file changes, so a change cut in the middle can be undone.
//! A file that is no longer the one Aster put belongs to someone else by now, and is never touched.
use std::{collections::{BTreeMap, BTreeSet}, io::{self, ErrorKind}, path::{Component, Path, PathBuf}};

use serde::{Deserialize, Serialize};

use crate::{failure::{Code, Failure}, optiscaler::{hash, link}};

const VERSION: u8 = 1;
pub(super) const FOLDER: &str = "aster-mods";
const RECORD: &str = "aster.json";
const ORIGINALS: &str = "originals";
const PART: &str = ".aster-part";
const REFUSED: &str = "Windows did not let Aster change this game's folder.";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Record {
    pub version: u8,
    /// False from before the first file changes until the last one has.
    pub complete: bool,
    pub files: Vec<PlacedFile>,
    /// Folders that were not in the game before.
    #[serde(default)]
    pub folders: BTreeSet<PathBuf>,
}

impl Default for Record {
    fn default() -> Self { Self { version: VERSION, complete: true, files: Vec::new(), folders: BTreeSet::new() } }
}

/// Every path is relative to the game's folder.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct PlacedFile {
    pub path: PathBuf,
    /// What Aster wrote.
    pub sha256: String,
    /// `InstalledMod::key`.
    pub owner: String,
    /// The copy of the game's own file that was there.
    pub original: Option<PathBuf>,
}

pub(super) struct StagedFile { pub path: PathBuf, pub source: PathBuf, pub sha256: String }
/// One enabled mod. The later of two wins.
pub(super) struct StagedMod { pub key: String, pub files: Vec<StagedFile> }

#[derive(Debug, PartialEq)]
pub(super) struct Conflict { pub path: PathBuf, pub winner: String, pub losers: Vec<String> }

#[derive(Debug)]
enum Step {
    Backup { path: PathBuf, original: PathBuf },
    Place { source: PathBuf, path: PathBuf, sha256: String },
    Remove { path: PathBuf, original: Option<PathBuf> },
}

#[derive(Debug)]
pub(super) struct Plan {
    journal: Record,
    after: Record,
    steps: Vec<Step>,
    pub conflicts: Vec<Conflict>,
    /// Files someone else changed: left as they are.
    pub changed: Vec<PathBuf>,
}

impl Plan {
    /// What will be copied into the game's folder, its own files kept aside included.
    pub(super) fn bytes(&self, game: &Path) -> u64 {
        self.steps.iter().map(|step| match step {
            Step::Backup { path, .. } => std::fs::metadata(game.join(path)),
            Step::Place { source, .. } => std::fs::metadata(source),
            Step::Remove { .. } => return 0,
        }.map_or(0, |data| data.len())).sum()
    }
}

/// One name for a path, however it is written: Windows does not tell capitals apart.
fn same(path: &Path) -> String { path.to_string_lossy().replace('\\', "/").to_lowercase() }

/// A path that stays inside the folder it is joined to and that Windows can write.
pub(super) fn plain(path: &Path) -> bool {
    path.file_name().is_some() && path.components().all(|part| {
        let Component::Normal(name) = part else { return false };
        let Some(name) = name.to_str() else { return false };
        let stem = name.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
        let port = stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT")).is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit());
        !name.ends_with(['.', ' ']) && !name.chars().any(|c| c.is_control() || r#":<>"|?*\"#.contains(c))
            && !port && !matches!(stem.as_str(), "CON" | "NUL" | "AUX" | "PRN")
    })
}

/// Aster's own folders in a game are not for a mod to write in.
fn reserved(path: &Path) -> bool {
    path.components().next().is_some_and(|first| {
        let first = first.as_os_str().to_string_lossy().to_lowercase();
        first == FOLDER || first == "aster-optiscaler"
    })
}

/// A link on the way would lead a file out of the game's folder.
fn through_a_link(game: &Path, path: &Path) -> bool {
    path.ancestors().filter(|part| !part.as_os_str().is_empty()).any(|part| link(&game.join(part)))
}

fn with_part(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(PART);
    name.into()
}

fn own(game: &Path) -> PathBuf { game.join(FOLDER) }

/// None: no mod was ever put there. An unreadable record is an error, never an empty one.
pub(super) fn read(game: &Path) -> io::Result<Option<Record>> {
    if link(&own(game)) { return Err(ErrorKind::PermissionDenied.into()); }
    let bytes = match std::fs::read(own(game).join(RECORD)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let record: Record = serde_json::from_slice(&bytes)?;
    let safe = record.version == VERSION && record.folders.iter().all(|path| plain(path))
        && record.files.iter().all(|file| plain(&file.path) && !reserved(&file.path)
            && file.original.as_ref().is_none_or(|kept| plain(kept) && kept.starts_with(Path::new(FOLDER).join(ORIGINALS))));
    if safe { Ok(Some(record)) } else { Err(ErrorKind::InvalidData.into()) }
}

fn save(game: &Path, record: &Record) -> io::Result<()> {
    crate::store::write_whole(&own(game).join(RECORD), &serde_json::to_vec(record)?)
}

#[derive(Debug, PartialEq)]
enum Now {
    Missing,
    /// What Aster put there.
    Ours,
    /// The game's own file, back by itself: a store checked its files.
    Original,
    Changed,
}

/// `known`: what the record says of one path. An interrupted change can have two lines for it.
fn now(game: &Path, known: &[&PlacedFile]) -> io::Result<Now> {
    let Some(first) = known.first() else { return Ok(Now::Changed) };
    let present = match hash(&game.join(&first.path)) {
        Ok(present) => present,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Now::Missing),
        Err(error) => return Err(error),
    };
    if known.iter().any(|file| file.sha256 == present) { return Ok(Now::Ours); }
    for kept in known.iter().filter_map(|file| file.original.as_ref()) {
        match hash(&game.join(kept)) {
            Ok(original) if original == present => return Ok(Now::Original),
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    Ok(Now::Changed)
}

/// Where the game's own file is kept. One left from another time is never overwritten.
fn free_original(game: &Path, path: &Path) -> PathBuf {
    let first = Path::new(FOLDER).join(ORIGINALS).join(path);
    if !game.join(&first).exists() { return first; }
    (1u32..).map(|n| {
        let mut name = first.as_os_str().to_owned();
        name.push(format!(".{n}"));
        PathBuf::from(name)
    }).find(|path| !game.join(path).exists()).unwrap_or(first)
}

/// What must change to get from `record` to these mods. Reads the game's folder and changes nothing.
pub(super) fn plan(record: &Record, mods: &[StagedMod], game: &Path) -> io::Result<Plan> {
    if !record.complete { return Err(io::Error::new(ErrorKind::InvalidInput, "an interrupted change comes first")); }
    let mut wanted: BTreeMap<String, (&StagedFile, &str)> = BTreeMap::new();
    let mut conflicts: BTreeMap<String, Conflict> = BTreeMap::new();
    for one in mods {
        for file in &one.files {
            if !plain(&file.path) || reserved(&file.path) { return Err(ErrorKind::InvalidInput.into()); }
            let Some((_, before)) = wanted.insert(same(&file.path), (file, &one.key)) else { continue };
            if before == one.key { continue; }
            let conflict = conflicts.entry(same(&file.path))
                .or_insert_with(|| Conflict { path: file.path.clone(), winner: String::new(), losers: Vec::new() });
            conflict.losers.push(before.to_owned());
            conflict.winner = one.key.clone();
        }
    }
    let known: BTreeMap<String, &PlacedFile> = record.files.iter().map(|file| (same(&file.path), file)).collect();
    let (mut backups, mut steps, mut changed) = (Vec::new(), Vec::new(), Vec::new());
    let mut after = Record { folders: record.folders.clone(), ..Default::default() };
    for (name, (file, owner)) in &wanted {
        if through_a_link(game, &file.path) { return Err(ErrorKind::PermissionDenied.into()); }
        let mut placed = PlacedFile { path: file.path.clone(), sha256: file.sha256.clone(), owner: (*owner).to_owned(), original: None };
        if let Some(old) = known.get(name) {
            placed.path = old.path.clone();
            placed.original = old.original.clone();
            match now(game, &[old])? {
                Now::Changed => {
                    changed.push(old.path.clone());
                    after.files.push((*old).clone());
                    continue;
                }
                Now::Ours if old.sha256 == file.sha256 => { after.files.push(placed); continue; }
                _ => {}
            }
        } else if let Ok(data) = std::fs::symlink_metadata(game.join(&file.path)) {
            if !data.is_file() { return Err(ErrorKind::AlreadyExists.into()); }
            let original = free_original(game, &file.path);
            backups.push(Step::Backup { path: file.path.clone(), original: original.clone() });
            placed.original = Some(original);
        }
        after.folders.extend(placed.path.ancestors().skip(1)
            .filter(|folder| !folder.as_os_str().is_empty() && !game.join(folder).exists()).map(Path::to_path_buf));
        steps.push(Step::Place { source: file.source.clone(), path: placed.path.clone(), sha256: file.sha256.clone() });
        after.files.push(placed);
    }
    for (name, old) in &known {
        if wanted.contains_key(name) { continue; }
        // Its original stays in Aster's folder: whoever changed the file may still want it.
        if now(game, &[old])? == Now::Changed { changed.push(old.path.clone()); continue; }
        steps.push(Step::Remove { path: old.path.clone(), original: old.original.clone() });
    }
    // Every original is safe before the first file is replaced.
    backups.append(&mut steps);
    let mut journal = Record { complete: false, files: record.files.clone(), folders: after.folders.clone(), ..Default::default() };
    for file in &after.files { if !journal.files.contains(file) { journal.files.push(file.clone()); } }
    Ok(Plan { journal, after, steps: backups, conflicts: conflicts.into_values().collect(), changed })
}

/// A copy that is whole before it takes its name.
fn copy(from: &Path, to: &Path, sha256: &str) -> io::Result<()> {
    if let Some(parent) = to.parent() { std::fs::create_dir_all(parent)?; }
    let part = with_part(to);
    let copied = (|| {
        std::fs::copy(from, &part)?;
        if hash(&part)? != sha256 { return Err(ErrorKind::InvalidData.into()); }
        writable(&part)?;
        std::fs::File::options().write(true).open(&part)?.sync_all()?;
        std::fs::rename(&part, to)
    })();
    if copied.is_err() { let _ = std::fs::remove_file(&part); }
    copied
}

/// A copy takes the read-only mark along, and could then not be flushed or removed.
#[allow(clippy::permissions_set_readonly_false)]
fn writable(path: &Path) -> io::Result<()> {
    let mut rights = std::fs::metadata(path)?.permissions();
    if !rights.readonly() { return Ok(()); }
    rights.set_readonly(false);
    std::fs::set_permissions(path, rights)
}

fn remove(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) { Err(error) if error.kind() != ErrorKind::NotFound => Err(error), _ => Ok(()) }
}

/// Aster's file goes and the game's own comes back.
fn take_out(game: &Path, path: &Path, original: Option<&Path>) -> io::Result<()> {
    let target = game.join(path);
    remove(&with_part(&target))?;
    match original.map(|kept| game.join(kept)).filter(|kept| kept.is_file()) {
        Some(kept) => {
            if let Some(parent) = target.parent() { std::fs::create_dir_all(parent)?; }
            std::fs::rename(kept, target)
        }
        None => remove(&target),
    }
}

fn step(game: &Path, step: &Step) -> io::Result<()> {
    match step {
        Step::Backup { path, original } => {
            let from = game.join(path);
            copy(&from, &game.join(original), &hash(&from)?)
        }
        Step::Place { source, path, sha256 } => copy(source, &game.join(path), sha256),
        Step::Remove { path, original } => take_out(game, path, original.as_deref()),
    }
}

/// Only empty folders go: something the player added there is not Aster's.
fn remove_empty(game: &Path, folders: &BTreeSet<PathBuf>) {
    let mut deepest: Vec<_> = folders.iter().collect();
    deepest.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    for path in deepest { let _ = std::fs::remove_dir(game.join(path)); }
}

/// Removes the empty folders under this one, and it too when nothing is left in it.
fn sweep(folder: &Path) {
    if link(folder) { return; }
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) { sweep(&entry.path()); }
    }
    let _ = std::fs::remove_dir(folder);
}

/// All of the plan, or nothing: after a failure the game is as it was without any mod.
pub(super) fn apply(plan: Plan, game: &Path) -> Result<Record, Failure> {
    let Plan { journal, mut after, steps, .. } = plan;
    if steps.is_empty() && after.files.is_empty() && !own(game).exists() { return Ok(after); }
    let mut done = || -> io::Result<()> {
        if link(&own(game)) { return Err(ErrorKind::PermissionDenied.into()); }
        std::fs::create_dir_all(own(game))?;
        save(game, &journal)?;
        for one in &steps { step(game, one)?; }
        remove_empty(game, &after.folders);
        after.folders.retain(|folder| game.join(folder).is_dir());
        if after.files.is_empty() { return forget(game); }
        save(game, &after)?;
        sweep(&own(game).join(ORIGINALS));
        Ok(())
    };
    done().map_err(|error| {
        let undone = undo(game).is_ok();
        crate::failure::warn(Code::ModsDeployFailed, &format!("mods: not put in place ({:?} {:?}), undone={undone}", error.kind(), error.raw_os_error()));
        Failure::fixed(Code::ModsDeployFailed, REFUSED)
    })?;
    Ok(after)
}

fn forget(game: &Path) -> io::Result<()> {
    remove(&own(game).join(RECORD))?;
    sweep(&own(game));
    Ok(())
}

/// Takes every mod out, also after a change cut in the middle. Gives back the files someone else changed, which stay.
pub(super) fn undo(game: &Path) -> io::Result<Vec<PathBuf>> {
    let Some(mut record) = read(game)? else { return Ok(Vec::new()) };
    let whole = record.complete;
    // On its way out from here on: cut in the middle, it is finished later.
    if whole {
        record.complete = false;
        let _ = save(game, &record);
    }
    let mut known: BTreeMap<String, Vec<&PlacedFile>> = BTreeMap::new();
    for file in &record.files { known.entry(same(&file.path)).or_default().push(file); }
    let (mut left, mut refused) = (Vec::new(), None);
    for files in known.values() {
        let kept = files.iter().filter_map(|file| file.original.as_deref()).find(|kept| game.join(kept).is_file());
        let path = &files[0].path;
        let done = now(game, files).and_then(|state| match state {
            // In a change that was cut, a file with no copy kept is one Aster had not come to yet.
            Now::Changed => { if whole || kept.is_some() { left.push(path.clone()); } remove(&with_part(&game.join(path))) }
            _ => take_out(game, path, kept),
        });
        if let Err(error) = done { refused = Some(error); }
    }
    // The record stays as long as something of it does, to be tried again.
    if let Some(error) = refused { return Err(error); }
    remove_empty(game, &record.folders);
    forget(game)?;
    Ok(left)
}

#[cfg(test)]
#[path = "deploy_tests.rs"]
mod tests;
