import MmuxClient
import SwiftUI

/// One pane. ─── wire Ghostty here ───
/// Replace `text` with a Ghostty surface (libghostty-vt + your renderer, or GhosttyKit):
///   .snapshot(bytes, seq, cols, rows) → ghostty_terminal_free(t); ghostty_terminal_new(nil, &t, cols, rows); ghostty_terminal_vt_write(t, bytes)
///   .data(bytes, seq)                 → ghostty_terminal_vt_write(t, bytes)
///   key press                         → ghostty_key_encoder_setopt_from_terminal(enc, t); ghostty_key_encoder_encode(enc, ev, buf, cap, &n) → pane.input(bytes:)
///   surface grid change               → ghostty_terminal_resize(t, cols, rows, cellW, cellH); pane.resize(cols:rows:)
///   terminal query replies (DA1/CPR) → do NOT send to input: the host's daemon answers them
/// Full recipe: docs/mobile.md §6.
struct PaneView: View {
    @EnvironmentObject var model: AppModel
    let host: Host
    let pane: Pane
    @State private var text = ""          // placeholder screen: raw bytes as text
    @State private var line = ""
    @State private var stream: PaneStream?
    @State private var banner: String?

    var body: some View {
        VStack(spacing: 0) {
            if let banner { Text(banner).font(.caption).frame(maxWidth: .infinity).background(Color.yellow) }
            ScrollView { Text(text).font(.system(.footnote, design: .monospaced)).frame(maxWidth: .infinity, alignment: .leading) }
            HStack {
                TextField("type, ⏎ sends", text: $line).onSubmit { send(line + "\r"); line = "" }
                    .textInputAutocapitalization(.never).autocorrectionDisabled()
            }.padding(8)
        }
        .navigationTitle(pane.title)
        .task { await run() }
        .onDisappear { Task { try? await stream?.detach() } }
    }

    private func send(_ s: String) { Task { try? await stream?.send(s) } }

    private func run() async {
        do {
            let s = try await model.connection(for: host).attach(paneId: pane.id, cols: 80, rows: 24)  // surface grid
            stream = s
            for await ev in s.events {
                switch ev {
                case let .snapshot(bytes, _, _, _): text = String(decoding: bytes, as: UTF8.self)   // reset + feed
                case let .data(bytes, _): text += String(decoding: bytes, as: UTF8.self)            // feed
                case .reconnecting: banner = "Reconnecting…"
                case .reconnected: banner = nil
                case let .exited(code, _): banner = "exited \(code.map(String.init) ?? "")"
                case let .detached(reason), let .failed(reason): banner = reason
                case .inputDropped: break
                }
            }
        } catch {
            banner = "\(error)"
        }
    }
}
