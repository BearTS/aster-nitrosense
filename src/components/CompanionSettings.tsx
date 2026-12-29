import { useEffect, useState } from "react";
import { enableCompanion, onCompanionChanged, readCompanion, removePhone, useCompanionStatus, type CompanionStatus } from "../companion";
import { errorText, locale, t } from "../i18n";
import { toast } from "../store";
import { PanelList, type PanelRow } from "../ui";
import { CompanionPairing } from "./CompanionPairing";
import { PanelRowAction } from "./PanelList";
import { SettingsContext } from "./SettingsContext";
import "./companion.css";

const problems: Record<NonNullable<CompanionStatus["problem"]>, string> = {
  publicNetwork: "Off for now: Windows treats this network as public. Set it to private in Internet connection if it is your home network.",
  firewall: "Windows Firewall keeps phones out. Aster needs your permission to add its rule.",
  portInUse: "Another program is using port 47820. Close it, and the companion starts by itself.",
  noAddress: "The chosen address is not on this PC any more. Choose another one.",
};

const day = (at: number) => new Date(at).toLocaleDateString(locale(), { day: "numeric", month: "long", year: "numeric" });

export function CompanionSettings({ onClose }: { onClose: () => void }) {
  const { status, busy } = useCompanionStatus();
  const [pairing, setPairing] = useState(false);
  const [removing, setRemoving] = useState<string>();
  const failed = (error: unknown) => toast(errorText(error), "warn");
  useEffect(() => {
    void readCompanion().catch(failed);
    return onCompanionChanged();
  }, []);

  const problem = status?.problem;
  const addresses = [...new Set([...(status?.address ? [status.address] : []), ...(status?.addresses ?? [])])];
  const rows: PanelRow[] = !status ? [] : [
    { id: "companion-on", label: t("Phone companion"), detail: status.on && !problem && status.url ? status.url : undefined, checked: status.on, disabled: busy,
      value: <span aria-hidden="true" className={`switch${status.on ? " on" : ""}`}><span /></span>, run: () => void enableCompanion(!status.on).catch(failed) },
    ...(problem === "firewall" ? [{ id: "companion-firewall", label: status.on ? t("Allow it in Windows Firewall") : t("Remove the rule from Windows Firewall"), disabled: busy,
      detail: t("Windows asks for your permission."), run: () => void enableCompanion(status.on).catch(failed) }] : []),
    ...(status.on && addresses.length ? [{ id: "companion-address", label: t("Network address"), disabled: busy, choice: {
      value: status.address ?? addresses[0], options: addresses.map((address) => ({ id: address, label: address })),
      onSelect: (address: string) => void enableCompanion(true, address).catch(failed),
    } }] : []),
    ...(status.on ? [{ id: "companion-pair", label: t("Pair a phone"), disabled: busy || !status.url, run: () => setPairing(true) }] : []),
    ...status.devices.map((device, index): PanelRow => ({
      id: "companion-phone-" + device.id, label: device.name || t("Phone"), sectionTitle: index ? undefined : t("Paired phones"),
      detail: t("Paired on {date} · last here on {seen}", { date: day(device.pairedAt), seen: day(device.seenAt) }),
      value: <PanelRowAction label={removing === device.id ? t("Remove this phone?") : t("Remove")} />,
      // Pressed twice: a phone taken off by mistake has to be paired again.
      run: () => {
        if (removing !== device.id) return setRemoving(device.id);
        setRemoving(undefined);
        void removePhone(device.id).catch(failed);
      },
    })),
  ];
  return <>
    <PanelList title={t("Phone companion")} rows={rows} themedScroll active={!pairing} onClose={onClose} onFocusRow={(id) => { if (id !== "companion-phone-" + removing) setRemoving(undefined); }}
      context={(item) => <SettingsContext item={{ id: item.id, label: item.label }} />}>
      <div className="aster-panel-heading companion-notes">
        <p>{t("See your library from the phone's browser, start installs and follow them. A phone can't start games, uninstall them or change settings.")}</p>
        <p>{t("The connection is not encrypted: someone who can read this network's traffic could copy a phone's access. On a network you share, use a VPN such as Tailscale and choose its address here.")}</p>
        {problem && (status.on || problem === "firewall") && <p role="status"><strong>{status.on ? t(problems[problem]) : t("The rule for the companion is still in Windows Firewall.")}</strong></p>}
      </div>
    </PanelList>
    {pairing && <CompanionPairing onClose={() => { setPairing(false); void readCompanion().catch(failed); }} />}
  </>;
}
