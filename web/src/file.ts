// One file: the column on the right with its preview and its older versions, and the large preview.

import * as api from "./api.ts";
import { failure } from "./folder.ts";
import { date, size } from "./names.ts";
import { button, closeOutside, create, icon, iconButton, newName, openDialog, shown } from "./page.ts";
import { load } from "./preview.ts";
import { language, words } from "./words.ts";

/** Larger ones are only loaded if their user asks for it. */
const SMALL = 8 * 1000 * 1000;

const IMAGE = /\.(avif|gif|jpe?g|png|webp|heic|svg|tiff?)$/i;

export function fileIcon(name: string, className = "ic"): SVGElement {
  return icon(IMAGE.test(name) ? "image" : "file", className);
}

export function downloadLink(id: string, name: string, version?: number): HTMLAnchorElement {
  // Where it is saved, it should not look like something else either.
  return create("a", { href: api.fileUrl(id, version), download: shown(name) });
}

/** What belongs to a file besides what can be read in it. */
export interface Handlers {
  close(): void;
  openMenu(anchor: Element): void;
  /** Says itself what came of it. */
  restore(path: string, version: number, seen: string): Promise<void>;
}

/** Everything in it ends with `signal`. */
export function fileColumn(file: api.Entry, handlers: Handlers, signal: AbortSignal): HTMLElement {
  const name = shown(file.name);
  const open = button("btn alt wide", words.look, () => look(file), "look");
  // Only for the eye and the mouse. Everybody else has the button below, and does not want to hear the
  // beginning of the file.
  const box = create("div", {
    className: "mini thumb",
    ariaHidden: "true",
    onclick: () => {
      open.focus();
      look(file);
    },
  });
  box.append(fileIcon(file.name));
  if (!/\.pdf$/i.test(file.name) && (file.size ?? Infinity) <= SMALL) {
    void show(box, file, signal, true).catch(() => box.replaceChildren(fileIcon(file.name)));
  }
  const download = downloadLink(file.id, file.name);
  download.className = "btn alt wide";
  download.append(icon("down"), words.download);
  const more = iconButton("more show", words.more(name), "more", () => handlers.openMenu(more));
  more.ariaHasPopup = "menu";
  const shut = iconButton("more show shut-file", words.close, "close", handlers.close);
  const title = create("h3", { textContent: name, ariaLevel: "2", tabIndex: -1 });
  const older = create("div", { className: "versions" });
  void showVersions(older, file, handlers, signal);
  const column = create(
    "aside",
    { className: "insp", ariaLabel: name },
    create("div", { className: "insp-head" }, title, more, shut),
    box,
    open,
    download,
    create("h3", { textContent: words.older, ariaLevel: "2" }),
    older,
  );
  // The row of the menu knows by this where the focus comes from.
  column.dataset["id"] = file.id;
  return column;
}

async function showVersions(
  place: HTMLElement,
  file: api.Entry,
  handlers: Handlers,
  signal: AbortSignal,
): Promise<void> {
  place.replaceChildren(create("p", { className: "m", textContent: words.loading }));
  let found: api.Versions | undefined;
  const why = await failure(async () => (found = await api.versions(file.id, signal))).catch(() => {});
  if (signal.aborted) return;
  if (!found) {
    place.replaceChildren(create("p", { className: "m", textContent: words.why[why || "server"] }));
    return;
  }
  const { path, versions, seen } = found;
  const rows = versions.map((version) => {
    const { changed } = version;
    const time = changed === null ? words.unknownDate : date(changed, language, true);
    const details = [
      version.current ? words.currentVersion : undefined,
      // As api.ts names those that sign in here. Which one it was, nobody knows by the time in it.
      /^Web browser, /.test(version.device ?? "") ? words.browser : version.device && shown(version.device),
      version.size !== null && size(version.size, language),
    ].filter((text) => text);
    const restore = () => handlers.restore(path, version.version, seen);
    const open = button("version", time, () => look(file, version.current ? undefined : { version, time, restore }));
    const row = create("li", { className: "row" }, open);
    if (!version.current) {
      const again = button("link m", words.restore, () => void restore());
      again.ariaLabel = words.restoreThis(time);
      row.append(again);
    }
    if (details.length > 0) {
      const more = create("div", { id: newName(), className: "m fine", textContent: details.join(", ") });
      open.setAttribute("aria-describedby", more.id);
      row.append(more);
    }
    return row;
  });
  place.replaceChildren(create("ul", { className: "plain", role: "list" }, ...rows));
}

/**
 * As large as the window allows, for a file as it is now or as it was. It has an entry of its own in
 * the history of the browser, so that going back closes it, as people expect of what fills a phone.
 */
export function look(
  file: api.Entry,
  old?: { version: api.Version; time: string; restore: () => Promise<void> },
): void {
  const closing = new AbortController();
  const title = create("h2", { id: newName(), textContent: shown(file.name) });
  const box = create("div", { className: "shown" });
  const version = old?.version.version;
  const download = downloadLink(file.id, file.name, version);
  download.className = "btn alt";
  download.append(icon("down"), words.download);
  const acts = create("div", { className: "acts" }, download);
  const dialog = create("dialog", { className: "dialog view" });
  if (old) {
    const restore = () => {
      dialog.close();
      void old.restore();
    };
    acts.append(button("btn alt", words.restore, restore, "restore"));
  }
  acts.append(button("btn", words.close, () => dialog.close()));
  const head = create("div", {}, title);
  if (old) head.append(create("p", { className: "m", textContent: old.time }));
  dialog.append(create("div", { className: "view-head" }, head, acts), box);
  dialog.setAttribute("aria-labelledby", title.id);
  dialog.addEventListener("close", () => {
    closing.abort();
    if (Object(history.state).passing) history.back();
  });
  closeOutside(dialog);
  openDialog(dialog);
  // Nobody comes back to a `passing` entry, see `arrive` in app.ts.
  history.pushState({ ...Object(history.state), over: false, passing: true }, "");
  const wanted = { ...file, size: old ? old.version.size : file.size };
  void show(box, version === undefined ? wanted : { ...wanted, version }, closing.signal, false);
}

/** Fills `box` with what can be shown. A small one leaves out everything that needs room. */
async function show(
  box: HTMLElement,
  file: { id: string; name: string; size: number | null; version?: number },
  signal: AbortSignal,
  isSmall: boolean,
): Promise<void> {
  const note = (text: string) => {
    const said = create("p", { className: "m", role: "status", textContent: text });
    box.replaceChildren(isSmall ? fileIcon(file.name) : said);
  };
  if (!isSmall) note(words.loading);
  let preview: Awaited<ReturnType<typeof load>>;
  try {
    preview = await load(file, signal, !isSmall && navigator.pdfViewerEnabled);
  } catch (error) {
    if (signal.aborted) return;
    const why = error instanceof api.Failed ? error.why : "server";
    note(words.why[why]);
    if (isSmall || why === "gone" || why === "signed out") return;
    const again = button("btn alt", words.again, () => {
      // This button goes, and the focus must not go with it.
      box.closest("dialog")?.querySelector<HTMLElement>("button.btn:not(.alt)")?.focus();
      void show(box, file, signal, isSmall);
    });
    box.append(again);
    return;
  }
  if (signal.aborted) return;
  if (preview.kind === "none") return note(words.noPreview);
  if (preview.kind === "no viewer") return note(words.noViewer);
  if (preview.kind === "large") return note(words.tooLarge);
  if (preview.kind === "text") {
    const { text, whole } = preview;
    const pre = create("pre", { textContent: isSmall ? text.slice(0, 1200) : text });
    box.replaceChildren(pre);
    if (isSmall) return;
    // So that the keyboard can scroll it.
    pre.tabIndex = 0;
    pre.role = "region";
    pre.ariaLabel = words.preview(shown(file.name));
    if (!whole) box.prepend(create("p", { className: "m", textContent: words.onlyBeginning }));
    return;
  }
  const url = URL.createObjectURL(preview.blob);
  signal.addEventListener("abort", () => URL.revokeObjectURL(url));
  if (preview.kind === "pdf") {
    // The viewer of the browser. The policy lets nothing but our own bytes into a frame.
    box.replaceChildren(create("iframe", { src: url, title: words.preview(shown(file.name)) }));
    return;
  }
  const image = create("img", { src: url, alt: isSmall ? "" : shown(file.name) });
  try {
    await image.decode();
  } catch {
    if (!signal.aborted) note(words.damaged);
    return;
  }
  if (!signal.aborted) box.replaceChildren(image);
}
