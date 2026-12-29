import { AnimatePresence, motion, useIsPresent, useReducedMotion } from "motion/react";
import { useEffect, useId, useRef, useState } from "react";
import { activityOrigin, type ActivityOrigin } from "../activityFlights";
import { api } from "../api";
import { errorText, t } from "../i18n";
import { Layer, useInput } from "../input";
import { ease, screenEntryDuration } from "../motion";
import { saveSettings, toast, useStore } from "../store";
import { useSurfaceDialog } from "../surface";
import { managedInstallOptions, type ManagedInstallOptions } from "../transfers";
import type { Game, StoreInstallChoice } from "../types";
import { size } from "../util";
import { AsterIcon } from "./AsterIcon";
import { AsterLoader } from "./AsterLoader";
import { backdropDismiss } from "./backdropDismiss";
import { FolderPicker } from "./FolderPicker";
import { HintBar } from "./Hints";
import { Img } from "./Img";
import { PanelList, type PanelRow } from "./PanelList";
import { SettingsShortcutIcon } from "./SettingsShortcutIcon";
import "./action-confirmation.css";
import "./store-install-dialog.css";

/** Kept free on top of the download, as the engine does (src-tauri/src/transfers/download.rs). */
const SPARE = 256 * 1024 ** 2;

/** Where a game Aster downloads itself goes, asked before it starts. */
export function CatalogInstallDialog({ game, onClose, onInstall }: { game: Game; onClose: () => void; onInstall: (choice: StoreInstallChoice, origin?: ActivityOrigin) => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const layer = useRef<HTMLDivElement>(null);
  const titleId = useId();
  const gameId = useId();
  const settled = useRef(false);
  const freeRequest = useRef(0);
  const present = useIsPresent();
  const reduced = useReducedMotion();
  const [options, setOptions] = useState<ManagedInstallOptions>();
  const [location, setLocation] = useState("");
  const [free, setFree] = useState<number | null | undefined>();
  const [browsing, setBrowsing] = useState(false);

  useSurfaceDialog(dialog);
  // Keep the page behind from receiving input during the fade out.
  useInput(() => "silent", Layer.modal, !present);

  const finish = (action: () => void) => {
    if (!present || settled.current) return;
    settled.current = true;
    freeRequest.current += 1;
    action();
  };
  const close = () => finish(onClose);

  useEffect(() => {
    let live = true;
    managedInstallOptions(game.id).then((result) => {
      if (!live || settled.current) return;
      setOptions(result);
      setLocation(result.location);
      setFree(result.freeBytes ?? null);
    }, (error) => {
      if (!live || settled.current) return;
      toast(errorText(error), "warn", "installs", game.id);
      close();
    });
    return () => { live = false; freeRequest.current += 1; };
  }, [game.id]);

  const choose = (path: string | null) => {
    setBrowsing(false);
    if (!path || path === location) return;
    setLocation(path);
    setFree(undefined);
    const request = ++freeRequest.current;
    const resolveSpace = (bytes: number | null) => { if (request === freeRequest.current) setFree(bytes); };
    void api.installLocationSpace(path).then(resolveSpace, () => resolveSpace(null));
  };
  const short = !!options && free != null && free < options.sizeBytes + SPARE;
  const canInstall = !!options && !short && free !== undefined;
  const install = () => {
    if (!canInstall) return;
    const origin = activityOrigin(layer.current?.querySelector('button[data-guide-target="row-install-start"]'));
    finish(() => {
      // The folder is suggested again for the next install, as the stores' dialog does.
      const settings = useStore.getState().settings;
      if (!options.locationLocked && settings && settings.aster?.installFolder !== location) void saveSettings({ aster: { ...settings.aster, installFolder: location } });
      onClose();
      onInstall(options.locationLocked ? {} : { location }, origin);
    });
  };
  const rows: PanelRow[] = options ? [
    {
      id: "install-location", label: t("Install location"), leading: <SettingsShortcutIcon id="install-location" />,
      detail: <span title={location}>{location}</span>,
      value: free === undefined ? <AsterLoader decorative micro /> : free === null ? undefined : t("{size} free", { size: size(free) }),
      ...(options.locationLocked ? { readOnly: true } : { hint: "Open", run: () => setBrowsing(true) }),
    },
    {
      id: "install-start", label: t("Install"), leading: <SettingsShortcutIcon id="install-start" />,
      value: size(options.sizeBytes), disabled: !canInstall, hint: "Install", run: install,
    },
  ] : [];
  const title = t("Install options");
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
        <div className="keyflow-card account-card account-card-compact store-install-card" inert={!active} aria-busy={!options || undefined} tabIndex={-1}>
          <header className="store-install-heading">
            <div className="store-install-art" aria-hidden="true">
              <Img srcs={game.art.cover} cacheLocalCover fallback={<AsterIcon name="gamepad" />} />
            </div>
            <div>
              <h2 className="keyflow-title" id={titleId}>{title}</h2>
              <p className="keyflow-intro" id={gameId}>{game.name}{options?.version ? ` · ${t("Version {version}", { version: options.version })}` : ""}</p>
            </div>
          </header>
          {short && <p className="keyflow-error" role="alert">
            {options.locationLocked ? t("Not enough free space for this game") : t("There isn't enough free space in the chosen folder for this game. Choose a folder on another drive.")}
          </p>}
          <PanelList title={title} rows={rows} active={active} settingsRows syncFocus embedded
            initialId={options?.locationLocked ? "install-start" : "install-location"} onClose={close} backLabel="Cancel">
            {!options && <AsterLoader variant="block" className="store-install-waiting" />}
          </PanelList>
        </div>
      </div>
      <HintBar />
      <AnimatePresence>
        {browsing && present && <FolderPicker key="install-location" cancelDirect portalHost={layer.current ?? undefined}
          title={t("Choose install location")} initial={location}
          footerNote={t("The game goes in a folder of its own inside the one you choose.")} onDone={choose} />}
      </AnimatePresence>
    </motion.div>
  </dialog>;
}
