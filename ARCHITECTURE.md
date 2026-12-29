# Aster extensions: architecture

Design for five independently shippable features on top of `nitrosense-custom-stores` (studied at `66e646a`):

1. a shared download engine
2. an extract and install pipeline
3. a catalog of freely distributable PC games
4. mods and trainers
5. a phone companion

Status: proposal, nothing here is implemented. File and line references were read from the branch at that commit.
Items marked **[verify]** were not confirmed and need checking before code is written against them.

## 1. Scope

### In scope

| # | Feature | Result for the player |
| --- | --- | --- |
| F1 | Transfers | Segmented HTTP downloads with pause, resume, queue and checksums |
| F2 | Unpack and install | zip / 7z / rar extraction, executable detection, managed install folder, clean uninstall |
| F3 | Open catalog | Browse and install open-source, freeware and publisher-distributed PC games |
| F4 | Mods and trainers | Nexus Mods on game pages, reversible installs, "Launch with trainer" for offline games |
| F5 | Phone companion | Paired phone sees the library, starts installs, follows progress |

### Out of scope

The original brief also asked for the items below. They are left out because their purpose is to obtain or run games
without a licence. No interface in this document is meant as a socket for them.

| Left out | Reason |
| --- | --- |
| LuaTools: Lua configs, depot keys, manifests, "fixes" | Unlocks Steam depots the account does not own |
| Online-Fix, SteamFix, FreeTP, Goldberg, overlay injection | Replaces the licence and ownership checks of cracked copies |
| Ascendara-format indexes, or any index of repacked commercial games | Index of unlicensed copies |
| Resolvers for GoFile, PixelDrain, BuzzHeavier, MegaDB; ad-blocked window for the rest | In this design they would only feed those indexes, and they bypass the hosts' own pages |

What covers the legitimate part of those needs:

- **Steam depots and DLC.** Aster already installs, verifies, moves and updates owned Steam games through Aurelia
  (`aurelia_library.rs`, `steam_install.rs`) and lists DLC with ownership (`steam_dlc.rs`). Section 8 adds a small
  read-only panel for installed games.
- **User-added sources.** `custom_store.rs` already accepts a `catalog.json` for homebrew and only takes direct links.
  It keeps working unchanged.

Ascendara was not cloned or read for this document. Its CC BY-NC licence is incompatible with Aster's
GPL-3.0-or-later, and an implementation designed without reading the source has no derivation question to answer.

## 2. What the codebase already gives us

| Need | Existing code | Use |
| --- | --- | --- |
| Progress events | `install::publish` (`install.rs:793`), event `install-progress`, `ProgressEvent` | Reuse. Every new install reports here, so Activities, toasts and Details work unchanged |
| Install dispatch | `install_game` (`lib.rs:1053`), `cancel_install` (`lib.rs:1235`) | Add one id-prefix branch each, as `romstore:` does |
| Paused after a restart | `installs` (`lib.rs:1265`) merges `store_game_operations::interrupted` | Merge ours the same way |
| Resumable HTTP | `custom_store::fetch`: `If-Range`, strong ETag, HTML refusal, free-space check | Generalise into F1 |
| Parallel chunk downloads | `gog_download.rs`, `epic_download.rs`, `amazon_download.rs` | Pattern only. They fetch store chunks, not one file |
| Archives | `bios_folder::{unpack_zip, unpack_7z, unpack_with_windows}`, `texture_rar.rs`, bundled `7z.exe` | Wrap behind one function |
| Executable detection | `folder_import::scan` returns `Candidate { path, name, recommended, group }` | Reuse |
| Local games | `CustomGame` (`store.rs:200`), `library::custom_game` | Installed catalog games become these |
| Reversible changes in a game folder | `optiscaler.rs`: record written before the first file, hashes, `before_launch`, `after_session`, `leave` | Pattern for mods |
| Anti-cheat detection | `in_game::has_guard`, `in_game::asked_of_steam` | Gate for mods and trainers |
| Secrets | `store::secret` (DPAPI on Windows) | Nexus key, companion tokens |
| Embedded site panel | `artwork_account.rs`: child webview with `on_navigation` allowlist | Pattern for the Nexus page |
| Firewall rules | `spotify_network.rs` (`INetFwPolicy2`) | Pattern for F5 |
| QR codes | `qrcode-generator` in `package.json` | Pairing |

### Conventions to follow

- One flat `.rs` file per concern in `src-tauri/src/`, or a folder with `mod.rs` when it needs several.
  Declare it in `lib.rs`, list commands in `generate_handler!` (from `lib.rs:4082`), start background work in `.setup`.
- Commands return `Result<T, String>` with a message the UI passes to `t()`. Failures the UI branches on use a code
  from `failure.rs`.
- Blocking disk work goes through `tauri::async_runtime::spawn_blocking`.
- Structs sent to the UI use `#[serde(rename_all = "camelCase")]`.
- Files are written with `store::write_whole`. An unreadable file is an error and is never replaced by an empty one.
- Frontend: a feature has one state module in `src/` (zustand, `invoke`, `listen`, browser sample data when
  `!isTauri`), a view in `src/views/`, parts in `src/components/`. `customStores.ts` is the model.
- Browsable lists use `<Browse modes={…}>`. Settings rows and dialogs use `PanelList`.
- Every screen works with a controller alone. Every string goes through `t()` with it, fr, de, es and ru entries in
  `src/locales/`; `translations.test.mjs` checks them.
- Aster ships for Windows. Non-Windows code only has to compile (`#[cfg(not(windows))]` stubs).

### New patterns this design introduces

1. An HTTP server reachable from the LAN (F5). Existing listeners bind to loopback only.
2. A second Vite entry point, for the phone page.
3. A shared transfer queue. Today each store owns its own.

## 3. Module map

```
src-tauri/src/
  transfers/            F1
    mod.rs              queue, public API, commands
    plan.rs             segment planning (pure)
    worker.rs           one segment: request, retry, write at offset
    journal.rs          resume file
  unpack.rs             F2  archive -> staging folder
  managed_games.rs      F2  install folder, record, uninstall
  open_catalog.rs       F3  catalog, search, install job
  game_guard.rs         F4  "may Aster touch this game?"
  mods/                 F4
    mod.rs              commands and lifecycle hooks
    nexus.rs            API client
    nexus_page.rs       embedded page, catches nxm links
    games.rs            Aster game -> Nexus game
    deploy.rs           reversible file changes
  trainers.rs           F4
  companion/            F5
    mod.rs              lifecycle, settings, commands
    server.rs           router and middleware
    pairing.rs          codes, devices, tokens
    feed.rs             progress -> WebSocket
  steam_content.rs      Section 8, read-only

src/
  transfers.ts  openCatalog.ts  mods.ts  trainers.ts  companion.ts
  views/OpenCatalog.tsx
  components/
    CatalogInstallDialog.tsx  ProgramPicker.tsx
    ModsPanel.tsx  ModRow.tsx  ModFilePicker.tsx  NexusAccount.tsx
    TrainerPanel.tsx
    CompanionSettings.tsx  CompanionPairing.tsx
    SteamContentPanel.tsx
  locales/  transfers.ts  open-catalog.ts  mods.ts  companion.ts
  companion/            phone page (own entry, no Tauri imports)
    index.html  main.tsx  App.tsx  client.ts  companion.css
```

Dependency direction, with no cycles:

```
open_catalog ──> managed_games ──> unpack
     │                               ▲
     └────────> transfers <── mods ──┘
                                │
                 trainers ──> game_guard
companion ──> library, open_catalog, install (through public functions only)
```

## 4. F1: transfers

### Behaviour

- One job is one file with one or more mirrors that all serve the same bytes.
- Default ceiling 16 connections, setting range 1 to 32. The real number is
  `min(ceiling, host_limit, size / 8 MiB)`, at least 1. A small file uses one connection.
- 429 or 503 halves the host's limit for the rest of the session and honours `Retry-After`.
- Three jobs run at once. The rest wait in order and report `pending` with a queue position.
- Pause keeps the partial file and the journal. Cancel removes both.
- https only, with the same private-network exception as `custom_store::allowed`. Redirects are checked per hop.
- An HTML answer is refused (`WEB_PAGE`), as today.

### Starting a file

1. `GET` with `Range: bytes=0-0` and `Accept-Encoding: identity`. HEAD is unreliable on many CDNs.
2. A 206 with a total size and a strong validator (strong ETag or Last-Modified) allows segments and resume.
   Anything else falls back to one connection without resume.
3. Check free space for the full size plus 256 MiB.
4. Set the file length, split into segments, write each at its offset (`FileExt::seek_write` on Windows).
5. Every segment sends `If-Range`. A 200 instead of 206 means the file changed: stop all segments and restart once.
6. When a segment ends early, split the largest remaining one so the last connection is not the bottleneck.
7. Flush, sync, verify size and SHA-256, then rename `.part` to the final name.

The journal is saved at most once a second, after the data it describes has been flushed. A crash can lose a second of
work but never claims bytes that are not on disk.

### Types

```rust
// transfers/mod.rs
pub(crate) struct Request {
    pub id: String,              // Aster id shown in Activities, e.g. "opencat:<item>"
    pub sources: Vec<Url>,       // mirrors, best first
    pub folder: PathBuf,         // staging folder, on the target drive
    pub sha256: Option<String>,
    pub size: Option<u64>,
    pub headers: HeaderMap,      // sent to the first host only, dropped on a cross-host redirect
}

pub(crate) struct Finished { pub path: PathBuf, pub name: String, pub bytes: u64 }

pub(crate) enum Outcome { Done(Finished), Paused, Cancelled }

/// Resolves when the job ends. Progress is reported through `progress`.
pub(crate) async fn run(app: &AppHandle, request: Request, progress: impl Fn(Tick) + Send + Sync)
    -> Result<Outcome, Failure>;

pub(crate) struct Tick { pub state: State, pub done: u64, pub total: u64, pub queue_position: usize }

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum State { Pending, Downloading, Verifying, Paused }

// transfers/plan.rs
pub(super) struct Segment { pub start: u64, pub end: u64, pub written: u64 }
pub(super) fn split(size: u64, connections: usize) -> Vec<Segment>;
pub(super) fn steal(segments: &mut Vec<Segment>) -> Option<usize>;

// transfers/journal.rs
#[derive(Serialize, Deserialize)]
pub(super) struct Journal {
    pub version: u8,
    pub url: String,
    pub validator: String,
    pub size: u64,
    pub segments: Vec<Segment>,
}
```

New codes in `failure.rs`: `transfer.network`, `transfer.no_space`, `transfer.web_page`, `transfer.changed`,
`transfer.checksum`, `transfer.write_failed`.

### Commands

```rust
#[tauri::command(async)]
pub fn transfer_pause(app: AppHandle, id: String) -> Result<(), String>;
#[tauri::command(async)]
pub fn transfer_resume(app: AppHandle, id: String) -> Result<(), String>;
#[tauri::command(async)]
pub fn transfer_reorder(app: AppHandle, id: String, before: Option<String>) -> Result<(), String>;
#[tauri::command(async)]
pub fn transfer_settings(app: AppHandle, settings: Option<TransferSettings>) -> Result<TransferSettings, String>;

pub struct TransferSettings { pub connections: u8, pub parallel: u8, pub limit_bytes_per_second: Option<u64> }
```

Starting and cancelling stay `install_game` and `cancel_install`, so the store keeps one path for all installs.

### Frontend

`InstallProgress.state` already has `pending`, `downloading`, `installing` and `paused`. `transfers.ts` only adds
`pauseTransfer`, `resumeTransfer` and `moveTransfer`. Activities gets Pause/Resume on rows whose id belongs to F3 or F4.

### Later

Move `custom_store::fetch` onto `transfers::run` in its own change, once F1 has shipped. Its tests define the behaviour
to keep.

## 5. F2: unpack and managed games

### unpack.rs

```rust
pub(crate) enum Kind { Zip, SevenZ, Rar }

/// By the first bytes, never by the name.
pub(crate) fn kind(path: &Path) -> io::Result<Option<Kind>>;

pub(crate) struct Limits { pub bytes: u64, pub entries: usize }

/// `output` must not exist yet: a failed run can then be removed whole.
pub(crate) fn unpack(archive: &Path, output: &Path, limits: Limits, stop: &AtomicBool,
    progress: &dyn Fn(u64, u64)) -> Result<(), Failure>;
```

- zip and 7z go through the `bios_folder` helpers, extended with cancellation and progress.
- rar goes through `texture_rar`, which already handles RAR5 names and the 7-Zip fallback. Move the shared part of
  `texture_rar.rs` here and leave a thin caller in `emulation_textures.rs`.
- Refuse absolute paths, `..`, links, reserved device names and alternate data streams. `texture_rar::inside` has the
  rules; use it for all three formats.
- Password-protected archives fail with a clear message. Aster does not store or guess passwords.

### managed_games.rs

Games live in `<game folder>\open\<item id>`, beside the store installs Aster manages. A record in Aster's data folder
and a marker in the game folder must both match before anything is deleted.

```rust
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Managed {
    pub item: String,          // catalog item id
    pub game: String,          // "custom:<id>"
    pub folder: PathBuf,
    pub program: PathBuf,      // relative to `folder`
    pub version: String,
    pub marker: String,        // random, also in `<folder>\.aster-managed`
    pub installed_at: i64,
}

pub(crate) fn finish(app: &AppHandle, item: &Item, staging: &Path) -> Result<Placed, Failure>;
pub(crate) enum Placed { Ready(String), ChooseProgram(Vec<Candidate>) }

pub(crate) fn record_of(state: &AppState, game_id: &str) -> Option<Managed>;
pub(crate) fn uninstall(app: &AppHandle, game_id: &str) -> Result<(), String>;
```

Choosing the program, in order: the catalog's `program` field, the single `recommended` candidate of
`folder_import::scan`, then the player's choice in `ProgramPicker.tsx`.

Hooks into existing code:

- `library::custom_game` sets `managed_install` when `record_of` finds a record. Details already shows Uninstall for it.
- `uninstall_game` calls `managed_games::uninstall` before the store branches.
- Update: unpack beside the old folder, move the paths listed in `keep` (saves, settings), swap the folders, delete the
  old one last.

### Installers

Some free games ship as a setup program. "Silent" does not mean "without asking":

- The catalog entry must say `"kind": "installer"` and give a SHA-256 and the expected Authenticode publisher.
- Aster checks both, shows the publisher, and starts it after confirmation. Windows shows its own UAC prompt.
- Silent switches (`/S`, `/VERYSILENT`) are used only when the entry lists them.
- Never run it through Aster's elevated task (`setup_pad.rs`).
- Such a game is not `Managed`: its own uninstaller removes it.

## 6. F3: open catalog

### Source

One curated index, kept in a public repository and changed by pull request. A game qualifies when its licence allows
redistribution, or its publisher offers the download itself for free. CI checks each entry: schema, https, live link,
size, checksum, and that the download host belongs to the project or publisher (`origin`).

The app accepts only an index signed with the project's key. The public key is compiled in. This makes the review
meaningful: a changed file on the host cannot add games. The Tauri updater already uses minisign, so the same tooling
signs the index.

Player-added sources stay where they are, in `custom_store.rs`, with its existing platform list.

```json
{
  "version": 1,
  "builtAt": "2026-12-29",
  "items": [{
    "id": "supertux",
    "title": "SuperTux",
    "summary": "Side-scrolling platform game",
    "licence": "GPL-3.0-or-later",
    "homepage": "https://www.supertux.org/",
    "origin": "github.com/SuperTux",
    "genres": ["Platformer"],
    "cover": "https://…",
    "steamAppId": null,
    "release": {
      "version": "…", "date": "…", "kind": "archive",
      "size": 0, "sha256": "…",
      "links": ["https://github.com/SuperTux/…"],
      "program": "bin/supertux2.exe",
      "keep": []
    }
  }]
}
```

### Rust

```rust
pub(crate) const ID_PREFIX: &str = "opencat:";

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Item {
    pub id: String, pub title: String, pub summary: String,
    pub licence: String, pub homepage: String, pub origin: String,
    pub genres: Vec<String>, pub cover: Option<String>, pub steam_app_id: Option<u32>,
    pub release: Release,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Release {
    pub version: String, pub date: String, pub kind: Kind,
    pub size: u64, pub sha256: String, pub links: Vec<String>,
    #[serde(default)] pub program: Option<String>,
    #[serde(default)] pub keep: Vec<String>,
    #[serde(default)] pub installer: Option<Installer>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Kind { Archive, Installer }

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Installer { pub publisher: String, #[serde(default)] pub silent: Vec<String> }

#[tauri::command]
pub async fn open_catalog(app: AppHandle, reload: bool) -> Result<CatalogAnswer, String>;
#[tauri::command(async)]
pub fn open_catalog_item(app: AppHandle, id: String) -> Result<Item, String>;
#[tauri::command(async)]
pub fn open_catalog_choose_program(app: AppHandle, id: String, program: String) -> Result<String, String>;

pub(crate) fn start(app: &AppHandle, id: &str, location: Option<PathBuf>) -> Result<(), String>;
pub(crate) fn cancel(app: &AppHandle, id: &str);
```

`CatalogAnswer` has the shape of `custom_store::StoreCatalog` (`games`, `installed`, `fetchedAt`, `error`) plus
`updates: Vec<String>`. Cache for 12 hours with the ETag and keep the saved copy when offline, as custom stores do.

### Install flow

```
install_game("opencat:x")
  -> open_catalog::start -> transfers::run -> unpack::unpack -> managed_games::finish
       pending              downloading        installing        done
                                                            └─> open-catalog-choose-program
```

### Frontend

- `views/OpenCatalog.tsx`: `<Browse>` with Recently added, Installed, one mode per genre, and All games.
- Tab id `opencatalog`, optional. Touch points: `BuiltinTab` (`types.ts:276`), tab list (`aster.ts`), `RetainedTab`
  and the search condition (`App.tsx:1616`, `App.tsx:1642`).
- `store.ts` tests `romstore:` in several places through `isCustomStoreItem`. Add `isOpenCatalogItem` and one shared
  `isDownloadItem`, then use the shared one where the rule is "not a library game yet".
- Details shows licence, publisher and homepage for these games.

## 7. F4: mods and trainers

### The gate

```rust
// game_guard.rs
pub(crate) enum Guard { Clear, AntiCheat, Unknown }
pub(crate) fn check(app: &AppHandle, game: &Game, patience: Duration) -> Guard;
```

It combines `in_game::has_guard`, `in_game::asked_of_steam` and OptiScaler's "seen at work" list; move that list here so
all features share it.

| | Clear | Unknown | AntiCheat |
| --- | --- | --- | --- |
| Browse mods | yes | yes | yes |
| Install mods | yes | after a warning | no |
| Trainer | yes | no | no |

### Nexus client

Read from Nexus Mods' own client (`node-nexus-api`, `src/Nexus.ts` and `parameters.ts`):

- Base `https://api.nexusmods.com/v1`, GraphQL at `https://api.nexusmods.com/v2/graphql`.
- Headers `APIKEY`, `Application-Name`, `Application-Version`.
- Remaining quota in `x-rl-hourly-remaining` and `x-rl-daily-remaining`.
- `/games/{gameId}/mods/trending`, `/latest_added`, `/latest_updated`, `/mods/{modId}`, `/mods/{modId}/files`.
- `/games/{gameId}/mods/{modId}/files/{fileId}/download_link`. Without Premium it needs `key` and `expires` from an
  nxm link, which only the website creates.

From the acceptable use policy: a public app must be registered with Nexus Mods, may not use personal keys, may not
scrape, and may not store keys on its own server. **Registering Aster is a prerequisite for release, so ask first.**

Consequences:

- Sign-in uses the SSO websocket (`wss://sso.nexusmods.com`) with the slug Nexus assigns. The key is stored through
  `store::secret` and never sent to the UI or the phone.
- Premium: Aster downloads directly.
- Free: `nexus_page.rs` opens the file's page in an embedded panel. The player presses the site's own download button;
  `on_navigation` catches the `nxm://` address, checks game, mod and file, and hands over `key` and `expires`.
  The page is shown as it is, adverts included.
- Do not register `nxm://` in Windows by default: it would take the links away from Vortex or Mod Organizer.
- **[verify]** full-text search. The v1 client has no search call. Check the GraphQL schema; until then offer trending,
  latest and updated, plus "Search on Nexus".

### Matching a game to Nexus

Nexus uses its own game domains, not Steam ids. `games.rs` resolves in this order:

1. The player's saved choice.
2. A bundled `steam app id -> domain` table for common games.
3. An exact match of the normalised title (`game_titles.rs`) against the cached list of Nexus games. **[verify]** the
   endpoint for that list.

A near match is offered as a question, never applied. No match means no Mods button.

### Deploying files

Follow `optiscaler.rs`. Each mod unpacks to `<data>\mods\<game>\<mod>-<file>\` and is then deployed.

```rust
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InstalledMod {
    pub key: String,             // "nexus:<domain>:<mod>:<file>" or "local:<hash>"
    pub name: String,
    pub version: Option<String>,
    pub enabled: bool,
    pub order: u32,              // later wins
    pub target: PathBuf,         // relative to the game folder
    pub installed_at: i64,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Record { pub version: u8, pub files: Vec<PlacedFile> }

#[derive(Serialize, Deserialize)]
pub(super) struct PlacedFile {
    pub path: PathBuf,           // relative to the game folder
    pub sha256: String,          // what Aster wrote
    pub owner: String,           // InstalledMod::key
    pub original: Option<PathBuf>, // backup of the game's own file
}

/// Pure: what must change to get from `record` to the enabled mods. Conflicts are listed, not hidden.
pub(super) fn plan(record: &Record, mods: &[StagedMod], game: &Path) -> io::Result<Plan>;
pub(super) fn apply(plan: Plan, game: &Path) -> Result<Record, Failure>;
```

Rules:

- The record is written before the first file changes, so an interrupted change can be undone.
- An original file is backed up once, before it is first replaced.
- On removal, a file whose hash no longer matches was changed by something else. Leave it and say so.
- Copy by default. Hard links are an optimisation for later: a game that writes to one would damage the staged copy.
- Nothing changes while the game runs, moves or updates (`library::moving::is_moving`, `install::updating`).

Lifecycle hooks, next to the OptiScaler calls:

| Moment | Existing place | Mods do |
| --- | --- | --- |
| Before launch | `launcher.rs:887` | Finish or undo an interrupted change |
| Before uninstall | `lib.rs:1289` | `mods::leave` restores the originals |
| Before a move, update or file check | store operations | Take mods out, put them back afterwards |
| Aster is removed | `lib.rs:363` | `mods::leave_all` |

**First version:** archives that map onto the game folder, with a detected root (`Data`, `Mods`, `BepInEx`, `~mods`) the
player confirms. FOMOD installers, Bethesda load orders and script extenders are not handled; the panel says so and
links to the mod page.

### Commands

```rust
#[tauri::command] pub async fn mods_available(app: AppHandle, id: String) -> Result<Option<ModSource>, String>;
#[tauri::command] pub async fn mods_browse(app: AppHandle, id: String, list: ModList, page: u32) -> Result<ModPage, String>;
#[tauri::command] pub async fn mod_files(app: AppHandle, id: String, mod_id: u64) -> Result<Vec<ModFile>, String>;
#[tauri::command] pub async fn mod_install(app: AppHandle, id: String, mod_id: u64, file_id: u64) -> Result<ModInstall, String>;
#[tauri::command] pub async fn mod_install_local(app: AppHandle, id: String, path: String) -> Result<ModInstall, String>;
#[tauri::command(async)] pub fn mods_installed(app: AppHandle, id: String) -> Result<Vec<InstalledMod>, String>;
#[tauri::command] pub async fn mods_apply(app: AppHandle, id: String, changes: Vec<ModChange>) -> Result<Vec<InstalledMod>, String>;
#[tauri::command] pub async fn nexus_sign_in(app: AppHandle) -> Result<NexusUser, String>;
#[tauri::command(async)] pub fn nexus_sign_out(app: AppHandle) -> Result<(), String>;

pub enum ModList { Trending, Latest, Updated }
pub enum ModInstall { Started, OpenPage { url: String }, ChooseTarget { roots: Vec<String> } }
pub enum ModChange { Enable { key: String }, Disable { key: String }, Remove { key: String }, Order { keys: Vec<String> } }
```

### In the game page

`Details.tsx` builds an `actions` array and already has the right pattern in DLC: `useGameDlcs(game)` decides whether the
button exists, `pickingDlc` opens the dialog (`Details.tsx:519`, `:682`, `:1172`).

- `useGameMods(game)` returns the source and installed mods. It is asked after the page has settled and cached for a day.
- The action `{ id: "mods", label: t("Mods"), … }` goes after DLC. It appears when the source has mods or some are
  installed, and is absent otherwise.
- `ModsPanel.tsx` is a `PanelList` with Installed, Trending, Latest and Updated.
- Include the new dialog in the two conditions that already list `pickingDlc` (`:741`, `:742`), or the theme music and
  controller focus will misbehave.

### Trainers

FLiNG publishes no API, and trainers are unsigned programs that antivirus tools often flag. So there is no scraping, no
automatic download and no bundled list.

- "Find a trainer" opens the official site in the player's own browser.
- The player picks the downloaded file. Aster stores its path and SHA-256 and suggests a match when the file name
  contains the game's title.
- "Launch with trainer" is a per-game switch, off by default, shown only when a trainer is set and the guard is `Clear`.
- Aster starts it once the game's process is seen (where `game-started` is emitted, `launcher.rs:3125`), as a normal
  user process. If it asks for elevation, Windows prompts. It never goes through Aster's elevated task.
- A changed hash turns the switch off until the player confirms the new file.
- Aster never adds antivirus exclusions.

```rust
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Trainer { pub path: PathBuf, pub sha256: String, pub game_version: Option<String>, pub enabled: bool }

#[tauri::command(async)] pub fn trainer_status(app: AppHandle, id: String) -> Result<TrainerStatus, String>;
#[tauri::command(async)] pub fn trainer_set(app: AppHandle, id: String, path: Option<String>) -> Result<TrainerStatus, String>;
#[tauri::command(async)] pub fn trainer_enable(app: AppHandle, id: String, on: bool) -> Result<TrainerStatus, String>;
```

## 8. Steam content panel (small, optional)

Read-only information about an **installed Steam game**, from files Steam already wrote:

```rust
#[tauri::command(async)]
pub fn steam_content(state: State<'_, AppState>, id: String) -> Result<SteamContent, String>;

pub struct SteamContent { pub build_id: Option<String>, pub branch: Option<String>, pub depots: Vec<Depot> }
pub struct Depot { pub id: u32, pub manifest: String, pub size_bytes: u64, pub dlc_app_id: Option<u32> }
```

- Source: `appmanifest_<appid>.acf` through `library::steam::manifest_path` and `vdf.rs`.
- `SteamContentPanel.tsx` opens from Game options and links to the existing Verify files and DLC actions.
- It has no input for manifests, keys or Lua files, and it does not appear on store pages of games that are not
  installed. `Steam.tsx` does not change.

## 9. F5: phone companion

### Shape

```
phone ──http/ws──> axum on <LAN address>:47820
                     ├─ /            static page (embedded in the binary)
                     ├─ /api/…       JSON, token required
                     └─ /api/feed    WebSocket, token required
                          ▲
        install::publish ─┴─ tokio broadcast channel
```

It runs inside Aster's process on the Tauri async runtime. Off by default. The page is served by the same server, so
there is no CORS to open.

### Security

The server can start installs on the PC, so treat the LAN as hostile:

| Risk | Measure |
| --- | --- |
| Anyone on the Wi-Fi | Pairing required. Nothing but the page and `/api/pair` answers without a token |
| Guessing the code | The QR carries a 128-bit secret, valid 2 minutes, single use. Typing uses a 6-digit code: 5 tries, then a new one |
| Stolen `user.json` | Only the SHA-256 of each 256-bit device token is stored |
| DNS rebinding, other websites | `Host` must be the bound address. State-changing calls and the WebSocket also check `Origin` |
| Exposure to the internet | Bind to the chosen private address, never `0.0.0.0`. Refuse non-private peers |
| Public networks | Stops when Windows marks the network Public |
| Token in logs or links | The pairing secret is in the URL fragment, which browsers do not send. Tokens go in a header, never a query |
| Large or repeated requests | 64 KiB body limit, per-device rate limit |

The connection is plain HTTP: a self-signed certificate would teach people to click through warnings. Someone who can
read traffic on the Wi-Fi could therefore take a token. The settings page says this, and the permission list below keeps
the damage small. For encryption, recommend a VPN such as Tailscale and allow binding to its address.

A phone can never: launch programs, uninstall, change settings, choose paths, add sources, see account data, install
mods or enable trainers.

### API

| Method | Path | Answer |
| --- | --- | --- |
| POST | `/api/pair` | `{ secret or code, name }` → `{ token, device }` |
| GET | `/api/library?query=&page=` | `PhoneGame[]` |
| GET | `/api/catalog?query=&genre=&page=` | `PhoneGame[]` from F3; empty when F3 is not built in |
| GET | `/api/games/{id}` | `PhoneGame` with description |
| GET | `/api/art/{id}` | Cover thumbnail through `art_thumbs`, by game id only |
| GET | `/api/installs` | Current `ProgressEvent[]` |
| POST | `/api/installs` | `{ id }`: default folder and language |
| POST | `/api/installs/{id}/pause`, `/resume`, `/cancel` | 204 |
| GET | `/api/feed` | WebSocket |

`PhoneGame` is a separate struct. Do not serialise `Game`: it has local paths and the launch command.

```rust
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PhoneGame {
    pub id: String, pub name: String, pub source: String,
    pub installed: bool, pub can_install: bool,
    pub size_bytes: Option<u64>, pub playtime_minutes: u64,
}
```

Browsers cannot set headers on a WebSocket, so the first message carries the token and the server closes the socket
after 3 seconds without it.

```ts
type FromPhone = { type: "hello"; token: string };
type ToPhone =
  | { type: "snapshot"; installs: PhoneInstall[] }
  | { type: "progress"; install: PhoneInstall }   // at most 4 per second for each install
  | { type: "library" }                            // changed, read it again
  | { type: "bye"; reason: "revoked" | "stopping" };
```

### Rust

```rust
pub(crate) struct Companion { running: Mutex<Option<Running>>, feed: broadcast::Sender<Feed> }

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Device { pub id: String, pub name: String, pub token_sha256: String, pub paired_at: i64, pub seen_at: i64 }

#[tauri::command] pub async fn companion_status(app: AppHandle) -> Result<CompanionStatus, String>;
#[tauri::command] pub async fn companion_enable(app: AppHandle, on: bool, address: Option<String>) -> Result<CompanionStatus, String>;
#[tauri::command(async)] pub fn companion_pair(app: AppHandle) -> Result<PairingOffer, String>;
#[tauri::command(async)] pub fn companion_revoke(app: AppHandle, device: String) -> Result<CompanionStatus, String>;
```

- `install_game` holds its dispatch in the command body. Move that body to
  `pub(crate) fn begin_install(app, id, chosen, options)` and let both the command and the server call it. Every ownership
  check then applies to the phone too.
- `publish_progress` gets one extra line that sends the event to the feed. A broadcast channel drops old messages for a
  slow phone, which then asks for a new snapshot.
- The firewall rule covers this program, this port, private profile, local subnet. Creating it needs elevation, so ask
  when the player enables the feature. Remove it when they turn it off.

### Phone page

A second Vite input, `src/companion/index.html`, built to `dist-companion/` and embedded with `include_dir`. React and
zustand only; it may import types but nothing that touches `@tauri-apps/*`. Three screens: Library, Catalog, Downloads.
Strict CSP (`default-src 'self'`).

Settings: a "Phone companion" row under System opens `CompanionSettings.tsx` with the switch, network address, QR code
and paired devices.

## 10. TypeScript types

```ts
export interface OpenCatalogItem {
  id: string; title: string; summary: string;
  licence: string; homepage: string; origin: string;
  genres: string[]; cover?: string | null; steamAppId?: number | null;
  release: { version: string; date: string; kind: "archive" | "installer"; size: number };
}

export interface ModSource { provider: "nexus"; domain: string; url: string; blocked: "antiCheat" | null; warn: boolean }
export interface ModSummary { id: number; name: string; summary: string; author: string; version?: string; picture?: string; url: string }
export interface ModPage { mods: ModSummary[]; more: boolean }
export interface ModFile { id: number; name: string; version?: string; sizeBytes: number; main: boolean }
export interface InstalledMod {
  key: string; name: string; version?: string | null;
  enabled: boolean; order: number; target: string; installedAt: number;
}

export interface TrainerStatus {
  allowed: boolean; reason?: "antiCheat" | "unknown";
  trainer?: { path: string; enabled: boolean; changed: boolean } | null;
}

export interface CompanionStatus {
  on: boolean; url?: string; addresses: string[];
  devices: { id: string; name: string; pairedAt: number; seenAt: number }[];
  problem?: "publicNetwork" | "firewall" | "portInUse";
}
```

## 11. Dependencies

| Crate | For | Note |
| --- | --- | --- |
| `axum` 0.8, features `http1`, `json`, `tokio`, `ws` | F5 | 0.8.9 is already in `Cargo.lock`. `ws` is new |
| `include_dir` | F5 | Embeds the phone page |
| `subtle` | F5 | Constant-time token compare. Already in the lock |
| `minisign-verify` 0.3 | F3 | Checks the index. 0.3.0 is already in the lock, through the updater |
| `tokio-tungstenite` | Nexus SSO | Already a Windows dependency |

Nothing else is needed: `reqwest`, `tokio`, `sha2`, `zip`, `sevenz-rust2` and `getrandom` are present.
No RAR crate, because `texture_rar.rs` and the bundled 7-Zip cover it. No new npm packages. Add new licences to
`CREDITS.md` and the bundle resources.

## 12. Branches and order

The brief suggested an `ascendara` and a `luatools` branch. Use one branch per feature instead, as the fork already does
with `custom-stores`, `how-long-to-beat` and `opensense-widget`. There is no `luatools` branch.

| Order | Branch | From | Contains |
| --- | --- | --- | --- |
| 1 | `transfers` | `nitrosense-custom-stores` | F1, F2, failure codes |
| 2 | `open-catalog` | `transfers` | F3 |
| 3 | `phone-companion` | `nitrosense-custom-stores` | F5, `begin_install` refactor |
| 4 | `mods` | `transfers` | Guard, Nexus, deploy |
| 5 | `trainers` | `mods` | Trainers |
| any | `steam-content` | `nitrosense-custom-stores` | Section 8 |

- F5 does not depend on F1: it works with today's store installs. Merge it before or after the others.
- Ask Nexus Mods for registration at the start. It is the only step with an outside wait.
- `lib.rs`, `store.ts`, `App.tsx` and `Details.tsx` will conflict between branches and with upstream. Keep edits there to
  single lines that call into the new modules.
- `begin_install` and the shared guard are useful to upstream on their own. Offer them as separate pull requests.

## 13. Tests

| Part | Rust tests | By hand on Windows |
| --- | --- | --- |
| Transfers | `plan` as pure functions. Loopback server that drops lines, ignores `Range`, changes its ETag, answers 429, sends HTML | Pull the cable, sleep, kill Aster, full disk |
| Unpack | Crafted archives: `..`, absolute, device names, links, bomb, truncated | RAR5 with names in another script |
| Managed games | Uninstall refuses without a matching marker; update keeps `keep` | Game on another drive |
| Catalog | Bad signature, unknown version, duplicate ids | Offline start |
| Deploy | Plan and undo restore every byte; crash after each step; file changed by someone else | Steam file check with mods in place |
| Trainers | Refused for `Unknown` and `AntiCheat`; changed hash turns it off | UAC declined |
| Companion | Every route without token, with a revoked token, wrong `Host`, wrong `Origin`; expired and reused pairing codes; `PhoneGame` has no path | iOS Safari, Android Chrome, Public network |

Frontend: `*.test.mjs` beside the module, sample data for `npm run dev`, controller-only pass in both themes.
Before each pull request: `npm run build` and `cargo test --manifest-path src-tauri/Cargo.toml`.

## 14. Open questions

1. Who maintains the catalog repository and holds its signing key?
2. Will Nexus Mods register this fork, or should the request come from upstream Aster?
3. Does the Nexus GraphQL API offer mod search and a game list to registered apps?
4. Should mods come out automatically before a Steam update, or should Aster ask each time?
