import AppKit
import ApplicationServices

// Only the locally built fixture registered on this disposable runner. Do not request permissions.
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
// CFUserNotificationDisplayAlert is presented by a separate system process.
// Never press a generic system button without verifying the exact test prompt.
func answerShortcut(_ answer: String) {
    let link = "orqella://module/sample?hub=shortcut-test&node=local"
    for attempt in 0..<40 {
        Thread.sleep(forTimeInterval: 0.3)
        guard !process.isTerminated else { exit(1) }
        let owners = CGWindowListCopyWindowInfo([.optionOnScreenOnly,.excludeDesktopElements], kCGNullWindowID) as? [[String:Any]] ?? []
        var checked = Set<Int32>()
        for win in owners {
            guard let pid = win["kCGWindowOwnerPID"] as? Int32,
                  pid != process.processIdentifier, checked.insert(pid).inserted,
                  let owner = NSRunningApplication(processIdentifier: pid),
                  let id = owner.bundleIdentifier, id.hasPrefix("com.apple.") else { continue }
            guard id == "com.apple.UserNotificationCenter" else { continue }
            let presenter = AXUIElementCreateApplication(pid)
            AXUIElementSetMessagingTimeout(presenter, 1)
            for window in read(presenter,"AXWindows") as? [AXUIElement] ?? [] {
                var queue = [window], texts = [String](), buttons = [AXUIElement]()
                var n = 0
                while n < queue.count && n < 100 {
                    let item = queue[n]
                    n += 1
                    let labels = ["AXTitle","AXDescription","AXValue"].compactMap { read(item, $0) as? String }
                    texts += labels
                    if read(item,"AXRole") as? String == "AXButton" && labels.contains(answer) { buttons.append(item) }
                    queue += read(item,"AXChildren") as? [AXUIElement] ?? []
                }
                let body = texts.joined(separator:"\n")
                let question = body.contains("Create this Orqella shortcut?")
                let target = body.contains(link)
                let path = body.contains("/Desktop/Orqella - ") && body.contains(".inetloc")
                if attempt == 8 { print("Presenter \(id) question=\(question) target=\(target) path=\(path) buttons=\(buttons.count)") }
                guard question && target && path && buttons.count == 1 else { continue }
                let result = AXUIElementPerformAction(buttons[0],"AXPress" as CFString)
                guard result == .success || result == .cannotComplete else { exit(1) }
                print("Matched shortcut confirmation in \(id): \(answer)")
                return
            }
        }
    }
    print("Missing exact shortcut confirmation for \(answer)")
    exit(1)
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
    answerShortcut("Cancel")
    find("Cancelled.", press: false)
    guard try count() == 0 else { exit(1) }
    find("Create desktop shortcut")
    answerShortcut("OK")
    find("Shortcut created on your desktop.", press: false)
    let created = try count()
    guard created == 1 else { print("Expected one test shortcut, found \(created)"); exit(1) }
    print("Exactly one shortcut after cancellation and creation")
case "Mismatch": find("Could not open Focus", press: false)
case "Correct": find("Unsent fixture note", press: false)
case "Offline":
    find("Use Local Service")
    find("service is stopped or unreachable", press: false)
case "Stay":
    find("Reconnect local service")
    find("Open a new dashboard session on this computer?", press: false)
    find("Unsaved drafts", press: false)
    find("Stay")
    find("Close settings")
    func settingsClosed() -> Bool {
        guard let windows = read(app, "AXWindows") as? [AXUIElement], !windows.isEmpty else { return false }
        return !windows.contains { (read($0, "AXTitle") as? String ?? "").hasPrefix("Desktop settings") }
    }
    for _ in 0..<30 where !settingsClosed() { Thread.sleep(forTimeInterval: 0.2) }
    guard settingsClosed() else { print("Settings remained open"); exit(1) }
    find("Unsent fixture note", press: false)
default: exit(2)
}
// The command line helper does not run an AppKit event loop. Check the
// actual fixture PID for the cold launch instead of cached termination state.
let pid = process.processIdentifier
guard pid > 1, client()?.processIdentifier == pid else { exit(1) }
guard kill(pid, SIGTERM) == 0 else { print("Cannot stop test app"); exit(1) }
for _ in 0..<50 {
    if kill(pid, 0) != 0 && errno == ESRCH { print("Test app stopped"); exit(0) }
    Thread.sleep(forTimeInterval: 0.2)
}
print("Test app still running")
exit(1)
