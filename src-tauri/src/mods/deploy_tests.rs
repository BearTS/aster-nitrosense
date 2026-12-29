use super::*;

struct Scene { root: PathBuf, game: PathBuf }

impl Scene {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("aster-mods-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let scene = Self { game: root.join("game"), root };
        for (path, text) in [("Game.exe", "program"), ("Data/a.txt", "the game's a"), ("Data/b.txt", "the game's b")] { scene.write(path, text); }
        std::fs::create_dir_all(scene.game.join("Mods")).unwrap();
        scene
    }
    fn write(&self, path: &str, text: &str) {
        let path = self.game.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    fn text(&self, path: &str) -> String { std::fs::read_to_string(self.game.join(path)).unwrap() }
    fn staged(&self, key: &str, files: &[(&str, &str)]) -> StagedMod {
        StagedMod { key: key.into(), files: files.iter().map(|(path, text)| {
            let source = self.root.join("staged").join(key).join(path);
            std::fs::create_dir_all(source.parent().unwrap()).unwrap();
            std::fs::write(&source, text).unwrap();
            StagedFile { path: path.into(), sha256: hash(&source).unwrap(), source }
        }).collect() }
    }
    /// Everything in the game's folder, folders included.
    fn all(&self) -> BTreeMap<String, Option<String>> {
        fn walk(folder: &Path, root: &Path, found: &mut BTreeMap<String, Option<String>>) {
            for entry in std::fs::read_dir(folder).unwrap().flatten() {
                let path = entry.path();
                let name = same(path.strip_prefix(root).unwrap());
                if path.is_dir() { found.insert(name, None); walk(&path, root, found); }
                else { found.insert(name, Some(std::fs::read_to_string(&path).unwrap())); }
            }
        }
        let mut found = BTreeMap::new();
        walk(&self.game, &self.game, &mut found);
        found
    }
    fn go(&self, mods: &[StagedMod]) -> (Vec<Conflict>, Vec<PathBuf>) {
        let mut plan = plan(&read(&self.game).unwrap().unwrap_or_default(), mods, &self.game).unwrap();
        let told = (std::mem::take(&mut plan.conflicts), std::mem::take(&mut plan.changed));
        let record = apply(plan, &self.game).unwrap();
        assert_eq!(read(&self.game).unwrap().unwrap_or_default(), record);
        told
    }
}

impl Drop for Scene { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.root); } }

#[test]
fn a_game_is_exactly_as_it_was_once_its_mods_are_out() {
    let scene = Scene::new("undo");
    let before = scene.all();
    let one = scene.staged("one", &[("Data/a.txt", "one's a"), ("Mods/new/deep/c.txt", "one's c")]);
    let two = scene.staged("two", &[("data/A.txt", "two's a"), ("d.txt", "two's d")]);
    scene.go(&[one]);
    assert_eq!((scene.text("Data/a.txt"), scene.text("Mods/new/deep/c.txt")), ("one's a".into(), "one's c".into()));
    let (one, again) = (scene.staged("one", &[("Data/a.txt", "one's a"), ("Mods/new/deep/c.txt", "one's c")]), two);
    let (conflicts, _) = scene.go(&[one, again]);
    assert_eq!(conflicts, [Conflict { path: "data/A.txt".into(), winner: "two".into(), losers: vec!["one".into()] }]);
    assert_eq!(scene.text("Data/a.txt"), "two's a");
    assert!(undo(&scene.game).unwrap().is_empty());
    assert_eq!(scene.all(), before);
}

#[test]
fn turning_mods_off_one_by_one_brings_back_the_loser_then_the_original() {
    let scene = Scene::new("order");
    let before = scene.all();
    let one = || scene.staged("one", &[("Data/a.txt", "one's a")]);
    scene.go(&[one(), scene.staged("two", &[("Data/a.txt", "two's a")])]);
    scene.go(&[one()]);
    assert_eq!(scene.text("Data/a.txt"), "one's a");
    scene.go(&[]);
    assert_eq!(scene.all(), before);
}

#[test]
fn a_change_cut_after_any_step_can_be_undone() {
    for cut in 0..8 {
        let scene = Scene::new(&format!("cut-{cut}"));
        let before = scene.all();
        scene.go(&[scene.staged("old", &[("Data/a.txt", "old a"), ("old.txt", "old")])]);
        let next = [scene.staged("new", &[("Data/a.txt", "new a"), ("Data/b.txt", "new b"), ("x/y.txt", "new y")])];
        let plan = plan(&read(&scene.game).unwrap().unwrap(), &next, &scene.game).unwrap();
        save(&scene.game, &plan.journal).unwrap();
        for one in plan.steps.iter().take(cut) { step(&scene.game, one).unwrap(); }
        // A copy that was still being written.
        scene.write("x/y.txt.aster-part", "hal");
        assert!(undo(&scene.game).unwrap().is_empty(), "cut {cut}");
        assert_eq!(scene.all(), before, "cut {cut}");
    }
}

#[test]
fn a_file_changed_by_someone_else_stays() {
    let scene = Scene::new("changed");
    let one = || scene.staged("one", &[("Data/a.txt", "one's a"), ("settings.ini", "default")]);
    scene.go(&[one()]);
    scene.write("settings.ini", "the player's");
    scene.write("Data/a.txt", "a game update");
    // Another change around it leaves it alone too.
    let (_, changed) = scene.go(&[one(), scene.staged("two", &[("Data/b.txt", "two's b")])]);
    assert_eq!(changed.len(), 2);
    let left = undo(&scene.game).unwrap();
    assert_eq!(left, [PathBuf::from("Data/a.txt"), "settings.ini".into()]);
    assert_eq!((scene.text("settings.ini"), scene.text("Data/a.txt")), ("the player's".into(), "a game update".into()));
    assert_eq!(scene.text("Data/b.txt"), "the game's b");
    assert_eq!(scene.text("aster-mods/originals/Data/a.txt"), "the game's a", "the only copy of the original is kept");
    // Its name is taken: the next original goes beside it.
    scene.go(&[one()]);
    assert_eq!(scene.text("aster-mods/originals/Data/a.txt.1"), "a game update");
}

#[test]
fn a_store_that_put_the_original_back_changes_nothing_for_the_player() {
    let scene = Scene::new("checked");
    let before = scene.all();
    let one = || scene.staged("one", &[("Data/a.txt", "one's a"), ("new.txt", "one's")]);
    scene.go(&[one()]);
    scene.write("Data/a.txt", "the game's a");
    std::fs::remove_file(scene.game.join("new.txt")).unwrap();
    let (_, changed) = scene.go(&[one()]);
    assert!(changed.is_empty());
    assert_eq!((scene.text("Data/a.txt"), scene.text("new.txt")), ("one's a".into(), "one's".into()));
    undo(&scene.game).unwrap();
    assert_eq!(scene.all(), before);
}

#[test]
fn a_damaged_staged_file_leaves_the_game_as_it_was() {
    let scene = Scene::new("damaged");
    let before = scene.all();
    let mut one = scene.staged("one", &[("Data/a.txt", "one's a"), ("Data/b.txt", "one's b")]);
    one.files[1].sha256 = "0".repeat(64);
    let plan = plan(&Record::default(), &[one], &scene.game).unwrap();
    assert!(apply(plan, &scene.game).unwrap_err().is(Code::ModsDeployFailed));
    assert_eq!(scene.all(), before);
}

#[test]
fn a_mod_stays_inside_the_game_and_out_of_asters_own_folder() {
    let scene = Scene::new("outside");
    let source = scene.staged("one", &[("ok.txt", "x")]).files.remove(0).source;
    for path in ["../out.txt", "/abs.txt", "Data/../../out.txt", "aster-mods/aster.json", "Aster-OptiScaler/x.dll", "a:b.txt", "NUL.txt", "a./b.txt"] {
        let one = StagedMod { key: "one".into(), files: vec![StagedFile { path: path.into(), source: source.clone(), sha256: String::new() }] };
        assert!(plan(&Record::default(), &[one], &scene.game).is_err(), "{path}");
    }
}

#[test]
fn a_damaged_record_is_an_error_and_never_an_empty_one() {
    let scene = Scene::new("record");
    scene.go(&[scene.staged("one", &[("a.txt", "x")])]);
    scene.write("aster-mods/aster.json", "{");
    assert!(read(&scene.game).is_err() && undo(&scene.game).is_err());
    let outside = Record { files: vec![PlacedFile { path: "../a".into(), sha256: String::new(), owner: String::new(), original: None }], ..Default::default() };
    scene.write("aster-mods/aster.json", &serde_json::to_string(&outside).unwrap());
    assert!(read(&scene.game).is_err());
    assert_eq!(scene.text("a.txt"), "x");
}
