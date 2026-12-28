// Every text of the app, in both languages. German, whatever language the browser has, until
// its user chooses the other one.

import type { Why } from "./api.ts";

const count = (number: number) => number.toLocaleString(language);

/** In a sentence. The quotes and the isolation keep a name from looking like the rest of it. */
const name = (text: string) => `\u2068${text}\u2069`;

const de = {
  // The frame
  skip: "Zum Inhalt springen",
  openMenu: "Menü öffnen",
  menu: "Menü",
  search: "Suchen",
  files: "Dateien",
  recent: "Zuletzt",
  trash: "Papierkorb",
  pinned: "Angeheftet",
  devices: "Geräte",
  current: "aktuell",
  settings: "Einstellungen",
  tabs: "Tabs",
  newTab: "Neuer Tab",
  closeTab: (text: string) => `Tab ${name(text)} schließen`,
  closeOthers: "Andere schließen",
  moveLeft: "Nach links",
  moveRight: "Nach rechts",
  close: "Schließen",
  cancel: "Abbrechen",
  stillRunning: "Wird noch ausgeführt.",
  notDone: (reason: string) => `Das hat nicht geklappt. ${reason}`,
  maybeDone: "Keine Verbindung zum Server. Vielleicht wurde es trotzdem ausgeführt.",
  noName: "Name ohne sichtbare Zeichen",

  // Signing in
  signIn: "Anmelden",
  user: "Name",
  password: "Passwort",
  wrongPassword: "Name oder Passwort ist falsch.",
  notSignedIn: "Die Anmeldung hat nicht geklappt.",
  notKept: "Dein Browser hat die Anmeldung nicht behalten. Erlaube Cookies für diese Seite.",
  signedOut: "Du wurdest abgemeldet. Bitte melde dich neu an.",
  stillSignedIn: "Du bist noch angemeldet.",
  nowSignedIn: (text: string) => `Jetzt ist ${name(text)} angemeldet.`,

  // A list
  path: "Pfad",
  name: "Name",
  changed: "Geändert",
  deleted: "Gelöscht",
  size: "Größe",
  folder: "Ordner",
  newFolder: "Neuer Ordner",
  upload: "Hochladen",
  fileCount: (number: number) => (number === 1 ? "1 Datei" : `${count(number)} Dateien`),
  actions: "Aktionen",
  more: (text: string) => `Aktionen für ${name(text)}`,
  showMore: "Mehr anzeigen",
  emptyFolder: "Hier ist noch nichts",
  emptyFolderText: "Lade deine ersten Dateien hoch.",
  emptyRecent: "Noch keine Dateien",
  emptyRecentText: "Lade unter „Dateien“ etwas hoch.",
  emptyTrash: "Der Papierkorb ist leer",
  leftOut: (number: number) =>
    number === 1
      ? "1 weitere Datei fehlt in der Liste, weil ihr Pfad zu lang ist."
      : `${count(number)} weitere Dateien fehlen in der Liste, weil ihr Pfad zu lang ist.`,
  toFiles: "Zu den Dateien",
  notShown: "Das lässt sich nicht anzeigen",
  again: "Nochmal versuchen",
  drop: "Loslassen, um hier hochzuladen",
  allSynced: "Alles synchronisiert",
  deviceSeen: (device: string, ago: string) => `${name(device)} zuletzt ${ago}`,
  seen: (ago: string) => `zuletzt ${ago}`,
  seenNow: "gerade verbunden",

  // What can be done
  open: "Öffnen",
  openInTab: "In neuem Tab öffnen",
  openFolder: "Ordner öffnen",
  download: "Herunterladen",
  rename: "Umbenennen",
  move: "Verschieben",
  older: "Ältere Versionen",
  remove: "Löschen",
  pin: "Anheften",
  unpin: "Nicht mehr anheften",
  restore: "Wiederherstellen",
  restoreThis: (text: string) => `${name(text)} wiederherstellen`,
  create: "Erstellen",
  created: (text: string) => `${name(text)} erstellt.`,
  renamed: (text: string) => `Umbenannt in ${name(text)}.`,
  moved: (text: string, folder: string) => `${name(text)} nach ${name(folder)} verschoben.`,
  removed: (text: string) => `${name(text)} ist im Papierkorb.`,
  removedFolder: (text: string) => `${name(text)} gelöscht.`,
  restored: (text: string) => `${name(text)} wiederhergestellt.`,
  renameTitle: (text: string) => `${name(text)} umbenennen`,
  newName: "Neuer Name",
  removeTitle: (text: string) => `${name(text)} löschen?`,
  removeFile: "Du kannst die Datei im Papierkorb wiederherstellen.",
  removeFolder:
    "Der Ordner wird mit allem darin gelöscht. Die Dateien kannst du im Papierkorb wiederherstellen.",
  removeEmpty: "In diesem Ordner sind keine Dateien. Er lässt sich nicht wiederherstellen.",
  moveTitle: (text: string) => `${name(text)} verschieben`,
  moveHere: "Hierher verschieben",
  backTo: (folder: string) => `Zurück zu ${name(folder)}`,
  takenIn: (folder: string) => `In ${name(folder)} gibt es schon etwas mit diesem Namen.`,
  noFolders: "Hier sind keine weiteren Ordner.",
  whyNotInto: {
    "inside itself": "Ein Ordner passt nicht in sich selbst.",
    "here already": "Hier liegt es schon.",
    taken: "Hier gibt es schon etwas mit diesem Namen.",
  },

  // One file
  look: "Ansehen",
  browser: "Browser",
  preview: (text: string) => `Vorschau von ${name(text)}`,
  loading: "Wird geladen",
  currentVersion: "Aktuell",
  noPreview: "Für diese Datei gibt es keine Vorschau.",
  noViewer: "Dieser Browser zeigt keine PDFs an. Lade die Datei herunter, um sie zu lesen.",
  tooLarge: "Die Datei ist zu groß für eine Vorschau.",
  damaged: "Dieses Bild ist beschädigt.",
  onlyBeginning: "Nur der Anfang wird gezeigt.",
  unknownDate: "Datum unbekannt",

  // Uploading
  uploads: "Uploads",
  sending: "Wird hochgeladen",
  uploading: (number: number, all: number) => `${count(number)} von ${count(all)} hochgeladen`,
  uploaded: (number: number) =>
    number === 1 ? "1 Datei hochgeladen." : `${count(number)} Dateien hochgeladen.`,
  uploadOpen: (number: number) =>
    number === 1 ? "1 Datei wurde nicht hochgeladen." : `${count(number)} Dateien wurden nicht hochgeladen.`,
  uploadsLost: (number: number) =>
    number === 1
      ? "1 Datei wurde nicht hochgeladen, weil ihr Konto hier abgemeldet wurde."
      : `${count(number)} Dateien wurden nicht hochgeladen, weil ihr Konto hier abgemeldet wurde.`,
  uploadsUnsure: (number: number) =>
    number === 1
      ? "Bei 1 Datei ist nicht sicher, ob sie noch angekommen ist."
      : `Bei ${count(number)} Dateien ist nicht sicher, ob sie noch angekommen sind.`,
  uploadAsks: (number: number) =>
    number === 1 ? "1 Datei wartet auf deine Antwort." : `${count(number)} Dateien warten auf deine Antwort.`,
  stop: "Stoppen",
  stopAll: "Alle stoppen",
  decide: "Entscheiden",
  waiting: "Wartet",
  asking: "Name schon vergeben",
  stopped: "Gestoppt",
  maybeArrived: "Gestoppt, vielleicht schon angekommen",
  takenTitle: (text: string) => `${name(text)} gibt es hier schon`,
  takenText: "Was soll mit der neuen Datei passieren?",
  changedText: "Ein anderes Gerät hat die Datei gerade geändert. Das ist der Stand von jetzt:",
  there: "Vorhanden",
  yours: "Neu",
  newVersion: "Neue Version",
  keepBoth: "Beide behalten",
  leaveOut: "Weglassen",
  forAll: (number: number) =>
    number === 1 ? "Auch für die andere Datei" : `Auch für die ${count(number)} anderen Dateien`,

  // Searching and settings
  searchFor: "Dateien und Ordner suchen",
  nothingFound: "Nichts gefunden. Versuche einen Teil des Namens.",
  found: (number: number) => (number === 1 ? "1 Treffer" : `${count(number)} Treffer`),
  language: "Sprache",
  appearance: "Aussehen",
  system: "System",
  light: "Hell",
  dark: "Dunkel",
  signOut: "Abmelden",
  signOutTitle: "Trotzdem abmelden?",
  signOutText: (number: number) =>
    number === 1
      ? "1 Datei ist noch nicht hochgeladen. Das Hochladen wird dann beendet."
      : `${count(number)} Dateien sind noch nicht hochgeladen. Das Hochladen wird dann beendet.`,

  // What went wrong
  why: {
    name: "Der Server nimmt diesen Namen nicht an.",
    taken: "Hier gibt es schon etwas mit diesem Namen.",
    changed: "Ein anderes Gerät war schneller. Es wurde nichts verändert, du siehst jetzt den neuen Stand.",
    gone: "Das gibt es nicht mehr.",
    "signed out": "Du wurdest abgemeldet.",
    "too often": "Zu viele Versuche. Versuch es in 10 Minuten noch einmal.",
    busy: "Gerade werden zu viele Dateien geladen. Versuch es gleich noch einmal.",
    full: "Der Speicher des Servers ist voll.",
    offline: "Keine Verbindung zum Server.",
    outdated: "Die App wurde aktualisiert. Lade diese Seite neu.",
    server: "Der Server hat ein Problem.",
  } satisfies Record<Why, string>,
  unreadable: "Das ist ein Ordner oder eine Datei, die sich nicht lesen lässt.",
  problem: {
    empty: "Gib einen Namen ein.",
    sign: "Ein Name darf keinen Schrägstrich enthalten.",
    dots: "Dieser Name ist nicht möglich.",
    long: "Der Name ist zu lang.",
    reserved: "Dieser Name ist nicht möglich, weil Geräte ihn selbst brauchen.",
  },
};

type Words = typeof de;

const en: Words = {
  skip: "Skip to content",
  openMenu: "Open menu",
  menu: "Menu",
  search: "Search",
  files: "Files",
  recent: "Recent",
  trash: "Trash",
  pinned: "Pinned",
  devices: "Devices",
  current: "up to date",
  settings: "Settings",
  tabs: "Tabs",
  newTab: "New tab",
  closeTab: (text) => `Close tab ${name(text)}`,
  closeOthers: "Close others",
  moveLeft: "Move left",
  moveRight: "Move right",
  close: "Close",
  cancel: "Cancel",
  stillRunning: "This is still being done.",
  notDone: (reason) => `That did not work. ${reason}`,
  maybeDone: "No connection to the server. It may have been done all the same.",
  noName: "Name without visible characters",

  signIn: "Sign in",
  user: "Name",
  password: "Password",
  wrongPassword: "The name or the password is wrong.",
  notSignedIn: "Signing in did not work.",
  notKept: "Your browser did not keep the sign-in. Allow cookies for this page.",
  signedOut: "You were signed out. Please sign in again.",
  stillSignedIn: "You are still signed in.",
  nowSignedIn: (text) => `${name(text)} is signed in now.`,

  path: "Path",
  name: "Name",
  changed: "Changed",
  deleted: "Deleted",
  size: "Size",
  folder: "Folder",
  newFolder: "New folder",
  upload: "Upload",
  fileCount: (number) => (number === 1 ? "1 file" : `${count(number)} files`),
  actions: "Actions",
  more: (text) => `Actions for ${name(text)}`,
  showMore: "Show more",
  emptyFolder: "Nothing here yet",
  emptyFolderText: "Upload your first files.",
  emptyRecent: "No files yet",
  emptyRecentText: "Upload something in “Files”.",
  emptyTrash: "The trash is empty",
  leftOut: (number) =>
    number === 1
      ? "1 more file is missing in the list, because its path is too long."
      : `${count(number)} more files are missing in the list, because their paths are too long.`,
  toFiles: "Go to files",
  notShown: "This cannot be shown",
  again: "Try again",
  drop: "Drop here to upload",
  allSynced: "Everything is synced",
  deviceSeen: (device, ago) => `${name(device)} last seen ${ago}`,
  seen: (ago) => `last seen ${ago}`,
  seenNow: "just connected",

  open: "Open",
  openInTab: "Open in new tab",
  openFolder: "Open folder",
  download: "Download",
  rename: "Rename",
  move: "Move",
  older: "Older versions",
  remove: "Delete",
  pin: "Pin",
  unpin: "Unpin",
  restore: "Restore",
  restoreThis: (text) => `Restore ${name(text)}`,
  create: "Create",
  created: (text) => `${name(text)} was created.`,
  renamed: (text) => `Renamed to ${name(text)}.`,
  moved: (text, folder) => `${name(text)} was moved to ${name(folder)}.`,
  removed: (text) => `${name(text)} is in the trash.`,
  removedFolder: (text) => `${name(text)} was deleted.`,
  restored: (text) => `${name(text)} was restored.`,
  renameTitle: (text) => `Rename ${name(text)}`,
  newName: "New name",
  removeTitle: (text) => `Delete ${name(text)}?`,
  removeFile: "You can restore the file from the trash.",
  removeFolder:
    "The folder is deleted with everything in it. You can restore the files from the trash.",
  removeEmpty: "There are no files in this folder. It cannot be restored.",
  moveTitle: (text) => `Move ${name(text)}`,
  moveHere: "Move here",
  backTo: (folder) => `Back to ${name(folder)}`,
  takenIn: (folder) => `There is something with this name in ${name(folder)} already.`,
  noFolders: "There are no more folders in here.",
  whyNotInto: {
    "inside itself": "A folder does not fit into itself.",
    "here already": "It is here already.",
    taken: "There is something with this name here already.",
  },

  look: "View",
  browser: "Browser",
  preview: (text) => `Preview of ${name(text)}`,
  loading: "Loading",
  currentVersion: "Current",
  noPreview: "There is no preview for this file.",
  noViewer: "This browser does not show PDFs. Download the file to read it.",
  tooLarge: "The file is too large for a preview.",
  damaged: "This image is damaged.",
  onlyBeginning: "Only the beginning is shown.",
  unknownDate: "Date unknown",

  uploads: "Uploads",
  sending: "Uploading",
  uploading: (number, all) => `${count(number)} of ${count(all)} uploaded`,
  uploaded: (number) => (number === 1 ? "1 file uploaded." : `${count(number)} files uploaded.`),
  uploadOpen: (number) =>
    number === 1 ? "1 file was not uploaded." : `${count(number)} files were not uploaded.`,
  uploadsLost: (number) =>
    number === 1
      ? "1 file was not uploaded, because its account was signed out here."
      : `${count(number)} files were not uploaded, because their account was signed out here.`,
  uploadsUnsure: (number) =>
    number === 1
      ? "It is not certain whether 1 file has still arrived."
      : `It is not certain whether ${count(number)} files have still arrived.`,
  uploadAsks: (number) =>
    number === 1 ? "1 file waits for your answer." : `${count(number)} files wait for your answer.`,
  stop: "Stop",
  stopAll: "Stop all",
  decide: "Decide",
  waiting: "Waiting",
  asking: "Name is taken",
  stopped: "Stopped",
  maybeArrived: "Stopped, may have arrived already",
  takenTitle: (text) => `${name(text)} is here already`,
  takenText: "What should happen to the new file?",
  changedText: "Another device has just changed the file. This is what is there now:",
  there: "Already here",
  yours: "New",
  newVersion: "New version",
  keepBoth: "Keep both",
  leaveOut: "Leave out",
  forAll: (number) =>
    number === 1 ? "Also for the other file" : `Also for the ${count(number)} other files`,

  searchFor: "Search files and folders",
  nothingFound: "Nothing found. Try a part of the name.",
  found: (number) => (number === 1 ? "1 result" : `${count(number)} results`),
  language: "Language",
  appearance: "Appearance",
  system: "System",
  light: "Light",
  dark: "Dark",
  signOut: "Sign out",
  signOutTitle: "Sign out all the same?",
  signOutText: (number) =>
    number === 1
      ? "1 file is not uploaded yet. The upload ends then."
      : `${count(number)} files are not uploaded yet. The upload ends then.`,

  why: {
    name: "The server does not accept this name.",
    taken: "There is something with this name here already.",
    changed: "Another device was faster. Nothing was changed, and you now see the new state.",
    gone: "This does not exist any more.",
    "signed out": "You were signed out.",
    "too often": "Too many tries. Try again in 10 minutes.",
    busy: "Too many files are being loaded right now. Try again in a moment.",
    full: "The storage of the server is full.",
    offline: "No connection to the server.",
    outdated: "The app was updated. Reload this page.",
    server: "The server has a problem.",
  },
  unreadable: "This is a folder, or a file that cannot be read.",
  problem: {
    empty: "Enter a name.",
    sign: "A name cannot have a slash in it.",
    dots: "This name is not possible.",
    long: "The name is too long.",
    reserved: "This name is not possible, because devices need it themselves.",
  },
};

export const language = localStorage.getItem("language") === "en" ? "en" : "de";

export const words = language === "de" ? de : en;
