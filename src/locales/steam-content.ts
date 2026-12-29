import type { Catalog } from "../i18n";

const entries = [
  ["Steam content", "Contenuto di Steam", "Contenu Steam", "Steam-Inhalte", "Contenido de Steam", "Содержимое Steam"],
  ["Build ID", "ID build", "ID de build", "Build-ID", "ID de compilación", "ID сборки"],
  ["Branch", "Ramo", "Branche", "Zweig", "Rama", "Ветка"],
  ["Depots", "Depot", "Dépôts", "Depots", "Depósitos", "Депо"],
  ["Depot {id}", "Depot {id}", "Dépôt {id}", "Depot {id}", "Depósito {id}", "Депо {id}"],
  ["Manifest {id}", "Manifesto {id}", "Manifeste {id}", "Manifest {id}", "Manifiesto {id}", "Манифест {id}"],
  ["Steam's record of this game couldn't be read", "Impossibile leggere i dati di Steam su questo gioco", "Impossible de lire les données de Steam sur ce jeu", "Die Steam-Daten zu diesem Spiel konnten nicht gelesen werden", "No se pudieron leer los datos de Steam sobre este juego", "Не удалось прочитать данные Steam об этой игре"],
] as const;

export const steamContentStrings: Record<string, Catalog> = Object.fromEntries(
  ["it", "fr", "de", "es", "ru"].map((language, index) => [
    language,
    Object.fromEntries(entries.map(([source, ...translations]) => [source, translations[index]])),
  ]),
);
