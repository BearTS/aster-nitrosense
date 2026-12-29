import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { create } from "zustand";
import { isTauri } from "./api";
import { checkEmulatorBios, createEmulatorProfile, discoverEmulators, emulatorPresets, installEmulator, persistEmulatorProfiles, type SavedEmulatorProfile } from "./emulator";
import { t } from "./i18n";
import { useServiceLinks } from "./serviceLinks";
import { keepStoreGames, prepareStoreInstallWith, toast, useStore } from "./store";
import type { Game } from "./types";

/** Stores the player adds by the address of a catalog.json (src-tauri/src/custom_store.rs). */
export type CustomStore = { id: string; name: string; url: string };
type CustomCatalog = CustomStore & {
  fetchedAt: number;
  games: Game[];
  downloadable: string[];
  installed: Record<string, string>;
  error?: string | null;
};

export const useCustomStores = create<{
  stores: CustomStore[];
  catalogs: Record<string, CustomCatalog>;
  /** Stores being read now. */
  loading: string[];
  /** Why a store with nothing saved could not be read. */
  failed: Record<string, string>;
}>(() => ({ stores: [], catalogs: {}, loading: [], failed: {} }));

function setStores(stores: CustomStore[]) {
  const ids = new Set(stores.map((store) => store.id));
  useCustomStores.setState((state) => ({
    stores,
    catalogs: Object.fromEntries(Object.entries(state.catalogs).filter(([id]) => ids.has(id))),
  }));
  useServiceLinks.setState({ customStores: stores.length > 0 });
}

const requests = new Map<string, Promise<void>>();

/** Reads a store's catalog: the saved copy, or a new one with `reload`. Two readers at once share the answer. */
export function loadCustomStore(id: string, reload = false): Promise<void> {
  const current = requests.get(id);
  if (current) return current;
  useCustomStores.setState((state) => ({ loading: [...state.loading, id] }));
  const request = (async () => {
    try {
      const catalog = isTauri ? await invoke<CustomCatalog>("custom_store_catalog", { id, reload }) : sampleCatalog();
      keepStoreGames(catalog.games);
      useStore.setState((state) => ({ storeCopies: { ...state.storeCopies, ...catalog.installed } }));
      useCustomStores.setState((state) => {
        const { [id]: _, ...failed } = state.failed;
        return { catalogs: { ...state.catalogs, [id]: catalog }, failed };
      });
      if (reload) toast(catalog.error ? t(catalog.error) : t("{name}: {n} games", { name: catalog.name, n: catalog.games.length }), catalog.error ? "warn" : "info");
    } catch (error) {
      useCustomStores.setState((state) => ({ failed: { ...state.failed, [id]: String(error) } }));
      if (reload) toast(t(String(error)), "warn");
    } finally {
      requests.delete(id);
      useCustomStores.setState((state) => ({ loading: state.loading.filter((entry) => entry !== id) }));
    }
  })();
  requests.set(id, request);
  return request;
}

export async function addCustomStore(url: string) {
  const known = new Set(useCustomStores.getState().stores.map((store) => store.id));
  const stores = await invoke<CustomStore[]>("custom_store_add", { url });
  setStores(stores);
  const added = stores.find((store) => !known.has(store.id));
  if (added) await loadCustomStore(added.id);
  return added;
}

export async function removeCustomStore(id: string) {
  setStores(await invoke<CustomStore[]>("custom_store_remove", { id }));
}

/** Whether the store offers a file Aster can download for this game. */
export const customStoreHasDownload = (id: string) =>
  Object.values(useCustomStores.getState().catalogs).some((catalog) => catalog.downloadable.includes(id));

const EDEN = "eden";
const plays = (profile: SavedEmulatorProfile, platform: string) =>
  profile.platform === platform || (!profile.platform && platform === "switch" && profile.preset === EDEN);

/** A download needs an emulator with a ROM folder: for the Switch, Aster sets up Eden the first time. */
async function prepareEmulator(game: Game) {
  const platform = game.emulationPlatform ?? "switch";
  const profiles = useStore.getState().settings?.aster?.emulatorProfiles ?? [];
  if (profiles.some((profile) => profile.folder && profile.executable && plays(profile, platform))) return;
  if (platform !== "switch") throw "Set up an emulator and choose its ROM folder first.";
  const existing = profiles.find((profile) => plays(profile, platform));
  const find = async () => (await discoverEmulators()).emulators.find((emulator) => emulator.preset === EDEN)?.executable;
  let executable = existing?.executable || await find();
  if (!executable) {
    await installEmulator(EDEN, true);
    executable = await find();
  }
  if (!executable) throw "Choose emulator executable";
  const folder = existing?.folder || await invoke<string>("custom_store_rom_folder", { platform });
  const base = existing ?? createEmulatorProfile(emulatorPresets.find((preset) => preset.id === EDEN)!);
  const profile: SavedEmulatorProfile = { ...base, executable, folder, discoveredFolder: base.discoveredFolder ?? folder, platform, autoSystemFiles: true };
  await persistEmulatorProfiles((items) => items.some((item) => item.id === profile.id)
    ? items.map((item) => item.id === profile.id ? profile : item) : [...items, profile]);
}

/** Homebrew programs start as they are; anything else needs the files of the player's own console. */
async function tellMissingKeys(format: string) {
  if (format === "nro") return;
  const profile = useStore.getState().settings?.aster?.emulatorProfiles?.find((entry) => plays(entry, "switch"));
  if (!profile?.executable || profile.preset !== EDEN) return;
  const status = await checkEmulatorBios(EDEN, profile.executable, profile.biosFolder, { platform: "switch" });
  if (status.requirements.some((file) => file.need === "required" && !file.found)) {
    toast(t("Eden needs the keys and firmware of your own console to start this game"), "warn");
  }
}

let started = false;
export function startCustomStores() {
  if (started) return;
  started = true;
  prepareStoreInstallWith(prepareEmulator);
  if (!isTauri) {
    setStores([{ id: "sample", name: "Homebrew", url: "https://games.example/catalog.json" }]);
    return;
  }
  void invoke<CustomStore[]>("custom_stores").then(setStores).catch((error) => toast(t(String(error)), "warn"));
  void listen<{ id: string; game: string; format: string }>("custom-store-installed", ({ payload }) => {
    useStore.setState((state) => ({ storeCopies: { ...state.storeCopies, [payload.id]: payload.game } }));
    void tellMissingKeys(payload.format).catch(() => undefined);
  });
}

/** Sample games for the browser preview (npm run dev). */
function sampleCatalog(): CustomCatalog {
  const names = ["Celeste Classic", "Space Cadet Pinball", "Cave Story", "2048", "Doom Shareware", "Open Hexagon", "Tetris Clone", "Wolf4SDL"];
  const games = names.map((name, index): Game => ({
    id: `romstore:sample:${index}`, source: "custom", sourceId: `sample:${index}`, name,
    art: { cover: [], hero: [], logo: [], icon: [] }, playtimeMinutes: 0, favorite: false, hidden: false, installed: false,
    emulationPlatform: "switch", tags: ["store"], genres: ["NRO"], releaseDate: `2026-${String(index + 1).padStart(2, "0")}-01`,
  }));
  return { id: "sample", name: "Homebrew", url: "https://games.example/catalog.json", fetchedAt: Date.now() / 1000, games,
    downloadable: games.slice(1).map((game) => game.id), installed: {} };
}
