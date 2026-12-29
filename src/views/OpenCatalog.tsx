import { useCallback, useEffect, useMemo } from "react";
import { gameNameOrder } from "../gameOrder";
import { locale, t } from "../i18n";
import { loadOpenCatalog, useOpenCatalog } from "../openCatalog";
import { catalogModes } from "../openCatalogModes";
import { ownCopy, useStore } from "../store";
import { Browse } from "./Browse";

/** Games anyone may share: open source, freeware and what publishers give away themselves. */
export function OpenCatalog({ active }: { active: boolean }) {
  const { games: entries, updates, loaded, loading, failed } = useOpenCatalog();
  const games = useStore((s) => s.games);
  const copies = useStore((s) => s.storeCopies);

  // Read on the first visit; Rust answers from its saved copy unless that is old.
  useEffect(() => { if (active && !loaded && !failed) void loadOpenCatalog(); }, [active, loaded, failed]);

  // A game installed from here opens the library's copy, which can play.
  const modes = useMemo(() => catalogModes(entries, updates, ownCopy, gameNameOrder(locale())),
    [entries, updates, games, copies]); // eslint-disable-line react-hooks/exhaustive-deps
  const reload = useCallback(() => void loadOpenCatalog(true), []);
  return <Browse active={active} label={t("Open catalog")} own={ownCopy} onReload={reload} modes={modes}
    emptyText={loading ? t("Reading the game list…") : failed ? t(failed) : undefined} />;
}
