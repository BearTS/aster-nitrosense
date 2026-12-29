import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { create } from "zustand";
import { isTauri } from "./api";

/** The phone companion's server (src-tauri/src/companion/mod.rs). */
export type CompanionStatus = {
  on: boolean;
  url?: string;
  /** The chosen one; `addresses` are those this PC has now. */
  address?: string | null;
  addresses: string[];
  devices: { id: string; name: string; pairedAt: number; seenAt: number }[];
  problem?: "publicNetwork" | "firewall" | "portInUse" | "noAddress";
};
export type PairingOffer = { url: string; code: string; seconds: number };

export const useCompanionStatus = create<{ status: CompanionStatus | null; busy: boolean }>(() => ({ status: null, busy: false }));

let sample: CompanionStatus = {
  on: false, address: "192.168.1.20", addresses: ["192.168.1.20", "100.101.102.103"],
  devices: [{ id: "sample", name: "iPhone", pairedAt: Date.now() - 864e5 * 9, seenAt: Date.now() - 36e5 }],
};

const keep = (status: CompanionStatus) => useCompanionStatus.setState({ status });

export async function readCompanion() {
  keep(isTauri ? await invoke<CompanionStatus>("companion_status") : sample);
}

/** Windows may ask the player for permission meanwhile. */
export async function enableCompanion(on: boolean, address?: string) {
  if (useCompanionStatus.getState().busy) return;
  useCompanionStatus.setState({ busy: true });
  try {
    if (isTauri) keep(await invoke<CompanionStatus>("companion_enable", { on, address }));
    else {
      const chosen = address ?? sample.address;
      keep(sample = { ...sample, on, address: chosen, url: on ? `http://${chosen}:47820/` : undefined });
    }
  } finally {
    useCompanionStatus.setState({ busy: false });
  }
}

export const pairPhone = async (): Promise<PairingOffer> => isTauri ? invoke<PairingOffer>("companion_pair")
  : { url: "http://192.168.1.20:47820/#pair=c2FtcGxlLXNhbXBsZS1zYQ", code: "482913", seconds: 120 };

/** The dialog closed: its code must not work any more. */
export function endPairing() {
  if (isTauri) void invoke("companion_pair_end").catch(() => undefined);
}

export async function removePhone(device: string) {
  if (isTauri) keep(await invoke<CompanionStatus>("companion_revoke", { device }));
  else keep(sample = { ...sample, devices: sample.devices.filter((entry) => entry.id !== device) });
}

/** `code` holds the new digits after too many wrong ones; null means a phone is in, or was turned away for good. */
export function onPairing(run: (code: string | null) => void): () => void {
  if (!isTauri) return () => undefined;
  const stop = listen<{ code: string | null }>("companion-pairing", ({ payload }) => run(payload.code));
  return () => void stop.then((end) => end());
}

export function onCompanionChanged(): () => void {
  if (!isTauri) return () => undefined;
  const stop = listen("companion-changed", () => void readCompanion().catch(() => undefined));
  return () => void stop.then((end) => end());
}
