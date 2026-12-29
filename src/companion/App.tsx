import { useEffect, useRef, useState, type ReactNode } from "react";
import { active, close, cover, dismiss, install, more, open, pair, refresh, search, show, step, useCompanion, type List, type PhoneGame, type PhoneInstall, type Tab } from "./client";
import { locale, t } from "./i18n";

const stores: Record<string, string> = {
  steam: "Steam", epic: "Epic Games", gog: "GOG", amazon: "Amazon Games", ubisoft: "Ubisoft Connect", ea: "EA app", xbox: "XBOX", gamepass: "XBOX Game Pass",
  itch: "itch.io", battlenet: "Battle.net",
};

const number = (value: number, digits = 0) => value.toLocaleString(locale, { maximumFractionDigits: digits });
function size(bytes: number) {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let at = 0;
  while (bytes >= 1024 && at < units.length - 1) { bytes /= 1024; at++; }
  return `${number(bytes, at > 2 ? 1 : 0)} ${units[at]}`;
}
const played = (minutes: number) => minutes < 60 ? t("{n} min played", { n: minutes }) : t("{n} hours played", { n: number(minutes / 60, 1) });

/** Tabler icons, as in Aster. */
const icons = {
  library: "M4 4h6v6h-6zM14 4h6v6h-6zM4 14h6v6h-6zM14 14h6v6h-6z",
  catalog: "M3 21h18M3 7v1a3 3 0 0 0 6 0v-1m0 1a3 3 0 0 0 6 0v-1m0 1a3 3 0 0 0 6 0v-1h-18l2 -4h14l2 4M5 21v-10.15M19 21v-10.15",
  downloads: "M4 17v2a2 2 0 0 0 2 2h12a2 2 0 0 0 2 -2v-2M7 11l5 5l5 -5M12 4v12",
};
const Icon = ({ path }: { path: string }) => <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><path d={path} /></svg>;

function Pair() {
  const notice = useCompanion((state) => state.notice), pairing = useCompanion((state) => state.pairing);
  const [code, setCode] = useState("");
  const change = (value: string) => {
    const digits = value.replace(/\D/g, "").slice(0, 6);
    setCode(digits);
    if (digits.length === 6) void pair({ code: digits }).then(() => setCode(""));
  };
  return <main className="pair">
    <h1>{t("Pair this phone")}</h1>
    <p>{t("In Aster on your PC, open Settings → System → Phone companion and choose «Pair a phone». Scan the QR code, or type the six digits here.")}</p>
    <input aria-label={t("Pairing code")} value={code} onChange={(event) => change(event.target.value)} inputMode="numeric" autoComplete="one-time-code" placeholder="000000" disabled={pairing} />
    <p className="notice" role="status">{pairing ? t("Pairing…") : notice}</p>
  </main>;
}

function Cover({ game }: { game: PhoneGame }) {
  const box = useRef<HTMLSpanElement>(null);
  const [url, setUrl] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    setUrl(null);
    const seen = new IntersectionObserver((entries) => {
      if (!entries.some((entry) => entry.isIntersecting)) return;
      seen.disconnect();
      void cover(game.id).then((made) => { if (live) setUrl(made); });
    }, { rootMargin: "300px" });
    seen.observe(box.current!);
    return () => { live = false; seen.disconnect(); };
  }, [game.id]);
  return <span ref={box} className="cover">{url ? <img src={url} alt="" /> : <span aria-hidden="true">{game.name.slice(0, 1)}</span>}</span>;
}

const percent = (row: PhoneInstall) => Math.max(0, Math.min(100, row.total > 0 ? row.downloaded / row.total * 100 : row.percent));
const Bar = ({ row }: { row: PhoneInstall }) => <span className="bar" role="progressbar" aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.floor(percent(row))}>
  <i style={{ transform: `scaleX(${percent(row) / 100})` }} /></span>;

function Games({ list, empty }: { list: List; empty: string }) {
  const query = useCompanion((state) => state.query), installs = useCompanion((state) => state.installs);
  const end = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const seen = new IntersectionObserver((entries) => { if (entries.some((entry) => entry.isIntersecting)) more(); }, { rootMargin: "600px" });
    seen.observe(end.current!);
    return () => seen.disconnect();
  }, [list.games.length]);
  return <>
    <input className="search" type="search" value={query} onChange={(event) => search(event.target.value)} placeholder={t("Search games")} aria-label={t("Search games")} />
    <ul className="games">{list.games.map((game) => <li key={game.id}>
      <button type="button" className={game.installed ? "" : "away"} onClick={() => void open(game)}>
        <Cover game={game} />
        {active(installs[game.id]) && <Bar row={installs[game.id]} />}
        <strong>{game.name}</strong>
      </button>
    </li>)}</ul>
    {list.failed ? <div className="empty"><p>{t("Aster does not answer. Check that the phone is on the same network as your PC.")}</p>
      <button type="button" className="act" onClick={refresh}>{t("Retry")}</button></div>
      : !list.loading && !list.games.length && <p className="empty">{query ? t("No results") : empty}</p>}
    <div ref={end} role="status" aria-label={list.loading ? t("Loading…") : undefined} className={list.loading ? "loading" : ""} />
  </>;
}

function phase(row: PhoneInstall) {
  if (row.phase === "verifying") return t("Checking the files");
  if (row.phase === "retrying") return t("Waiting to try again");
  switch (row.state) {
    case "pending": case "client": return t("Queued");
    case "downloading": return t("Downloading…");
    case "installing": return t("Installing…");
    case "paused": return t("Paused");
    case "canceling": return t("Canceling…");
    case "error": return t("Not installed. Look at it on your PC.");
    default: return "";
  }
}

function Install({ row }: { row: PhoneInstall }) {
  const [asking, setAsking] = useState(false);
  return <li className="install">
    <strong>{row.name ?? t("Another download")}</strong>
    <span className="line"><span>{row.update && row.state !== "error" ? t("Update · {state}", { state: phase(row) }) : phase(row)}</span>
      {row.total > 0 && row.state !== "error" && <span>{t("{done} of {total}", { done: size(row.downloaded), total: size(row.total) })}</span>}</span>
    {row.state !== "error" && <Bar row={row} />}
    <span className="acts">
      {row.canPause && <button type="button" className="act" onClick={() => void step(row.id, "pause")}>{t("Pause")}</button>}
      {row.canResume && <button type="button" className="act" onClick={() => void step(row.id, "resume")}>{t("Resume")}</button>}
      {row.canCancel && !asking && <button type="button" className="act" onClick={() => setAsking(true)}>{t("Cancel")}</button>}
      {row.canCancel && asking && <>
        <button type="button" className="act bad" onClick={() => { setAsking(false); void step(row.id, "cancel"); }}>{t("Cancel the install")}</button>
        <button type="button" className="act" onClick={() => setAsking(false)}>{t("Keep it")}</button>
      </>}
      {row.state === "error" && <button type="button" className="act" onClick={() => dismiss(row.id)}>{t("Remove from the list")}</button>}
    </span>
  </li>;
}

function Downloads() {
  const installs = Object.values(useCompanion((state) => state.installs));
  if (!installs.length) return <p className="empty">{t("Nothing is downloading")}</p>;
  return <ul className="installs">{installs.map((row) => <Install key={row.id} row={row} />)}</ul>;
}

function Game({ game }: { game: PhoneGame }) {
  const row = useCompanion((state) => state.installs[game.id]);
  const sheet = useRef<HTMLDialogElement>(null);
  useEffect(() => { sheet.current?.showModal(); }, []);
  return <dialog ref={sheet} className="game" aria-labelledby="game-name" onClose={close} onClick={(event) => { if (event.target === event.currentTarget) sheet.current?.close(); }}>
    <div className="game-body">
      <header><Cover game={game} /><div>
        <h2 id="game-name">{game.name}</h2>
        <p>{[stores[game.source], game.installed ? t("Installed") : t("Not installed on this PC"), game.sizeBytes ? size(game.sizeBytes) : null,
          game.playtimeMinutes ? played(game.playtimeMinutes) : null].filter(Boolean).join(" · ")}</p>
      </div></header>
      {active(row) ? <ul className="installs"><Install row={row} /></ul>
        : game.canInstall ? <button type="button" className="act main" onClick={() => void install(game.id)}>{t("Install on the PC")}</button>
        : !game.installed && <p className="notice">{t("Aster can't install this game by itself. Start the install on your PC.")}</p>}
      {game.description && <p className="description">{game.description}</p>}
    </div>
  </dialog>;
}

export function App() {
  const state = useCompanion();
  if (!state.paired) return <Pair />;
  const running = Object.values(state.installs).filter(active).length;
  const tabs: [Tab, string][] = [["library", t("Library")], ["catalog", t("Catalog")], ["downloads", t("Downloads")]];
  const views: Record<Tab, ReactNode> = {
    library: <Games list={state.library} empty={t("Your library is empty")} />,
    catalog: <Games list={state.catalog} empty={t("Aster has no catalog to show yet")} />,
    downloads: <Downloads />,
  };
  return <>
    <main>
      <h1>{tabs.find(([id]) => id === state.tab)![1]}</h1>
      {!state.online && <p className="offline" role="status">{t("Connecting to Aster…")}</p>}
      <section key={state.tab}>{views[state.tab]}</section>
    </main>
    {state.game && <Game key={state.game.id} game={state.game} />}
    {state.toast && <p className="toast" role="status">{state.toast}</p>}
    <nav>{tabs.map(([id, label]) => <button key={id} type="button" aria-current={state.tab === id ? "page" : undefined} onClick={() => show(id)}>
      <span className="mark"><Icon path={icons[id]} />{id === "downloads" && running > 0 && <b>{running}</b>}</span>{label}
    </button>)}</nav>
  </>;
}
