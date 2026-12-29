import { useEffect, useState } from "react";
import { api } from "../api";
import type { GameDlc } from "../gameLanguages";
import { errorText, t } from "../i18n";
import { toast } from "../store";
import type { Game, SteamContent } from "../types";
import { size } from "../util";
import { AsterIcon } from "./AsterIcon";
import { AsterLoader } from "./AsterLoader";
import type { PanelRow } from "./PanelList";
import { SettingsPopup } from "./SettingsPopup";

/** What Steam installed for a game: build, branch and depots. Read-only. */
export function SteamContentPanel({ game, dlcs, onDlc, onClose }: {
  game: Game; dlcs: GameDlc[]; onDlc?: () => void; onClose: () => void;
}) {
  const [content, setContent] = useState<SteamContent>();
  const [failed, setFailed] = useState<string>();
  useEffect(() => {
    let live = true;
    api.steamContent(game.id).then((value) => { if (live) setContent(value); },
      (error) => { if (live) setFailed(errorText(error)); });
    return () => { live = false; };
  }, [game.id]);

  const dlcName = (id: number) => dlcs.find((dlc) => dlc.id === String(id))?.title ?? `${t("DLC")} ${id}`;
  const rows: PanelRow[] = [
    { id: "build", label: t("Build ID"), readOnly: true,
      value: content || failed ? content?.buildId ?? "—" : <AsterLoader decorative micro /> },
    ...(content?.branch ? [{ id: "branch", label: t("Branch"), readOnly: true, value: content.branch }] : []),
    { id: "verify", label: t("Verify game files"), leading: <AsterIcon name="activity" />, run: () => {
      onClose();
      void api.steamVerifyGame(game.id).catch((error) => toast(errorText(error), "warn"));
    } },
    ...(onDlc ? [{ id: "dlc", label: t("DLC"), leading: <AsterIcon name="collection" />, hint: "Open", run: () => { onClose(); onDlc(); } }] : []),
    ...(content?.depots ?? []).map((depot, n): PanelRow => ({
      id: `depot:${depot.id}`, readOnly: true, sectionTitle: n ? undefined : t("Depots"),
      label: t("Depot {id}", { id: depot.id }), value: size(depot.sizeBytes),
      detail: [t("Manifest {id}", { id: depot.manifest }), ...(depot.dlcAppId ? [dlcName(depot.dlcAppId)] : [])].join(" · "),
    })),
  ];
  return <SettingsPopup label={t("Steam content")} heading={t("Steam content")} intro={game.name} rows={rows} onClose={onClose}>
    {failed && <p className="keyflow-error" role="alert">{failed}</p>}
  </SettingsPopup>;
}
