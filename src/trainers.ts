/**
 * The trainer of an installed game (src-tauri/src/trainers.rs): a program that runs beside it. Off until the player
 * turns it on, and only for games without an anti-cheat.
 */
import { invoke } from "@tauri-apps/api/core";
import { useEffect } from "react";
import { create } from "zustand";
import { isTauri } from "./api";
import { mockTrainers } from "./mock";
import { offersMods } from "./mods";
import type { Game } from "./types";

export type Trainer = {
  path: string; name: string; enabled: boolean;
  /** Not the file the player accepted: it stays off until confirmed. */
  changed: boolean;
  gameVersion: string | null;
  /** The file's name has the game's title in it. */
  fits: boolean;
};
export type TrainerStatus = { allowed: boolean; reason?: "antiCheat" | "unknown"; trainer: Trainer | null };
export type TrainerMatch = { title: string; url: string; exact: boolean };

const useTrainers = create<{ status: Record<string, TrainerStatus> }>(() => ({ status: {} }));

function call<T>(command: string, args: Record<string, unknown>): Promise<T> {
  return isTauri ? invoke<T>(command, args) : mockTrainers(command, args) as Promise<T>;
}
async function change(command: string, id: string, args: Record<string, unknown> = {}) {
  const status = await call<TrainerStatus>(command, { id, ...args });
  useTrainers.setState((state) => ({ status: { ...state.status, [id]: status } }));
}

export const askTrainer = (id: string) => change("trainer_status", id);
/** Chooses a program, or confirms the same one after it changed; null takes it away. */
export const setTrainer = (id: string, path: string | null) => change("trainer_set", id, { path });
export const enableTrainer = (id: string, on: boolean) => change("trainer_enable", id, { on });
export const downloadTrainer = (id: string, url: string) => change("trainer_download", id, { url });
export const searchTrainers = (id: string) => call<TrainerMatch[]>("trainer_search", { id });

/** Undefined until known. Asked again each time the page opens: an update may have brought an anti-cheat. */
export function useTrainer(game: Game | null | undefined): TrainerStatus | undefined {
  const id = offersMods(game) ? game.id : "";
  useEffect(() => {
    if (!id) return;
    const timer = window.setTimeout(() => void askTrainer(id).catch(() => {}), 1200);
    return () => window.clearTimeout(timer);
  }, [id]);
  return useTrainers((state) => state.status[id]);
}
