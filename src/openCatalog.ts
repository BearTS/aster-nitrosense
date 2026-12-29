import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useEffect } from "react";
import { create } from "zustand";
import { isTauri } from "./api";
import { t } from "./i18n";
import { useServiceLinks } from "./serviceLinks";
import { keepStoreGames, openCatalogId, startInstall, toast, useStore } from "./store";
import type { Game } from "./types";

/** The signed list of games anyone may share (src-tauri/src/open_catalog). */
type CatalogAnswer = { games: Game[]; installed: Record<string, string>; updates: string[]; fetchedAt: number; error?: string | null };
type CatalogStatus = { available: boolean; installed: Record<string, string>; updates: string[]; waiting: string[] };
export type CatalogItem = {
  id: string; title: string; summary: string; licence: string; homepage: string; origin: string;
  release: { version: string; date: string; size: number };
};

export const useOpenCatalog = create<{
  games: Game[];
  /** Catalog ids of installed games with another version out. */
  updates: string[];
  loaded: boolean;
  loading: boolean;
  /** Why there is no list at all. */
  failed?: string;
  items: Record<string, CatalogItem>;
}>(() => ({ games: [], updates: [], loaded: false, loading: false, items: {} }));

let request: Promise<void> | undefined;

/** The saved list, or a new one with `reload`. Two readers at once share the answer. */
export function loadOpenCatalog(reload = false): Promise<void> {
  if (request) return request;
  useOpenCatalog.setState({ loading: true });
  request = (async () => {
    try {
      const catalog = isTauri ? await invoke<CatalogAnswer>("open_catalog", { reload }) : sampleCatalog();
      keepStoreGames(catalog.games);
      rememberCopies(catalog.installed);
      useOpenCatalog.setState({ games: catalog.games, updates: catalog.updates, loaded: true, failed: undefined, ...(reload ? { items: {} } : {}) });
      if (reload) toast(catalog.error ? t(catalog.error) : t("{name}: {n} games", { name: t("Open catalog"), n: catalog.games.length }), catalog.error ? "warn" : "info");
    } catch (error) {
      useOpenCatalog.setState({ failed: String(error) });
      if (reload) toast(t(String(error)), "warn");
    } finally {
      request = undefined;
      useOpenCatalog.setState({ loading: false });
    }
  })();
  return request;
}

const rememberCopies = (installed: Record<string, string>) =>
  useStore.setState((state) => ({ storeCopies: { ...state.storeCopies, ...installed } }));

/** The catalog's entry for this page's game, installed or not. */
export function useCatalogItem(game: Game | null | undefined) {
  const id = useStore(() => game ? openCatalogId(game) : undefined);
  const item = useOpenCatalog((state) => id ? state.items[id] : undefined);
  useEffect(() => {
    if (!id || item) return;
    const keep = (found: CatalogItem) => useOpenCatalog.setState((state) => ({ items: { ...state.items, [id]: found } }));
    if (!isTauri) return keep(sampleItem(id));
    // A game taken out of the catalog since has no entry: its page shows what the library knows.
    void invoke<CatalogItem>("open_catalog_item", { id }).then(keep, () => undefined);
  }, [id, item]);
  return id ? item : undefined;
}

/** Downloads the catalog's version over the installed one, in the same folder. */
export async function updateCatalogGame(id: string) {
  if (!useStore.getState().storeGames[id]) await loadOpenCatalog();
  const entry = useStore.getState().storeGames[id];
  if (entry) await startInstall(entry, true);
}

let started = false;
export function startOpenCatalog() {
  if (started) return;
  started = true;
  if (!isTauri) {
    useServiceLinks.setState({ openCatalog: true });
    return;
  }
  void invoke<CatalogStatus>("open_catalog_status").then((status) => {
    useServiceLinks.setState({ openCatalog: status.available });
    rememberCopies(status.installed);
    useOpenCatalog.setState({ updates: status.updates });
    // A download waiting for its program needs its game known, to be finished or canceled.
    if (status.waiting.length) void loadOpenCatalog();
  }).catch(() => undefined);
  void listen<{ id: string; game: string }>("open-catalog-installed", ({ payload }) => {
    rememberCopies({ [payload.id]: payload.game });
    useOpenCatalog.setState((state) => ({ updates: state.updates.filter((id) => id !== payload.id) }));
  });
}

/** Sample games for the browser preview (npm run dev). */
function sampleCatalog(): CatalogAnswer {
  const games = [["SuperTux", "Platformer"], ["SuperTuxKart", "Racing"], ["Battle for Wesnoth", "Strategy"], ["0 A.D.", "Strategy"], ["Xonotic", "Shooter"], ["Luanti", "Sandbox"]]
    .map(([name, genre], index): Game => ({
      id: `opencat:sample-${index}`, source: "custom", sourceId: `sample-${index}`, name, managedInstall: true,
      art: { cover: [], hero: [], logo: [], icon: [] }, playtimeMinutes: 0, favorite: false, hidden: false, installed: false,
      tags: ["store"], genres: [genre], releaseDate: `2026-0${index + 1}-01`, sizeBytes: (index + 1) * 200 * 1024 ** 2,
    }));
  return { games, installed: {}, updates: [], fetchedAt: Date.now() / 1000 };
}

function sampleItem(id: string): CatalogItem {
  const game = useStore.getState().storeGames[id];
  return { id, title: game?.name ?? "", summary: "An open-source game, shown as a sample.", licence: "GPL-3.0-or-later",
    homepage: "https://games.example/", origin: "games.example", release: { version: "1.0", date: "2026-01-01", size: game?.sizeBytes ?? 0 } };
}
