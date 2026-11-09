# Skins: on, off, removed (mmux herdr enable/disable/toggle/rm/restore/trash)

Source of truth: docs/herdr.md §9. Code: `crates/mmux-herdr/src/skins.rs` (store, grouping, hidden set, trash),
`crates/mmux-cli/src/herdr/skins.rs` (verbs), `crates/mmux-ffi/src/herdr.rs` `on_skins` (app).

## What a skin is

| skin | from | name |
| --- | --- | --- |
| a bundle in `.state/approvals.json` | `add`, `import`, or grandfathering (layout + the mods it names) | the bundle's name (its one layout, or `--as`) |
| a layout no bundle lists | hand-made, or mmux's seeded `mmux` (first-party) | the layout |

Owns: its layouts, its mods, its themes + `themes/<layout>.json`.

## Flip it

```bash
mmux herdr list                      # ● on ○ off * showing + status
mmux herdr disable pixel-hq          # off; showing → mmux's own UI
mmux herdr enable pixel-hq --use     # on + show
mmux herdr toggle pixel-hq
mmux herdr list --json | jq '.skins[] | {name, enabled, showing, status}'
```

Palette (app): `herdr disable <skin>`, `herdr enable <skin>`, `herdr toggle <skin>`. The palette lists every
installed skin: on → `herdr layout <layout>` + `herdr disable <skin>`; off → `herdr enable <skin>` only.

## What "off" does

1. Layouts: refused by `use`, `herdr layout`, the app at start; left out of herdr's `layouts()`.
2. Mods: the engine does not open them (no top-level code, no `init`). A mod an enabled skin also uses still loads.
3. Themes: `theme` refuses them; a pick of one is dropped when the skin goes off.
4. Approvals: untouched. On again = same approval while files hash the same.
5. `check` still checks it (it runs on a copy without `.state/`).

## Remove / restore

```bash
mmux herdr rm board                  # prints "- path" (goes) and "kept path (why)", asks [y/N]
mmux herdr rm board --yes            # no terminal: required (else exit 3, nothing moved)
mmux herdr rm board --yes --purge    # delete, no trash
mmux herdr trash                     # skin, UTC stamp, paths, folder
mmux herdr restore board             # latest copy back + approval record
mmux herdr trash --empty --yes
```

- Kept (reported with the reason): a mod/theme another installed skin uses (layout JSON names it, its JS names
  `"name"` or imports a file of it); mmux's seeded mods. Kept mods move to the skin that uses them, at their
  approved hash.
- Goes: `layouts/<l>.*`, `layouts/.state/<l>.json`, `mods/<m>/`, `.state/storage/<m>-*.json`, `themes/<t>.json`;
  plus its approval record, on/off entry, and a `picks.json` layout/theme pointing at it.
- Key sections: its `layout:<l>` sections leave `keys.json` / `keys.macos.json` (listed as `- keys.json [layout:l]`;
  rest of the file byte-for-byte), kept in the manifest's `keys`; `restore` appends them back; `--purge` drops them.
  A section of that name you wrote since is kept and reported (`key section not put back`).
- Restore refuses when a path already exists in the home. Edited files after restore → `mmux herdr approve <skin>`.

## Exit codes

| code | when |
| --- | --- |
| 0 | done (also "already on/off") |
| 1 | unknown skin, `rm mmux`, restore conflict / nothing in the trash, `use`/`theme` of something off |
| 3 | `rm` / `trash --empty` refused: no terminal and no `--yes` (or the person said no) |

## Files

```text
<home>/.state/skins.json     {"version": 1, "disabled": {"<skin>": {"at": <unix s>}}}   absent = all on
<home>/.state/skins.json.lock   held during a write (stale after 10 s)
<home>/.trash/<skin>-<YYYYMMDDTHHMMSSZ>/skin.json   manifest: files, kept, approval, enabled, keys
```
