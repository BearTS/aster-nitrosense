//! The folder of a game from the open catalog: what goes in it, what an update keeps, how it is removed.
//! A folder is changed or deleted only when the record in Aster's data and the mark inside it agree.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::index::{inside, Item};
use crate::custom_store::{content, Content, DAMAGED, NO_SPACE, UNPACKED_LIMIT};

pub(crate) const DISK: &str = "Could not write to the game folder";
pub(crate) const NOT_OURS: &str = "This game's folder has files Aster didn't put there";
pub(crate) const IN_USE: &str = "Close the game first";
const NO_PROGRAM: &str = "There is no Windows program in this download";
const MARK: &str = ".aster-managed";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Managed {
    /// The library game, `custom:<id>`; none until its program is known.
    pub game: Option<String>,
    pub folder: PathBuf,
    /// Inside `folder`.
    pub program: Option<String>,
    pub version: String,
    /// Random, also written in the folder.
    pub marker: String,
    pub installed_at: i64,
}

impl Managed {
    pub fn owns_folder(&self) -> bool {
        fs::symlink_metadata(&self.folder).is_ok_and(|entry| entry.is_dir() && !crate::replaced_media::reparse_point(&entry))
            && fs::read_to_string(self.folder.join(MARK)).is_ok_and(|mark| mark == self.marker)
    }
}

/// `output` must not exist yet: a failed run is then removed whole.
pub(crate) fn unpack(download: &Path, name: &str, output: &Path) -> Result<(), String> {
    let Content::Archive(kind) = content(download, name).map_err(|_| DISK)? else { return Err(DAMAGED.into()) };
    fs::create_dir(output).map_err(|_| DISK)?;
    let mut budget = UNPACKED_LIMIT.min(crate::emulators::emulation_textures::free_space(output).unwrap_or(UNPACKED_LIMIT));
    match kind {
        "zip" => crate::bios_folder::unpack_zip(download, output, &mut budget),
        "7z" => crate::bios_folder::unpack_7z(download, output, &mut budget),
        _ => crate::bios_folder::unpack_with_windows(download, output),
    }.map_err(|error| if error == "the archive is too large" { NO_SPACE.to_owned() } else {
        crate::log::warn(&format!("open catalog: archive: {error}"));
        DAMAGED.to_owned()
    })
}

/// The program in `files` that starts the game; none when only the player can tell.
pub(crate) fn program(item: &Item, files: &Path, before: Option<&str>) -> Result<Option<String>, String> {
    let there = |path: &&str| inside(path) && files.join(path).is_file();
    if let Some(program) = item.release.program.as_deref().filter(there).or(before.filter(there)) { return Ok(Some(program.to_owned())); }
    let found = crate::folder_import::scan(&files.to_string_lossy(), &HashSet::new())?.candidates;
    if found.is_empty() { return Err(NO_PROGRAM.into()); }
    let mut recommended = found.iter().filter(|candidate| candidate.recommended);
    match (recommended.next(), recommended.next()) {
        (Some(only), None) => relative(files, Path::new(&only.path)).map(Some),
        _ => Ok(None),
    }
}

/// `program` as written in the catalog: inside `folder`, with forward slashes.
pub(crate) fn relative(folder: &Path, program: &Path) -> Result<String, String> {
    let real = |path: &Path| crate::library::real_path(&path.to_string_lossy());
    let (folder, program) = (PathBuf::from(real(folder)), PathBuf::from(real(program)));
    let path = program.strip_prefix(&folder).map_err(|_| "Select a Windows game executable inside the chosen folder")?;
    Ok(path.iter().map(|part| part.to_string_lossy()).collect::<Vec<_>>().join("/"))
}

/// Puts `files` where the game lives. An earlier version stays whole until the new one has taken its place,
/// and goes to `aside`, which the caller deletes.
pub(crate) fn place(item: &Item, files: &Path, target: &Path, before: Option<&Managed>, marker: String, aside: &Path) -> Result<(), String> {
    let replaces = match fs::symlink_metadata(target) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Ok(_) if before.is_some_and(|managed| managed.folder == target && managed.owns_folder()) => true,
        Ok(_) => return Err(NOT_OURS.into()),
        Err(_) => return Err(DISK.into()),
    };
    if replaces {
        for path in &item.release.keep { copy(&target.join(path), &files.join(path)).map_err(|_| DISK)?; }
    } else if let Some(parent) = target.parent() { fs::create_dir_all(parent).map_err(|_| DISK)?; }
    // The archive has no say in what marks the folder as Aster's.
    let mark = files.join(MARK);
    if mark.is_dir() { fs::remove_dir_all(&mark).map_err(|_| DISK)?; }
    fs::write(&mark, marker).map_err(|_| DISK)?;
    if replaces { fs::rename(target, aside).map_err(|_| IN_USE)?; }
    if fs::rename(files, target).is_err() {
        if replaces { fs::rename(aside, target).map_err(|_| DISK)?; }
        return Err(DISK.into());
    }
    Ok(())
}

/// Files the player's game wrote, over the ones that came with the new version. Links are not followed.
fn copy(from: &Path, to: &Path) -> io::Result<()> {
    let entry = match fs::symlink_metadata(from) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        entry => entry?,
    };
    if crate::replaced_media::reparse_point(&entry) { return Ok(()); }
    if entry.is_dir() {
        fs::create_dir_all(to)?;
        for child in fs::read_dir(from)? { let child = child?; copy(&child.path(), &to.join(child.file_name()))?; }
        return Ok(());
    }
    if let Some(parent) = to.parent() { fs::create_dir_all(parent)?; }
    fs::copy(from, to).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);
    impl Folder {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("aster-open-catalog-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Folder(path)
        }
        fn write(&self, path: &str, bytes: &[u8]) {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
        fn read(&self, path: &str) -> String { fs::read_to_string(self.0.join(path)).unwrap() }
    }
    impl Drop for Folder { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

    fn item() -> Item {
        let mut value: serde_json::Value = serde_json::from_slice(include_bytes!("fixture.json")).unwrap();
        value["items"][0]["release"]["keep"] = serde_json::json!(["saves/", "config.ini"]);
        serde_json::from_value(value["items"][0].take()).unwrap()
    }

    fn managed(folder: PathBuf) -> Managed {
        Managed { game: None, folder, program: None, version: "1.0".into(), marker: "one".into(), installed_at: 0 }
    }

    /// The least of a Windows program that the folder scan takes for one.
    fn exe() -> Vec<u8> {
        let mut header = vec![0u8; 158];
        header[..2].copy_from_slice(b"MZ");
        header[60] = 64;
        header[64..66].copy_from_slice(b"PE");
        header[68..70].copy_from_slice(&0x8664u16.to_le_bytes());
        header[84] = 70;
        header[86] = 2;
        header[88..90].copy_from_slice(&0x020bu16.to_le_bytes());
        header[156] = 2;
        header
    }

    #[test]
    fn an_update_keeps_the_saves_and_replaces_the_rest() {
        let test = Folder::new("update");
        test.write("new/game.exe", b"v1");
        let (target, aside) = (test.0.join("open/tux"), test.0.join("aside"));
        place(&item(), &test.0.join("new"), &target, None, "one".into(), &aside).unwrap();
        assert!(managed(target.clone()).owns_folder());
        test.write("open/tux/saves/slot/1.sav", b"mine");
        test.write("open/tux/config.ini", b"mine");
        test.write("open/tux/old.dll", b"v1");
        test.write("new/game.exe", b"v2");
        test.write("new/config.ini", b"default");
        test.write("new/saves/demo.sav", b"demo");
        place(&item(), &test.0.join("new"), &target, Some(&managed(target.clone())), "two".into(), &aside).unwrap();
        assert_eq!((test.read("open/tux/game.exe"), test.read("open/tux/config.ini")), ("v2".into(), "mine".into()));
        assert_eq!((test.read("open/tux/saves/slot/1.sav"), test.read("open/tux/saves/demo.sav")), ("mine".into(), "demo".into()));
        assert!(!target.join("old.dll").exists() && aside.join("old.dll").exists());
    }

    #[test]
    fn a_folder_without_asters_mark_is_never_replaced() {
        let test = Folder::new("foreign");
        test.write("open/tux/photo.png", b"mine");
        let target = test.0.join("open/tux");
        for before in [None, Some(managed(target.clone()))] {
            test.write("new/game.exe", b"v1");
            assert_eq!(place(&item(), &test.0.join("new"), &target, before.as_ref(), "one".into(), &test.0.join("aside")).unwrap_err(), NOT_OURS);
        }
        assert_eq!(test.read("open/tux/photo.png"), "mine");
        test.write("open/tux/.aster-managed", b"another");
        assert!(!managed(target).owns_folder());
    }

    #[test]
    fn the_program_is_the_catalogs_then_the_only_likely_one() {
        let test = Folder::new("program");
        assert_eq!(program(&item(), &test.0, None).unwrap_err(), NO_PROGRAM);
        test.write("Tux Racer.exe", &exe());
        assert_eq!(program(&item(), &test.0, None).unwrap().as_deref(), Some("Tux Racer.exe"));
        test.write("Level Editor.exe", &exe());
        assert_eq!(program(&item(), &test.0, None).unwrap(), None);
        // What the player chose for the last version still counts.
        assert_eq!(program(&item(), &test.0, Some("Tux Racer.exe")).unwrap().as_deref(), Some("Tux Racer.exe"));
        test.write("bin/tux.exe", b"MZ");
        assert_eq!(program(&item(), &test.0, Some("Tux Racer.exe")).unwrap().as_deref(), Some("bin/tux.exe"));
        assert_eq!(relative(&test.0, &test.0.join("bin/tux.exe")).unwrap(), "bin/tux.exe");
        assert!(relative(&test.0.join("bin"), &test.0.join("Tux Racer.exe")).is_err());
    }

    #[test]
    fn a_download_that_is_not_an_archive_is_refused() {
        let test = Folder::new("archive");
        test.write("page", b"<html>");
        assert_eq!(unpack(&test.0.join("page"), "game.zip", &test.0.join("out")).unwrap_err(), DAMAGED);
        assert!(!test.0.join("out").exists());
        let mut zip = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        zip.start_file("bin/tux.exe", zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored)).unwrap();
        io::Write::write_all(&mut zip, b"MZ").unwrap();
        test.write("file", &zip.finish().unwrap().into_inner());
        unpack(&test.0.join("file"), "game", &test.0.join("out")).unwrap();
        assert_eq!(test.read("out/bin/tux.exe"), "MZ");
    }
}
