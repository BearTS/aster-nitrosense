import { motion, useIsPresent, useReducedMotion } from "motion/react";
import { useEffect, useRef, useState } from "react";
import { api } from "../api";
import { errorText, t } from "../i18n";
import { Layer, useInput } from "../input";
import { applyMods, askInstalledMods, askModSource, browseMods, installLocalMod, installMod, matchMods, openModPage, placeMod, useGameMods, useMods,
  type ModChange, type ModFile, type ModList, type ModSummary } from "../mods";
import { toast } from "../store";
import type { Game } from "../types";
import { AsterIcon } from "./AsterIcon";
import { AsterLoader } from "./AsterLoader";
import { backdropDismiss } from "./backdropDismiss";
import { FilterRibbon } from "./FilterRibbon";
import { FolderPicker } from "./FolderPicker";
import { ModFilePicker } from "./ModFilePicker";
import { browsedModRow, installedModRow, modJobRow } from "./ModRow";
import { NexusPage, useNexusAccount } from "./NexusAccount";
import { PanelList, PanelRowAction, type PanelRow } from "./PanelList";
import "./curtain-backdrop.css";

type Tab = "installed" | ModList;
type Browsed = { mods: ModSummary[]; next: number; more: boolean; busy: boolean; issue: string };
/** What the card shows over its tabs. `risk` goes on with what the player was doing. */
type View = { kind: "mod" | "place"; key: string } | { kind: "files"; mod: ModSummary } | { kind: "risk"; go: () => void; back: View | null };

const EMPTY: Browsed = { mods: [], next: 0, more: true, busy: false, issue: "" };

/** A game's mods: the ones it has, and Nexus Mods' lists. */
export function ModsPanel({ game, onClose }: { game: Game; onClose: () => void }) {
  const { source, installed } = useGameMods(game);
  const jobs = useMods((state) => state.jobs[game.id]);
  const account = useNexusAccount();
  const [tab, setTab] = useState<Tab>("installed");
  const [view, setView] = useState<View | null>(null);
  const [lists, setLists] = useState<Partial<Record<ModList, Browsed>>>({});
  const [busy, setBusy] = useState(false);
  const [picking, setPicking] = useState(false);
  const [removing, setRemoving] = useState("");
  const [page, setPage] = useState<{ mod: number; file: number }>();
  const accepted = useRef(false);
  const lastMod = useRef("");
  const reduced = useReducedMotion();
  const present = useIsPresent();
  const active = present && !picking && !page && !account.signingIn;
  const blocked = source?.blocked === "antiCheat";
  const asking = source?.ask.length ? source.ask : null;
  const tabs: Tab[] = source?.domain ? ["installed", "trending", "latest", "updated"] : ["installed"];

  useEffect(() => {
    useMods.setState({ open: game.id });
    // The kept answer may be hours old, and an update can bring an anti-cheat.
    void askModSource(game).catch(() => {});
    void askInstalledMods(game.id).catch((error) => toast(errorText(error), "warn", "installs", game.id));
    return () => useMods.setState({ open: null });
  }, [game.id]); // eslint-disable-line react-hooks/exhaustive-deps

  const fetchList = async (list: ModList) => {
    const known = lists[list] ?? EMPTY;
    if (known.busy || !known.more) return;
    setLists((all) => ({ ...all, [list]: { ...known, busy: true, issue: "" } }));
    try {
      const { mods, more } = await browseMods(game.id, list, known.next);
      const seen = new Set(known.mods.map((mod) => mod.id));
      setLists((all) => ({ ...all, [list]: { mods: [...known.mods, ...mods.filter((mod) => !seen.has(mod.id))], next: known.next + 1, more, busy: false, issue: "" } }));
      account.refresh();
    } catch (error) { setLists((all) => ({ ...all, [list]: { ...known, busy: false, issue: errorText(error) } })); }
  };
  const choose = (next: Tab) => {
    setTab(next);
    if (next !== "installed" && !lists[next]) void fetchList(next);
  };
  useInput((action) => {
    if (action !== "lb" && action !== "rb") return false;
    if (view || tabs.length < 2) return "silent";
    const next = tabs[tabs.indexOf(tab) + (action === "lb" ? -1 : 1)];
    return next ? choose(next) : "edge";
  }, Layer.modal + 1, active);

  const work = async (run: () => Promise<unknown>) => {
    if (busy) return;
    setBusy(true);
    try { await run(); } catch (error) { toast(errorText(error), "warn", "installs", game.id); } finally { setBusy(false); }
  };
  /** Before the first change to a game nothing certain is known of, the player reads why it may be a bad idea. */
  const withConsent = (go: () => void) => {
    if (accepted.current || (source && !source.warn)) go(); else setView({ kind: "risk", go, back: view });
  };
  const apply = (changes: ModChange[]) => work(() => applyMods(game.id, changes, accepted.current));
  const pick = (mod: ModSummary, file: ModFile) => withConsent(() => void work(async () => {
    const answer = await installMod(game.id, mod.id, file.id, accepted.current);
    if (answer.kind === "openPage") return setPage({ mod: mod.id, file: file.id });
    setView(null);
    setTab("installed");
  }));

  const back = () => { setRemoving(""); setView(view?.kind === "risk" ? view.back : null); };
  const open = view && view.kind !== "risk" && view.kind !== "files" ? view : null;
  const shown = open?.kind === "mod" ? installed.find((mod) => mod.key === open.key) : undefined;
  const waiting = open?.kind === "place" ? jobs?.[open.key] : undefined;
  useEffect(() => { if (open && !shown && !waiting) setView(null); }, [open, shown, waiting]);

  const listRows = (): PanelRow[] => {
    if (tab !== "installed") {
      const { mods, more, busy: reading, issue } = lists[tab] ?? EMPTY;
      return [
        ...mods.map((mod) => browsedModRow(mod, () => { lastMod.current = `mod:${mod.id}`; setView({ kind: "files", mod }); })),
        ...(issue ? [{ id: "issue", label: issue, value: <PanelRowAction label={t("Try again")} />, hint: "Try again", run: () => void fetchList(tab) }]
          : reading ? [{ id: "more", label: t("Loading"), leading: <AsterLoader size="1.2em" delay={0} />, readOnly: true }]
          : more ? [{ id: "more", label: t("Show more"), run: () => void fetchList(tab) }]
          : mods.length ? [] : [{ id: "empty", label: t("No mods here"), readOnly: true }]),
      ];
    }
    return [
      ...(blocked ? [{ id: "blocked", label: t("This game has an anti-cheat: its mods can only be looked at"), leading: <AsterIcon name="hidden" />, readOnly: true }] : []),
      ...Object.values(jobs ?? {}).map((job) => modJobRow(job, () => setView({ kind: "place", key: job.key }))),
      ...installed.map((mod) => installedModRow(mod, () => { lastMod.current = `installed:${mod.key}`; setView({ kind: "mod", key: mod.key }); })),
      ...(!installed.length && !Object.keys(jobs ?? {}).length ? [{ id: "none", label: t("No mods installed"), readOnly: true }] : []),
      ...(blocked ? [] : [{ id: "local", label: t("Install from a file"), leading: <AsterIcon name="addGame" />, detail: t("A zip, 7z or rar you already have"), hint: "Choose",
        run: () => withConsent(() => { setView(null); setPicking(true); }) }]),
      ...(asking ? asking.map((near, index) => ({ id: `ask:${near.domain}`, label: near.name, leading: <AsterIcon name="search" />, hint: "Select",
        sectionTitle: index ? undefined : t("Which game is it on Nexus Mods?"), run: () => void work(() => matchMods(game, near.domain)) })) : []),
      ...(asking ? [{ id: "ask:none", label: t("None of these"), hint: "Select", run: () => void work(() => matchMods(game, null)) }] : []),
      ...(source?.domain ? account.rows.map((row, index) => index ? row : { ...row, sectionTitle: "Nexus Mods" }) : []),
    ];
  };
  const modRows = (): PanelRow[] => {
    if (!shown) return [];
    const at = installed.indexOf(shown);
    const move = (step: -1 | 1) => {
      const keys = installed.map((mod) => mod.key);
      [keys[at], keys[at + step]] = [keys[at + step], keys[at]];
      void apply([{ kind: "order", keys }]);
    };
    const nexus = /^nexus:([a-z0-9]+):(\d+):/.exec(shown.key);
    return [
      { id: "on", label: t("Enabled"), leading: <AsterIcon name="plug" />, checked: shown.enabled, hint: "Change", disabled: blocked && !shown.enabled,
        value: <span className={`switch${shown.enabled ? " on" : ""}`} aria-hidden="true"><span /></span>,
        run: () => shown.enabled ? void apply([{ kind: "disable", key: shown.key }])
          : withConsent(() => { setView({ kind: "mod", key: shown.key }); void apply([{ kind: "enable", key: shown.key }]); }) },
      ...(installed.length > 1 ? [
        { id: "up", label: t("Move up"), detail: t("When two mods change the same file, the lower one wins"), disabled: !at, run: () => move(-1) },
        { id: "down", label: t("Move down"), disabled: at === installed.length - 1, run: () => move(1) },
      ] : []),
      ...(nexus ? [{ id: "page", label: t("Open the mod's page"), leading: <AsterIcon name="link" />, hint: "Open",
        run: () => void api.openUrl(`https://www.nexusmods.com/${nexus[1]}/mods/${nexus[2]}`).catch((error) => toast(errorText(error), "warn")) }] : []),
      { id: "remove", label: removing === shown.key ? t("Press again to remove it") : t("Remove"), leading: <AsterIcon name="trash" />, hint: "Remove",
        detail: t("The game's own files come back"), run: () => {
          if (removing !== shown.key) return setRemoving(shown.key);
          setRemoving("");
          void apply([{ kind: "remove", key: shown.key }]);
        } },
    ];
  };
  const placeRows = (): PanelRow[] => waiting ? [
    ...waiting.roots.map((root, index) => ({ id: `root:${root}`, label: root || t("The game's main folder"), leading: <AsterIcon name="diskDrive" />, hint: "Install",
      sectionTitle: index ? undefined : t("Where does it go?"), detail: index ? undefined : t("Suggested"), value: <PanelRowAction label={t("Install")} />,
      run: () => withConsent(() => void work(async () => {
        await placeMod(game.id, waiting.key, root, accepted.current);
        setView(null);
        toast(t("{name} is installed", { name: waiting.name }), "good", "installs", game.id);
      })) })),
    { id: "discard", label: t("Don't install it"), leading: <AsterIcon name="trash" />, hint: "Remove", run: () => void apply([{ kind: "remove", key: waiting.key }]) },
  ] : [];
  const riskRows = (go: () => void): PanelRow[] => [
    { id: "why", label: t("Aster can't tell whether this game has an anti-cheat"), detail: t("With one, mods can get your account banned. Go on only if you play it offline or know it allows mods."), readOnly: true },
    { id: "cancel", label: t("Cancel"), run: back },
    { id: "accept", label: t("Go on anyway"), run: () => { accepted.current = true; go(); } },
  ];

  const title = view?.kind === "files" ? view.mod.name : shown?.name ?? waiting?.name ?? t("Mods");
  const rows = view?.kind === "risk" ? riskRows(view.go) : open?.kind === "mod" ? modRows() : open?.kind === "place" ? placeRows() : listRows();
  const label = { installed: t("Installed"), trending: t("Trending"), latest: t("Latest"), updated: t("Updated") };

  return <>
    <motion.div className="curtain-backdrop-overlay texture-manager-overlay" {...backdropDismiss(onClose)} inert={!present}
      initial={{ opacity: 0 }} animate={{ opacity: 1 }} exit={{ opacity: 0 }} transition={{ duration: reduced ? .12 : .2 }}>
      <motion.section className="curtain-backdrop-popin texture-manager-popin" role="dialog" aria-modal="true" aria-label={title} aria-busy={busy}
        initial={reduced ? false : { scale: .97 }} animate={{ scale: 1 }} transition={{ duration: .24, ease: [.2, .78, .26, 1] }}>
        <header className="texture-manager-title">
          {busy && <span><AsterLoader size="1em" delay={300} /></span>}
          <h2>{title}</h2>
        </header>
        {!view && tabs.length > 1 && <FilterRibbon appearance="text" items={tabs.map((id) => ({ id, label: label[id] }))} value={tab} label={t("Mods")} onSelect={choose} buttons={["lb", "rb"]} showAll />}
        <div className="texture-manager-rows">
          {view?.kind === "files"
            ? <ModFilePicker key={view.mod.id} gameId={game.id} mod={view.mod} signIn={account.user ? undefined : account.signInRow} blocked={blocked}
              active={active} onPick={(file) => pick(view.mod, file)} onClose={back} />
            : <PanelList key={view ? view.kind : tab} embedded title={title} rows={rows} themedScroll active={active}
              initialId={view ? undefined : lastMod.current} onClose={view ? back : onClose} />}
        </div>
      </motion.section>
    </motion.div>
    {picking && <FolderPicker mode="file" cancelDirect title={t("Choose the mod's archive")} onDone={(path) => {
      setPicking(false);
      if (path) void work(async () => {
        const answer = await installLocalMod(game.id, path, accepted.current);
        if (answer.kind === "chooseTarget") setView({ kind: "place", key: answer.key });
      });
    }} />}
    {account.page}
    {page && <NexusPage run={(request) => openModPage(request, game.id, page.mod, page.file, accepted.current).then((started) => {
      if (started) { setView(null); setTab("installed"); }
    })} onClose={(error) => {
      setPage(undefined);
      if (error) toast(errorText(error), "warn", "installs", game.id);
    }} />}
  </>;
}
