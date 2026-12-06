import AppKit

@main
final class Fixture: NSObject, NSApplicationDelegate {
    private var window: NSWindow?
    private let note = NSTextField(string: "")
    private let status = NSTextField(labelWithString: "No note saved")

    static func main() {
        let app = NSApplication.shared
        let delegate = Fixture()
        app.delegate = delegate
        app.setActivationPolicy(.regular)
        app.run()
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 380, height: 190),
            styleMask: [.titled, .closable, .miniaturizable],
            backing: .buffered,
            defer: false
        )
        self.window = window
        window.title = PracticeForm.title
        window.setAccessibilityIdentifier(PracticeForm.window)
        window.isReleasedWhenClosed = false
        note.placeholderString = "Sample note"
        note.setAccessibilityLabel("Practice note")
        note.setAccessibilityIdentifier(PracticeForm.note)
        let save = NSButton(title: "Save practice note", target: self, action: #selector(saveNote))
        save.setAccessibilityIdentifier(PracticeForm.save)
        let label = NSTextField(labelWithString: "Practice note")
        label.font = .preferredFont(forTextStyle: .headline)
        let form = NSStackView(views: [label, note, save, status])
        form.orientation = .vertical
        form.alignment = .leading
        form.spacing = 12
        form.translatesAutoresizingMaskIntoConstraints = false
        window.contentView?.addSubview(form)
        if let content = window.contentView {
            NSLayoutConstraint.activate([
                form.leadingAnchor.constraint(equalTo: content.leadingAnchor, constant: 24),
                form.trailingAnchor.constraint(equalTo: content.trailingAnchor, constant: -24),
                form.centerYAnchor.constraint(equalTo: content.centerYAnchor),
                note.widthAnchor.constraint(equalTo: form.widthAnchor)
            ])
        }
        window.initialFirstResponder = save
        window.center()
        window.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
    }

    @objc private func saveNote() {
        status.stringValue = note.stringValue.isEmpty ? "No note to save" : "Practice note saved"
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
}
