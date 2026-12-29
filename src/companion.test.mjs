import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import { test } from "node:test";
import { companionStrings } from "./locales/companion.ts";

const folder = new URL("./companion/", import.meta.url);
const files = readdirSync(folder).filter((name) => /\.tsx?$/.test(name)).map((name) => [name, readFileSync(new URL(name, folder), "utf8")]);

test("the phone's page imports React, zustand and its own files only", () => {
  const allowed = new Set(["react", "react-dom/client", "zustand", "../locales/companion"]);
  for (const [name, code] of files) {
    for (const [line, from] of code.matchAll(/^import .*?"([^"]+)";$/gm)) {
      assert.ok(allowed.has(from) || from.startsWith("./") || line.startsWith("import type "), `${name}: ${line}`);
    }
  }
});

test("every phrase of the phone's page is in its own table", () => {
  const known = companionStrings.it;
  const phrases = files.flatMap(([name, code]) => [
    ...[...code.matchAll(/\bt\("([^"]+)"/g)].map((match) => [name, match[1]]),
    // Phrases handed to t() by another name: whole sentences.
    ...[...code.matchAll(/"([A-Z][^"]+\.)"/g)].map((match) => [name, match[1]]),
  ]);
  assert.ok(phrases.length > 50);
  assert.deepEqual(phrases.filter(([, phrase]) => !known[phrase]), []);
});
