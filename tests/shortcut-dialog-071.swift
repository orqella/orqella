import AppKit
import ApplicationServices

// Only the signed app registered on this disposable runner. Do not request permissions.
let env = ProcessInfo.processInfo.environment
guard env["GITHUB_ACTIONS"] == "true", env["RUNNER_OS"] == "macOS",
      AXIsProcessTrusted(), CommandLine.arguments.count == 3 else { exit(2) }
let fixture = URL(fileURLWithPath: CommandLine.arguments[1]).resolvingSymlinksInPath()
let mode = CommandLine.arguments[2]
func client() -> NSRunningApplication? {
    NSRunningApplication.runningApplications(withBundleIdentifier: "io.orqella.desktop")
        .first { $0.bundleURL?.resolvingSymlinksInPath().path == fixture.path }
}
for _ in 0..<50 where client() == nil { Thread.sleep(forTimeInterval: 0.2) }
guard let process = client() else { fatalError("No registered Desktop at fixture path") }
let app = AXUIElementCreateApplication(process.processIdentifier)
AXUIElementSetMessagingTimeout(app, 1)
func read(_ el: AXUIElement, _ key: String) -> AnyObject? {
    var value: CFTypeRef?
    guard AXUIElementCopyAttributeValue(el, key as CFString, &value) == .success else { return nil }
    return value
}
func find(_ text: String, press: Bool = true) {
    var seen: [String] = []
    for attempt in 0..<12 {
        Thread.sleep(forTimeInterval: 0.3)
        seen = []
        var queue = read(app, "AXWindows") as? [AXUIElement] ?? []
        if let window = read(app, "AXFocusedWindow"), CFGetTypeID(window) == AXUIElementGetTypeID() {
            queue.insert(window as! AXUIElement, at: 0)
        }
        var count = 0, roles: [String:Int] = [:]
        while count < queue.count && count < 500 {
            let item = queue[count]
            count += 1
            let role = read(item, "AXRole") as? String ?? ""
            roles[role,default:0] += 1
            let button = ["AXButton","AXPopUpButton","AXMenuButton"].contains(role)
            if button || !press {
                let labels = ["AXTitle","AXDescription","AXValue"].compactMap {
                    (read(item, $0) as? String)?.trimmingCharacters(in: .whitespacesAndNewlines)
                }
                if button { seen += labels.filter { $0.count < 45 && !$0.contains(":") } }
                if press ? labels.contains(text) : labels.contains(where: { $0.contains(text) }) {
                    if press {
                        let result = AXUIElementPerformAction(item, "AXPress" as CFString)
                        guard result == .success || result == .cannotComplete else { continue }
                    }
                    print("Verified \(text)")
                    return
                }
            }
            queue += read(item, "AXChildren") as? [AXUIElement] ?? []
        }
        if attempt == 1 || attempt == 9 {
            var windows: CFTypeRef?
            let status = AXUIElementCopyAttributeValue(app, "AXWindows" as CFString, &windows)
            print("Looking for \(text): active=\(process.isActive), terminated=\(process.isTerminated), status=\(status.rawValue), roles=\(roles)")
            let info = CGWindowListCopyWindowInfo([.optionOnScreenOnly,.excludeDesktopElements], kCGNullWindowID) as? [[String:Any]] ?? []
            for win in info where win["kCGWindowOwnerPID"] as? Int32 == process.processIdentifier {
                print("Fixture window bounds", win["kCGWindowBounds"] ?? "?")
            }
            if attempt == 1 && status == .cannotComplete {
                let sample = Process()
                sample.executableURL = URL(fileURLWithPath: "/usr/bin/sample")
                sample.arguments = ["\(process.processIdentifier)", "1", "25", "-file", env["RUNNER_TEMP"]! + "/desktop-sample.txt"]
                try? sample.run()
                sample.waitUntilExit()
            }
        }
    }
    print("Missing \(text). Fixture controls: \(seen)")
    exit(1)
}
switch mode {
case "Create":
    let desktop = FileManager.default.urls(for: .desktopDirectory, in: .userDomainMask)[0]
    func count() throws -> Int {
        try FileManager.default.contentsOfDirectory(atPath: desktop.path)
            .filter { $0.hasPrefix("Orqella - ") && $0.hasSuffix(".inetloc") }.count
    }
    guard try count() == 0 else { exit(1) }
    find("Shortcuts")
    find("Create desktop shortcut")
    find("Cancel")
    find("Cancelled.", press: false)
    guard try count() == 0 else { exit(1) }
    find("Create desktop shortcut")
    find("OK")
    find("Shortcut created on your desktop.", press: false)
    guard try count() == 1 else { exit(1) }
case "Mismatch": find("Could not open Focus", press: false)
case "Offline":
    find("Use Local Service")
    find("service is stopped or unreachable", press: false)
case "Quit": break
default: exit(2)
}
guard process.terminate() else { exit(1) }
for _ in 0..<50 where !process.isTerminated { Thread.sleep(forTimeInterval: 0.2) }
guard process.isTerminated else { exit(1) }
