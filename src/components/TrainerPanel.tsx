import { motion, useIsPresent, useReducedMotion } from "motion/react";
import { useEffect, useState } from "react";
import { errorText, t } from "../i18n";
import { toast } from "../store";
import { downloadTrainer, enableTrainer, searchTrainers, setTrainer, useTrainer, type TrainerMatch } from "../trainers";
import type { Game } from "../types";
import { AsterIcon } from "./AsterIcon";
import { AsterLoader } from "./AsterLoader";
import { backdropDismiss } from "./backdropDismiss";
import { FolderPicker } from "./FolderPicker";
import { PanelList, PanelRowAction, type PanelRow } from "./PanelList";
import "./curtain-backdrop.css";

/** A game's trainer: FLiNG's for its title, or a program the player has, and whether it starts with the game. */
export function TrainerPanel({ game, onClose }: { game: Game; onClose: () => void }) {
  const status = useTrainer(game);
  const [matches, setMatches] = useState<TrainerMatch[]>();
  const [issue, setIssue] = useState("");
  const [busy, setBusy] = useState("");
  const [picking, setPicking] = useState(false);
  const reduced = useReducedMotion();
  const present = useIsPresent();
  const allowed = !!status?.allowed;
  const trainer = status?.trainer;

  const search = () => {
    setIssue("");
    setMatches(undefined);
    searchTrainers(game.id).then(setMatches, (error) => setIssue(errorText(error)));
  };
  useEffect(() => { if (allowed) search(); }, [allowed, game.id]); // eslint-disable-line react-hooks/exhaustive-deps

  const work = async (id: string, run: () => Promise<void>) => {
    if (busy) return;
    setBusy(id);
    try { await run(); } catch (error) { toast(errorText(error), "warn", "system", game.id); } finally { setBusy(""); }
  };
  const found = (): PanelRow[] => {
    const sectionTitle = t("On FLiNG's site");
    if (issue) return [{ id: "issue", sectionTitle, label: issue, value: <PanelRowAction label={t("Try again")} />, hint: "Try again", run: search }];
    if (!matches) return [{ id: "searching", sectionTitle, label: t("Searching…"), leading: <AsterLoader size="1.2em" delay={0} />, readOnly: true }];
    if (!matches.length) return [{ id: "nothing", sectionTitle, label: t("No trainer for this game"), readOnly: true }];
    return matches.map((match, index) => ({
      id: match.url, sectionTitle: index ? undefined : sectionTitle, label: match.title, leading: <AsterIcon name="download" />, hint: "Download",
      detail: match.exact ? t("Same title as the game") : t("A similar title: check that it is the same game"),
      value: busy === match.url ? <AsterLoader size="1.2em" delay={0} /> : <PanelRowAction label={t("Download")} />,
      run: () => void work(match.url, () => downloadTrainer(game.id, match.url)),
    }));
  };
  const rows: PanelRow[] = !status ? [] : [
    ...(allowed ? [] : [{ id: "refused", label: status.reason === "antiCheat" ? t("This game has an anti-cheat: trainers aren't offered for it") : t("Aster can't tell whether this game has an anti-cheat: trainers aren't offered for it"),
      leading: <AsterIcon name="hidden" />, readOnly: true }]),
    ...(trainer ? [
      ...(allowed && trainer.changed ? [{ id: "confirm", label: t("The trainer's file has changed"), detail: trainer.path, leading: <AsterIcon name="restore" />, hint: "Confirm",
        value: <PanelRowAction label={t("Use this file")} />, run: () => void work("confirm", () => setTrainer(game.id, trainer.path)) }]
        : allowed ? [{ id: "launch", label: t("Launch with trainer"), leading: <AsterIcon name="play" />, checked: trainer.enabled, hint: "Change",
          detail: [trainer.name, !trainer.fits && t("Its name doesn't mention this game")].filter(Boolean).join(" · "),
          value: <span className={`switch${trainer.enabled ? " on" : ""}`} aria-hidden="true"><span /></span>,
          run: () => void work("launch", () => enableTrainer(game.id, !trainer.enabled)) }] : []),
      ...(allowed && trainer.gameVersion ? [{ id: "version", label: t("Made for these versions of the game"), value: trainer.gameVersion, readOnly: true }] : []),
      { id: "remove", label: t("Remove this trainer"), detail: trainer.name, leading: <AsterIcon name="trash" />, hint: "Remove", run: () => void work("remove", () => setTrainer(game.id, null)) },
    ] : []),
    ...(allowed ? [
      { id: "choose", label: trainer ? t("Choose another file") : t("Choose a trainer you have"), leading: <AsterIcon name="addGame" />, hint: "Choose", run: () => setPicking(true) },
      ...found(),
      { id: "note", label: t("Trainers are unofficial programs. Aster doesn't check them, and your antivirus may block them."), readOnly: true },
    ] : []),
  ];
  const title = t("Trainer");
  return <>
    <motion.div className="curtain-backdrop-overlay texture-manager-overlay" {...backdropDismiss(onClose)} inert={!present}
      initial={{ opacity: 0 }} animate={{ opacity: 1 }} exit={{ opacity: 0 }} transition={{ duration: reduced ? .12 : .2 }}>
      <motion.section className="curtain-backdrop-popin texture-manager-popin" role="dialog" aria-modal="true" aria-label={title} aria-busy={!!busy}
        initial={reduced ? false : { scale: .97 }} animate={{ scale: 1 }} transition={{ duration: .24, ease: [.2, .78, .26, 1] }}>
        <header className="texture-manager-title"><h2>{title}</h2></header>
        <div className="texture-manager-rows">
          <PanelList embedded title={title} rows={rows} themedScroll active={present && !picking} onClose={onClose} />
        </div>
      </motion.section>
    </motion.div>
    {picking && <FolderPicker mode="file" fileExtension=".exe" cancelDirect title={t("Choose the trainer")} onDone={(path) => {
      setPicking(false);
      if (path) void work("choose", () => setTrainer(game.id, path));
    }} />}
  </>;
}
