import ServiceManagement
import SwiftUI
import UniformTypeIdentifiers

/// The accent of the web app, dark enough for white text on it.
private let accent = Color(red: 0.043, green: 0.451, blue: 0.486)

/// The only window. It shows what is to be done next, or how things are.
struct Content: View {
    @ObservedObject var sync: Sync

    var body: some View {
        Group {
            switch sync.now {
            case nil: Color.clear
            // One place for both, or what is typed would be gone when one becomes the other.
            case .some(let now) where now.needsSignIn: SignIn(sync: sync, note: now.signedOutBy.map(sentence))
            case .noFolder: ChooseFolder(sync: sync)
            case .some(let now): Overview(sync: sync, now: now)
            }
        }
        .frame(width: 460, height: 540)
    }
}

private struct Title: View {
    let text: String
    let detail: String

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(text).font(.title.bold()).accessibilityAddTraits(.isHeader)
            Text(detail).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// What went wrong, also for whoever does not see it.
private struct Problem: View {
    let text: String?

    var body: some View {
        Text(text ?? "")
            .foregroundStyle(.red)
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .leading)
            .onChange(of: text) { text in
                guard let text, let app = NSApp else { return }
                NSAccessibility.post(
                    element: app, notification: .announcementRequested,
                    userInfo: [.announcement: text, .priority: NSAccessibilityPriorityLevel.high.rawValue])
            }
    }
}

private struct SignIn: View {
    let sync: Sync
    let note: String?
    @State private var address = ""
    @State private var account = ""
    @State private var password = ""
    @State private var code = ""
    @State private var name = Host.current().localizedName ?? "Mac"
    @State private var needsCode = false
    @State private var isRunning = false
    @State private var problem: String?
    @FocusState private var focus: Field?

    private enum Field { case address, account, password, code, name }

    var body: some View {
        VStack(spacing: 18) {
            Title(
                text: words("Anmelden", "Sign in"),
                detail: needsCode
                    ? sentence(Why(code: "code_needed", text: ""))
                    : note ?? words(
                        "Mit deinem Konto auf deinem eigenen Server.", "With your account on your own server."))
            VStack(spacing: 12) {
                field(words("Adresse des Servers", "Address of the server"), .address) {
                    TextField("", text: $address, prompt: Text(verbatim: "https://"))
                }
                field(words("Konto", "Account"), .account) { TextField("", text: $account) }
                field(words("Passwort", "Password"), .password) {
                    // Otherwise macOS suggests to look for a password, and that stays in the way when the field is gone.
                    SecureField("", text: $password).textContentType(.oneTimeCode)
                }
                if needsCode {
                    field(words("Code aus der App oder für den Notfall", "Code from the app, or for an emergency"), .code) {
                        TextField("", text: $code).textContentType(.oneTimeCode)
                    }
                }
                field(words("Name dieses Macs in der Liste deiner Geräte", "Name of this Mac in the list of your devices"), .name) {
                    TextField("", text: $name)
                }
            }
            .disabled(isRunning)
            Problem(text: problem)
            Spacer(minLength: 0)
            HStack {
                if isRunning { ProgressView().controlSize(.small) }
                Spacer()
                Button(words("Anmelden", "Sign in"), action: submit)
                    .buttonStyle(.borderedProminent).controlSize(.large).tint(accent)
                    .keyboardShortcut(.defaultAction)
                    .disabled(isRunning || [address, account, password, name].contains(""))
            }
        }
        .padding(28)
        .onAppear { focus = .address }
    }

    private func field(_ label: String, _ field: Field, @ViewBuilder input: () -> some View) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(label).font(.callout).foregroundStyle(.secondary).accessibilityHidden(true)
            input()
                .textFieldStyle(.roundedBorder).controlSize(.large)
                .accessibilityLabel(label)
                .focused($focus, equals: field)
        }
    }

    private func submit() {
        (isRunning, problem) = (true, nil)
        Task {
            let why = await sync.signIn(
                address: url, account: account, password: password, code: needsCode ? code : "", name: name)
            isRunning = false
            guard let why else { return password = "" }
            if why.code == "code_needed" { needsCode = true } else { problem = sentence(why) }
            switch why.code {
            case "code_needed", "wrong_code", "two_codes": focus = .code
            case "wrong_password": focus = .password
            default: focus = .address
            }
        }
    }

    /// As somebody types it, without `https`. The server on this Mac needs no encryption.
    private var url: String {
        let address = address.trimmingCharacters(in: .whitespaces)
        if address.contains("://") { return address }
        let isHere = ["localhost", "127.0.0.1"].contains { address.hasPrefix($0) }
        return (isHere ? "http://" : "https://") + address
    }
}

private struct ChooseFolder: View {
    let sync: Sync
    @State private var folder = FileManager.default.homeDirectoryForCurrentUser.appending(path: "Lagune")
    @State private var startsAtLogin = canStartAtLogin
    @State private var problem: String?

    var body: some View {
        VStack(spacing: 18) {
            Title(
                text: words("Ordner wählen", "Choose a folder"),
                detail: words(
                    "Er bleibt gleich mit deinem Server. Was schon darin liegt, wird hochgeladen, und was auf dem Server ist, kommt dazu.",
                    "It stays the same as your server. What is in it already is uploaded, and what is on the server is added."))
            HStack {
                Image(nsImage: NSWorkspace.shared.icon(for: .folder)).accessibilityHidden(true)
                Text(verbatim: short(folder.path)).lineLimit(1).truncationMode(.middle)
                Spacer()
                Button(words("Anderer Ordner …", "Other folder…")) {
                    if let chosen = askForFolder() { folder = chosen }
                }
            }
            Toggle(words("Lagune bei der Anmeldung am Mac starten", "Start Lagune when you log in to this Mac"), isOn: $startsAtLogin)
                .disabled(!canStartAtLogin)
                .frame(maxWidth: .infinity, alignment: .leading)
            if !canStartAtLogin {
                Text(words(
                    "Dafür muss Lagune im Ordner Programme liegen.", "For that, Lagune has to be in the Applications folder."))
                    .font(.callout).foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            Problem(text: problem)
            Spacer(minLength: 0)
            HStack {
                Spacer()
                Button(words("Synchronisieren", "Sync"), action: submit)
                    .buttonStyle(.borderedProminent).controlSize(.large).tint(accent)
                    .keyboardShortcut(.defaultAction)
            }
        }
        .padding(28)
    }

    private func submit() {
        do {
            try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
            if startsAtLogin { try SMAppService.mainApp.register() }
            Task { await sync.choose(folder.path) }
        } catch {
            problem = error.localizedDescription
        }
    }
}

private struct Overview: View {
    @ObservedObject var sync: Sync
    let now: Sync.Now

    private static let changes = [
        "created": words("Neu", "New"), "edited": words("Geändert", "Changed"),
        "moved": words("Verschoben", "Moved"), "deleted": words("Gelöscht", "Deleted"),
    ]

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(alignment: .top, spacing: 12) {
                Title(text: now.title, detail: detail)
                if case .needsYou(let why) = now { action(why) } else { pause }
            }
            .padding([.horizontal, .top], 28).padding(.bottom, 14)
            let items = sync.status?.notSynced ?? []
            List {
                if !items.isEmpty {
                    heading(words("Nicht synchronisiert", "Not synced") + ": " + number(items.count))
                    ForEach(items, id: \.self) { row($0.path, sentence($0)) }
                }
                heading(words("Letzte Änderungen", "Last changes"))
                let changes = sync.status?.recent ?? []
                if changes.isEmpty {
                    Text(words("Noch keine.", "None yet.")).foregroundStyle(.secondary)
                }
                ForEach(changes, id: \.self) { change in
                    row(change.path, [
                        Self.changes[change.what] ?? change.what,
                        change.isSent ? words("von diesem Mac", "from this Mac") : words("vom Server", "from the server"),
                        date(change.time),
                    ].joined(separator: ", "))
                }
            }
            .listStyle(.inset).scrollContentBackground(.hidden)
            // Under the title.
            .padding(.leading, 12)
            // What appears above the rest would be scrolled halfway out of sight.
            .id(items.isEmpty)
        }
    }

    private var detail: String {
        switch now {
        case .needsYou(let why): return sentence(why)
        case .waiting: return words("Lagune versucht es weiter.", "Lagune keeps trying.")
        case .stopping: return words("Das dauert höchstens eine halbe Minute.", "This takes half a minute at most.")
        case .paused: return words("Bis du weitermachst, ändert sich nichts.", "Nothing changes until you go on.")
        default: return short(sync.folder ?? "")
        }
    }

    private var pause: some View {
        Button(now == .paused ? words("Weiter", "Resume") : words("Pause", "Pause")) {
            Task { await sync.setPaused(now != .paused) }
        }
        .disabled(now == .stopping)
    }

    /// What helps against that.
    @ViewBuilder private func action(_ why: Why) -> some View {
        if ["not_there", "unfit_folder", "holds_state", "no_access"].contains(why.code) {
            Button(words("Ordner wählen …", "Choose folder…")) {
                if let folder = askForFolder() { Task { await sync.choose(folder.path) } }
            }
        } else if sync.ended != nil || sync.blind != nil || sync.isStuck {
            Button(words("Jetzt versuchen", "Try now")) { Task { await sync.tryAgain() } }
        } else {
            pause
        }
    }

    /// Not that of a `Section`, which has a background of its own.
    private func heading(_ text: String) -> some View {
        Text(text).font(.callout.bold()).foregroundStyle(.secondary)
            .padding(.top, 8)
            .accessibilityAddTraits(.isHeader)
    }

    private func row(_ path: String, _ detail: String) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(verbatim: path).lineLimit(1).truncationMode(.middle).help(path)
            Text(detail).font(.callout).foregroundStyle(.secondary)
        }
        .padding(.vertical, 3)
        .accessibilityElement(children: .combine)
    }
}

extension Sync.Now {
    /// Why the server does not know this Mac any more.
    var signedOutBy: Why? {
        if case .needsYou(let why) = self, why.code == "signed_out" { return why }
        return nil
    }

    var needsSignIn: Bool { self == .signedOut || signedOutBy != nil }

    /// Also in the menu, so it is short.
    var title: String {
        switch self {
        case .signedOut: return words("Nicht angemeldet", "Not signed in")
        case .noFolder: return words("Kein Ordner gewählt", "No folder chosen")
        case .paused: return words("Pause", "Paused")
        case .synced: return words("Auf dem neuesten Stand", "Up to date")
        case .syncing(nil), .syncing(0?): return words("Der Ordner wird gelesen", "Reading the folder")
        case .syncing(1?): return words("Noch 1 Änderung", "1 change left")
        case .syncing(let left?): return words("Noch \(number(left)) Änderungen", "\(number(left)) changes left")
        case .stopping: return words("Einen Moment", "One moment")
        case .waiting: return words("Keine Verbindung zum Server", "No connection to the server")
        // That goes away by itself, if it is not every time.
        case .needsYou(let why) where why.code == "crashed":
            return words("Lagune startet gleich neu", "Lagune restarts in a moment")
        case .needsYou: return words("Lagune braucht dich", "Lagune needs you")
        }
    }
}

/// One in a disk image or in quarantine is somewhere else the next time.
func isInPlace(_ app: URL) -> Bool {
    !["/Volumes/", "/private/var/folders/"].contains { app.path.hasPrefix($0) }
}

let canStartAtLogin = isInPlace(Bundle.main.bundleURL)

private func short(_ path: String) -> String { (path as NSString).abbreviatingWithTildeInPath }

@MainActor
private func askForFolder() -> URL? {
    let panel = NSOpenPanel()
    (panel.canChooseFiles, panel.canChooseDirectories, panel.canCreateDirectories) = (false, true, true)
    panel.prompt = words("Wählen", "Choose")
    let check = FolderCheck()
    panel.delegate = check
    return withExtendedLifetime(check) { panel.runModal() == .OK ? panel.url : nil }
}

/// `lagune` would refuse that too, but only when the dialog is gone.
private final class FolderCheck: NSObject, NSOpenSavePanelDelegate {
    func panel(_: Any, validate url: URL) throws {
        let state = FileManager.default.homeDirectoryForCurrentUser.appending(path: ".local/state/lagune")
        guard state.pathComponents.starts(with: url.pathComponents) else { return }
        let text = sentence(Why(code: "holds_state", text: ""))
        throw NSError(domain: "Lagune", code: 1, userInfo: [NSLocalizedDescriptionKey: text])
    }
}
