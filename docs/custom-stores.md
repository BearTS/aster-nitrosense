# Custom stores

A custom store is a `catalog.json` you host yourself. Aster lists its games beside the other stores, downloads
them, puts them in your emulator's games folder and adds them to the library with the catalog's names and covers.

Only publish and download games you have the right to share, such as homebrew. Aster comes with no store.

## Adding a store

Open **Settings → Library → Custom stores → Add a store** and enter one of these:

- the address of the `catalog.json`;
- the site that has it, such as `https://example.com/store`;
- the GitHub repository that has it, such as `https://github.com/you/your-store`. Aster looks for `catalog.json` at
  the top of the default branch, then in `public`, `data` and `docs`.

Addresses must use `https`. Plain `http` works only for a server on your own PC or home network.

The catalog is kept on disk. Aster asks for it again when it is more than 12 hours old, or when you reload it: **X** on
the store page, or **Reload the catalog** in Settings. If the store cannot be reached, the saved copy stays.

## The catalog

The format is the one [switch-store](https://github.com/DoctorXGR/switch-store) uses, so one file can serve both.

```json
{
  "name": "My homebrew",
  "builtAt": "2026-12-29",
  "count": 1,
  "items": [
    {
      "id": "space-game",
      "title": "Space Game",
      "cover": "covers/space-game.png",
      "date": "2026-12-01",
      "version": "1.0.0",
      "formats": ["NRO"],
      "links": [
        { "url": "files/space-game.nro", "host": "direct", "kind": "game", "mirror": false }
      ]
    }
  ]
}
```

| Field | Use |
| --- | --- |
| `name` | Optional. The store's name in Aster. |
| `id` | A name for the game that never changes. |
| `title` | The game's name. Tags such as `[0100…][v0]` and `NSP` are left out when it is shown. |
| `cover` | Optional. Without one, Aster looks the game up in its own artwork sources. |
| `date`, `version`, `formats` | Optional details. |
| `platform` | Optional, only in Aster. The console, `switch` when it is missing. |
| `links` | Where to download it. Relative addresses start from the catalog. |

Of each link, Aster reads:

| Field | Use |
| --- | --- |
| `url` | The address of the file itself. A page with a download button does not work. |
| `host` | Only `direct` links, or links without a host, are used. |
| `kind` | Only `game` links, or links without a kind, are used. Updates and add-ons are left out. |
| `mirror` | Mirrors are tried after the other links. |
| `sha256`, `size` | Optional, only in Aster. A file with another checksum is refused. |

## Downloads

Switch files can be NSP, XCI, NSZ, XCZ or NRO, alone or in a ZIP, 7z or RAR archive, as long as the emulator opens
that format. Aster checks what the file is by its contents, continues interrupted downloads when the server supports
it, and never replaces a different game with the same name.

The first Switch download also sets up Eden if no Switch emulator is configured. Aster never supplies console keys or
firmware. Dump them from your own console. NRO homebrew usually runs without them.
