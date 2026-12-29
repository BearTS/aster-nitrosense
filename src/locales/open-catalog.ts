import type { Catalog } from "../i18n";

const entries = [
  ["Open catalog", "Catalogo libero", "Catalogue libre", "Freier Katalog", "Catálogo libre", "Открытый каталог"],
  ["Reading the game list…", "Lettura dell'elenco dei giochi…", "Lecture de la liste des jeux…", "Spieleliste wird gelesen…", "Leyendo la lista de juegos…", "Чтение списка игр…"],
  ["Updates available", "Aggiornamenti disponibili", "Mises à jour disponibles", "Updates verfügbar", "Actualizaciones disponibles", "Доступны обновления"],
  ["Updating…", "Aggiornamento…", "Mise à jour…", "Wird aktualisiert…", "Actualizando…", "Обновление…"],
  ["Official site", "Sito ufficiale", "Site officiel", "Offizielle Website", "Sitio oficial", "Официальный сайт"],
  ["Couldn't reach the game list", "Impossibile raggiungere l'elenco dei giochi", "Impossible d’accéder à la liste des jeux", "Die Spieleliste ist nicht erreichbar", "No se pudo acceder a la lista de juegos", "Не удалось получить список игр"],
  ["The game list isn't signed by the catalog's maintainers, so it wasn't used", "L'elenco dei giochi non è firmato da chi cura il catalogo, quindi non è stato usato", "La liste des jeux n’est pas signée par les responsables du catalogue ; elle n’a donc pas été utilisée", "Die Spieleliste ist nicht von den Betreuern des Katalogs signiert und wurde daher nicht verwendet", "La lista de juegos no está firmada por los responsables del catálogo, así que no se ha usado", "Список игр не подписан составителями каталога, поэтому он не использован"],
  ["The game list can't be read. Update Aster and try again", "L'elenco dei giochi non è leggibile. Aggiorna Aster e riprova", "La liste des jeux est illisible. Mettez Aster à jour et réessayez", "Die Spieleliste kann nicht gelesen werden. Aktualisiere Aster und versuche es erneut", "No se puede leer la lista de juegos. Actualiza Aster e inténtalo de nuevo", "Не удаётся прочитать список игр. Обновите Aster и повторите попытку"],
  ["Choose the game's program to finish the installation", "Scegli il programma del gioco per completare l'installazione", "Choisissez le programme du jeu pour terminer l’installation", "Wähle das Programm des Spiels, um die Installation abzuschließen", "Elige el programa del juego para terminar la instalación", "Выберите программу игры, чтобы завершить установку"],
  ["Could not write to the game folder", "Impossibile scrivere nella cartella del gioco", "Impossible d’écrire dans le dossier du jeu", "In den Spieleordner konnte nicht geschrieben werden", "No se pudo escribir en la carpeta del juego", "Не удалось записать в папку игры"],
  ["This game's folder has files Aster didn't put there", "La cartella di questo gioco contiene file che non ha messo Aster", "Le dossier de ce jeu contient des fichiers qu’Aster n’y a pas mis", "Der Ordner dieses Spiels enthält Dateien, die nicht von Aster stammen", "La carpeta de este juego contiene archivos que Aster no puso ahí", "В папке этой игры есть файлы, которые поместил туда не Aster"],
  ["There is no Windows program in this download", "In questo download non c'è un programma per Windows", "Ce téléchargement ne contient aucun programme Windows", "Dieser Download enthält kein Windows-Programm", "Esta descarga no contiene ningún programa de Windows", "В этой загрузке нет программы для Windows"],
  ["Wait for the update to finish, or cancel it", "Aspetta la fine dell'aggiornamento o annullalo", "Attendez la fin de la mise à jour ou annulez-la", "Warte, bis das Update fertig ist, oder brich es ab", "Espera a que termine la actualización o cancélala", "Дождитесь окончания обновления или отмените его"],
] as const;

export const openCatalogStrings: Record<string, Catalog> = Object.fromEntries(
  ["it", "fr", "de", "es", "ru"].map((language, index) => [
    language,
    Object.fromEntries(entries.map(([source, ...translations]) => [source, translations[index]])),
  ]),
);
