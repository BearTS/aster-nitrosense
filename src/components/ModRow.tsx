import { t } from "../i18n";
import type { InstalledMod, ModJob, ModSummary } from "../mods";
import { AsterIcon } from "./AsterIcon";
import { Img } from "./Img";
import { PanelRowAction, type PanelRow } from "./PanelList";

const picture = (url: string | null) => <span className="texture-manager-cover" aria-hidden="true">
  <Img srcs={url ? [url] : []} lazy fallback={<AsterIcon name="photo" />} />
</span>;

/** A mod of one of Nexus Mods' lists. */
export const browsedModRow = (mod: ModSummary, run: () => void): PanelRow => ({
  id: `mod:${mod.id}`, label: mod.name, leading: picture(mod.picture), hint: "Open", run,
  detail: [mod.author, mod.summary].filter(Boolean).join(" · ") || undefined, value: <PanelRowAction label={t("Open")} />,
});

/** A mod the game has; its own list changes it. */
export const installedModRow = (mod: InstalledMod, run: () => void): PanelRow => ({
  id: `installed:${mod.key}`, label: mod.name, leading: <AsterIcon name="plug" />, hint: "Open", run,
  detail: mod.version ? t("Version {version}", { version: mod.version }) : undefined, value: mod.enabled ? t("On") : t("Off"),
});

/** A mod on its way, or unpacked and waiting for its place. */
export const modJobRow = (job: ModJob, run: () => void): PanelRow => job.state === "choose"
  ? { id: `job:${job.key}`, label: job.name, leading: <AsterIcon name="download" />, detail: t("Choose where it goes in the game"), value: <PanelRowAction label={t("Choose")} />, hint: "Choose", run }
  : { id: `job:${job.key}`, label: job.name || t("Downloading…"), leading: <AsterIcon name="download" />, readOnly: true, meter: job.percent,
    value: job.state === "unpacking" ? t("Unpacking…") : `${Math.round(job.percent)}%` };
