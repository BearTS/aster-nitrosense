import { useCallback, useEffect, useMemo } from "react";
import { loadCustomStore, useCustomStores } from "../customStores";
import { gameNameOrder } from "../gameOrder";
import { locale, t } from "../i18n";
import { ownCopy, useStore } from "../store";
import type { Game } from "../types";
import { Browse, type Mode, type Shelf } from "./Browse";

/** The stores added by address, one filter each: what is new first, then everything. */
export function CustomStores({ active }: { active: boolean }) {
  const { stores, catalogs, loading, failed } = useCustomStores();
  const games = useStore((s) => s.games);
  const copies = useStore((s) => s.storeCopies);

  // Read on the first visit; Rust answers from its saved copy unless that is old.
  useEffect(() => {
    if (!active) return;
    for (const store of stores) if (!catalogs[store.id] && !failed[store.id]) void loadCustomStore(store.id);
  }, [active, stores]); // eslint-disable-line react-hooks/exhaustive-deps

  // A game installed from here opens the library's copy, which can play.
  const modes = useMemo<Mode[]>(() => stores.map((store) => {
    const all = (catalogs[store.id]?.games ?? []).map(ownCopy);
    if (!all.length) return { id: store.id, label: store.name, games: [] };
    const dated = (catalogs[store.id]?.games ?? []).filter((game) => game.releaseDate)
      .sort((a, b) => b.releaseDate!.localeCompare(a.releaseDate!)).slice(0, 30).map(ownCopy);
    const sorted = [...all].sort(gameNameOrder(locale()));
    const installed = sorted.filter((game: Game) => game.installed);
    const shelves: Shelf[] = [
      { id: "new", title: "Recently added", games: dated },
      { id: "installed", title: "Installed", games: installed },
      { id: "all", title: "All games", games: sorted },
    ];
    return { id: store.id, label: store.name, shelves: shelves.filter((shelf) => shelf.games.length) };
  }), [stores, catalogs, games, copies]); // eslint-disable-line react-hooks/exhaustive-deps

  const reload = useCallback((id: string) => void loadCustomStore(id, true), []);
  const waiting = stores.some((store) => loading.includes(store.id) && !catalogs[store.id]);
  const problem = stores.map((store) => failed[store.id]).find(Boolean);
  return <Browse active={active} label={t("Custom stores")} own={ownCopy} onReload={reload}
    modes={modes.length ? modes : [{ id: "none", label: "Custom stores", games: [] }]}
    emptyText={waiting ? t("Reading the store…") : problem ? t(problem) : undefined} />;
}
