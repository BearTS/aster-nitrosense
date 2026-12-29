import type { Game } from "./types";

type CatalogMode = { id: string; label: string; games: Game[] };
const RECENT = 30;

/** The filters of the open catalog. `own` gives the library's copy of an installed game. */
export function catalogModes(entries: Game[], updates: string[], own: (game: Game) => Game, order: (a: Game, b: Game) => number): CatalogMode[] {
  const sorted = [...entries].sort(order);
  const pick = (games: Game[]) => games.map(own);
  const recent = sorted.filter((game) => game.releaseDate)
    .sort((a, b) => b.releaseDate!.localeCompare(a.releaseDate!)).slice(0, RECENT);
  const genres = [...new Set(entries.flatMap((game) => game.genres ?? []))].sort((a, b) => a.localeCompare(b));
  const modes: CatalogMode[] = [
    { id: "all", label: "All games", games: pick(sorted) },
    { id: "recent", label: "Recently added", games: pick(recent) },
    { id: "updates", label: "Updates available", games: pick(sorted.filter((game) => updates.includes(game.id))).filter((game) => game.installed) },
    { id: "installed", label: "Installed", games: pick(sorted).filter((game) => game.installed) },
    ...genres.map((genre) => ({ id: `genre:${genre}`, label: genre, games: pick(sorted.filter((game) => game.genres?.includes(genre))) })),
  ];
  // The first one stays even when empty: it says why there is nothing.
  return modes.filter((mode, index) => index === 0 || mode.games.length);
}
