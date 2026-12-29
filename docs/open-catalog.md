# Open catalog

A tab of PC games anyone may share. Aster downloads them, checks them, installs them in `<game folder>\open\<id>` and
adds them to the library.

A game belongs in the index when its licence allows redistribution, or its publisher gives the download away itself.
Other games don't, whatever their source.

## Build

The tab appears only in a build that has both:

- `ASTER_OPEN_CATALOG_URL`: the https address of the index
- `ASTER_OPEN_CATALOG_KEY`: the minisign public key (the `RW…` line)

Sign the index with `minisign -Sm index.json` and publish `index.json.minisig` beside it. An index without a valid
signature is not used. Aster asks for it again after 12 hours and shows the saved copy when offline.

## Index

```json
{
  "version": 1,
  "builtAt": "2026-12-29",
  "items": [{
    "id": "my-game",
    "title": "My Game",
    "summary": "One or two sentences",
    "licence": "GPL-3.0-or-later",
    "homepage": "https://example.org/",
    "origin": "github.com/example",
    "genres": ["Platformer"],
    "cover": "https://example.org/cover.jpg",
    "steamAppId": null,
    "release": {
      "version": "1.0", "date": "2026-12-01", "kind": "archive",
      "size": 123456, "sha256": "…",
      "links": ["https://example.org/my-game.zip"],
      "program": "bin/my-game.exe",
      "keep": ["saves/", "config.ini"]
    }
  }]
}
```

- `id`: lowercase letters, digits and hyphens.
- `links`: https only, all to the same file, tried in order. zip, 7z and rar are unpacked.
- `program`: optional. Without it Aster picks the only likely program, or asks the player.
- `keep`: what an update carries over from the installed version.
- `kind`: only `archive` is offered for now.

An entry that breaks a rule is left out; the others stay.
