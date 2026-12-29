import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { create } from "zustand";
import { isTauri } from "./api";
import { errorText } from "./i18n";
import { isOpenCatalogItem, keepStoreGames, toast, useStore } from "./store";
import type { Game, InstallProgress } from "./types";

/** Games Aster downloads and unpacks itself (src-tauri/src/managed_games.rs). Their progress is in `installs`, as every other. */
export type ManagedInstallOptions = {
  title: string;
  version: string;
  location: string;
  /** An update goes where the game already is. */
  locationLocked: boolean;
  freeBytes?: number | null;
  sizeBytes: number;
};
export type ProgramChoice = { path: string; name: string; recommended: boolean };

/** The game whose program the player is asked to point at. */
export const useTransfers = create<{ programAsk: string | null }>(() => ({ programAsk: null }));

const PROGRAM_MISSING = "store.program_missing";
export const waitsForProgram = (install: InstallProgress | undefined) =>
  install?.state === "paused" && install.errorCode === PROGRAM_MISSING;

const failed = (id: string) => (error: unknown) => { toast(errorText(error), "warn", "installs", id); };

export const pauseTransfer = (id: string) =>
  isTauri ? invoke<void>("transfer_pause", { id }).catch(failed(id)) : sampleState(id, "paused");

export function resumeTransfer(id: string): Promise<void> {
  if (waitsForProgram(useStore.getState().installs[id])) return Promise.resolve(chooseProgram(id));
  return isTauri ? invoke<void>("transfer_resume", { id }).catch(failed(id)) : sampleState(id, "downloading");
}

/** Puts a waiting download before another one, or last. */
export const moveTransfer = (id: string, before?: string) =>
  isTauri ? invoke<void>("transfer_reorder", { id, before }).catch(failed(id)) : Promise.resolve();

/** The waiting download that starts next, unless it is this one. */
export function nextTransfer(installs: Record<string, InstallProgress>, id: string) {
  const waiting = Object.values(installs).filter((install) =>
    install.id.startsWith("opencat:") && install.state === "pending" && !!install.queuePosition);
  const first = waiting.sort((a, b) => a.queuePosition! - b.queuePosition!)[0];
  return first && first.id !== id && waiting.some((install) => install.id === id) ? first.id : undefined;
}

export function chooseProgram(id: string) {
  useStore.setState({ detailsId: id, overlay: null });
  useTransfers.setState({ programAsk: id });
}

export const managedInstallOptions = (id: string): Promise<ManagedInstallOptions> => isTauri
  ? invoke("managed_install_options", { id })
  : Promise.resolve({ title: "SuperTux", version: "0.6.3", location: "C:\\Games", locationLocked: false, freeBytes: 212e9, sizeBytes: 268e6 });

export const managedProgramChoices = (id: string): Promise<ProgramChoice[]> => isTauri
  ? invoke("managed_program_choices", { id })
  : Promise.resolve([{ path: "bin\\supertux2.exe", name: "SuperTux", recommended: true }, { path: "tools\\editor.exe", name: "Editor", recommended: false }]);

/** Stands for a game no list has yet, so its row and page have a name. */
const placeholder = (id: string, name: string): Game => ({
  id, source: "custom", sourceId: id.slice(id.indexOf(":") + 1), name, art: { cover: [], hero: [], logo: [], icon: [] },
  playtimeMinutes: 0, favorite: false, hidden: false, installed: false, managedInstall: true, tags: ["store"], genres: [],
});

let started = false;
export function startTransfers() {
  if (started || !isTauri) return;
  started = true;
  void invoke<Record<string, string>>("managed_install_titles").then((titles) => {
    const known = useStore.getState().storeGames;
    const missing = Object.entries(titles).filter(([id]) => !known[id]);
    if (missing.length) keepStoreGames(missing.map(([id, title]) => placeholder(id, title)));
  }).catch((error) => toast(errorText(error), "warn"));
  void listen<{ id: string; game: string }>("managed-game-installed", ({ payload }) => {
    useStore.setState((state) => ({ storeCopies: { ...state.storeCopies, [payload.id]: payload.game } }));
  });
  // Asked at once only on the game's own page; elsewhere its row and page offer the choice.
  void listen<string>("managed-game-choose-program", ({ payload: id }) => {
    const { detailsId, storeGames } = useStore.getState();
    if (detailsId === id && storeGames[id] && isOpenCatalogItem(storeGames[id])) useTransfers.setState({ programAsk: id });
  });
}

/** The browser preview (npm run dev) has no engine: only the row changes. */
function sampleState(id: string, state: InstallProgress["state"]): Promise<void> {
  useStore.setState((now) => now.installs[id] ? { installs: { ...now.installs, [id]: { ...now.installs[id], state } } } : now);
  return Promise.resolve();
}
