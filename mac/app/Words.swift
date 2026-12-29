import Foundation

private let isGerman = Bundle.main.preferredLocalizations.first == "de"

/// Every text is there in both languages, side by side.
func words(_ german: String, _ english: String) -> String { isGerman ? german : english }

func date(_ time: TimeInterval) -> String {
    let formatter = DateFormatter()
    formatter.locale = Locale(identifier: isGerman ? "de" : "en")
    formatter.dateStyle = .short
    formatter.timeStyle = .short
    formatter.doesRelativeDateFormatting = true
    formatter.formattingContext = .middleOfSentence
    return formatter.string(from: Date(timeIntervalSince1970: time))
}

func number(_ number: Int) -> String {
    number.formatted(.number.locale(Locale(identifier: isGerman ? "de" : "en")))
}

/// Why something does not work. The codes are from `Error::code`.
func sentence(_ why: Why) -> String {
    switch why.code {
    case "crashed":
        return words(
            "Das Programm dahinter wurde unerwartet beendet.",
            "The program behind it has ended unexpectedly.")
    case "signed_out":
        return words(
            "Dieser Mac wurde abgemeldet. Deine Dateien sind noch hier.",
            "This Mac was signed out. Your files are still here.")
    case "keychain":
        return words(
            "Der Schlüsselbund gibt die Anmeldung nicht heraus. Nach einer neuen Version fragt macOS einmal nach dem Passwort dieses Macs.",
            "The keychain does not give the sign-in away. After an update, macOS asks once for the password of this Mac.")
    case "not_there":
        return words(
            "Der Ordner ist nicht da, oder es ist ein anderer. Ist sein Laufwerk angeschlossen?",
            "The folder is not there, or it is another one. Is its disk connected?")
    case "unfit_folder":
        return words(
            "Dieser Ordner geht nicht. Er liegt nicht auf einem Laufwerk mit APFS, oder ein anderes Programm wie iCloud synchronisiert ihn schon.",
            "This folder does not work. It is not on a disk with APFS, or another program such as iCloud syncs it already.")
    case "holds_state":
        return words(
            "Dieser Ordner geht nicht, denn darin liegt auch, was sich Lagune selbst merkt. Nimm einen Ordner nur für Lagune, zum Beispiel einen neuen in deinem Benutzerordner.",
            "This folder does not work, because it also contains what Lagune itself keeps. Use a folder only for Lagune, for example a new one in your home folder.")
    case "damaged":
        return words(
            "Was sich Lagune auf diesem Mac merkt, ist beschädigt. Deine Dateien sind noch da. Wähl im Menü „Diesen Mac abmelden“ und melde dich neu an.",
            "What Lagune keeps on this Mac is damaged. Your files are still there. Choose “Sign this Mac out” in the menu, and sign in again.")
    case "no_program":
        return words(
            "Ein Teil von Lagune fehlt oder lässt sich nicht starten. Lade die App neu und ersetze sie.",
            "A part of Lagune is missing or does not start. Download the app again and replace it.")
    case "stuck":
        return words(
            "Seit einer Weile geht es nicht weiter. Vielleicht antwortet der Server nicht mehr.",
            "Nothing has happened for a while. Maybe the server does not answer any more.")
    case "no_access":
        return words(
            "macOS lässt Lagune nicht in den Ordner. Erlauben kannst du das in den Systemeinstellungen unter Datenschutz & Sicherheit, Dateien & Ordner.",
            "macOS does not let Lagune into the folder. You can allow it in System Settings, under Privacy & Security, Files & Folders.")
    case "some":
        return words(
            "Einiges ließ sich nicht synchronisieren. Lagune versucht es weiter.",
            "Some things could not be synced. Lagune keeps trying.")
    case "runs_already":
        return words(
            "Ein anderes Programm synchronisiert diesen Ordner schon.",
            "Another program syncs this folder already.")
    case "disk_full":
        return words("Auf diesem Mac ist kein Platz mehr.", "This Mac has no space left.")
    case "server_full":
        return words(
            "Der Speicher des Servers ist fast voll. Neues bleibt hier und wird gesendet, sobald wieder Platz ist.",
            "The storage of the server is almost full. What is new stays here and is sent as soon as there is space.")
    case "no_answer":
        return words(
            "Der Server antwortet nicht. Ist die Adresse richtig, und ist dieser Mac im Internet?",
            "The server does not answer. Is the address right, and is this Mac online?")
    case "no_lagune":
        return words(
            "Unter dieser Adresse antwortet kein Lagune-Server, oder er ist älter als diese App.",
            "What answers at this address is not a Lagune server, or it is older than this app.")
    case "wrong_certificate":
        return words(
            "Das Zertifikat des Servers ist ungültig. Vielleicht ist es abgelaufen, oder es gehört zu einer anderen Adresse. Es wurde nichts gesendet.",
            "The certificate of the server is not valid. It may have expired, or belong to another address. Nothing was sent.")
    case "not_encrypted":
        return words(
            "Die Adresse muss mit https beginnen. Sonst könnte unterwegs jeder mitlesen.",
            "The address has to begin with https. Otherwise everyone on the way could read along.")
    case "wrong_password":
        return words("Konto oder Passwort ist falsch.", "The account or the password is wrong.")
    case "too_many_tries":
        return words(
            "Das waren zu viele Versuche. Versuch es in zehn Minuten noch einmal.",
            "Too many attempts. Try again in ten minutes.")
    case "code_needed":
        return words(
            "Gib auch den Code aus der App auf deinem Handy ein.",
            "Enter the code from the app on your phone too.")
    case "wrong_code":
        return words(
            "Der Code ist falsch oder wurde schon benutzt. Wenn die App ihn gerade zeigt, geht vielleicht die Uhr des Handys oder die des Servers falsch.",
            "The code is wrong or was used before. If the app shows it right now, the clock of the phone or of the server may be wrong.")
    case "two_codes":
        return words(
            "Es gab viele falsche Codes mit dem richtigen Passwort. Darum reicht einer jetzt nicht. Gib zwei nacheinander ein, zum Beispiel 123456 654321: den, den die App gerade zeigt, und dann den nächsten. Waren die falschen nicht von dir, ändere danach dein Passwort.",
            "There were many wrong codes with the right password. So one is not enough now. Enter two in a row, for example 123456 654321: the one that the app shows now, and then the next one. If the wrong ones were not yours, change your password after this.")
    default:
        return why.text
    }
}

/// Why one file or folder is not synced.
func sentence(_ item: Status.LeftOut) -> String {
    switch item.code {
    case "rule": return words("Eine Regel schließt es aus.", "A rule leaves it out.")
    case "git":
        return words(
            "Die Daten von Git werden nie synchronisiert. Commits ohne Push sind nur hier.",
            "Git's own data is never synced. Commits that were not pushed are only here.")
    case "resource_fork":
        return words(
            "Die Datei wird synchronisiert, aber nicht ihr zweiter Inhalt, den nur macOS kennt (Resource Fork).",
            "The file is synced, but not its second content that only macOS knows (resource fork).")
    case "left_out_before":
        return words(
            "Eine Regel hat es ausgeschlossen. Die gibt es nicht mehr. Benenn es um, dann wird es synchronisiert.",
            "A rule left it out that is gone now. Rename it to sync it.")
    case "link":
        return words("Symbolische Links werden nicht synchronisiert.", "Symbolic links are not synced.")
    case "special": return words("Es ist weder Datei noch Ordner.", "It is neither a file nor a folder.")
    case "other_disk": return words("Es liegt auf einem anderen Laufwerk.", "It is on another disk.")
    case "repository":
        return words(
            "Lagune kann nicht lesen, was Git darin verwaltet.",
            "Lagune cannot read what Git tracks in it.")
    case "placeholder":
        return words(
            "Der Inhalt liegt nur in der Cloud eines anderen Programms, zum Beispiel iCloud.",
            "Its content is only in the cloud of another program, such as iCloud.")
    case "not_unicode":
        return words("Der Name ist kein gültiger Text.", "Its name is not valid text.")
    case "no_access": return words("Dafür fehlt die Berechtigung.", "The permission for it is missing.")
    case "unreadable": return words("Es lässt sich nicht lesen.", "It cannot be read.")
    case "name_taken":
        return words("Der Name ist auf diesem Mac schon vergeben.", "Its name is taken on this Mac.")
    case "damaged": return words("Es kam beschädigt an.", "It arrived damaged.")
    case "changes": return words("Es ändert sich die ganze Zeit.", "It changes all the time.")
    case "waits":
        return words(
            "Es wartet auf etwas anderes, das gerade nicht geht.",
            "It waits for something else that is not possible now.")
    case "server_lost_it":
        return words("Der Server hat den Inhalt nicht mehr.", "The server does not have the content any more.")
    default: return sentence(Why(code: item.code, text: item.text))
    }
}
