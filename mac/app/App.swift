import Combine
import ServiceManagement
import SwiftUI

@main
@MainActor
final class App: NSObject, NSApplicationDelegate, NSMenuDelegate {
    private let sync = Sync()
    private let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
    private var window: NSWindow?
    private var changes: AnyCancellable?
    private var isQuitting = false

    static func main() {
        // `lagune` may have ended before it has read all that it gets.
        signal(SIGPIPE, SIG_IGN)
        // What macOS suggests beside a password stays in the way when that field is gone, and takes the keys.
        UserDefaults.standard.register(defaults: ["NSAutoFillHeuristicControllerEnabled": false])
        // Before anything in the menu bar.
        let app = NSApplication.shared
        let delegate = App()
        app.delegate = delegate
        withExtendedLifetime(delegate) { app.run() }
    }

    func applicationDidFinishLaunching(_: Notification) {
        Task {
            guard await isOnlyOne() else { exit(0) }
            begin()
            await sync.watch()
        }
    }

    /// If there is another one, that shows its window. Only one in a disk image makes way for one that is not,
    /// because it cannot start at login. The lock ends with the app, and only one can have it if two start at once.
    private func isOnlyOne() async -> Bool {
        let folder = URL.applicationSupportDirectory.appending(path: "Lagune")
        try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        var isAsked = false
        for _ in 0..<100 {
            if open(folder.path, O_RDONLY | O_EXLOCK | O_NONBLOCK | O_CLOEXEC) >= 0 || errno != EWOULDBLOCK { return true }
            let id = Bundle.main.bundleIdentifier ?? ""
            let others = NSRunningApplication.runningApplications(withBundleIdentifier: id).filter { $0 != .current }
            if let other = others.first, let place = other.bundleURL, !isAsked {
                guard canStartAtLogin, !isInPlace(place) else {
                    _ = try? await NSWorkspace.shared.openApplication(at: place, configuration: .init())
                    return false
                }
                isAsked = other.terminate()
            }
            try? await Task.sleep(for: .milliseconds(100))
        }
        return false
    }

    private func begin() {
        NSApp.mainMenu = mainMenu()
        let menu = NSMenu()
        menu.delegate = self
        item.menu = menu
        show()
        changes = sync.objectWillChange.receive(on: DispatchQueue.main).sink { [weak self] in self?.show() }
    }

    /// Before the first look at the state, nobody knows whether the window is needed.
    private func openIfNeeded() {
        guard window == nil, let now = sync.now else { return }
        if now == .signedOut || now == .noFolder { openWindow() }
    }

    /// Whoever starts it again, for example because the menu bar is full, wants to see something. Also if it
    /// was just about to quit.
    func applicationShouldHandleReopen(_: NSApplication, hasVisibleWindows _: Bool) -> Bool {
        isQuitting = false
        openWindow()
        return false
    }

    /// Also when the user logs out or switches the Mac off. If this app is killed, `lagune` ends by itself.
    func applicationShouldTerminate(_ app: NSApplication) -> NSApplication.TerminateReply {
        isQuitting = true
        Task {
            await sync.stop()
            if !isQuitting { sync.restart() }
            app.reply(toApplicationShouldTerminate: isQuitting)
        }
        return .terminateLater
    }

    // The menu bar

    private func show() {
        openIfNeeded()
        let title = sync.now?.title ?? "Lagune"
        item.button?.image = mark(sync.now)
        item.button?.toolTip = title
        item.button?.setAccessibilityLabel("Lagune, \(title)")
        // If the menu is open, nothing else in it may change under the hand of its user.
        item.menu?.items.first?.title = title
    }

    func menuNeedsUpdate(_ menu: NSMenu) {
        menu.removeAllItems()
        func add(_ title: String, _ action: Selector?, _ key: String = "") {
            menu.addItem(withTitle: title, action: action, keyEquivalent: key).target = self
        }
        add(sync.now?.title ?? "Lagune", #selector(openWindow))
        let left = sync.status?.notSynced.count ?? 0
        if left > 0 {
            add(words("Nicht synchronisiert: \(number(left))", "Not synced: \(number(left))"), #selector(openWindow))
        }
        menu.addItem(.separator())
        switch sync.now {
        case nil: break
        case .signedOut: add(words("Anmelden …", "Sign in…"), #selector(openWindow))
        case .noFolder: add(words("Ordner wählen …", "Choose folder…"), #selector(openWindow))
        case .some(let now):
            add(now == .paused ? words("Weiter", "Resume") : words("Pause", "Pause"), #selector(togglePause))
            add(words("Letzte Änderungen", "Last changes"), #selector(openWindow))
            add(words("Ordner im Finder zeigen", "Show folder in Finder"), #selector(openFolder))
            add(words("Web-App öffnen", "Open web app"), #selector(openWeb))
        }
        if let now = sync.now, now != .signedOut {
            menu.addItem(.separator())
            add(words("Bei der Anmeldung am Mac starten", "Start when you log in to this Mac"), canStartAtLogin ? #selector(toggleLogin) : nil)
            menu.items.last?.state = SMAppService.mainApp.status == .enabled ? .on : .off
            add(words("Diesen Mac abmelden …", "Sign this Mac out…"), #selector(signOut))
        }
        menu.addItem(.separator())
        menu.addItem(withTitle: words("Lagune beenden", "Quit Lagune"), action: #selector(NSApplication.terminate), keyEquivalent: "q")
    }

    @objc private func openWindow() {
        if window == nil {
            let new = NSWindow(contentViewController: NSHostingController(rootView: Content(sync: sync)))
            new.title = "Lagune"
            new.styleMask = [.titled, .closable, .miniaturizable]
            new.isReleasedWhenClosed = false
            new.center()
            window = new
        }
        NSApp.activate(ignoringOtherApps: true)
        window?.makeKeyAndOrderFront(nil)
    }

    @objc private func togglePause() {
        Task { await sync.setPaused(sync.now != .paused) }
    }

    @objc private func openFolder() {
        if let folder = sync.folder { NSWorkspace.shared.open(URL(filePath: folder)) }
    }

    @objc private func openWeb() {
        if let server = sync.status?.server, let url = URL(string: server) { NSWorkspace.shared.open(url) }
    }

    @objc private func toggleLogin() {
        do {
            let service = SMAppService.mainApp
            if service.status == .enabled { try service.unregister() } else { try service.register() }
            // The user has switched it off there, and only they can switch it on again.
            if service.status == .requiresApproval { SMAppService.openSystemSettingsLoginItems() }
        } catch {
            Task { await ask(words("Das hat nicht geklappt", "That did not work"), error.localizedDescription) }
        }
    }

    @objc private func signOut() {
        Task {
            guard await ask(
                words("Diesen Mac abmelden?", "Sign this Mac out?"),
                words(
                    "Deine Dateien bleiben hier und auf dem Server, werden aber nicht mehr synchronisiert. Meldest du dich später mit demselben Ordner wieder an, liegt danach jede Datei doppelt darin.",
                    "Your files stay here and on the server, but are not synced any more. If you sign in again later with the same folder, every file is there twice after that."),
                words("Abmelden", "Sign out"), words("Abbrechen", "Cancel")) == .alertFirstButtonReturn,
                let why = await sync.signOut()
            else { return }
            let title = words("Dieser Mac ist noch angemeldet", "This Mac is still signed in")
            guard ["no_answer", "no_lagune", "wrong_certificate"].contains(why.code) else {
                await ask(title, sentence(why))
                return
            }
            guard await ask(
                title,
                sentence(why) + "\n\n" + words(
                    "Du kannst ihn trotzdem abmelden. Der Server führt ihn dann weiter in seiner Liste, und abmelden kannst du ihn dort in der Web-App. Deine Dateien bleiben auf diesem Mac.",
                    "You can sign it out anyway. The server then still lists it, and you can sign it out there in the web app. Your files stay on this Mac."),
                words("Abbrechen", "Cancel"), words("Trotzdem abmelden", "Sign out anyway")) == .alertSecondButtonReturn,
                let why = await sync.signOut(isOffline: true)
            else { return }
            await ask(title, sentence(why))
        }
    }

    /// In the window. On its own, a question would not get the keys. Return is for the first button.
    @discardableResult
    private func ask(_ title: String, _ text: String, _ buttons: String...) async -> NSApplication.ModalResponse {
        openWindow()
        guard let window else { return .abort }
        let alert = NSAlert()
        (alert.messageText, alert.informativeText) = (title, text)
        for button in buttons { alert.addButton(withTitle: button) }
        // Not if it is called "Cancel", without this.
        alert.buttons.first?.keyEquivalent = "\r"
        return await alert.beginSheetModal(for: window)
    }

    /// Nobody sees it, but without it no text can be copied or pasted, and no window closed.
    private func mainMenu() -> NSMenu {
        let main = NSMenu()
        func add(_ title: String, _ items: [(String, Selector, String)]) {
            let menu = NSMenu(title: title)
            for (title, action, key) in items { menu.addItem(withTitle: title, action: action, keyEquivalent: key) }
            main.addItem(withTitle: title, action: nil, keyEquivalent: "").submenu = menu
        }
        add("Lagune", [(words("Lagune beenden", "Quit Lagune"), #selector(NSApplication.terminate), "q")])
        add(words("Bearbeiten", "Edit"), [
            (words("Widerrufen", "Undo"), Selector(("undo:")), "z"),
            (words("Ausschneiden", "Cut"), #selector(NSText.cut), "x"),
            (words("Kopieren", "Copy"), #selector(NSText.copy(_:)), "c"),
            (words("Einsetzen", "Paste"), #selector(NSText.paste), "v"),
            (words("Alles auswählen", "Select All"), #selector(NSText.selectAll), "a"),
        ])
        add(words("Fenster", "Window"), [
            (words("Schließen", "Close"), #selector(NSWindow.performClose), "w")
        ])
        return main
    }
}

/// The mark of the web app in one colour. What needs a look has another shape, because the menu bar has no
/// colours.
private func mark(_ now: Sync.Now?) -> NSImage {
    let badge: String?
    switch now {
    case nil, .synced: badge = nil
    case .syncing, .waiting, .stopping: badge = "arrow.triangle.2.circlepath"
    case .paused: badge = "pause.fill"
    case .signedOut, .noFolder, .needsYou: badge = "exclamationmark"
    }
    let image = NSImage(size: NSSize(width: 20, height: 18), flipped: false) { _ in
        folder?.draw(in: NSRect(x: 0, y: 0, width: 18, height: 18))
        guard let badge else { return true }
        let style = NSImage.SymbolConfiguration(pointSize: 8, weight: .black)
        guard let symbol = NSImage(systemSymbolName: badge, accessibilityDescription: nil)?.withSymbolConfiguration(style)
        else { return true }
        let center = NSPoint(x: 15, y: 5)
        NSGraphicsContext.current?.compositingOperation = .clear
        NSBezierPath(ovalIn: NSRect(x: center.x - 6, y: center.y - 6, width: 12, height: 12)).fill()
        let size = symbol.size
        symbol.draw(in: NSRect(x: center.x - size.width / 2, y: center.y - size.height / 2, width: size.width, height: size.height))
        return true
    }
    image.isTemplate = true
    return image
}

/// From `web/icons/icon.svg`.
private let folder = NSImage(data: Data(#"""
    <svg xmlns="http://www.w3.org/2000/svg" width="18" height="18" viewBox="7 7 34 34"><path d="M8 13.2A3.2 3.2 0 0111.2 10h6.9c.9 0 1.7.4 2.3 1l2.5 2.7h13.9A3.2 3.2 0 0140 16.9v5.3c-8 0-8-4.5-16-4.5S16 22.2 8 22.2zM8 26.2c8 0 8-4.5 16-4.5s8 4.5 16 4.5v8.6a3.2 3.2 0 01-3.2 3.2H11.2A3.2 3.2 0 018 34.8z"/></svg>
    """#.utf8))
