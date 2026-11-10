import MmuxClient
import SwiftUI

struct HostsView: View {
    @EnvironmentObject var model: AppModel
    @State private var qr = ""

    var body: some View {
        List {
            Section("Pair") {
                TextField("mmux://pair?p=…", text: $qr).textInputAutocapitalization(.never).autocorrectionDisabled()
                Button("Pair") { Task { await model.pair(qr: qr); qr = "" } }.disabled(qr.isEmpty)
                ForEach(model.status.sorted(by: { $0.key < $1.key }), id: \.key) { k, v in
                    Text("\(k): \(v)").font(.footnote).foregroundColor(.red)
                }
            }
            Section("Hosts") {
                ForEach(model.hosts, id: \.name) { h in
                    NavigationLink(h.name) { SessionsView(host: h) }
                }
            }
        }
        .navigationTitle("mmux")
    }
}

struct SessionsView: View {
    @EnvironmentObject var model: AppModel
    let host: Host
    @State private var panes: [Pane] = []
    @State private var error: String?

    var body: some View {
        List(panes, id: \.id) { p in
            NavigationLink { PaneView(host: host, pane: p) } label: {
                VStack(alignment: .leading) {
                    Text(p.title.isEmpty ? (p.program ?? "shell") : p.title)
                    Text("\(p.sessionName) · \(p.cwd)").font(.caption).foregroundColor(.secondary)
                    if let a = p.agent, a.needsYou { Text("needs you").font(.caption).foregroundColor(.orange) }
                }
            }
        }
        .overlay { if let error { Text(error).foregroundColor(.red).padding() } }
        .navigationTitle(host.name)
        .task {
            do { panes = try await model.connection(for: host).panes() } catch { self.error = "\(error)" }
        }
    }
}
