import { AnimatePresence, motion, useIsPresent, useReducedMotion } from "motion/react";
import { useEffect, useId, useRef, useState } from "react";
import { api } from "../api";
import { errorText, t } from "../i18n";
import { Layer, useInput } from "../input";
import { ease, screenEntryDuration } from "../motion";
import { useSurfaceDialog } from "../surface";
import { managedProgramChoices, type ProgramChoice } from "../transfers";
import type { Game } from "../types";
import { AsterIcon } from "./AsterIcon";
import { AsterLoader } from "./AsterLoader";
import { backdropDismiss } from "./backdropDismiss";
import { FolderPicker } from "./FolderPicker";
import { HintBar } from "./Hints";
import { PanelList, type PanelRow } from "./PanelList";
import { SettingsShortcutIcon } from "./SettingsShortcutIcon";
import "./action-confirmation.css";
import "./store-install-dialog.css";

/** Which program starts a game that is downloaded and unpacked, when Aster can't tell by itself. */
export function ProgramPicker({ game, onClose, onChoose }: { game: Game; onClose: () => void; onChoose: (program: string) => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const layer = useRef<HTMLDivElement>(null);
  const titleId = useId();
  const gameId = useId();
  const settled = useRef(false);
  const present = useIsPresent();
  const reduced = useReducedMotion();
  const [choices, setChoices] = useState<ProgramChoice[]>();
  const [folder, setFolder] = useState<string | null>(null);
  const [browsing, setBrowsing] = useState(false);
  const [error, setError] = useState<string>();

  useSurfaceDialog(dialog);
  // Keep the page behind from receiving input during the fade out.
  useInput(() => "silent", Layer.modal, !present);

  useEffect(() => {
    let live = true;
    void managedProgramChoices(game.id).then((list) => {
      if (live) setChoices([...list].sort((a, b) => Number(b.recommended) - Number(a.recommended)));
    }, (reason) => { if (live) { setChoices([]); setError(errorText(reason)); } });
    void api.installProgramFolder(game.id).then((path) => { if (live) setFolder(path); }, () => {});
    return () => { live = false; };
  }, [game.id]);

  const finish = (action: () => void) => {
    if (!present || settled.current) return;
    settled.current = true;
    action();
  };
  const close = () => finish(onClose);
  const choose = (program: string) => finish(() => { onClose(); onChoose(program); });

  const rows: PanelRow[] = (choices ?? []).map((choice) => ({
    id: `program:${choice.path}`, label: choice.name, detail: <span title={choice.path}>{choice.path}</span>,
    leading: <AsterIcon name="gamepad" />, value: choice.recommended ? t("Recommended") : undefined,
    hint: "Select", run: () => choose(choice.path),
  }));
  if (choices && folder) rows.push({
    id: "program-browse", label: t("Browse files"), leading: <SettingsShortcutIcon id="install-location" />, hint: "Open", run: () => setBrowsing(true),
  });
  const title = t("Choose the game's program");
  const active = present && !browsing;
  return <dialog ref={dialog} className="action-confirm store-install-dialog" aria-labelledby={titleId} aria-describedby={gameId}
    onCancel={(event) => {
      event.preventDefault();
      if (browsing) setBrowsing(false);
      else close();
    }}>
    <motion.div ref={layer} className="action-confirm-layer" initial={{ opacity: 0 }} animate={{ opacity: 1 }} exit={{ opacity: 0 }}
      transition={{ duration: reduced ? 0 : screenEntryDuration, ease }}>
      <div className="keyflow store-install-scrim" {...backdropDismiss(() => { if (active) close(); })}>
        <div className="keyflow-card account-card account-card-compact store-install-card" inert={!active} aria-busy={!choices || undefined} tabIndex={-1}>
          <header>
            <h2 className="keyflow-title" id={titleId}>{title}</h2>
            <p className="keyflow-intro" id={gameId}>{game.name}</p>
          </header>
          {(error || choices?.length === 0) && <p className="keyflow-error" role="alert">{error ?? t("Aster found no program in this game's folder")}</p>}
          <PanelList title={title} rows={rows} active={active} settingsRows syncFocus embedded onClose={close} backLabel="Cancel">
            {!choices && <AsterLoader variant="block" className="store-install-waiting" />}
          </PanelList>
        </div>
      </div>
      <HintBar />
      <AnimatePresence>
        {browsing && present && <FolderPicker key="program" mode="executable" cancelDirect portalHost={layer.current ?? undefined}
          title={title} initial={folder} onDone={(path) => { setBrowsing(false); if (path) choose(path); }} />}
      </AnimatePresence>
    </motion.div>
  </dialog>;
}
