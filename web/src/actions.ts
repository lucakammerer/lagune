// What can be done to a file or a folder. Nothing asks whether it is meant: what was done says how to take
// it back. Names are typed in the place where they are, and stay there until it has worked.

import * as api from "./api.ts";
import { type Asked, type Current, failure, whyNotInto } from "./folder.ts";
import { enter } from "./motion.ts";
import { freeName, key, problem, sorted, visible } from "./names.ts";
import { ask, button, create, did, icon, type Outcome, shown, warn } from "./page.ts";
import type { List } from "./rows.ts";
import { wayOf } from "./search.ts";
import { language, words } from "./words.ts";

/** What the actions need of the rest of the app. */
export interface Place {
  current: Current;
  /** Shows what is there now, or the sign-in if that is why nothing was done. */
  refresh(why?: api.Why): void;
  /** Whether its user has the list of this folder in front of them. */
  isShown(folder: string): boolean;
  /** Something is being done to this one. */
  busy(id: string, isBusy: boolean): void;
}

/** A name in which nobody sees anything is no name for somebody who types it. */
function wrongName(name: string, parent: string): string | undefined {
  const wrong = visible(name) === undefined ? "empty" : problem(name, parent);
  return wrong && words.problem[wrong];
}

/**
 * What its user saw when they opened the menu, `asked`, counts until it is done. If another device was
 * faster, they are told and see the new state, and what they see then counts for the next try.
 */
function since(current: Current, asked: Asked) {
  return async (act: (asked: Asked) => Promise<api.Why | undefined>): Promise<api.Why | undefined> => {
    const why = await act(asked);
    if (why === "changed") asked = { ...asked, seen: current.asked.seen };
    return why;
  };
}

/** Whether trying again can help. */
const CANNOT = new Set<api.Why>(["changed", "gone", "inside itself", "outdated"]);

/** What came of taking something back: `text` if it worked. `folder` is the one where that can be seen. */
function came(place: Place, why: api.Why | undefined, text: string, folder?: string): Outcome | undefined {
  if (api.isOut(why)) return undefined;
  place.refresh(why);
  if (why) return { text: words.why[why], kind: CANNOT.has(why) ? "over" : "failed" };
  return { text, kind: folder !== undefined && place.isShown(folder) ? "seen" : "done" };
}

/** Something else has been done to it since, so that must stay. */
function elsewhere(place: Place, text: string): Outcome {
  place.refresh();
  return { text, kind: "over" };
}

export function rename(place: Place, list: List, entry: api.Entry, asked: Asked): void {
  const { current } = place;
  const { id } = asked;
  const change = since(current, asked);
  // The end says what kind of file it is, and most people want to keep that.
  const dot = entry.name.lastIndexOf(".");
  const end = !entry.folder && dot > 0 ? dot : entry.name.length;
  const act = async (name: string) => {
    if (name === entry.name) return undefined;
    const wrong = wrongName(name, id);
    if (wrong) return wrong;
    const why = await change((asked) => current.move(entry, id, name, asked));
    if (why) {
      place.refresh(why);
      return api.isOut(why) ? "" : words.why[why];
    }
    did(words.renamed(shown(name)), { isSeen: place.isShown(id) });
    return undefined;
  };
  const lost = (name: string, problem: string) => warn(words.notRenamed(shown(entry.name), shown(name), problem));
  void list.edit(entry.id, entry.name, end, { act, lost, done: () => place.refresh(), drop: () => {} });
}

/** `draft` is a row that is only here until the server has it, with the id that it gets there. */
export function newFolder(place: Place, list: List, draft: api.Entry, drop: () => void): void {
  const { current } = place;
  const { id } = current;
  const change = since(current, current.asked);
  const act = async (name: string) => {
    const wrong = wrongName(name, id);
    if (wrong) return wrong;
    const why = await change((asked) => current.createFolder(name, asked, draft.id));
    if (why) {
      place.refresh(why);
      return api.isOut(why) ? "" : words.why[why];
    }
    did(words.created(shown(name)), { isSeen: place.isShown(id) });
    return undefined;
  };
  const lost = (name: string, problem: string) => {
    drop();
    warn(words.notCreated(shown(name), problem));
  };
  const end = () => {
    drop();
    place.refresh();
  };
  void list.edit(draft.id, draft.name, draft.name.length, { act, lost, done: end, drop: end });
}

export function draftFolder(folder: api.Folder): api.Entry {
  const taken = new Set(folder.entries.map(({ name }) => key(name)));
  const isTaken = (name: string) => taken.has(key(name));
  const name = isTaken(words.newFolder) ? freeName(words.newFolder, isTaken) : words.newFolder;
  return { id: api.newId(), name, folder: true, size: null, changed: null };
}

/** `folder` is the one it is in, as its user sees it. */
export async function remove(place: Place, entry: api.Entry, id: string, folder: api.Folder): Promise<void> {
  const { current } = place;
  const path = [...folder.path, entry].map(({ name }) => name).join("/");
  place.busy(entry.id, true);
  let deletion = "";
  const why = await current.remove(entry, { id, seen: folder.seen }, (one) => (deletion = one));
  place.busy(entry.id, false);
  if (api.isOut(why)) return;
  place.refresh(why);
  if (why) return warn(words.why[why]);
  const back = () => undelete(place, deletion, { path, parent: id });
  did(words.removed(shown(entry.name)), { back });
}

/** So many names are tried for something whose own one is taken. */
const NAMES = 20;

/** Brings back all that was deleted together. `path` is where it was, and `parent` the folder, if that is known. */
async function undelete(
  place: Place,
  deletion: string,
  { path, parent }: { path: string; parent?: string },
): Promise<Outcome | undefined> {
  const name = path.split("/").at(-1) ?? "";
  const tried = new Set<string>();
  let back: api.Restored | undefined;
  let missing = 0;
  const why = await place.current.all(async () => {
    for (let next: string | undefined; !back; ) {
      try {
        back = await api.undelete(deletion, next);
      } catch (error) {
        if (!(error instanceof api.Failed)) throw error;
        missing = error.missing;
        tried.add(next ?? name);
        // It can also be a file that is where a folder above it was, and then no name helps.
        const isName = error.why === "taken" && error.path?.split("/").at(-1) === (next ?? name);
        if (!isName || tried.size > NAMES) throw error;
        next = freeName(name, (one) => tried.has(one));
      }
    }
  }, true);
  if (!back) {
    const outcome = came(place, why, "");
    return outcome && missing > 0 ? { text: words.contentGone(shown(name), missing), kind: "over" } : outcome;
  }
  const isSame = back.made === 0 && (parent === undefined ? back.path === path : back.parent === parent);
  // Whoever thinks of the old name would not find it.
  if (back.name !== name) {
    const outcome = came(place, undefined, words.restoredAs(shown(name), shown(back.name)));
    return outcome && { ...outcome, kind: "done" };
  }
  if (isSame) return came(place, undefined, words.restored(shown(name)), parent);
  const way = wayOf(back.path);
  const says = back.made > 0 ? words.restoredAlone(shown(name), way) : words.restoredIn(shown(name), way);
  return came(place, undefined, says);
}

/** For a file from a list that is not its folder. */
export async function removeFound(place: Place, file: api.Found): Promise<void> {
  let folder: api.Folder | undefined;
  const why = await failure(async () => (folder = await api.folder(file.parent)));
  if (api.isOut(why)) return;
  if (!folder) return warn(words.why[why ?? "server"]);
  const entry = folder.entries.find(({ id }) => id === file.id);
  const isSame = entry && entry.changed === file.changed && entry.size === file.size && entry.name === file.name;
  if (isSame) return remove(place, entry, file.parent, folder);
  // It is not what they have in front of them.
  place.refresh();
  warn(words.why[entry ? "changed" : "gone"]);
}

/** For what was dropped on a folder, or chosen in the dialog. Says why it was not done. */
async function moveTo(place: Place, entry: api.Entry, into: { id: string; name: string }, asked: Asked): Promise<api.Why | undefined> {
  const { current } = place;
  place.busy(entry.id, true);
  const why = await current.move(entry, into.id, entry.name, asked);
  place.busy(entry.id, false);
  if (api.isOut(why)) return why;
  place.refresh(why);
  if (why) return why;
  // The server refuses it if another device has done something to it since. For what was done in another
  // window of this browser it takes the word of the app, so that looks whether it is still there.
  const { id, seen } = asked;
  const back = async (): Promise<Outcome | undefined> => {
    let now: api.Folder | undefined;
    let why = await failure(async () => (now = await api.folder(into.id)));
    if (why === "gone" || now?.entries.every((one) => one.id !== entry.id || one.name !== entry.name)) {
      return elsewhere(place, words.notThere(shown(entry.name), into.name));
    }
    why ??= await current.move(entry, id, entry.name, { id: into.id, seen });
    return came(place, why, words.movedBack(shown(entry.name)), id);
  };
  did(words.moved(shown(entry.name), into.name), { back });
  return undefined;
}

export async function drop(place: Place, entry: api.Entry, into: { id: string; name: string }): Promise<void> {
  if (into.id === place.current.id || into.id === entry.id) return;
  const why = await moveTo(place, entry, into, place.current.asked);
  if (why && !api.isOut(why)) warn(why === "taken" ? words.takenIn(into.name) : words.why[why]);
}

/** Its user walks through the folders, one at a time, and says when they are there. */
export function move(place: Place, entry: api.Entry, asked: Asked): void {
  const { current } = place;
  const from = asked.id;
  const change = since(current, asked);
  const way = create("nav", { className: "way", ariaLabel: words.path });
  const list = create("ul", { className: "places", role: "list" });
  const reason = create("p", { className: "reason m", role: "status" });
  let into: { id: string; folder: api.Folder } | undefined;
  let loading = new AbortController();

  const { submit, wrong, dialog } = ask({
    title: words.moveTitle(shown(entry.name)),
    content: [way, list, reason],
    action: words.moveHere,
    act: async (signal) => {
      if (!into || whyNotInto(entry, from, into)) return "";
      const { id, folder } = into;
      const name = id === api.ROOT ? words.files : shown(folder.path.at(-1)?.name ?? "");
      const why = await change((asked) => moveTo(place, entry, { id, name }, { ...asked, signal }));
      if (!why || api.isOut(why)) return undefined;
      // It may have another name now, so its user has to look at it before they decide again.
      if (why === "changed") {
        warn(words.why[why]);
        return undefined;
      }
      return words.why[why];
    },
  });
  dialog.addEventListener("close", () => loading.abort());

  const open = async (id: string, direction = 0): Promise<void> => {
    loading.abort();
    loading = new AbortController();
    const { signal } = loading;
    let folder: api.Folder | undefined = direction === 0 ? current.known.get(id) : undefined;
    const why = folder
      ? undefined
      : await failure(async () => (folder = await api.folder(id, signal))).catch(() => {});
    if (signal.aborted) return;
    wrong.textContent = why ? words.why[why] : "";
    if (!folder) return;
    into = { id, folder };
    const steps = [{ id: api.ROOT, name: words.files }, ...folder.path].map((step, index, all) => {
      const name = index === 0 ? step.name : shown(step.name);
      const isLast = index === all.length - 1;
      const crumb = button("cut", name, () => void open(step.id, isLast ? 0 : -1));
      if (isLast) crumb.ariaCurrent = "location";
      return index === 0 ? [crumb] : [icon("right"), crumb];
    });
    way.replaceChildren(...steps.flat());
    const folders = sorted(folder.entries, "name", "up", language).filter(
      (child) => child.folder && child.id !== entry.id,
    );
    const rows = folders.map((child) => {
      const row = button("", "", () => void open(child.id, 1));
      row.append(icon("folder"), create("span", { className: "cut", textContent: shown(child.name) }));
      return create("li", {}, row);
    });
    if (rows.length === 0) rows.push(create("li", { className: "m", textContent: words.noFolders }));
    list.replaceChildren(...rows);
    if (direction !== 0) {
      for (const row of rows.slice(0, 8)) enter(row, { opacity: 0, transform: `translateX(${direction * 20}px)` }, { time: 340, easing: "sm" });
    }
    const not = whyNotInto(entry, from, into);
    submit.disabled = not !== undefined;
    reason.textContent = not ? words.whyNotInto[not] : "";
    if (direction !== 0) (list.querySelector("button") ?? way.querySelector<HTMLElement>("[aria-current]"))?.focus();
  };
  submit.disabled = true;
  void open(from);
}

/** A file alone, or a folder with all that went with it. Never in the place of something that is there now. */
export async function putBack(place: Place, row: string, { deletion, path }: api.Deleted | api.GoneFolder): Promise<void> {
  place.busy(row, true);
  const outcome = await undelete(place, deletion, { path });
  place.busy(row, false);
  if (!outcome) return;
  const { text, kind } = outcome;
  if (kind === "seen" || kind === "done") did(text);
  else warn(text);
}

/** The versions, if the newest one is still this one. Otherwise nobody here has seen the newest one yet. */
async function ifNewest(id: string, version: number | undefined): Promise<api.Versions | undefined> {
  const now = await api.versions(id);
  const [newest] = now.versions;
  return newest?.current && newest.version === version ? now : undefined;
}

/**
 * An older version is the current one again. `time` is how its user knows it. Nothing newer than what they
 * have in front of them is replaced: the server looks for that of other devices, and the app for its own.
 */
export async function bringBack(
  place: Place,
  id: string,
  { seen, versions }: api.Versions,
  version: number,
  { name, time }: { name: string; time: string },
): Promise<api.Why | undefined> {
  const last = versions.find(({ current }) => current)?.version;
  /** Whether it was left alone, because there is a newer one. */
  const restore = async (which: number, newest: number | undefined, seen: string) => {
    let isNewer = false;
    const why = await place.current.all(async () => {
      const now = await ifNewest(id, newest);
      isNewer = !now;
      if (now) await api.restore(now.path, which, seen);
    });
    return { why, isNewer };
  };
  const { why, isNewer } = await restore(version, last, seen);
  if (api.isOut(why)) return why;
  place.refresh(why);
  if (why || isNewer) {
    warn(why ? words.why[why] : words.newer(shown(name)));
    return why ?? "changed";
  }
  // What there is right afterwards. If another device was faster even now, nothing is offered.
  let after: api.Versions | undefined;
  await failure(async () => (after = await api.versions(id)));
  const [mine, before] = after?.versions ?? [];
  if (!after || !mine || !before || before.version !== last) {
    did(words.broughtBack(time));
    return undefined;
  }
  const { seen: then } = after;
  const back = async (): Promise<Outcome | undefined> => {
    const { why, isNewer } = await restore(before.version, mine.version, then);
    return isNewer ? elsewhere(place, words.newer(shown(name))) : came(place, why, words.takenBack);
  };
  did(words.broughtBack(time), { back });
  return undefined;
}
