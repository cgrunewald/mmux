// App lifecycle: creates the core (live or fixture), one window per core window, and wires ctl.
import AppKit
import MmuxCore
import MmuxUI

final class AppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate {
    let args: Args
    let bridge = CoreBridge()
    var window: NSWindow!
    var root: RootView!
    var driver: Driver?
    var systemWatch: SystemWatch?

    init(args: Args) { self.args = args }

    func applicationDidFinishLaunching(_ n: Notification) {
        // docs/logging.md: Swift and the Rust core log to ~/.local/state/mmux/logs/app.jsonl
        // (fixture runs keep their logs in their temp data dir: never the user's)
        let logsDir = args.fixture != nil && args.data == nil ? NSTemporaryDirectory() + "mmux-fixture-\(getpid())/logs" : nil
        CoreLog.bootstrap(dir: logsDir)
        Log.sink = { level, category, message in CoreLog.log(level.rawValue, category, message) }
        Log.info("launch", "mmux app \(MmuxCore.version) launching (pid \(getpid()), fixture: \(args.fixture ?? "-"), offscreen: \(args.offscreen))")
        NSApp.setActivationPolicy(args.offscreen ? .accessory : .regular)
        let home = FileManager.default.homeDirectoryForCurrentUser.path
        let config = args.config ?? "\(home)/.config/mmux"
        var data = args.data ?? "\(home)/Library/Application Support/mmux"
        if args.fixture != nil && args.data == nil {
            data = NSTemporaryDirectory() + "mmux-fixture-\(getpid())"
        }
        try? FileManager.default.createDirectory(atPath: data, withIntermediateDirectories: true)

        installMainMenu()
        root = RootView(windowId: 1, frame: CGRect(origin: .zero, size: args.size))
        root.offscreen = args.offscreen
        makeWindow()

        bridge.onModel = { [weak self] vm in self?.root.apply(vm) }
        bridge.onCtl = { [weak self] id, r in self?.handleCtl(id, r) }
        do {
            let mode: CoreMode = args.fixture.map { .fixture(path: $0) } ?? .live
            bridge.core = try MmuxCore(configDir: config, dataDir: data, mode: mode, observer: bridge,
                                       ctlSocket: args.ctlSocket, ctl: true, callbackQueue: .main)
        } catch {
            Log.error("launch", "core failed to start: \(error)")
            exit(2)
        }
        root.sink = bridge
        installAgentAlerts()
        if args.fixture == nil {
            systemWatch = SystemWatch { [weak self] event in
                self?.bridge.dispatch(#"{"intent":"command","text":"system \#(event)"}"#)
            }
        }
        root.frameSource = bridge
        root.fetcher = bridge
        bridge.startHerdr(root: root, configDir: config)   // h14: herdr layouts (canvas hidden until one is active)
        root.reportViewport()
        if let vm = bridge.core.viewModel(), let d = try? JSONEncoder().encode(vm), let m = try? ViewModelUI.decode(d), bridge.merger.model == nil {
            root.apply(m)
        }
        Log.info("launch", "core started; ctl \(bridge.core.ctlSocketPath)")
        print("mmux: ctl \(bridge.core.ctlSocketPath)")
        fflush(stdout)
        if args.drive { driver = Driver(socket: bridge.core.ctlSocketPath)
            driver?.dispatch = { [weak self] j in self?.bridge.dispatch(j) }
            driver?.patch = { [weak self] j in
                guard let self, let o = try? JSONSerialization.jsonObject(with: Data(j.utf8)) as? [String: Any] else { return false }
                self.bridge.merger.overlay = ViewModelMerger.deepMerge(self.bridge.merger.overlay, o)
                guard let m = try? self.bridge.merger.rebuild() else { return false }
                self.root.apply(m)
                return true
            }
            driver?.start() }
    }

    /// App menu. R-SINGLE: "Install Command-Line Tool…" runs the core's `install-cli`
    /// command (core copies the bundled `mmux` to ~/.local/bin + the `mmuxd` link).
    func installMainMenu() {
        let main = NSMenu()
        let appItem = NSMenuItem()
        main.addItem(appItem)
        let app = NSMenu(title: "mmux")
        // f62: About / Quit run the `about` / `quit` commands (the core answers with mmux-event:app)
        let about = NSMenuItem(title: "About mmux", action: #selector(aboutCommand(_:)), keyEquivalent: "")
        about.target = self
        app.addItem(about)
        app.addItem(.separator())
        let install = NSMenuItem(title: "Install Command-Line Tool…", action: #selector(installCommandLineTool(_:)), keyEquivalent: "")
        install.target = self
        app.addItem(install)
        // docs/mobile.md: the `pair-phone` command (the sheet with the QR the phone app scans)
        let pairItem = NSMenuItem(title: "Pair a Phone…", action: #selector(pairPhone(_:)), keyEquivalent: "")
        pairItem.target = self
        app.addItem(pairItem)
        app.addItem(.separator())
        let quit = NSMenuItem(title: "Quit mmux", action: #selector(quitCommand(_:)), keyEquivalent: "") // ⌘Q stays with the core keymap
        quit.target = self
        app.addItem(quit)
        appItem.submenu = app
        NSApp.mainMenu = main
    }

    @objc func aboutCommand(_ sender: Any?) { bridge.dispatch(Intents.about) } // f62
    @objc func quitCommand(_ sender: Any?) { bridge.dispatch(Intents.quit) } // f62

    @objc func pairPhone(_ sender: Any?) {
        bridge.dispatch(#"{"intent":"command","text":"pair-phone"}"#)
    }

    @objc func installCommandLineTool(_ sender: Any?) {
        bridge.dispatch(#"{"intent":"command","text":"install-cli"}"#)
    }

    func makeWindow() {
        let style: NSWindow.StyleMask = [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView]
        let w = NSWindow(contentRect: CGRect(origin: .zero, size: args.size), styleMask: style, backing: .buffered, defer: false)
        w.titlebarAppearsTransparent = true
        w.titleVisibility = .hidden
        w.isMovableByWindowBackground = false
        w.contentView = root
        w.delegate = self
        w.acceptsMouseMovedEvents = true
        w.makeFirstResponder(root)
        w.isReleasedWhenClosed = false
        if args.offscreen {
            // never ordered in: rendering for `shot` happens in-process (Snapshot)
            w.setFrameOrigin(NSPoint(x: -30000, y: -30000))
        } else {
            w.center()
            w.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
        }
        window = w
    }

    // MARK: agents (CONTRACTS §7, a12): notification clicks, Intent::AppActive

    func installAgentAlerts() {
        AgentAlerts.shared.offscreen = args.offscreen
        AgentAlerts.shared.onClick = { [weak self] key in
            guard let self else { return }
            self.bridge.dispatch(Intents.agentsFocus(key)) // f62: `agents focus <key>`
            NSApp.activate(ignoringOtherApps: true)
            self.window.makeKeyAndOrderFront(nil)
        }
        AgentAlerts.shared.report = { [weak self] j in self?.bridge.dispatch(j) }
        AgentAlerts.shared.install()
        let nc = NotificationCenter.default
        for n in [NSApplication.didBecomeActiveNotification, NSApplication.didResignActiveNotification] {
            nc.addObserver(forName: n, object: nil, queue: .main) { [weak self] _ in self?.syncAppActive() }
        }
        syncAppActive()
    }

    /// Core's focus suppression needs "mmux is the active app and the pane's window is key" (§7 rule 2).
    private var appActive = false
    func syncAppActive() {
        guard bridge.core != nil else { return }   // window can turn key in makeWindow, before the core exists
        let active = NSApp.isActive && (window?.isKeyWindow ?? false)
        guard active != appActive else { return }
        appActive = active
        bridge.dispatch(#"{"intent":"app_active","active":\#(active)}"#)
    }

    func windowDidBecomeKey(_ n: Notification) { syncAppActive() }
    func windowDidResignKey(_ n: Notification) { syncAppActive() }

    func handleCtl(_ id: UInt64, _ r: CtlUIRequest) {
        if case .approve(_, let agent, let what) = r {
            guard !args.offscreen else { bridge.reply(id, ["ok": false, "error": "offscreen: no one to approve \(what)"]); return }
            let a = NSAlert()
            a.messageText = ApprovalText.title(agent: agent, what: what)
            a.informativeText = ApprovalText.info(what: what)
            a.addButton(withTitle: "Allow"); a.addButton(withTitle: "Deny")
            a.beginSheetModal(for: window) { [weak self] resp in
                self?.bridge.reply(id, resp == .alertFirstButtonReturn ? ["ok": true] : ["ok": false, "error": "denied by user"])
            }
            return
        }
        if case .os(_, let inner) = r {
            OSInput.perform(inner, in: window) { [weak self] res in
                switch res {
                case .success: self?.bridge.reply(id, ["ok": true])
                case .failure(let e): self?.bridge.reply(id, ["ok": false, "error": e.localizedDescription])
                }
            }
            return
        }
        if case .shot = r {
            EventSynth.shot(r, root: root) { [weak self] o in self?.bridge.reply(id, o) }
            return
        }
        switch EventSynth.perform(r, in: window) {
        case .success: bridge.reply(id, ["ok": true])
        case .failure(let e): bridge.reply(id, ["ok": false, "error": e.localizedDescription])
        }
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ s: NSApplication) -> Bool { true }
    func applicationWillTerminate(_ n: Notification) { bridge.core?.shutdown() }
}
