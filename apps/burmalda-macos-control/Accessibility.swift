import AppKit
import ApplicationServices

struct LiveControl {
    let id = UUID()
    let identifier: String
    let element: AXUIElement
    let role: String
    let label: String
    let value: String?
    let input: String

    var wire: [String: Any] {
        [
            "id": id.uuidString, "role": role, "label": label,
            "value": value as Any? ?? NSNull(), "supported_inputs": [input]
        ]
    }

    func stillMatches(_ other: LiveControl) -> Bool {
        identifier == other.identifier && CFEqual(element, other.element)
            && role == other.role && label == other.label && value == other.value && input == other.input
    }
}

func axValue(_ element: AXUIElement, _ attribute: String) -> CFTypeRef? {
    var value: CFTypeRef?
    return AXUIElementCopyAttributeValue(element, attribute as CFString, &value) == .success ? value : nil
}

func fixtureWindow(pid: pid_t) -> AXUIElement? {
    guard AXIsProcessTrusted() else { return nil }
    let app = AXUIElementCreateApplication(pid)
    AXUIElementSetMessagingTimeout(app, 0.2)
    guard let windows = axValue(app, kAXWindowsAttribute) as? [AXUIElement],
          windows.count == 1, let window = windows.first,
          axValue(window, kAXRoleAttribute) as? String == kAXWindowRole,
          axValue(window, kAXIdentifierAttribute) as? String == PracticeForm.window,
          axValue(window, kAXTitleAttribute) as? String == PracticeForm.title,
          (axValue(window, kAXMinimizedAttribute) as? Bool) != true else { return nil }
    return window
}

func fixtureControls(in window: AXUIElement) -> [LiveControl] {
    var pending = [window]
    var controls: [LiveControl] = []
    var visited = 0
    while let element = pending.popLast(), visited < 40 {
        visited += 1
        if let control = fixtureControl(element) {
            controls.append(control)
        }
        var children: CFArray?
        if AXUIElementCopyAttributeValues(element, kAXChildrenAttribute as CFString, 0, 16, &children) == .success,
           let children = children as? [AXUIElement] {
            pending.append(contentsOf: children.reversed())
        }
    }
    guard Set(controls.map(\.identifier)).count == controls.count else { return [] }
    return controls
}

private func fixtureControl(_ element: AXUIElement) -> LiveControl? {
    guard let identifier = axValue(element, kAXIdentifierAttribute) as? String,
          let role = axValue(element, kAXRoleAttribute) as? String,
          (axValue(element, kAXEnabledAttribute) as? Bool) == true else { return nil }
    switch (identifier, role) {
    case (PracticeForm.note, kAXTextFieldRole):
        var writable: DarwinBoolean = false
        guard axValue(element, kAXSubroleAttribute) as? String != kAXSecureTextFieldSubrole,
              AXUIElementIsAttributeSettable(element, kAXValueAttribute as CFString, &writable) == .success,
              writable.boolValue, let current = axValue(element, kAXValueAttribute) as? String,
              current.utf8.count <= 512 else { return nil }
        return LiveControl(identifier: identifier, element: element, role: "text_field",
                           label: "Practice note", value: current, input: "type_text")
    case (PracticeForm.save, kAXButtonRole):
        var actions: CFArray?
        guard AXUIElementCopyActionNames(element, &actions) == .success,
              (actions as? [String])?.contains(kAXPressAction) == true else { return nil }
        return LiveControl(identifier: identifier, element: element, role: "button",
                           label: "Save practice note", value: nil, input: "click")
    default:
        return nil
    }
}
