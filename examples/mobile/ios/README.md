# MmuxSample (iOS, SwiftUI)

Minimal app on top of the `MmuxClient` Swift package (docs/mobile.md):
paste/scan a pairing QR → pair every host in it → session list → one pane.

1. `scripts/build-mobile.sh` (builds `crates/mmux-client-ffi/swift`: xcframework + generated Swift).
2. Xcode → new iOS App "MmuxSample" (SwiftUI, iOS 15+) → File ▸ Add Package Dependencies ▸ Add Local…
   → `crates/mmux-client-ffi/swift` → product `MmuxClient`.
3. Replace the generated sources with `MmuxSample/*.swift`.
4. Phone: Tailscale on. Mac: "Pair a phone…" (or `mmux pair --qr --label iPhone`), paste the
   `mmux://pair?p=…` text (or wire a camera scanner: `AVCaptureMetadataOutput`, type `.qr`).

The terminal view is a placeholder: **wire Ghostty here** (`PaneView.swift`), with the exact calls in
comments and in docs/mobile.md §6. It shows the stream's bytes as plain text meanwhile.
