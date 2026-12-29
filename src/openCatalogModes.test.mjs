import assert from "node:assert/strict";
import test from "node:test";
import { catalogModes } from "./openCatalogModes.ts";

const game = (id, releaseDate, genres) => ({ id: `opencat:${id}`, name: id, releaseDate, genres, installed: false });
const entries = [game("b", "2026-02-01", ["Puzzle"]), game("a", "2026-01-01", ["Racing", "Puzzle"]), game("c", undefined, undefined)];
const byName = (x, y) => x.name.localeCompare(y.name);
const ids = (modes, id) => modes.find((mode) => mode.id === id)?.games.map((entry) => entry.id);

test("the catalog is filtered by date, state and genre", () => {
  const own = (entry) => entry.id === "opencat:a" ? { ...entry, id: "custom:opencat-a", installed: true } : entry;
  const modes = catalogModes(entries, ["opencat:a"], own, byName);
  assert.deepEqual(modes.map((mode) => mode.id), ["all", "recent", "updates", "installed", "genre:Puzzle", "genre:Racing"]);
  assert.deepEqual(ids(modes, "all"), ["custom:opencat-a", "opencat:b", "opencat:c"]);
  assert.deepEqual(ids(modes, "recent"), ["opencat:b", "custom:opencat-a"]);
  assert.deepEqual(ids(modes, "updates"), ["custom:opencat-a"]);
  assert.deepEqual(ids(modes, "installed"), ["custom:opencat-a"]);
  assert.deepEqual(ids(modes, "genre:Puzzle"), ["custom:opencat-a", "opencat:b"]);
});

test("empty filters stay away, except the first", () => {
  assert.deepEqual(catalogModes([], [], (entry) => entry, byName).map((mode) => mode.id), ["all"]);
  assert.deepEqual(catalogModes([entries[2]], [], (entry) => entry, byName).map((mode) => mode.id), ["all"]);
});
