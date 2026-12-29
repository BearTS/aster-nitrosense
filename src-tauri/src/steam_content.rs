//! What Steam installed for a game: its build, branch and depots, read from the game's appmanifest.
//! Read-only.
//!
//! Part of Aster, GPL-3.0-or-later.
use serde::Serialize;
use tauri::State;

use crate::store::AppState;

const NOT_FOUND: &str = "Game not found — refresh the library";
const UNREADABLE: &str = "Steam's record of this game couldn't be read";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SteamContent {
    pub build_id: Option<String>,
    /// None on the default branch.
    pub branch: Option<String>,
    pub depots: Vec<Depot>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Depot {
    pub id: u32,
    /// A string because its 64 bits don't fit a JavaScript number.
    pub manifest: String,
    pub size_bytes: u64,
    pub dlc_app_id: Option<u32>,
}

#[tauri::command(async)]
pub fn steam_content(state: State<'_, AppState>, id: String) -> Result<SteamContent, String> {
    let game = crate::find_game(&state, &id).filter(|game| game.installed && game.source == "steam").ok_or(NOT_FOUND)?;
    let appid = game.source_id.parse::<u32>().map_err(|_| NOT_FOUND)?;
    let path = crate::library::steam::manifest_path(appid).ok_or(UNREADABLE)?;
    let text = std::fs::read_to_string(path).map_err(|_| UNREADABLE)?;
    Ok(from_manifest(&text).ok_or(UNREADABLE)?)
}

/// None when Steam is still writing the file, or it is damaged.
fn from_manifest(text: &str) -> Option<SteamContent> {
    let document = crate::vdf::parse_whole(text)?;
    let state = document.get("AppState")?;
    let depots = state.get("InstalledDepots").map(crate::vdf::Vdf::entries).unwrap_or_default().iter()
        .filter_map(|(id, depot)| Some(Depot {
            id: id.parse().ok()?,
            manifest: depot.str("manifest")?.to_string(),
            size_bytes: depot.str("size").and_then(|size| size.parse().ok()).unwrap_or_default(),
            dlc_app_id: depot.str("dlcappid").and_then(|id| id.parse().ok()).filter(|id| *id > 0),
        }))
        .collect();
    Some(SteamContent {
        build_id: state.str("buildid").filter(|id| !matches!(*id, "" | "0")).map(String::from),
        branch: state.get("UserConfig").and_then(|config| config.str("betakey"))
            .filter(|branch| !branch.is_empty() && !branch.eq_ignore_ascii_case("public")).map(String::from),
        depots,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_build_branch_and_depots() {
        let content = from_manifest(r#""AppState"
        {
            "appid" "100"
            "buildid" "19"
            "InstalledDepots"
            {
                "101" { "manifest" "7617088375292372759" "size" "5000000000" }
                "102" { "manifest" "2" "size" "20" "dlcappid" "200" }
                "103" { "size" "30" }
            }
            "UserConfig" { "BetaKey" "experimental" }
        }"#).unwrap();
        assert_eq!(content.build_id.as_deref(), Some("19"));
        assert_eq!(content.branch.as_deref(), Some("experimental"));
        let depots: Vec<_> = content.depots.iter().map(|d| (d.id, d.manifest.as_str(), d.size_bytes, d.dlc_app_id)).collect();
        assert_eq!(depots, [(101, "7617088375292372759", 5_000_000_000, None), (102, "2", 20, Some(200))]);
    }

    #[test]
    fn the_default_branch_and_missing_fields_are_empty() {
        for config in [r#""UserConfig" { "BetaKey" "" }"#, r#""UserConfig" { "BetaKey" "public" }"#, ""] {
            let content = from_manifest(&format!(r#""AppState" {{ "appid" "100" "buildid" "0" {config} }}"#)).unwrap();
            assert!(content.build_id.is_none() && content.branch.is_none() && content.depots.is_empty(), "{config}");
        }
    }

    #[test]
    fn a_cut_manifest_is_an_error() {
        for text in ["", r#""AppState" { "buildid" "19""#, r#""Other" { }"#] {
            assert!(from_manifest(text).is_none(), "{text:?}");
        }
    }
}
