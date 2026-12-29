import { useEffect, useState } from "react";
import { api } from "../api";
import { errorText, t } from "../i18n";
import { modFiles, type ModFile, type ModSummary } from "../mods";
import { toast } from "../store";
import { size } from "../util";
import { AsterIcon } from "./AsterIcon";
import { AsterLoader } from "./AsterLoader";
import { PanelList, PanelRowAction, type PanelRow } from "./PanelList";

/** The files of one mod. Without an account only its page can be opened. */
export function ModFilePicker({ gameId, mod, signIn, blocked, active, onPick, onClose }: {
  gameId: string;
  mod: ModSummary;
  /** The row to sign in with, when nobody is signed in. */
  signIn?: PanelRow;
  blocked: boolean;
  active: boolean;
  onPick: (file: ModFile) => void;
  onClose: () => void;
}) {
  const [files, setFiles] = useState<ModFile[]>();
  const [issue, setIssue] = useState("");
  const asks = !signIn && !blocked;
  useEffect(() => {
    if (!asks) return;
    let live = true;
    setIssue("");
    modFiles(gameId, mod.id).then((list) => { if (live) setFiles(list); }, (error) => { if (live) setIssue(errorText(error)); });
    return () => { live = false; };
  }, [asks, gameId, mod.id]);
  const loading = asks && !files && !issue;
  const rows: PanelRow[] = [
    ...(blocked ? [{ id: "blocked", label: t("This game has an anti-cheat: its mods can only be looked at"), leading: <AsterIcon name="hidden" />, readOnly: true }] : []),
    ...(signIn && !blocked ? [signIn] : []),
    ...(issue ? [{ id: "issue", label: issue, readOnly: true }] : []),
    ...(asks && files && !files.length ? [{ id: "empty", label: t("This mod has no files"), readOnly: true }] : []),
    ...(asks ? files ?? [] : []).map((file) => ({
      id: `file:${file.id}`, label: file.name, leading: <AsterIcon name="download" />, hint: "Install", run: () => onPick(file),
      detail: [file.main && t("Main file"), file.version && t("Version {version}", { version: file.version }), size(file.sizeBytes)].filter(Boolean).join(" · "),
      value: <PanelRowAction label={t("Install")} />,
    })),
    { id: "page", label: t("Open the mod's page"), leading: <AsterIcon name="link" />, hint: "Open", run: () => void api.openUrl(mod.url).catch((error) => toast(errorText(error), "warn")),
      detail: t("Mods with their own installer, script extenders and load orders are set up by hand, as the page explains") },
  ];
  return <>
    {loading && <AsterLoader variant="block" size="3rem" delay={200} />}
    <PanelList embedded title={mod.name} rows={rows} themedScroll active={active} onClose={onClose} />
  </>;
}
