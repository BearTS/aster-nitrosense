import { create } from "zustand";
import { t } from "./i18n";

/** What the PC tells a phone (src-tauri/src/companion/desk.rs). */
export type PhoneGame = {
  id: string; name: string; source: string; installed: boolean; canInstall: boolean;
  sizeBytes: number | null; playtimeMinutes: number; description?: string | null;
};
export type PhoneInstall = {
  id: string; name: string | null; state: string; percent: number; downloaded: number; total: number; update: boolean;
  queuePosition?: number; phase?: string; errorCode?: string; canPause: boolean; canResume: boolean; canCancel: boolean;
};
type FromPc = { type: "snapshot"; installs: PhoneInstall[] } | { type: "progress"; install: PhoneInstall }
  | { type: "library" } | { type: "bye"; reason: "revoked" | "stopping" };

export type Tab = "library" | "catalog" | "downloads";
export type List = { games: PhoneGame[]; page: number; more: boolean; loading: boolean; failed: boolean };
const emptyList: List = { games: [], page: 0, more: false, loading: false, failed: false };

const TOKEN = "aster-companion-token";
/** The page size of server.rs: a full page means there may be another. */
const PAGE = 60;
const ENDED = new Set(["done", "canceled", "error", "untracked"]);

export const useCompanion = create<{
  paired: boolean;
  /** Why the phone is not paired, or what the last code did wrong. */
  notice: string | null;
  pairing: boolean;
  online: boolean;
  tab: Tab;
  query: string;
  library: List;
  catalog: List;
  installs: Record<string, PhoneInstall>;
  game: PhoneGame | null;
  toast: string | null;
}>(() => ({
  paired: !!saved(), notice: null, pairing: false, online: false, tab: "library", query: "",
  library: emptyList, catalog: emptyList, installs: {}, game: null, toast: null,
}));
const set = useCompanion.setState, get = useCompanion.getState;

function saved(): string | null {
  try { return localStorage.getItem(TOKEN); } catch { return null; }
}

let token = saved();
function keep(next: string | null) {
  token = next;
  // Private browsing can refuse: the phone then stays paired until the page closes.
  try { if (next) localStorage.setItem(TOKEN, next); else localStorage.removeItem(TOKEN); } catch { /* as above */ }
}

function unpaired(notice: string | null) {
  keep(null);
  socket?.close();
  for (const url of covers.values()) void url.then((made) => { if (made) URL.revokeObjectURL(made); });
  covers.clear();
  set({ paired: false, notice, online: false, library: emptyList, catalog: emptyList, installs: {}, game: null });
}

let toastTimer = 0;
export function say(text: string) {
  clearTimeout(toastTimer);
  set({ toast: text });
  toastTimer = window.setTimeout(() => set({ toast: null }), 4000);
}

const wait = (ms: number) => new Promise((done) => setTimeout(done, ms));

async function ask(path: string, init: RequestInit = {}, tries = 3): Promise<Response> {
  const answer = await fetch(path, { ...init, cache: init.method ? "no-store" : "default", headers: { ...init.headers, Authorization: `Bearer ${token}` } });
  if (answer.status === 401) {
    unpaired(t("This phone is no longer paired. Pair it again from Aster on your PC."));
    throw new Error("unpaired");
  }
  if (answer.status === 429 && tries > 1) {
    await wait(1500);
    return ask(path, init, tries - 1);
  }
  return answer;
}

const pairErrors: Record<string, string> = {
  expired: "This code has expired. Show a new one in Aster.",
  wrong: "Wrong code. Check it and try again.",
  replaced: "Too many wrong codes. Aster now shows a new one.",
  tooMany: "Too many tries. Wait a minute, or scan the QR code.",
  full: "Aster has no room for another phone. Remove one in its settings first.",
};

const phoneName = () => /iPhone/.test(navigator.userAgent) ? "iPhone" : /iPad/.test(navigator.userAgent) ? "iPad"
  : /Android/.test(navigator.userAgent) ? "Android" : t("Phone");

export async function pair(proof: { secret: string } | { code: string }) {
  if (get().pairing) return;
  set({ pairing: true, notice: null });
  try {
    const answer = await fetch("/api/pair", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ ...proof, name: phoneName() }) });
    const reply = await answer.json() as { token?: string; error?: string };
    if (!answer.ok || !reply.token) {
      set({ notice: t(pairErrors[reply.error ?? ""] ?? "Could not pair this phone. Try again.") });
      return;
    }
    keep(reply.token);
    set({ paired: true, notice: null });
    begin();
  } catch {
    set({ notice: t("Aster does not answer. Check that the phone is on the same network as your PC.") });
  } finally {
    set({ pairing: false });
  }
}

// ---------------------------------------------------------------- lists

let turn = 0;
/** Reads one more page, or every page shown so far again so that the list keeps its length. */
async function read(list: "library" | "catalog", next: boolean) {
  const mine = ++turn, { query, [list]: shown } = get(), last = next ? shown.page + 1 : shown.page;
  set((state) => ({ [list]: { ...state[list], loading: true, failed: false } }));
  try {
    const games = new Map<string, PhoneGame>((next ? shown.games : []).map((game) => [game.id, game]));
    let page = next ? last : 0, full = true;
    for (; full && page <= last; page++) {
      const answer = await ask(`/api/${list}?${new URLSearchParams({ query, page: String(page) })}`);
      if (!answer.ok) throw new Error(String(answer.status));
      const found = await answer.json() as PhoneGame[];
      if (mine !== turn) return;
      for (const game of found) games.set(game.id, game);
      full = found.length === PAGE;
    }
    set({ [list]: { games: [...games.values()], page: page - 1, more: full, loading: false, failed: false } });
  } catch {
    if (mine === turn) set((state) => ({ [list]: { ...state[list], loading: false, failed: true } }));
  }
}

const shownList = () => { const { tab } = get(); return tab === "downloads" ? null : tab; };
export const refresh = () => { const list = shownList(); if (list) void read(list, false); };
export const more = () => {
  const list = shownList();
  if (list && get()[list].more && !get()[list].loading) void read(list, true);
};
export function show(tab: Tab) {
  set({ tab, game: null });
  refresh();
}
let typing = 0;
export function search(query: string) {
  set((state) => ({ query, library: { ...state.library, page: 0 }, catalog: { ...state.catalog, page: 0 } }));
  clearTimeout(typing);
  typing = window.setTimeout(refresh, 250);
}

export async function open(game: PhoneGame) {
  set({ game });
  try {
    const answer = await ask(`/api/games/${encodeURIComponent(game.id)}`);
    if (answer.ok && get().game?.id === game.id) set({ game: await answer.json() as PhoneGame });
  } catch { /* The page shows what the list already knew. */ }
}
export const close = () => set({ game: null });

const covers = new Map<string, Promise<string | null>>();
/** Pictures need the token too, so they are fetched and shown from memory. */
export function cover(id: string): Promise<string | null> {
  let url = covers.get(id);
  if (!url) {
    url = ask(`/api/art/${encodeURIComponent(id)}`)
      .then(async (answer) => answer.ok ? URL.createObjectURL(await answer.blob()) : null)
      .catch(() => { covers.delete(id); return null; });
    covers.set(id, url);
  }
  return url;
}

// ---------------------------------------------------------------- installs

export async function install(id: string) {
  await act("/api/installs", { "Content-Type": "application/json" }, JSON.stringify({ id }), "Aster could not start this install. Look at it on your PC.");
}
export const step = (id: string, what: "pause" | "resume" | "cancel") =>
  act(`/api/installs/${encodeURIComponent(id)}/${what}`, undefined, undefined, "Aster could not do that. Look at it on your PC.");

async function act(path: string, headers: HeadersInit | undefined, body: string | undefined, failed: string) {
  try {
    const answer = await ask(path, { method: "POST", headers, body });
    if (!answer.ok) say(t(failed));
    else if (path === "/api/installs") say(t("The install is starting on your PC"));
  } catch {
    if (get().paired) say(t("Aster does not answer. Check that the phone is on the same network as your PC."));
  }
}

function received(install: PhoneInstall) {
  set((state) => {
    const { [install.id]: _, ...rest } = state.installs;
    return { installs: install.state === "done" || install.state === "canceled" || install.state === "untracked" ? rest : { ...rest, [install.id]: install } };
  });
  if (install.state === "done") say(t("{name} is installed", { name: install.name ?? t("The game") }));
}
/** A failed row stays until it is read. */
export const dismiss = (id: string) => set((state) => {
  const { [id]: _, ...rest } = state.installs;
  return { installs: rest };
});
export const active = (install: PhoneInstall | undefined) => !!install && !ENDED.has(install.state);

// ---------------------------------------------------------------- live feed

let socket: WebSocket | undefined;
let retry = 0, delay = 1000;

function connect() {
  clearTimeout(retry);
  if (!token || document.hidden || socket && socket.readyState <= WebSocket.OPEN) return;
  const mine = socket = new WebSocket(`ws://${location.host}/api/feed`);
  let heard = false;
  mine.onopen = () => mine.send(JSON.stringify({ type: "hello", token }));
  mine.onmessage = ({ data }) => {
    if (mine !== socket) return;
    const message = JSON.parse(data as string) as FromPc;
    if (message.type === "snapshot") {
      heard = true;
      delay = 1000;
      set((state) => ({ online: true, installs: {
        ...Object.fromEntries(Object.entries(state.installs).filter(([, install]) => install.state === "error")),
        ...Object.fromEntries(message.installs.map((install) => [install.id, install])),
      } }));
    } else if (message.type === "progress") received(message.install);
    else if (message.type === "library") refresh();
    else if (message.reason === "revoked") unpaired(t("This phone is no longer paired. Pair it again from Aster on your PC."));
  };
  mine.onclose = () => {
    if (mine !== socket) return;
    socket = undefined;
    set({ online: false });
    if (!token) return;
    // Closed before the first message: the answer to a plain request tells whether the token still counts.
    if (!heard) void ask("/api/installs").catch(() => undefined);
    retry = window.setTimeout(connect, delay);
    delay = Math.min(delay * 2, 15_000);
  };
}

document.addEventListener("visibilitychange", () => {
  if (document.hidden || !token) return;
  delay = 1000;
  if (socket?.readyState === WebSocket.OPEN) socket.send(JSON.stringify({ type: "snapshot" }));
  else connect();
  refresh();
});

function begin() {
  // Paired again: the old connection belongs to the old token.
  const old = socket;
  socket = undefined;
  old?.close();
  connect();
  refresh();
}

/** The secret of a scanned QR code, taken out of the address so it is not kept in the history or shared with the page. */
function scanned(): string | undefined {
  const secret = /^#pair=([\w-]+)$/.exec(location.hash)?.[1];
  if (location.hash) history.replaceState(null, "", location.pathname);
  return secret;
}

export function start() {
  const secret = scanned();
  if (secret) void pair({ secret });
  else if (token) begin();
  // The code can open in the tab that already shows this page.
  addEventListener("hashchange", () => {
    const secret = scanned();
    if (secret) void pair({ secret });
  });
}
