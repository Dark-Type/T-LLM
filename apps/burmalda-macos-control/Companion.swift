import AppKit
import ApplicationServices
import ScreenCaptureKit

private let windowLifetime: Duration = .seconds(120)

struct SelectionKey: Codable, Equatable {
    let device_id: UUID
    let target_id: UUID
}

private struct Request: Decodable {
    struct Session: Decodable {
        struct Target: Decodable {
            let device_id: UUID
            let target_id: UUID
            let simulated: Bool
        }
        let id: UUID
        let run_id: UUID
        let target: Target
        let expires_at: String
        let status: String
    }
    struct Proposal: Decodable {
        struct Input: Decodable {
            let kind: String
            let text: String?
        }
        let snapshot_id: UUID
        let element_id: UUID
        let input: Input
    }
    let op: String
    let include_screenshot: Bool?
    let session: Session?
    let proposal: Proposal?
    let expires_at_ms: Int64?
}

private struct Snapshot {
    let id = UUID()
    let window: AXUIElement
    let controls: [LiveControl]
}

@MainActor
final class MacSession {
    fileprivate let selection: SelectionKey
    fileprivate let deadline: ContinuousClock.Instant
    fileprivate var snapshot: Snapshot?

    init(selection: SelectionKey, deadline: ContinuousClock.Instant) {
        self.selection = selection
        self.deadline = deadline
    }
}

@MainActor
private final class SharedWindow {
    let key: SelectionKey
    let filter: SCContentFilter
    let number: CGWindowID
    let pid: pid_t
    let launch: Date
    let deadline = ContinuousClock.now + windowLifetime
    weak var peer: Peer?
    var ready = false

    init?(filter: SCContentFilter, device: UUID) {
        guard filter.style == .window, filter.includedWindows.count == 1,
              let window = filter.includedWindows.first,
              window.title == PracticeForm.title,
              let owner = window.owningApplication, owner.bundleIdentifier == PracticeForm.bundle,
              let running = NSRunningApplication(processIdentifier: owner.processID),
              running.bundleIdentifier == PracticeForm.bundle,
              let launch = running.launchDate else { return nil }
        key = SelectionKey(device_id: device, target_id: UUID())
        self.filter = filter
        number = window.windowID
        pid = owner.processID
        self.launch = launch
    }

    var axWindow: AXUIElement? {
        guard ContinuousClock.now < deadline,
              let running = NSRunningApplication(processIdentifier: pid),
              running.bundleIdentifier == PracticeForm.bundle, running.launchDate == launch,
              let windows = CGWindowListCopyWindowInfo(.optionIncludingWindow, number) as? [[String: Any]],
              windows.contains(where: {
                  ($0[kCGWindowNumber as String] as? CGWindowID) == number
                      && ($0[kCGWindowOwnerPID as String] as? pid_t) == pid
              }) else { return nil }
        return fixtureWindow(pid: pid)
    }

    var wire: [String: Any] {
        [
            "device_id": key.device_id.uuidString, "target_id": key.target_id.uuidString,
            "device_label": "This Mac", "window_label": PracticeForm.title, "simulated": false
        ]
    }

    func capture() async throws -> CGImage {
        let config = SCStreamConfiguration()
        let size = filter.contentRect.size
        let scale = min(1, 640 / max(size.width, size.height, 1))
        config.width = max(1, Int(size.width * scale))
        config.height = max(1, Int(size.height * scale))
        config.showsCursor = false
        config.includeChildWindows = false
        config.ignoreShadowsSingleWindow = true
        return try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: config)
    }
}

@main
@MainActor
final class Companion: NSObject, NSApplicationDelegate, SCContentSharingPickerObserver {
    private let device = UUID()
    private let picker = SCContentSharingPicker.shared
    private let status = NSTextField(wrappingLabelWithString: "Allow Accessibility, then choose the practice window.")
    private let preview = NSImageView()
    private var interface: NSWindow?
    private var socket: LocalSocket?
    private var selected: SharedWindow?
    private var picking = false

    static func main() {
        let app = NSApplication.shared
        let delegate = Companion()
        app.delegate = delegate
        app.setActivationPolicy(.regular)
        app.run()
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        showInterface()
        let args = CommandLine.arguments
        guard args.count == 5, args[1] == "--socket", args[3] == "--agent-pid",
              let agentPID = pid_t(args[4]), agentPID > 1 else {
            status.stringValue = "Launch the companion with a private socket and the native backend PID."
            return
        }
        do {
            socket = try LocalSocket(path: args[2], agentPID: agentPID) { [weak self] peer, data in
                guard let self else { return failure("control_closed", "The companion has stopped.") }
                return await self.handle(peer, data: data)
            }
        } catch {
            status.stringValue = error.localizedDescription
            return
        }
        picker.add(self)
        var configuration = SCContentSharingPickerConfiguration()
        configuration.allowedPickerModes = [.singleWindow]
        configuration.allowsChangingSelectedContent = false
        picker.defaultConfiguration = configuration
        picker.maximumStreamCount = 1
        picker.isActive = true
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }

    private func showInterface() {
        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 530, height: 295),
            styleMask: [.titled, .closable, .miniaturizable],
            backing: .buffered, defer: false
        )
        interface = window
        window.title = "Adlamrub Computer Control"
        window.isReleasedWhenClosed = false
        let permission = NSButton(title: "Allow Accessibility", target: self, action: #selector(requestAccessibility))
        let choose = NSButton(title: "Choose practice window", target: self, action: #selector(chooseWindow))
        let stop = NSButton(title: "Stop sharing", target: self, action: #selector(stopSharing))
        let actions = NSStackView(views: [permission, choose, stop])
        actions.spacing = 10
        preview.imageScaling = .scaleProportionallyUpOrDown
        preview.setAccessibilityLabel("Selected practice window preview")
        let stack = NSStackView(views: [actions, status, preview])
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 12
        stack.translatesAutoresizingMaskIntoConstraints = false
        if let content = window.contentView {
            content.addSubview(stack)
            NSLayoutConstraint.activate([
                stack.leadingAnchor.constraint(equalTo: content.leadingAnchor, constant: 20),
                stack.trailingAnchor.constraint(equalTo: content.trailingAnchor, constant: -20),
                stack.topAnchor.constraint(equalTo: content.topAnchor, constant: 20),
                stack.bottomAnchor.constraint(equalTo: content.bottomAnchor, constant: -20),
                status.widthAnchor.constraint(equalTo: stack.widthAnchor),
                preview.widthAnchor.constraint(equalTo: stack.widthAnchor),
                preview.heightAnchor.constraint(greaterThanOrEqualToConstant: 150)
            ])
        }
        window.center()
        window.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
    }

    @objc private func requestAccessibility() {
        let key = kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String
        if AXIsProcessTrustedWithOptions([key: true] as CFDictionary) {
            status.stringValue = "Accessibility is enabled. Choose the practice window."
        } else {
            status.stringValue = "Enable Adlamrub Computer Control in System Settings → Privacy & Security → Accessibility."
        }
    }

    @objc private func chooseWindow() {
        guard socket != nil, !picking else { return }
        guard AXIsProcessTrusted() else {
            status.stringValue = "Allow Accessibility before choosing the practice window."
            return
        }
        stopSharing()
        picking = true
        status.stringValue = "Select Adlamrub Practice Form in the macOS picker."
        picker.present(using: .window)
    }

    @objc private func stopSharing() {
        selected = nil
        picking = false
        preview.image = nil
        status.stringValue = "Sharing is stopped."
    }

    nonisolated func contentSharingPicker(
        _ picker: SCContentSharingPicker, didUpdateWith filter: SCContentFilter, for stream: SCStream?
    ) {
        Task { @MainActor in await accept(filter) }
    }

    nonisolated func contentSharingPicker(_ picker: SCContentSharingPicker, didCancelFor stream: SCStream?) {
        Task { @MainActor in stopSharing() }
    }

    nonisolated func contentSharingPickerStartDidFailWithError(_ error: Error) {
        Task { @MainActor in
            stopSharing()
            status.stringValue = "The macOS window picker could not open."
        }
    }

    private func accept(_ filter: SCContentFilter) async {
        guard picking else { return }
        picking = false
        guard let choice = SharedWindow(filter: filter, device: device), choice.axWindow != nil else {
            status.stringValue = "Choose the visible Adlamrub Practice Form window."
            return
        }
        selected = choice
        do {
            let image = try await choice.capture()
            guard selected === choice, choice.axWindow != nil else { return }
            show(image)
            choice.ready = true
            status.stringValue = "Practice window ready for two minutes. Refresh the target list in Adlamrub."
        } catch {
            guard selected === choice else { return }
            stopSharing()
            status.stringValue = "Capture failed. Check macOS Screen & System Audio Recording permissions, then choose the window again."
            return
        }
        Task { @MainActor [weak self, weak choice] in
            guard let deadline = choice?.deadline else { return }
            try? await ContinuousClock().sleep(until: deadline)
            if let choice, self?.selected === choice { self?.stopSharing() }
        }
    }

    private func show(_ image: CGImage) {
        preview.image = NSImage(cgImage: image, size: .zero)
    }

    private func handle(_ peer: Peer, data: Data) async -> Data {
        guard peer.isAwaitingResponse, let request = try? JSONDecoder().decode(Request.self, from: data) else {
            return failure("invalid_control_request", "The companion request is invalid.")
        }
        if request.op == "targets" {
            if let selected, selected.ready, selected.axWindow != nil { return success([selected.wire]) }
            return success([] as [[String: Any]])
        }
        guard let selected, selected.ready, let window = selected.axWindow else {
            return failure("control_target_stale", "Select the visible practice window again.")
        }
        if request.op == "open" {
            let format = ISO8601DateFormatter()
            format.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
            guard peer.session == nil, selected.peer?.isAwaitingResponse != true,
                  let session = request.session, session.status == "active", !session.target.simulated,
                  session.target.device_id == selected.key.device_id, session.target.target_id == selected.key.target_id,
                  let expires = format.date(from: session.expires_at), expires > Date() else {
                return failure("control_closed", "The practice window session is unavailable.")
            }
            let remaining = min(120, expires.timeIntervalSinceNow)
            peer.session = MacSession(selection: selected.key, deadline: min(selected.deadline, .now + .seconds(remaining)))
            selected.peer = peer
            preview.image = nil
            return success(NSNull())
        }
        guard let session = peer.session, selected.peer === peer, session.selection == selected.key,
              ContinuousClock.now < session.deadline else {
            return failure("control_closed", "The practice window session has stopped or expired.")
        }
        let snapshot = session.snapshot
        session.snapshot = nil
        guard ["observe", "execute"].contains(request.op) else {
            return failure("invalid_control_request", "This companion operation is unavailable.")
        }
        let image = try? await selected.capture()
        guard self.selected === selected, selected.peer === peer, peer.isAwaitingResponse,
              ContinuousClock.now < session.deadline else {
            return failure("control_closed", "The practice window session has stopped or expired.")
        }
        guard let image, let live = selected.axWindow, CFEqual(live, window) else {
            return failure("control_target_stale", "The practice window changed or could not be captured.")
        }
        if request.op == "observe" {
            let controls = fixtureControls(in: live)
            let current = Snapshot(window: live, controls: controls)
            session.snapshot = current
            var result: [String: Any] = [
                "snapshot_id": current.id.uuidString,
                "selection": ["device_id": selected.key.device_id.uuidString, "target_id": selected.key.target_id.uuidString],
                "elements": current.controls.map(\.wire)
            ]
            if request.include_screenshot == true,
               let png = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]),
               png.count <= 144 * 1024 {
                result["screenshot_png"] = png.base64EncodedString()
            }
            return success(result)
        }
        return execute(request, peer: peer, snapshot: snapshot, selected: selected, session: session)
    }

    private func execute(
        _ request: Request, peer: Peer, snapshot: Snapshot?, selected: SharedWindow, session: MacSession
    ) -> Data {
        guard let proposal = request.proposal, let snapshot, snapshot.id == proposal.snapshot_id,
              let prior = snapshot.controls.first(where: { $0.id == proposal.element_id }),
              proposal.input.kind == prior.input else {
            return failure("control_target_stale", "The observed control or its value changed.")
        }
        let text: String?
        switch (proposal.input.kind, proposal.input.text) {
        case ("click", nil):
            text = nil
        case ("type_text", let value?):
            guard (1...512).contains(value.utf8.count), !value.unicodeScalars.contains(where: {
                $0.properties.generalCategory == .control
            }) else { return failure("invalid_tool_arguments", "The approved input is not a short single line.") }
            text = value
        default:
            return failure("invalid_tool_arguments", "The approved input is unsupported.")
        }
        guard let live = selected.axWindow, CFEqual(snapshot.window, live),
              let control = fixtureControls(in: live).first(where: { $0.stillMatches(prior) }) else {
            return failure("control_target_stale", "The observed control or its value changed.")
        }
        let now = Date().timeIntervalSince1970 * 1000
        guard let expires = request.expires_at_ms, Double(expires) > now, Double(expires) <= now + 30_000,
              ContinuousClock.now < session.deadline, self.selected === selected,
              selected.peer === peer, peer.isAwaitingResponse, AXIsProcessTrusted() else {
            return failure("control_closed", "The approved practice input has expired or been revoked.")
        }
        let result: AXError
        if let text {
            result = AXUIElementSetAttributeValue(control.element, kAXValueAttribute as CFString, text as CFString)
        } else {
            result = AXUIElementPerformAction(control.element, kAXPressAction as CFString)
        }
        guard result == .success else {
            return failure("control_device_unavailable", "macOS did not confirm the approved input. Observe the window again.")
        }
        return success(NSNull())
    }
}

private func success(_ value: Any) -> Data {
    encode(["value": value])
}

private func failure(_ code: String, _ message: String) -> Data {
    encode(["error": ["code": code, "message": message]])
}

private func encode(_ object: [String: Any]) -> Data {
    (try? JSONSerialization.data(withJSONObject: object)) ?? Data("{}".utf8)
}
