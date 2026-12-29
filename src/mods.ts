/**
 * Mods of an installed game (src-tauri/src/mods). Whether Nexus Mods knows the game is asked once its page has
 * settled, and kept for a day; what is installed is asked each time.
 */
import { invoke } from "@tauri-apps/api/core";
import { useEffect } from "react";
import { create } from "zustand";
import { api, isTauri } from "./api";
import { errorText, t } from "./i18n";
import { mockMods } from "./mock";
import { gameById, toast } from "./store";
import type { Game } from "./types";

export type ModSource = {
  provider: "nexus"; domain: string; url: string;
  /** An anti-cheat: the mods can be looked at, not installed. */
  blocked: "antiCheat" | null;
  /** Nothing certain is known: the player is warned first. */
  warn: boolean;
  /** Games with a similar name, when none is certain. */
  ask: { domain: string; name: string }[];
};
export type InstalledMod = { key: string; name: string; version: string | null; enabled: boolean; order: number; target: string; installedAt: number };
export type ModSummary = { id: number; name: string; summary: string; author: string; version: string | null; picture: string | null; url: string };
export type ModFile = { id: number; name: string; version: string | null; sizeBytes: number; main: boolean };
export type ModList = "trending" | "latest" | "updated";
export type ModPage = { mods: ModSummary[]; more: boolean };
export type ModChange = { kind: "enable" | "disable" | "remove"; key: string } | { kind: "order"; keys: string[] };
export type ModInstall = { kind: "started" } | { kind: "openPage"; url: string } | { kind: "chooseTarget"; key: string; name: string; roots: string[] };
export type NexusUser = { name: string; premium: boolean; hourlyRemaining: number | null; dailyRemaining: number | null };
/** A download, or an unpacked mod waiting for its place in the game. */
export type ModJob = { key: string; name: string; state: "downloading" | "unpacking" | "choose"; percent: number; roots: string[] };

type Kept = { at: number; stamp: string; value: ModSource | null };
const KEY = "aster.modSources";
const DAY = 24 * 60 * 60 * 1000;
/** The page's own pictures and texts come first. */
const SETTLED = 900;

function load(): Record<string, Kept> {
  try { return JSON.parse(localStorage.getItem(KEY) ?? "{}") as Record<string, Kept>; } catch { return {}; }
}
const stamp = (game: Game) => `${game.name}|${game.installDir ?? ""}`;

export const useMods = create<{
  sources: Record<string, Kept>;
  installed: Record<string, InstalledMod[]>;
  jobs: Record<string, Record<string, ModJob>>;
  /** The game whose panel is open: it shows by itself what a notice would say. */
  open: string | null;
}>(() => ({ sources: load(), installed: {}, jobs: {}, open: null }));

/** A command, or its stand-in in a browser. */
function call<T>(command: string, args: Record<string, unknown>): Promise<T> {
  return isTauri ? invoke<T>(command, args) : mockMods(command, args) as Promise<T>;
}

/** Whether mods can be put in this copy of the game. */
export const offersMods = (game: Game | null | undefined): game is Game =>
  !!game && game.installed && game.kind !== "app" && !game.site && !game.emulationPlatform && !!game.installDir;

export async function askModSource(game: Game) {
  const value = await call<ModSource | null>("mods_available", { id: game.id });
  useMods.setState((state) => {
    const now = Date.now();
    const sources = Object.fromEntries(Object.entries(state.sources).filter(([, kept]) => now - kept.at < DAY));
    sources[game.id] = { at: now, stamp: stamp(game), value };
    try { localStorage.setItem(KEY, JSON.stringify(sources)); } catch { /* full or unavailable: kept for this session */ }
    return { sources };
  });
}

const keepInstalled = (id: string, mods: InstalledMod[]) => useMods.setState((state) => ({ installed: { ...state.installed, [id]: mods } }));
export const askInstalledMods = async (id: string) => keepInstalled(id, await call<InstalledMod[]>("mods_installed", { id }));

function setJob(id: string, key: string, job?: ModJob) {
  useMods.setState((state) => {
    const jobs = { ...state.jobs[id] };
    if (job) jobs[key] = job; else delete jobs[key];
    return { jobs: { ...state.jobs, [id]: jobs } };
  });
}

type Progress = Omit<ModJob, "state" | "roots"> & { id: string; state: ModJob["state"] | "error"; roots?: string[]; error?: string };
let watching = false;
function watch() {
  if (watching || !isTauri) return;
  watching = true;
  api.on("aster-mods-progress", (payload) => {
    const { id, error, roots = [], ...job } = payload as Progress;
    if (job.state === "error") {
      setJob(id, job.key);
      toast(errorText(error ?? ""), "warn", "installs", id);
      return;
    }
    setJob(id, job.key, { ...job, state: job.state, roots });
    if (job.state === "choose" && useMods.getState().open !== id) toast(t("{name} is ready: open Mods to choose where it goes", { name: job.name }), "info", "installs", id);
  });
  api.on("aster-mods-notice", (payload) => {
    const { id, conflicts, changed } = payload as { id: string; conflicts: string[]; changed: string[] };
    const game = gameById(id)?.name ?? "";
    if (conflicts.length) toast(t("{game}: some mods change the same files. The one lower in the list wins", { game }), "info", "installs", id);
    if (changed.length) toast(t("{game}: files changed by something else were left as they are", { game }), "warn", "installs", id);
  });
}

/** Where a game's mods come from and the ones it has. Both empty until known. */
export function useGameMods(game: Game | null | undefined): { source: ModSource | null; installed: InstalledMod[] } {
  const offered = offersMods(game);
  const id = offered ? game.id : "";
  const mark = offered ? stamp(game) : "";
  useEffect(() => {
    if (!offered) return;
    watch();
    const timer = window.setTimeout(() => {
      // What fails is asked again the next time the page opens.
      void askInstalledMods(id).catch(() => {});
      const kept = useMods.getState().sources[id];
      if (!kept || kept.stamp !== mark || Date.now() - kept.at > DAY) void askModSource(game).catch(() => {});
    }, SETTLED);
    return () => window.clearTimeout(timer);
  }, [id, mark]); // eslint-disable-line react-hooks/exhaustive-deps
  const source = useMods((state) => state.sources[id]?.stamp === mark ? state.sources[id].value : null);
  const installed = useMods((state) => state.installed[id]) ?? NONE;
  return { source, installed };
}
const NONE: InstalledMod[] = [];

export const browseMods = (id: string, list: ModList, page: number) => call<ModPage>("mods_browse", { id, list, page });
export const modFiles = (id: string, modId: number) => call<ModFile[]>("mod_files", { id, modId });

/** The player's answer to «which game is it?»; null for none of them. */
export async function matchMods(game: Game, domain: string | null) {
  await call("mods_match", { id: game.id, domain });
  await askModSource(game);
}

export async function applyMods(id: string, changes: ModChange[], acceptRisk = false) {
  keepInstalled(id, await call<InstalledMod[]>("mods_apply", { id, changes, acceptRisk }));
  for (const change of changes) if (change.kind === "remove") setJob(id, change.key);
}

export async function placeMod(id: string, key: string, target: string, acceptRisk: boolean) {
  keepInstalled(id, await call<InstalledMod[]>("mod_place", { id, key, target, acceptRisk }));
  setJob(id, key);
}

export const installMod = (id: string, modId: number, fileId: number, acceptRisk: boolean) => call<ModInstall>("mod_install", { id, modId, fileId, acceptRisk });
export async function installLocalMod(id: string, path: string, acceptRisk: boolean) {
  const answer = await call<ModInstall>("mod_install_local", { id, path, acceptRisk });
  if (answer.kind === "chooseTarget") setJob(id, answer.key, { key: answer.key, name: answer.name, state: "choose", percent: 100, roots: answer.roots });
  return answer;
}

export const openModPage = (request: string, id: string, modId: number, fileId: number, acceptRisk: boolean) =>
  call<boolean>("nexus_open_page", { request, id, modId, fileId, acceptRisk });
export const nexusAccount = () => call<NexusUser | null>("nexus_account", {});
export const nexusSignIn = (request: string) => call<NexusUser>("nexus_sign_in", { request });
export const nexusSignOut = () => call<void>("nexus_sign_out", {});
export const closeNexusPage = (request: string) => call<void>("nexus_close_page", { request });
