import sys
S, A, V = "mac/app/Sync.swift", "mac/app/App.swift", "mac/app/Views.swift"
CHANGES = {
  "quit-now": [(A, "return .terminateLater", "return .terminateNow")],
  "offline-is-synced": [(S, 'reason.code != "no_answer" else { return .waiting }', 'reason.code != "no_answer" else { return .synced }')],
  "folder-stays": [(S, 'UserDefaults.standard.removeObject(forKey: "folder")\n        folder = nil', "")],
  "two-apps": [(A, "|| errno != EWOULDBLOCK { return true }", "|| true { return true }")],
  "always-http": [(V, '(isHere ? "http://" : "https://")', '"http://"')],
  "no-signed-out-note": [(V, "note: now.signedOutBy.map(sentence)", "note: nil")],
  "no-close": [(S, "try? input?.fileHandleForWriting.close()\n", "\n")],
  "no-backoff": [(S, "min(pow(2, Double(failures)), 60)", "0.1")],
  "never-stuck": [(S, "let isStuck = silentSince.map { clock.now - $0 > .seconds(15) } ?? false", "let isStuck = false")],
  "blind-hidden": [(S, "if let blind { return .needsYou(blind) }", "")],
  "reopen-ignored": [(A, "isQuitting = false\n        openWindow()", "openWindow()")],
}
for name in sys.argv[1].split(","):
    for path, old, new in CHANGES[name]:
        text = open(path).read()
        assert text.count(old) == 1, (name, old, text.count(old))
        open(path, "w").write(text.replace(old, new))
    print("changed:", name)
