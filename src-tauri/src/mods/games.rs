//! Which game of Nexus Mods a game of the library is. Nexus has names of its own for them («domains»).
use std::{path::PathBuf, sync::Mutex, time::Duration};

use serde::{Deserialize, Serialize};

use crate::art_match::{detail_score, score, search_title};

/// The list Nexus Mods publishes for its own mod manager.
const LIST: &str = "https://data.nexusmods.com/file/nexus-data/games.json";
const LIST_LIMIT: usize = 32 * 1024 * 1024;
const STALE: i64 = 7 * 24 * 3600;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct NexusGame {
    pub name: String,
    #[serde(alias = "domain_name")]
    pub domain: String,
    #[serde(default)]
    pub mods: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct Candidate { pub domain: String, pub name: String }

#[derive(Debug, PartialEq)]
pub(super) enum Match {
    Found(NexusGame),
    /// Alike and not the same: the player is asked, and nothing is assumed.
    Ask(Vec<Candidate>),
    Nothing,
}

/// Steam's number of common games, checked against both lists on 29 Dec 2026. Most are here because their titles differ.
const STEAM: [(u32, &str); 50] = [
    (20920, "witcher2"), (22320, "morrowind"), (22330, "oblivion"), (22370, "fallout3"), (22380, "newvegas"), (72850, "skyrim"),
    (105600, "terraria"), (261550, "mountandblade2bannerlord"), (264710, "subnautica"), (268500, "xcom2"), (271590, "gta5"),
    (275850, "nomanssky"), (281990, "stellaris"), (292030, "witcher3"), (294100, "rimworld"), (367520, "hollowknight"),
    (374320, "darksouls3"), (377160, "fallout4"), (413150, "stardewvalley"), (435150, "divinityoriginalsin2definitiveedition"),
    (489830, "skyrimspecialedition"), (524220, "nierautomata"), (570940, "darksoulsremastered"), (582010, "monsterhunterworld"),
    (620980, "beatsaber"), (814380, "sekiro"), (883710, "residentevil22019"), (892970, "valheim"), (990080, "hogwartslegacy"),
    (1086940, "baldursgate3"), (1091500, "cyberpunk2077"), (1142710, "totalwarwarhammer3"), (1145360, "hades"),
    (1151640, "horizonzerodawn"), (1158310, "crusaderkings3"), (1174180, "reddeadredemption2"), (1245620, "eldenring"),
    (1328670, "masseffectlegendaryedition"), (1446780, "monsterhunterrise"), (1593500, "godofwar"), (1716740, "starfield"),
    (1817070, "marvelsspidermanremastered"), (1888930, "thelastofuspart1"), (1903340, "clairobscurexpedition33"),
    (1966720, "lethalcompany"), (2050650, "residentevil42023"), (2246340, "monsterhunterwilds"), (2358720, "blackmythwukong"),
    (2379780, "balatro"), (2623190, "oblivionremastered"),
];

/// A name Nexus could have given a game: it goes in an address.
pub(super) fn valid(domain: &str) -> bool {
    !domain.is_empty() && domain.len() <= 80 && domain.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

/// `saved`: what the player answered, empty for «none of these». `steam`: only for a game that is Steam's own.
pub(super) fn resolve(saved: Option<&str>, steam: Option<u32>, title: &str, list: &[NexusGame]) -> Match {
    let by_domain = |domain: &str| list.iter().find(|game| game.domain == domain).cloned();
    match saved {
        Some("") => return Match::Nothing,
        Some(domain) => if let Some(game) = by_domain(domain) { return Match::Found(game); },
        None => {}
    }
    let known = steam.and_then(|appid| STEAM.iter().find(|(id, _)| *id == appid)).and_then(|(_, domain)| by_domain(domain));
    if let Some(game) = known { return Match::Found(game); }
    let wanted = search_title(title);
    if wanted.is_empty() { return Match::Nothing; }
    let mut exact = list.iter().filter(|game| search_title(&game.name) == wanted);
    if let (Some(game), None) = (exact.next(), exact.next()) { return Match::Found(game.clone()); }
    let mut near: Vec<(u8, &NexusGame)> = list.iter().filter(|game| game.mods > 0).filter_map(|game| {
        let name = search_title(&game.name);
        // Of two games with the same name, or an edition, a subtitle or a typo away.
        let close = if name == wanted { 9 } else {
            detail_score(title, None, &game.name, None).max(score(title, &game.name)).max(u8::from(begins(&name, &wanted) || begins(&wanted, &name)))
        };
        (close > 0).then_some((close, game))
    }).collect();
    near.sort_by_key(|(close, game)| std::cmp::Reverse((*close, game.mods)));
    if near.is_empty() { return Match::Nothing; }
    Match::Ask(near.into_iter().take(4).map(|(_, game)| Candidate { domain: game.domain.clone(), name: game.name.clone() }).collect())
}

/// Two words or more, or «Portal» would ask about every game that starts so.
fn begins(long: &str, short: &str) -> bool {
    short.contains(' ') && long.strip_prefix(short).is_some_and(|rest| rest.starts_with(' '))
}

#[derive(Default, Serialize, Deserialize)]
struct Kept { at: i64, games: Vec<NexusGame> }

static LISTED: Mutex<Option<Kept>> = Mutex::new(None);

fn file() -> PathBuf { crate::paths::get().cache().join("nexus-games.json") }

/// Every game of Nexus Mods, asked for once a week. An old list is better than none.
pub(super) async fn list() -> Option<Vec<NexusGame>> {
    static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = ONE.lock().await;
    let old = {
        let mut held = LISTED.lock().unwrap_or_else(|error| error.into_inner());
        let kept = held.get_or_insert_with(|| crate::store::read_json(&file(), Duration::ZERO).0);
        if !kept.games.is_empty() && (crate::model::now() - kept.at).abs() < STALE { return Some(kept.games.clone()); }
        kept.games.clone()
    };
    match download().await.filter(|games| !games.is_empty()) {
        Some(games) => {
            let kept = Kept { at: crate::model::now(), games };
            crate::store::write_json(&file(), &kept);
            let games = kept.games.clone();
            *LISTED.lock().unwrap_or_else(|error| error.into_inner()) = Some(kept);
            Some(games)
        }
        None => (!old.is_empty()).then_some(old),
    }
}

async fn download() -> Option<Vec<NexusGame>> {
    let bytes = super::nexus::read(super::nexus::client().ok()?.get(LIST), LIST_LIMIT).await?;
    let mut games: Vec<NexusGame> = serde_json::from_slice(&bytes).ok()?;
    games.retain(|game| valid(&game.domain));
    Some(games)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list() -> Vec<NexusGame> {
        [("Skyrim", "skyrim"), ("Skyrim Special Edition", "skyrimspecialedition"), ("Elden Ring", "eldenring"), ("Hades", "hades"),
            ("Portal", "portal"), ("Portal 2", "portal2"), ("Dark Souls Remastered", "darksoulsremastered"), ("Prey", "prey2006"), ("Prey", "prey2017"),
            ("Elden Ring Nightreign", "eldenringnightreign")]
            .map(|(name, domain)| NexusGame { name: name.into(), domain: domain.into(), mods: 5 }).to_vec()
    }
    fn found(saved: Option<&str>, steam: Option<u32>, title: &str) -> Option<String> {
        match resolve(saved, steam, title, &list()) { Match::Found(game) => Some(game.domain), _ => None }
    }

    #[test]
    fn the_players_choice_comes_first_then_steams_number_then_the_title() {
        assert_eq!(found(Some("skyrim"), Some(489830), "Elden Ring").as_deref(), Some("skyrim"));
        assert_eq!(found(None, Some(489830), "The Elder Scrolls V: Skyrim Special Edition").as_deref(), Some("skyrimspecialedition"));
        assert_eq!(found(None, None, "ELDEN RING™").as_deref(), Some("eldenring"));
        assert_eq!(resolve(Some(""), Some(1145360), "Hades", &list()), Match::Nothing);
    }

    #[test]
    fn a_near_title_is_asked_about_and_never_taken() {
        let Match::Ask(near) = resolve(None, None, "Dark Souls", &list()) else { panic!("not asked") };
        assert_eq!(near[0].domain, "darksoulsremastered");
        let Match::Ask(both) = resolve(None, None, "Prey", &list()) else { panic!("two games of one name") };
        assert_eq!(both.len(), 2);
    }

    #[test]
    fn a_game_nexus_does_not_have_matches_nothing() {
        assert_eq!(resolve(None, None, "Portal Stories Mel", &list()), Match::Nothing);
        assert_eq!(resolve(None, None, "Some Other Game", &list()), Match::Nothing);
        assert_eq!(resolve(None, None, "™", &list()), Match::Nothing);
    }

    #[test]
    fn the_bundled_table_is_sorted_unique_and_well_formed() {
        assert!(STEAM.windows(2).all(|pair| pair[0].0 < pair[1].0));
        assert!(STEAM.iter().all(|(_, domain)| valid(domain)));
        assert!(!valid("../users") && !valid("") && !valid("Sky rim"));
    }
}
