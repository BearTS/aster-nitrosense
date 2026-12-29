import { useCallback, useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { errorText, t } from "../i18n";
import { Layer, useInput } from "../input";
import { closeNexusPage, nexusAccount, nexusSignIn, nexusSignOut, type NexusUser } from "../mods";
import { toast, useStore } from "../store";
import { AsterIcon } from "./AsterIcon";
import { AsterLoader } from "./AsterLoader";
import { useHints } from "./Hints";
import { PanelRowAction, type PanelRow } from "./PanelList";
import "./amazon-signin.css";

/** A page of Nexus Mods over Aster: `run` opens it and answers when it is done or closed. */
export function NexusPage({ run, onClose }: { run: (request: string) => Promise<unknown>; onClose: (error?: unknown) => void }) {
  const [request] = useState(() => crypto.randomUUID());
  const [closing, setClosing] = useState(false);
  const paused = useStore((state) => state.overlay === "menu");
  const work = useRef(run);
  const finish = useRef(onClose);
  finish.current = onClose;
  useEffect(() => {
    let mounted = true;
    let started = false;
    // Not at once: React's double mount would open two pages.
    queueMicrotask(async () => {
      if (!mounted) return;
      started = true;
      let error: unknown;
      try { await work.current(request); } catch (reason) { error = reason; }
      started = false;
      if (mounted) finish.current(error);
    });
    return () => {
      mounted = false;
      if (started) void closeNexusPage(request).catch(() => {});
    };
  }, [request]);
  const close = () => {
    if (closing) return;
    setClosing(true);
    void closeNexusPage(request).catch(() => setClosing(false));
  };
  useInput((action) => { if (action === "b") close(); return "silent"; }, Layer.update + 1, !paused);
  useHints([["b", "Back"]], Layer.update + 1, !paused);
  return createPortal(<section className="amazon-signin aster-screen-enter" hidden={paused} inert={paused} role="dialog" aria-modal="true" aria-label="Nexus Mods">
    <div className="amazon-signin-loading"><AsterLoader variant="block" label={t("Loading")} /></div>
  </section>, document.querySelector(".app") ?? document.body);
}

/** The account as rows of the Mods panel, and the sign-in page while it is open. */
export function useNexusAccount() {
  const [user, setUser] = useState<NexusUser | null>();
  const [signingIn, setSigningIn] = useState(false);
  const [leaving, setLeaving] = useState(false);
  const refresh = useCallback(() => void nexusAccount().then(setUser, () => setUser(null)), []);
  useEffect(refresh, [refresh]);
  const signIn = () => setSigningIn(true);
  const signInRow: PanelRow = { id: "nexus-sign-in", label: t("Sign in to Nexus Mods"), leading: <AsterIcon name="link" />,
    detail: t("Needed to install mods from here. Aster never sees your password."), value: <PanelRowAction label={t("Sign in")} />, hint: "Sign in", run: signIn };
  const left = user && [user.dailyRemaining != null && t("{n} requests left today", { n: user.dailyRemaining }),
    user.hourlyRemaining != null && t("{n} this hour", { n: user.hourlyRemaining })].filter(Boolean).join(" · ");
  const rows: PanelRow[] = user === undefined ? [] : user ? [{
    id: "nexus-account", label: user.name, leading: <AsterIcon name="link" />, detail: [user.premium ? "Premium" : "", left].filter(Boolean).join(" · ") || undefined,
    value: <PanelRowAction label={leaving ? t("Press again to sign out") : t("Sign out")} />, hint: "Sign out",
    run: () => {
      if (!leaving) return setLeaving(true);
      setLeaving(false);
      nexusSignOut().catch((error) => toast(errorText(error), "warn")).finally(refresh);
    },
  }] : [signInRow];
  const page = signingIn && <NexusPage run={nexusSignIn} onClose={(error) => {
    setSigningIn(false);
    refresh();
    if (error) toast(errorText(error), "warn");
  }} />;
  return { user, rows, signInRow, refresh, page, signingIn };
}
