//! What is already on disk of an unfinished download, so it goes on after a pause, a crash or a restart.
//!
//! The segments are copied first, then the data is flushed, then the copy is saved: the journal can be up to a
//! second behind the file, never ahead of it.
use std::{fs, io, path::{Path, PathBuf}, time::{Duration, Instant}};

use serde::{Deserialize, Serialize};

use super::plan::{covers, Segment};

const VERSION: u8 = 1;
const EVERY: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Journal {
    pub version: u8,
    pub url: String,
    pub validator: String,
    pub size: u64,
    pub segments: Vec<Segment>,
}

pub(super) fn path(part: &Path) -> PathBuf {
    let mut name = part.as_os_str().to_owned();
    name.push(".json");
    PathBuf::from(name)
}

impl Journal {
    pub(super) fn new(url: &str, validator: &str, size: u64, segments: Vec<Segment>) -> Self {
        Self { version: VERSION, url: url.to_owned(), validator: validator.to_owned(), size, segments }
    }

    /// The journal beside `part`, only when both still describe the same unfinished file.
    pub(super) fn load(part: &Path) -> Option<Self> {
        let journal: Self = serde_json::from_slice(&fs::read(path(part)).ok()?).ok()?;
        let whole = journal.version == VERSION && covers(&journal.segments, journal.size)
            && fs::metadata(part).is_ok_and(|meta| meta.is_file() && meta.len() == journal.size);
        whole.then_some(journal)
    }

    /// Whether the server still offers the file this journal was started for.
    pub(super) fn continues(&self, url: &str, validator: &str, size: u64) -> bool {
        self.url == url && self.validator == validator && self.size == size
    }

    pub(super) fn save(&self, part: &Path) -> io::Result<()> {
        crate::store::write_whole(&path(part), &serde_json::to_vec(self).map_err(io::Error::other)?)
    }
}

pub(super) fn remove(part: &Path) {
    let _ = fs::remove_file(path(part));
    let _ = fs::remove_file(part);
}

/// Says when a second has passed since the last save.
pub(super) struct Clock(Instant);

impl Clock {
    pub(super) fn start() -> Self { Self(Instant::now()) }
    pub(super) fn due(&mut self) -> bool {
        if self.0.elapsed() < EVERY { return false; }
        self.0 = Instant::now();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transfers::plan::split;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("aster-journal-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_journal_comes_back_as_it_was() {
        let dir = folder("round");
        let part = dir.join("game.part");
        fs::write(&part, [0u8; 100]).unwrap();
        let mut segments = split(100, 3);
        segments[1].written = 7;
        let journal = Journal::new("https://example.org/a.zip", "\"v1\"", 100, segments);
        journal.save(&part).unwrap();
        assert_eq!(Journal::load(&part).as_ref(), Some(&journal));
        assert!(journal.continues("https://example.org/a.zip", "\"v1\"", 100));
        assert!(!journal.continues("https://example.org/a.zip", "\"v2\"", 100));
        assert!(!journal.continues("https://example.org/a.zip", "\"v1\"", 101));
        assert!(!journal.continues("https://example.org/b.zip", "\"v1\"", 100));
        remove(&part);
        assert!(!part.exists() && !path(&part).exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_journal_that_does_not_fit_its_file_is_ignored() {
        let dir = folder("unfit");
        let part = dir.join("game.part");
        let journal = Journal::new("https://example.org/a.zip", "\"v1\"", 100, split(100, 2));
        journal.save(&part).unwrap();
        assert!(Journal::load(&part).is_none(), "no file");
        fs::write(&part, [0u8; 99]).unwrap();
        assert!(Journal::load(&part).is_none(), "another length");
        fs::write(&part, [0u8; 100]).unwrap();
        assert!(Journal::load(&part).is_some());
        Journal { version: 2, ..journal.clone() }.save(&part).unwrap();
        assert!(Journal::load(&part).is_none(), "another version");
        Journal { segments: vec![Segment { start: 0, end: 50, written: 0 }], ..journal }.save(&part).unwrap();
        assert!(Journal::load(&part).is_none(), "a hole");
        fs::write(path(&part), b"{\"version\":1").unwrap();
        assert!(Journal::load(&part).is_none(), "half a file");
        fs::remove_dir_all(dir).unwrap();
    }
}
