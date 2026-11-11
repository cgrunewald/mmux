# shot-feed

Each machine labelled `cam` captures a screenshot every `every_s` seconds into a fleet blob; a Mac
panel shows a live feed. The reference app for fleet blobs (docs/apps.md §16): bytes stay on the
machine that wrote them, the panel's `<img>` URLs work anyway.

```text
 cam (every machine labelled cam)
   screencapture -x (macOS) | a generated PNG (no screen) ─► app.blobs.put({path}) ─► sha256-…, on this machine
   pin "feed" (newest `keep`), unpin older ones (they go after [blobs] ttl)
   signal shots.new {id, node, ts} ─► mac
 Mac panel "Shots"
   mmux.app.subscribe("shots.new") + mmux.app.request("cam", "shots.list") on open
   <img src="mmux-app://shot-feed/_blob/<id>"> ─► the Mac's mmuxd fetches it from the holder, checks the hash, caches it
```

| file | what |
| --- | --- |
| `app.toml` | role `cam` (`every = true`, `label:cam`), `grants = ["blobs"]`, `[blobs] quota_mb = 256, ttl = "1d"`, talk, panel, `[config] every_s, keep` |
| `cam.mjs` | the service: the capture loop, serves `shots.list` |
| `lib.mjs` | a PNG without a screen, the feed (what to unpin), one shot (`shoot`) |
| `web/index.html`, `web/feed.js` | the panel: a grid of shots, newest first, node + time |
| `vendor/mmux-app-sdk.mjs` | the TypeScript SDK, vendored |
| `test/` | `node --test apps/shot-feed/test/*.test.mjs` (not shipped: `.mmuxignore`) |

## Setup

```sh
mmux fleet label <machine> cam
mmux apps install apps/shot-feed      # consent shows: blobs: up to 256 MB per machine · unpinned blobs kept 1d
mmux blobs ls --app shot-feed         # this machine's shots
```

On macOS the first `screencapture` needs Screen Recording permission for the process running
mmuxd; without it (or with `SHOT_FEED_FAKE=1` in the role's env) the cam sends generated PNGs.
`shots.list` answers from one cam instance (the bus picks one), so a panel opened late fills with
that machine's newest shots; new ones from every machine arrive as signals.
