// Print a process's macOS accessibility tree, as VoiceOver would read it: role, then title, value and description.
// Usage: swift ax_tree.swift PID  (the terminal needs the Accessibility permission)
import ApplicationServices

func text(_ element: AXUIElement, _ name: String) -> String? {
    var value: CFTypeRef?
    guard AXUIElementCopyAttributeValue(element, name as CFString, &value) == .success else { return nil }
    return value as? String
}

func show(_ element: AXUIElement, _ depth: Int) {
    let names = [kAXTitleAttribute, kAXValueAttribute, kAXDescriptionAttribute]
        .compactMap { text(element, $0) }.filter { !$0.isEmpty }.map { "'\($0)'" }
    let role = text(element, kAXRoleAttribute) ?? "?"
    print(String(repeating: "  ", count: depth) + ([role] + names).joined(separator: " "))
    var children: CFTypeRef?
    AXUIElementCopyAttributeValue(element, kAXChildrenAttribute as CFString, &children)
    // The menu bar belongs to macOS, not to the window.
    for child in children as? [AXUIElement] ?? [] where text(child, kAXRoleAttribute) != kAXMenuBarRole {
        show(child, depth + 1)
    }
}

guard AXIsProcessTrusted() else { fatalError("this terminal has no Accessibility permission") }
show(AXUIElementCreateApplication(pid_t(CommandLine.arguments[1])!), 0)
