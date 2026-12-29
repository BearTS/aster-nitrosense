import { useEffect, useMemo, useRef, useState } from "react";
import qrcode from "qrcode-generator";
import { endPairing, onPairing, pairPhone, useCompanionStatus, type PairingOffer } from "../companion";
import { errorText, t } from "../i18n";
import { Layer } from "../input";
import { sound } from "../sound";
import { toast } from "../store";
import { AccountCard } from "./AccountCard";
import { AsterLoader } from "./AsterLoader";
import { QrFailed } from "./SteamSignIn";
import "./steam-sign-in.css";
import "./companion.css";

/** A QR code for the phone's camera, and six digits for typing. Both work once, for two minutes. */
export function CompanionPairing({ onClose }: { onClose: () => void }) {
  const [offer, setOffer] = useState<PairingOffer | null>(null);
  const [left, setLeft] = useState(0);
  const [error, setError] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  const phones = useCompanionStatus((state) => state.status?.devices.length ?? 0);

  useEffect(() => {
    let live = true;
    setOffer(null);
    setError(null);
    pairPhone().then((made) => {
      if (!live) return endPairing();
      setOffer(made);
      setLeft(made.seconds);
    }, (reason) => { if (live) setError(errorText(reason)); });
    return () => { live = false; endPairing(); };
  }, [attempt]);

  useEffect(() => {
    if (!offer) return;
    const ends = performance.now() + offer.seconds * 1000;
    const timer = window.setInterval(() => setLeft(Math.max(0, Math.ceil((ends - performance.now()) / 1000))), 500);
    return () => window.clearInterval(timer);
  }, [offer?.url]); // eslint-disable-line react-hooks/exhaustive-deps

  const close = useRef(onClose);
  close.current = onClose;
  useEffect(() => onPairing((code) => {
    if (code) return setOffer((shown) => shown && { ...shown, code });
    sound.success();
    toast(t("Phone paired"), "good");
    close.current();
  }), []);

  const qr = useMemo(() => {
    if (!offer) return null;
    const code = qrcode(0, "M");
    code.addData(offer.url);
    code.make();
    return code.createDataURL(6, 16);
  }, [offer?.url]); // eslint-disable-line react-hooks/exhaustive-deps

  const over = !!offer && left === 0;
  const working = offer && !over;
  return <AccountCard className="steam-sign-in companion-pairing" title={t("Pair a phone")}
    intro={t("Scan this code with the phone's camera. The phone must be on the same network as this PC.")}
    inputPriority={Layer.modal + 1} onClose={onClose} selectAction={over || error ? "again" : undefined} initialAction="back"
    actions={[
      ...(over || error ? [{ id: "again", icon: "sync" as const, label: t("Show a new code"), run: () => setAttempt((n) => n + 1) }] : []),
      { id: "back", icon: "back", label: phones ? t("Done") : t("Cancel"), run: onClose },
    ]}>
    <div className="steam-sign-in-code">
      {working && qr ? <img src={qr} alt={t("QR code for the phone")} width={232} height={232} className="steam-sign-in-qr" />
        : over || error ? <QrFailed /> : <AsterLoader decorative variant="block" />}
    </div>
    <p className={"keyflow-intro steam-sign-in-line" + (error ? " steam-sign-in-error" : "")} role={error ? "alert" : "status"}>
      {error ?? (over ? t("This code has expired. Show a new one in Aster.") : working ? t("Or open {address} on the phone and type:", { address: offer.url.split("/#")[0].replace("http://", "") }) : "")}
    </p>
    <p className="companion-pairing-code" aria-hidden={!working}>{working ? `${offer.code.slice(0, 3)} ${offer.code.slice(3)}` : "\u00a0"}</p>
    <p className="keyflow-intro steam-sign-in-note">{working ? t("The code works once, for {n} more seconds.", { n: left }) : "\u00a0"}</p>
  </AccountCard>;
}
