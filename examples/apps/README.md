# Mini apps

Run Node 22.18+ on each eligible machine. Set up a [fleet](../../docs/apps.md) with a Mac controller and a routed mesh first. Run these commands on the Mac from the repository root, review each placement and grant, then accept the desired plan.

```fish
mmux apps install ./examples/apps/pinboard
mmux app 'open app:pinboard/canvas --split right'
mmux apps install ./examples/apps/sonar
mmux app 'open app:sonar/map --split right'
mmux apps install ./examples/apps/parcel
mmux app 'open app:parcel/inbox --split right'
```

Each singleton prefers a machine labelled `always-on`. Pinboard and Parcel keep their authoritative data on that machine. Back it up before moving it. Every app works with the existing role-based network and web bridge. Review each manifest’s `[talk]` rules before use.

Use `mmux apps status pinboard` to check placement and `mmux apps logs pinboard/board` for diagnostics. Replace the app or role as needed. The palette can open a panel in the inspector. Use `web-pane dock`, `web-pane tile` and `web-pane reload` in the running app. Remove with `mmux apps rm <name>` when finished.
