// os-e2e accessibility probe (scripts/os-e2e.sh, VM only; the VM has no compiler, scripts/build-app.sh builds it
// into app/build/os-e2e-axprobe). Reads other apps' AX trees: where the notification banner and its buttons
// are, what the Dock's mmux item shows as its badge. It never clicks: os-e2e clicks with `ctl --os` (real events).
//   axprobe tree <bundle-id>                 role / title / desc / value / frame of every element (depth-first)
//   axprobe find <bundle-id> <text> [role]   first element whose title/desc/value/identifier contains text:
//                                            `x y w h` (global, top-left origin, points); exit 1 when none
//   axprobe press <bundle-id> <text> [role]  AXPress it (only for the "Options" menu that has no real-click path)
//   axprobe dock <title>                     the running app's Dock item badge (AXStatusLabel), empty when none
//   axprobe window <pid>                     the app's first window frame: `x y w h`
// Needs Accessibility for the TCC-responsible process (the ssh session in the VM; os-e2e grants it).
import AppKit
import ApplicationServices

func attr(_ e: AXUIElement, _ a: String) -> AnyObject? {
    var v: AnyObject?
    return AXUIElementCopyAttributeValue(e, a as CFString, &v) == .success ? v : nil
}
func str(_ e: AXUIElement, _ a: String) -> String { (attr(e, a) as? String) ?? "" }
func frame(_ e: AXUIElement) -> CGRect? {
    guard let p = attr(e, kAXPositionAttribute), let s = attr(e, kAXSizeAttribute) else { return nil }
    var pt = CGPoint.zero, sz = CGSize.zero
    AXValueGetValue(p as! AXValue, .cgPoint, &pt)
    AXValueGetValue(s as! AXValue, .cgSize, &sz)
    return CGRect(origin: pt, size: sz)
}
func children(_ e: AXUIElement) -> [AXUIElement] { (attr(e, kAXChildrenAttribute) as? [AXUIElement]) ?? [] }
func walk(_ e: AXUIElement, _ d: Int = 0, _ f: (AXUIElement, Int) -> Bool) -> Bool {
    if f(e, d) { return true }
    guard d < 40 else { return false }
    for c in children(e) where walk(c, d + 1, f) { return true }
    return false
}
func app(_ bundle: String) -> AXUIElement? {
    guard let a = NSRunningApplication.runningApplications(withBundleIdentifier: bundle).first else { return nil }
    return AXUIElementCreateApplication(a.processIdentifier)
}
func text(_ e: AXUIElement) -> String {
    [kAXTitleAttribute, kAXDescriptionAttribute, kAXValueAttribute, kAXIdentifierAttribute].map { str(e, $0) }
        .filter { !$0.isEmpty }.joined(separator: " | ")
}
func fmt(_ r: CGRect) -> String { String(format: "%.0f %.0f %.0f %.0f", r.minX, r.minY, r.width, r.height) }
func find(_ bundle: String, _ needle: String, _ role: String?) -> AXUIElement? {
    guard let a = app(bundle) else { return nil }
    var hit: AXUIElement?
    _ = walk(a) { e, _ in
        if let role, str(e, kAXRoleAttribute) != role { return false }
        if text(e).localizedCaseInsensitiveContains(needle), frame(e) != nil { hit = e; return true }
        return false
    }
    return hit
}

setvbuf(stdout, nil, _IONBF, 0)
let a = Array(CommandLine.arguments.dropFirst())
guard AXIsProcessTrusted() else { fputs("axprobe: no Accessibility permission\n", stderr); exit(2) }
switch a.first {
case "tree" where a.count >= 2:
    guard let root = app(a[1]) else { fputs("axprobe: \(a[1]) not running\n", stderr); exit(1) }
    _ = walk(root) { e, d in
        print(String(repeating: "  ", count: d) + str(e, kAXRoleAttribute) + " [" + text(e) + "] " + (frame(e).map(fmt) ?? "-"))
        return false
    }
case "find" where a.count >= 3, "press" where a.count >= 3:
    guard let e = find(a[1], a[2], a.count > 3 ? a[3] : nil), let r = frame(e) else { exit(1) }
    if a[0] == "press" { exit(AXUIElementPerformAction(e, kAXPressAction as CFString) == .success ? 0 : 1) }
    print(fmt(r))
case "dock" where a.count >= 2:
    // the running app's item (a pinned copy of the same name may sit next to it)
    guard let dock = app("com.apple.dock") else { exit(1) }
    var items: [AXUIElement] = []
    _ = walk(dock) { e, _ in
        if str(e, kAXRoleAttribute) == "AXDockItem", str(e, kAXTitleAttribute) == a[1] { items.append(e) }
        return false
    }
    guard let e = items.first(where: { (attr($0, "AXIsApplicationRunning") as? Bool) == true }) ?? items.first else {
        fputs("axprobe: no dock item \(a[1])\n", stderr); exit(1)
    }
    print(str(e, "AXStatusLabel"))
case "window" where a.count >= 2:
    guard let pid = Int32(a[1]) else { exit(2) }
    let ax = AXUIElementCreateApplication(pid)
    guard let w = (attr(ax, kAXWindowsAttribute) as? [AXUIElement])?.first, let r = frame(w) else { exit(1) }
    print(fmt(r))
default:
    fputs("usage: axprobe tree <bundle> | find <bundle> <text> [role] | press <bundle> <text> [role] | dock <title> | window <pid>\n", stderr)
    exit(2)
}
