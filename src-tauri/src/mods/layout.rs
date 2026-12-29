//! Which folder of a game the files of an archive belong in. A guess, best first: the player confirms it.
use std::path::{Component, Path, PathBuf};

/// `strip`: the folder of the archive whose content goes in `target`, a folder of the game.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Root { pub target: PathBuf, pub strip: PathBuf }

#[derive(Debug, PartialEq)]
pub(super) enum Shape {
    Roots(Vec<Root>),
    /// It has an installer of its own (FOMOD).
    Installer,
    ScriptExtender,
    Empty,
}

/// The folders of a game that mods go in, as they are written there.
#[derive(Debug, Default)]
pub(super) struct Folders { pub top: Vec<String>, pub data: Option<PathBuf>, pub mods: Option<PathBuf>, pub paks: Option<PathBuf> }

impl Folders {
    pub(super) fn of(game: &Path) -> Self {
        let inside = |folder: &Path| -> Vec<String> {
            let mut names: Vec<_> = std::fs::read_dir(folder).into_iter().flatten().flatten()
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                .map(|entry| entry.file_name().to_string_lossy().into_owned()).collect();
            names.sort();
            names
        };
        let top = inside(game);
        let named = |name: &str| top.iter().find(|folder| folder.eq_ignore_ascii_case(name)).map(PathBuf::from);
        // «Engine» has a folder of the same shape, which is not the game's.
        let paks = top.iter().filter(|folder| !folder.eq_ignore_ascii_case("Engine"))
            .map(|folder| Path::new(folder).join("Content").join("Paks")).find(|paks| game.join(paks).is_dir());
        Self { data: named("Data"), mods: named("Mods"), paks, top }
    }
}

fn names(path: &Path) -> Vec<&str> {
    path.components().filter_map(|part| match part { Component::Normal(name) => name.to_str(), _ => None }).collect()
}

fn ends_with(path: &Path, kinds: &[&str]) -> bool {
    path.extension().and_then(|kind| kind.to_str()).is_some_and(|kind| kinds.iter().any(|known| kind.eq_ignore_ascii_case(known)))
}

const EXTENDERS: [&str; 9] = ["skse_loader.exe", "skse64_loader.exe", "sksevr_loader.exe", "f4se_loader.exe", "f4sevr_loader.exe",
    "nvse_loader.exe", "fose_loader.exe", "obse_loader.exe", "sfse_loader.exe"];

/// The single folder everything is in, however many times.
fn wrapper(files: &[PathBuf]) -> PathBuf {
    let Some(mut shared) = files.first().and_then(|file| file.parent()).map(Path::to_path_buf) else { return PathBuf::new() };
    while !files.iter().all(|file| file.starts_with(&shared)) { shared.pop(); }
    shared
}

pub(super) fn read(files: &[PathBuf], game: &Folders) -> Shape {
    if files.is_empty() { return Shape::Empty; }
    let mut roots: Vec<Root> = Vec::new();
    let mut offer = |target: PathBuf, strip: PathBuf| if !roots.iter().any(|root| root.target == target) { roots.push(Root { target, strip }); };
    for file in files {
        let parts = names(file);
        let last = parts.last().copied().unwrap_or_default();
        if last.eq_ignore_ascii_case("ModuleConfig.xml") && parts.iter().rev().nth(1).is_some_and(|folder| folder.eq_ignore_ascii_case("fomod")) {
            return Shape::Installer;
        }
        if EXTENDERS.iter().any(|known| last.eq_ignore_ascii_case(known)) { return Shape::ScriptExtender; }
    }

    // The archive names a folder every game keeps its mods in: what is around it is the game's folder.
    let named = files.iter().filter_map(|file| {
        let parts = names(file);
        let at = parts[..parts.len().saturating_sub(1)].iter()
            .position(|name| ["data", "mods", "bepinex", "~mods"].iter().any(|known| name.eq_ignore_ascii_case(known)))?;
        Some((at, parts[at].to_ascii_lowercase(), parts[..at].iter().collect::<PathBuf>()))
    }).min_by_key(|(at, ..)| *at);
    if let Some((_, name, around)) = named {
        if name != "~mods" { offer(PathBuf::new(), around); }
        else {
            let outer = names(&around);
            let whole = outer.len() >= 3 && outer[outer.len() - 1].eq_ignore_ascii_case("Paks") && outer[outer.len() - 2].eq_ignore_ascii_case("Content");
            if whole { offer(PathBuf::new(), outer[..outer.len() - 3].iter().collect()); }
            if let Some(paks) = &game.paks { offer(paks.join("~mods"), around.join("~mods")); }
        }
    }

    let shallowest = |kinds: &[&str]| files.iter().filter(|file| ends_with(file, kinds)).min_by_key(|file| file.components().count())
        .and_then(|file| file.parent()).map(Path::to_path_buf);
    if let (Some(paks), Some(from)) = (&game.paks, shallowest(&["pak", "ucas", "utoc"])) { offer(paks.join("~mods"), from); }
    if let (Some(data), Some(from)) = (&game.data, shallowest(&["esp", "esm", "esl", "bsa", "ba2"])) { offer(data.clone(), from); }

    // A folder the game has too says where the archive starts. Without one, a single folder around it all is a wrapper.
    let wrapper = wrapper(files);
    let known = |folder: &Path| files.iter().filter_map(|file| file.strip_prefix(folder).ok())
        .filter(|rest| rest.components().count() > 1)
        .any(|rest| names(rest).first().is_some_and(|first| game.top.iter().any(|top| top.eq_ignore_ascii_case(first))));
    let start = wrapper.ancestors().find(|folder| known(folder)).map(Path::to_path_buf);
    let fits = start.is_some();
    if fits { offer(PathBuf::new(), start.unwrap_or_default()); }
    // A mod in the «Mods» folder keeps its own folder around it.
    if let Some(mods) = &game.mods { offer(mods.clone(), PathBuf::new()); }
    if let Some(data) = &game.data { offer(data.clone(), wrapper.clone()); }
    offer(PathBuf::new(), wrapper);
    Shape::Roots(roots)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(list: &[&str]) -> Vec<PathBuf> { list.iter().map(PathBuf::from).collect() }
    fn first(files: &[&str], game: &Folders) -> (String, String) {
        let Shape::Roots(roots) = read(&paths(files), game) else { panic!("no folder found") };
        let show = |path: &Path| path.to_string_lossy().replace('\\', "/");
        (show(&roots[0].target), show(&roots[0].strip))
    }

    #[test]
    fn an_archive_that_names_the_folder_starts_around_it() {
        let game = Folders::default();
        assert_eq!(first(&["BepInEx/plugins/a.dll", "winhttp.dll"], &game), (String::new(), String::new()));
        assert_eq!(first(&["My mod 1.2/Data/a.esp", "My mod 1.2/readme.txt"], &game), (String::new(), "My mod 1.2".into()));
        assert_eq!(first(&["Hero/Content/Paks/~mods/a.pak"], &game), (String::new(), String::new()));
    }

    #[test]
    fn loose_files_go_where_their_kind_belongs() {
        let skyrim = Folders { top: vec!["Data".into()], data: Some("Data".into()), ..Default::default() };
        assert_eq!(first(&["Pack/a.esp", "Pack/meshes/b.nif"], &skyrim), ("Data".into(), "Pack".into()));
        let unreal = Folders { top: vec!["Hero".into()], paks: Some("Hero/Content/Paks".into()), ..Default::default() };
        assert_eq!(first(&["cool/a_P.pak", "cool/a_P.ucas"], &unreal), ("Hero/Content/Paks/~mods".into(), "cool".into()));
        assert_eq!(first(&["~mods/a_P.pak"], &unreal), ("Hero/Content/Paks/~mods".into(), "~mods".into()));
        let stardew = Folders { top: vec!["Mods".into()], mods: Some("Mods".into()), ..Default::default() };
        assert_eq!(first(&["Farm/manifest.json", "Farm/a.dll"], &stardew), ("Mods".into(), String::new()));
    }

    #[test]
    fn a_folder_the_game_has_too_shows_where_the_archive_starts() {
        let game = Folders { top: vec!["archive".into()], ..Default::default() };
        assert_eq!(first(&["archive/pc/mod/a.archive"], &game), (String::new(), String::new()));
        assert_eq!(first(&["Wrap/archive/pc/mod/a.archive"], &game), (String::new(), "Wrap".into()));
    }

    #[test]
    fn what_this_version_cannot_install_is_told_apart() {
        let game = Folders::default();
        assert_eq!(read(&paths(&["x/fomod/ModuleConfig.xml", "x/a.esp"]), &game), Shape::Installer);
        assert_eq!(read(&paths(&["skse64_2_2/skse64_loader.exe"]), &game), Shape::ScriptExtender);
        assert_eq!(read(&[], &game), Shape::Empty);
    }
}
