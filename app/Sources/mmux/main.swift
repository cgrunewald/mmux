// mmux.app entry point. See Args.swift for flags.
import AppKit
import MmuxUI

let args = Args.parse(CommandLine.arguments)
if CommandLine.arguments.contains("--keychain-selftest") { exit(AppContrib.keychainSelfTest()) }   // f37: MMUX_KEYCHAIN_TEST=1, test service only
if let state = args.preview {
    _ = NSApplication.shared
    let ok = PreviewRunner.render(state: state, theme: args.theme ?? "graphite", out: args.out ?? "/tmp/mmux-preview.png")
    exit(ok ? 0 : 1)
}
if let (a, b) = args.compare {
    // `mmux --compare a.png b.png`: golden-image check used by scripts/ui-test.sh
    guard let ra = NSBitmapImageRep(data: (try? Data(contentsOf: URL(fileURLWithPath: a))) ?? Data()),
          let rb = NSBitmapImageRep(data: (try? Data(contentsOf: URL(fileURLWithPath: b))) ?? Data())
    else { print("compare: cannot read images"); exit(2) }
    let r = Snapshot.compare(ra, rb)
    let ok = r.frac <= (Double(ProcessInfo.processInfo.environment["MMUX_DIFF_MAX"] ?? "") ?? 0.005)
    print(String(format: "compare: mean=%.3f differing=%.4f%% %@", r.mean, r.frac * 100, ok ? "OK" : "DIFF"))
    exit(ok ? 0 : 1)
}
let app = NSApplication.shared
let delegate = AppDelegate(args: args)
app.delegate = delegate
app.run()
