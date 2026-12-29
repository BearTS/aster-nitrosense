import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { stripTypeScriptTypes } from "node:module";
import test from "node:test";
import { runInNewContext } from "node:vm";

const code = readFileSync(new URL("./transfers.ts", import.meta.url), "utf8");
const from = code.indexOf("export function nextTransfer(");
const next = runInNewContext(stripTypeScriptTypes(code.slice(from + "export ".length, code.indexOf("\n}\n", from) + 3)) + "\nnextTransfer");
const row = (id, state, queuePosition) => ({ id, state, queuePosition });
const list = (...rows) => Object.fromEntries(rows.map((entry) => [entry.id, entry]));

test("only a waiting download that isn't first can go before the others", () => {
  const installs = list(row("opencat:c", "pending", 2), row("opencat:b", "pending", 1), row("opencat:a", "downloading"), row("epic:x", "pending", 1));
  assert.equal(next(installs, "opencat:c"), "opencat:b");
  assert.equal(next(installs, "opencat:b"), undefined);
  assert.equal(next(installs, "opencat:a"), undefined);
  assert.equal(next(installs, "epic:x"), undefined);
});
