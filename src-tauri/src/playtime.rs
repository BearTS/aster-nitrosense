//! HowLongToBeat community estimates. Look up titles locally, including offline.
use serde::Serialize;
use std::{
    collections::HashMap,
    path::Path,
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, OnceCell};

const DATA: &str = "https://raw.githubusercontent.com/johagan94/hltb-dataset-plugin/main/dataset/hltb_dataset_filtered.csv";
const LIMIT: usize = 24 * 1024 * 1024;
const WEEK: Duration = Duration::from_secs(7 * 86400);

#[derive(Clone, Copy, Serialize)]
pub(crate) struct Estimate {
    hours: f32,
    reports: u32,
}

#[derive(Clone, Copy, Serialize)]
pub(crate) struct Playtime {
    year: Option<u16>,
    estimates: [Option<Estimate>; 6],
}

/// The rows of the data, and where each way of writing a title leads.
#[derive(Default)]
struct Catalog {
    rows: Vec<Playtime>,
    /// Which rows are games of their own, and not expansions or mods.
    games: Vec<bool>,
    exact: HashMap<String, Vec<u32>>,
    loose: HashMap<String, Vec<u32>>,
    /// Titles by what comes before their subtitle: «Crash Bandicoot 4» for «Crash Bandicoot 4: It's About Time».
    heads: HashMap<String, Vec<u32>>,
}

/// Names of owners some shops write before a title and others leave out.
const OWNERS: [&str; 12] = ["disney's ", "disney ", "sid meier's ", "tom clancy's ", "vin diesel's ", "tim burton's ",
    "american mcgee's ", "clive barker's ", "marvel's ", "john woo presents ", "james bond ", "marvel "];
/// What a shop adds after the title of the same game.
const EDITIONS: [&str; 41] = ["goty edition", "game of the year edition", "the definitive edition", "definitive edition",
    "complete edition", "legacy edition", "windows edition", "special edition", "anniversary edition", "gold edition",
    "deluxe edition", "ultimate edition", "ultimate evil edition", "director's cut", "uncaged edition",
    "championship edition", "enhanced", "legacy", "remastered", "demo", "free to play", "the videogame",
    "the video game", "version", "digital standard edition", "standard edition", "standard", "premium edition",
    "maximum edition", "enhanced edition", "extended edition", "remastered edition", "40th anniversary edition",
    "ea play edition", "year 1 edition", "year 2 edition", "starter pack", "planetary pack", "the final cut", "final cut",
    "standalone"];
/// Where a shop says the game runs, or that it is not finished: the game is the same.
const PLATFORMS: [&str; 7] = ["for windows + launcher", "for windows 10", "for windows 11", "for windows", "for pc", "windows", "pc"];
const BRACKETS: [&str; 10] = ["pc", "windows", "windows 10", "windows 11", "windows 10/11", "game preview", "early access",
    "add-on", "xbox one", "xbox series x|s"];

/// Accents, «&», articles, apostrophes and Roman numerals do not tell two titles apart.
fn loose(name: &str) -> String {
    let mut plain = String::with_capacity(name.len());
    for ch in name.chars().flat_map(char::to_lowercase) {
        match ch {
            '&' => plain.push_str(" and "),
            '\'' | '’' | '™' | '®' | '©' => {}
            'à'..='å' | 'ā' => plain.push('a'),
            'ç' => plain.push('c'),
            'è'..='ë' | 'ē' => plain.push('e'),
            'ì'..='ï' | 'ī' => plain.push('i'),
            'ñ' => plain.push('n'),
            'ò'..='ö' | 'ō' => plain.push('o'),
            'ù'..='ü' | 'ū' => plain.push('u'),
            ch if ch.is_alphanumeric() => plain.push(ch),
            _ => plain.push(' '),
        }
    }
    plain.split_whitespace().filter(|word| !matches!(*word, "the" | "a" | "an" | "and")).map(|word| match word {
        "ii" => "2", "iii" => "3", "iv" => "4", "v" => "5", "vi" => "6", "vii" => "7", "viii" => "8", "ix" => "9",
        "xi" => "11", "xii" => "12", "xiii" => "13", "xiv" => "14", "xv" => "15", "xvi" => "16", "3rd" => "third",
        word => word,
    }).collect()
}

fn without_owner(name: &str) -> Option<&str> {
    OWNERS.iter().find_map(|owner| name.get(..owner.len()).filter(|start| start.eq_ignore_ascii_case(owner))
        .map(|_| &name[owner.len()..]))
}

/// A title with one thing less of what a shop adds after it.
struct Shorter { title: String, year: Option<u16>, edition: bool }

fn year_of(text: &str) -> Option<u16> {
    (text.len() == 4 && text.bytes().all(|b| b.is_ascii_digit())).then(|| text.parse().ok()).flatten()
        .filter(|year| (1950..2100).contains(year))
}

/// «Forza Horizon 5 Standard Edition», «Dishonored (PC)», «Dead Space - 2008»: takes the last addition away.
fn shorter(title: &str) -> Option<Shorter> {
    let less = |start: &str, year, edition| {
        let start = start.trim_end_matches([' ', ':', '-', '–', '—', '(']);
        (!start.is_empty()).then(|| Shorter { title: start.to_owned(), year, edition })
    };
    if let Some((start, inside)) = title.strip_suffix(')').and_then(|rest| rest.rsplit_once('(')) {
        let inside = inside.trim().to_lowercase();
        let year = year_of(inside.strip_suffix(" edition").unwrap_or(&inside));
        if year.is_some() || BRACKETS.contains(&inside.as_str()) { return less(start, year, false); }
    }
    for mark in [" - ", " – ", " — "] {
        if let Some((start, year)) = title.rsplit_once(mark).and_then(|(start, end)| Some((start, year_of(end)?))) {
            return less(start, Some(year), false);
        }
    }
    let ending = |list: &[&str]| list.iter().find_map(|last| {
        let end = title.len().checked_sub(last.len())?;
        let start = title.get(..end).filter(|_| title.get(end..).is_some_and(|text| text.eq_ignore_ascii_case(last)))?;
        start.ends_with([' ', ':', '-', '–', '—', '(']).then_some(start)
    });
    if let Some(start) = ending(&PLATFORMS) { return less(start, None, false); }
    if let Some(start) = ending(&EDITIONS) { return less(start, None, true); }
    // Any other edition with its own name, when the title says where it begins: «Hollow Knight: Voidheart Edition».
    let (at, last) = [": ", " - ", " – ", " — "].iter().filter_map(|mark| title.rfind(mark).map(|at| (at, &title[at + mark.len()..]))).max_by_key(|(at, _)| *at)?;
    let last = last.to_lowercase();
    // «ARK: Ultimate Survivor Edition»: a name as short as «ARK» is also how other games are written.
    if loose(&title[..at]).len() < 4 { return None; }
    if last.ends_with(" edition") || last.ends_with(" bundle") { less(&title[..at], None, true) } else { None }
}

/// Where the subtitles of a title begin.
fn cuts(name: &str) -> Vec<(&str, &str)> {
    let mut cuts = Vec::new();
    for mark in [": ", " - ", " – ", " — ", " / ", " ("] {
        cuts.extend(name.match_indices(mark).map(|(at, _)| (&name[..at], &name[at + mark.len()..])));
    }
    if let Some(at) = name.to_ascii_lowercase().find(" starring ") { cuts.push((&name[..at], &name[at + 10..])); }
    cuts
}

impl Catalog {
    fn len(&self) -> usize { self.exact.len() }

    fn insert(&mut self, name: &str, game: bool, times: Playtime) {
        let row = self.rows.len() as u32;
        self.rows.push(times);
        self.games.push(game);
        self.exact.entry(key(name)).or_default().push(row);
        // Mods and expansions are found only by their own name.
        if !game { return; }
        fn put(map: &mut HashMap<String, Vec<u32>>, name: &str, row: u32) {
            let id = loose(name);
            if id.is_empty() { return; }
            let list = map.entry(id).or_default();
            if list.last() != Some(&row) { list.push(row); }
        }
        put(&mut self.loose, name, row);
        if let Some(rest) = without_owner(name) { put(&mut self.loose, rest, row); }
        for part in name.split(" / ").filter(|part| part.len() < name.len()) { put(&mut self.loose, part, row); }
        // «Pokémon Ruby and Sapphire» is what shops sell as two games.
        if let Some((first, second)) = name.strip_prefix("Pokémon ").and_then(|rest| rest.split_once(" and ")) {
            put(&mut self.loose, &format!("Pokémon {first}"), row);
            put(&mut self.loose, &format!("Pokémon {second}"), row);
        }
        for (head, _) in cuts(name) { put(&mut self.heads, head, row); }
    }

    /// The one row of this list, or the one of the game's year. A port can come out the year after.
    fn one(&self, list: Option<&Vec<u32>>, year: Option<u16>) -> Option<Playtime> {
        let rows: Vec<Playtime> = list?.iter().filter_map(|&row| self.rows.get(row as usize).copied()).collect();
        if let [only] = rows.as_slice() { return Some(*only); }
        let year = year?;
        for distance in [0, 1] {
            let mut near = rows.iter().filter(|item| item.year.is_some_and(|other| other.abs_diff(year) == distance));
            if let Some(found) = near.next() { return near.next().is_none().then_some(*found); }
        }
        None
    }
}

fn key(name: &str) -> String {
    name.chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn parse(text: &str) -> Option<Catalog> {
    let mut rows = text.trim_start_matches('\u{feff}').lines();
    let header = rows.next()?;
    if !header.starts_with("\"id\",\"name\",") || !header.ends_with("\"main_story_polled\",\"main_story\",\"main_plus_sides_polled\",\"main_plus_sides\",\"completionist_polled\",\"completionist\",\"all_styles_polled\",\"all_styles\",\"single_player_polled\",\"single_player\",\"co_op_polled\",\"co_op\",\"versus_polled\",\"versus\"") {
        return None;
    }
    let mut catalog = Catalog::default();
    for row in rows {
        let Some(row) = row.strip_prefix('"').and_then(|r| r.strip_suffix('"')) else {
            continue;
        };
        let fields: Vec<_> = row.split("\",\"").collect();
        if fields.len() != 26 {
            continue;
        }
        if key(fields[1]).is_empty() {
            continue;
        }
        let estimates = [12, 14, 16, 18, 22, 24].map(|i: usize| {
            let reports: u32 = fields[i].parse().ok()?;
            let hours: f32 = fields[i + 1].parse().ok()?;
            (reports > 0 && hours > 0. && hours < 100_000.).then_some(Estimate { hours, reports })
        });
        if estimates.iter().all(Option::is_none) {
            continue;
        }
        let game = matches!(fields[2], "game" | "compil" | "multi" | "sports" | "endless");
        catalog.insert(fields[1], game, Playtime {
            year: fields[9].parse().ok(),
            estimates,
        });
    }
    Some(catalog)
}

/// Andrea, 22 Dec: «Crash Bandicoot 4» of Battle.net had no times, because the data has its full title. The
/// title as written comes first; then the same title written another way; then with or without its subtitle,
/// only when no other game could be meant.
fn lookup(catalog: &Catalog, title: &str, year: Option<u16>) -> Option<Playtime> {
    if let Some(same) = catalog.exact.get(&key(title)) { return catalog.one(Some(same), year); }
    // What the shop adds goes one piece at a time: an edition with times of its own is found before the plain game.
    let mut base = title.replace(['™', '®', '©'], "").replace('’', "'").trim().to_owned();
    let (mut year, mut edition) = (year, false);
    loop {
        if let Some(same) = catalog.exact.get(&key(&base)) {
            // An edition holds the whole game: the times of an expansion with its name are not its own.
            let rows: Vec<u32> = same.iter().copied().filter(|&row| !edition || catalog.games[row as usize]).collect();
            if !rows.is_empty() { return catalog.one(Some(&rows), year); }
        }
        if let Some(list) = catalog.loose.get(&loose(&base)) { return catalog.one(Some(list), year); }
        let Some(next) = shorter(&base) else { break };
        // A year in the title is the game's own; the shop's can be the one of a later sale.
        year = next.year.or(year);
        edition |= next.edition;
        base = next.title;
    }
    let near = |found: Playtime| year.zip(found.year).is_some_and(|(a, b)| a.abs_diff(b) <= 1);
    let mut names = vec![title, base.as_str()];
    names.extend(title.split(" / ").next().filter(|first| first.len() < title.len()));
    names.extend(without_owner(&base));
    for (at, name) in names.iter().enumerate() {
        let Some(list) = catalog.loose.get(&loose(name)) else { continue };
        let found = catalog.one(Some(list), year);
        // Half a title or one without its publisher can be another game: its year must not disagree.
        if at < 2 || found.is_none_or(|found| year.zip(found.year).is_none_or(|(a, b)| a.abs_diff(b) <= 1)) { return found; }
    }
    for name in &names {
        let id = loose(name);
        // Without a number the name can be the first of a series: then its year must agree.
        let found = catalog.one(catalog.heads.get(&id), year);
        if let Some(found) = found.filter(|found| near(*found) || id.chars().any(|ch| ch.is_ascii_digit())) { return Some(found); }
    }
    for (head, tail) in cuts(&base) {
        // «JSRF: Jet Set Radio Future»: initials, then the title.
        // «Hellblade II: Senua's Saga» and «Senua's Saga: Hellblade II».
        if let Some(found) = catalog.one(catalog.loose.get(&loose(&format!("{tail} {head}"))), year) { return Some(found); }
        let initials = head.len() <= 5 && head.chars().all(|ch| ch.is_ascii_uppercase());
        for (name, sure) in [(head, false), (tail, initials)] {
            let found = catalog.one(catalog.loose.get(&loose(name)), year);
            if let Some(found) = found.filter(|found| sure || near(*found)) { return Some(found); }
        }
    }
    None
}

async fn download() -> Option<String> {
    let mut response = crate::art::client()
        .get(DATA)
        .timeout(Duration::from_secs(25))
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?;
    if response
        .content_length()
        .is_some_and(|len| len > LIMIT as u64)
    {
        return None;
    }
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if data.len() + chunk.len() > LIMIT {
            return None;
        }
        data.extend_from_slice(&chunk);
    }
    String::from_utf8(data).ok()
}

async fn index(text: String, save: Option<&Path>) -> Option<Catalog> {
    let (catalog, text) = tokio::task::spawn_blocking(move || (parse(&text), text))
        .await
        .ok()?;
    // A truncated response must not replace a usable offline catalog.
    let catalog = catalog.filter(|c| c.len() > 30_000)?;
    if let Some(path) = save {
        let temp = path.with_extension("part");
        if let Some(dir) = path.parent() {
            let _ = tokio::fs::create_dir_all(dir).await;
        }
        if tokio::fs::write(&temp, text).await.is_ok() {
            let _ = tokio::fs::rename(&temp, path).await;
        }
        let _ = tokio::fs::remove_file(temp).await;
    }
    Some(catalog)
}

async fn load() -> Result<Catalog, ()> {
    static RETRY: Mutex<Option<Instant>> = Mutex::const_new(None);
    let mut retry = RETRY.lock().await;
    if retry.is_some_and(|time| Instant::now() < time) {
        return Err(());
    }
    let path = crate::paths::get().cache().join("hltb-v1.csv");
    let file = tokio::fs::metadata(&path)
        .await
        .ok()
        .filter(|m| m.len() <= LIMIT as u64);
    let fresh = file
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < WEEK);
    for local in [fresh, !fresh] {
        let result = if local {
            if file.is_none() {
                continue;
            }
            let Ok(text) = tokio::fs::read_to_string(&path).await else {
                continue;
            };
            index(text, None).await
        } else {
            let Some(text) = download().await else {
                continue;
            };
            index(text, Some(&path)).await
        };
        if let Some(data) = result {
            return Ok(data);
        }
    }
    *retry = Some(Instant::now() + Duration::from_secs(300));
    Err(())
}

#[tauri::command]
pub(crate) async fn game_playtime(title: String, year: Option<u16>) -> Result<Option<Playtime>, ()> {
    static CATALOG: OnceCell<Catalog> = OnceCell::const_new();
    if title.trim().is_empty() || title.len() > 512 {
        return Ok(None);
    }
    // Without the data nothing is known: that is not the same as a game without times.
    Ok(lookup(CATALOG.get_or_try_init(load).await?, &title, year))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ambiguous_remakes_require_a_unique_year() {
        let row = |year| Playtime {
            year: Some(year),
            estimates: [None; 6],
        };
        let mut catalog = Catalog::default();
        catalog.insert("Example: A", true, row(1998));
        catalog.insert("Example: A", true, row(2020));
        assert!(lookup(&catalog, "Example A", None).is_none());
        assert!(lookup(&catalog, "Example A", Some(2001)).is_none());
        assert_eq!(
            lookup(&catalog, "Example A™", Some(2020)).unwrap().year,
            Some(2020)
        );
        assert!(lookup(&catalog, "Example A II", Some(2020)).is_none());
    }

    #[test]
    fn a_shop_can_write_the_title_its_own_way() {
        let mut catalog = Catalog::default();
        for (name, game, year) in [
            ("Crash Bandicoot 4: It's About Time", true, 2020), ("Crash Bandicoot 4: N. Hanced", false, 2024),
            ("Gears of War", true, 2006), ("Mega Man 2", true, 1988), ("BioShock", true, 2007),
            ("Pokémon Ruby and Sapphire", true, 2002), ("Sid Meier's Civilization II", true, 1996),
            ("Jet Set Radio Future", true, 2002), ("Brave: The Video Game", true, 2012),
            ("The Witcher 3: Wild Hunt", true, 2015), ("Alpha Protocol", true, 2010),
        ] { catalog.insert(name, game, Playtime { year: Some(year), estimates: [None; 6] }); }
        let year = |title: &str, year: Option<u16>| lookup(&catalog, title, year).and_then(|found| found.year);
        assert_eq!(year("Crash Bandicoot 4", None), Some(2020));
        assert_eq!(year("Crash Bandicoot 4", Some(2021)), Some(2020));
        assert_eq!(year("Mega Man II", None), Some(1988));
        assert_eq!(year("BioShock (2007)", None), Some(2007));
        assert_eq!(year("BioShock™ Remastered", Some(2016)), Some(2007));
        assert_eq!(year("Pokémon Sapphire Version", None), Some(2002));
        assert_eq!(year("Civilization II", None), Some(1996));
        assert_eq!(year("JSRF: Jet Set Radio Future", None), Some(2002));
        assert_eq!(year("The Witcher 3: Wild Hunt — Remastered", None), Some(2015));
        assert_eq!(year("Alpha Protocol: The Espionage RPG", Some(2010)), Some(2010));
        // Another game of the series must never lend its times.
        assert_eq!(year("Gears of War: E-Day", Some(2026)), None);
        assert_eq!(year("Brave", None), None);
        assert_eq!(year("Brave", Some(2012)), Some(2012));
    }

    #[test]
    fn what_a_shop_adds_to_a_title_does_not_hide_its_times() {
        let mut catalog = Catalog::default();
        for (name, game, year) in [
            ("Dishonored", true, 2012), ("Forza Horizon 5", true, 2021), ("Dead Space", true, 2008), ("Dead Space", true, 2023),
            ("Call of Duty: Modern Warfare 2", true, 2009), ("Call of Duty: Modern Warfare II", true, 2022),
            ("Shadowrun: Hong Kong", true, 2015), ("Shadowrun: Hong Kong - Extended Edition", true, 2016),
            ("Hollow Knight", true, 2017), ("Schedule I", true, 2025), ("Senua's Saga: Hellblade II", true, 2024),
            ("Prey: Mooncrash", false, 2018), ("Diablo III: Reaper of Souls", false, 2014), ("Cooking Simulator", true, 2019),
            ("Microsoft Flight Simulator", true, 2020), ("Overcooked", true, 2016),
            ("AR-K", true, 2014), ("Star Wars: Battlefront", true, 2004), ("Star Wars: Battlefront", true, 2015),
        ] { catalog.insert(name, game, Playtime { year: Some(year), estimates: [None; 6] }); }
        let year = |title: &str, year: Option<u16>| lookup(&catalog, title, year).and_then(|found| found.year);
        assert_eq!(year("Dishonored® Definitive Edition (PC)", Some(2015)), Some(2012));
        assert_eq!(year("Forza Horizon 5 Standard Edition", None), Some(2021));
        assert_eq!(year("Dead Space - 2008", Some(2021)), Some(2008));
        assert_eq!(year("Dead Space", None), None);
        assert_eq!(year("Call of Duty®: Modern Warfare® II - Standard Edition (Windows)", None), Some(2022));
        assert_eq!(year("Shadowrun: Hong Kong - Extended Edition PC", None), Some(2016));
        assert_eq!(year("Hollow Knight: Voidheart Edition", Some(2018)), Some(2017));
        assert_eq!(year("Schedule I (Game Preview)", None), Some(2025));
        assert_eq!(year("Hellblade II: Senua's Saga", None), Some(2024));
        assert_eq!(year("Prey®: Mooncrash (Add-On)", None), Some(2018));
        assert_eq!(year("Diablo® III: Reaper of Souls™ – Ultimate Evil Edition PC", None), None);
        assert_eq!(year("Cooking Simulator Windows", None), Some(2019));
        assert_eq!(year("Microsoft Flight Simulator (2020) Standard 40th Anniversary Edition", Some(2021)), Some(2020));
        assert_eq!(year("ARK: Ultimate Survivor Edition", None), None);
        assert_eq!(year("STAR WARS™ Battlefront™ Ultimate Edition", Some(2016)), Some(2015));
        assert_eq!(year("STAR WARS™ Battlefront™ Ultimate Edition", None), None);
        // The end of a word is not an addition, and a title is never emptied.
        assert_eq!(year("OvercookedPC", None), None);
        assert_eq!(year("Standard Edition (PC)", None), None);
    }
}
