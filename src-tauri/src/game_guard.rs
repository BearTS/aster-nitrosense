//! Whether Aster may change a game. Mods, trainers and OptiScaler all ask here, so a game with an anti-cheat is
//! judged the same way everywhere.
use std::{collections::BTreeSet, sync::Mutex, time::Duration};

use tauri::{AppHandle, Manager};

use crate::{model::Game, store::AppState};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Guard {
    Clear,
    AntiCheat,
    /// Its folder could not be read, or Steam did not answer.
    Unknown,
}

impl Guard {
    /// `accepted`: the player read the warning for a game nothing certain is known of.
    pub(crate) fn allows_mods(self, accepted: bool) -> bool {
        match self { Guard::Clear => true, Guard::Unknown => accepted, Guard::AntiCheat => false }
    }

    pub(crate) fn allows_trainer(self) -> bool { self == Guard::Clear }
}

/// `found`: in the game's folder, its programs or its Steam page. `steam`: None when Steam did not answer.
fn judge(at_work: bool, found: bool, readable: bool, steam: Option<bool>) -> Guard {
    if at_work || found || steam == Some(true) { return Guard::AntiCheat; }
    if readable && steam == Some(false) { Guard::Clear } else { Guard::Unknown }
}

/// Reads the game's folder and may ask Steam: never on an async thread. `patience`: how long Steam may take.
pub(crate) fn check(app: &AppHandle, game: &Game, patience: Duration) -> Guard {
    let at_work = seen(app, &game.id);
    let found = at_work || crate::in_game::has_guard(app, game);
    if found { return judge(at_work, found, true, None); }
    let readable = game.install_dir.as_deref().is_some_and(|root| std::fs::read_dir(root).is_ok());
    judge(false, false, readable, crate::in_game::asked_of_steam(app, game, patience))
}

/// Games an anti-cheat was seen at work in, for good: nothing in their folder says it. With whether it may be written.
static SEEN: Mutex<Option<(BTreeSet<String>, bool)>> = Mutex::new(None);

fn list<T>(app: &AppHandle, act: impl FnOnce(&mut BTreeSet<String>) -> T) -> T {
    let path = app.state::<AppState>().dir().join("anti-cheat-seen.json");
    let mut held = SEEN.lock().unwrap_or_else(|error| error.into_inner());
    let (known, safe) = held.get_or_insert_with(|| {
        let (mut known, safe): (BTreeSet<String>, bool) = crate::store::read_json(&path, Duration::from_millis(500));
        // Earlier versions kept these in OptiScaler's own list.
        known.extend(crate::optiscaler::watched_before(app));
        (known, safe)
    });
    let before = known.len();
    let answer = act(known);
    if known.len() != before && *safe { crate::store::write_json(&path, known); }
    answer
}

pub(crate) fn seen(app: &AppHandle, id: &str) -> bool { list(app, |known| known.contains(id)) }

pub(crate) fn all_seen(app: &AppHandle) -> BTreeSet<String> { list(app, |known| known.clone()) }

/// An anti-cheat was seen at work in the running game.
pub(crate) fn seen_at_work(app: &AppHandle, id: &str) {
    if list(app, |known| known.insert(id.to_owned())) { crate::optiscaler::changed(app); }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_anti_cheat_wins_over_every_other_answer() {
        assert_eq!(judge(true, false, true, Some(false)), Guard::AntiCheat);
        assert_eq!(judge(false, true, true, Some(false)), Guard::AntiCheat);
        assert_eq!(judge(false, false, false, Some(true)), Guard::AntiCheat);
    }

    #[test]
    fn only_a_read_folder_and_an_answer_make_a_game_clear() {
        assert_eq!(judge(false, false, true, Some(false)), Guard::Clear);
        assert_eq!(judge(false, false, false, Some(false)), Guard::Unknown);
        assert_eq!(judge(false, false, true, None), Guard::Unknown);
    }

    #[test]
    fn what_each_answer_allows() {
        assert!(Guard::Clear.allows_mods(false) && Guard::Clear.allows_trainer());
        assert!(!Guard::Unknown.allows_mods(false) && Guard::Unknown.allows_mods(true) && !Guard::Unknown.allows_trainer());
        assert!(!Guard::AntiCheat.allows_mods(true) && !Guard::AntiCheat.allows_trainer());
    }
}
