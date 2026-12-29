import type { Catalog } from "../i18n";
import { companionStrings } from "../locales/companion";

// The app's own i18n brings every string of Aster with it. A phone gets this page's table alone.
const base = navigator.language.toLowerCase().split("-")[0];
const catalog: Catalog = companionStrings[base] ?? {};
export const locale = base in companionStrings ? navigator.language : "en-US";
document.documentElement.lang = base in companionStrings ? base : "en";

export function t(text: string, vars?: Record<string, string | number>): string {
  const entry = catalog[text] ?? text;
  const phrase = typeof entry === "string" ? entry : entry.other;
  return phrase.replace(/\{(\w+)\}/g, (all, name: string) => name in (vars ?? {}) ? String(vars![name]) : all);
}
