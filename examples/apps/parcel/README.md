# Parcel

A shared visual inbox for screenshots, render proofs and CI results. [Install](../README.md), then run on any participating machine after the drop role starts.

```fish
set out ~/.local/state/mmux/apps/parcel/data/outbox
cp ./frame.png "$out/.waiting"
mv "$out/.waiting" "$out/frame.png"
```

For nondefault state locations use the path logged by `mmux apps logs parcel/drop`. Use unique names and atomic moves. The service only reads finished, non-hidden PNG and JPEG files up to 8 MiB in that explicit directory. It ignores symbolic links. Anyone allowed to view this app sees the images, file names and source machines. Only submit files meant to be shared.

The drop role puts bytes in mmux blob storage, sends metadata via durable request, then marks the local file with a digest suffix and `.sent`. Those local copies stay until you remove them. The index keeps the newest 60 distinct digest entries in fleet KV. The panel requests previews through the app blob URL. Remote images may be unavailable when the holder is offline. Blob quota is 256 MiB with a seven-day TTL. This is a review inbox, not archival storage.
