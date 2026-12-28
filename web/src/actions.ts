// What can be done to a file or a folder. Nothing asks whether it is meant: what was done says how to take
// it back. Names are typed in the place where they are, and stay there until it has worked.

import * as api from "./api.ts";
import { type Asked, type Current, failure, whyNotInto } from "./folder.ts";
import { enter } from "./motion.ts";
import { freeName, key, problem, sorted, visible } from "./names.ts";
import { ask, button, create, did, icon, type Outcome, say, shown, warn } from "./page.ts";
import type { List } from "./rows.ts";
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

/** So many requests of one change are on their way at the same time. */
const AT_ONCE = 4;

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
    did(words.renamed(shown(name)), { isSeen: true });
    return undefined;
  };
  const lost = (problem: string) => warn(words.notRenamed(shown(entry.name), problem));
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
    did(words.created(shown(name)), { isSeen: true });
    return undefined;
  };
  const lost = (problem: string) => {
    drop();
    warn(words.notCreated(shown(draft.name), problem));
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
  const name = shown(entry.name);
  place.busy(entry.id, true);
  let before: Before | undefined;
  let why = entry.folder ? await failure(async () => (before = await stateOf())) : undefined;
  why ??= await current.remove(entry, { id, seen: folder.seen });
  place.busy(entry.id, false);
  if (api.isOut(why)) return;
  place.refresh(why);
  if (why) return warn(words.why[why]);
  const back = async (): Promise<Outcome | undefined> => {
    let missing = 0;
    const why = await current.all(async () => {
      if (before) missing = await bringBackFolder(entry, id, path, before);
      else await bringBackFile(path);
    });
    return came(place, why, missing > 0 ? words.restoredPartly(name, missing) : words.restored(name), id);
  };
  did(entry.files === 0 ? words.removedEmpty(name) : words.removed(name), { back });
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

/** What was there before a folder is deleted. The trash only has files, and also those of long ago. */
interface Before {
  branches: api.Branch[];
  /** There are more folders than these. */
  isCut: boolean;
  versions: Set<number>;
  leftOut: number;
}

async function stateOf(): Promise<Before> {
  const [{ folders, cut }, { files, leftOut }] = await Promise.all([api.folders(), api.deleted()]);
  return { branches: folders, isCut: cut, versions: new Set(files.map(({ version }) => version)), leftOut };
}

async function bringBackFile(path: string): Promise<void> {
  const { files, seen } = await api.deleted();
  const [last] = files.filter((file) => file.path === path).sort((a, b) => b.version - a.version);
  if (!last) throw new api.Failed("gone");
  await api.restore(path, last.version, seen);
}

/**
 * First all of its folders, also the empty ones, and then the files that went with it. Says how many of them
 * it cannot bring back, because their path is too long for the list.
 */
async function bringBackFolder(entry: api.Entry, parent: string, path: string, before: Before): Promise<number> {
  const { files, leftOut, seen } = await api.deleted();
  let level = [{ id: entry.id, name: entry.name, into: parent }];
  while (level.length > 0) {
    // The old ids are gone for good.
    const made = level.map((folder) => ({ ...folder, now: api.newId() }));
    await each(made, ({ now, into, name }) => api.createFolder({ id: now, parent: into, name }));
    level = made.flatMap(({ id, now }) =>
      before.branches.filter((branch) => branch.parent === id).map(({ id, name }) => ({ id, name, into: now })),
    );
  }
  const its = files.filter((file) => file.path.startsWith(`${path}/`) && !before.versions.has(file.version));
  await each(its, (file) => api.restore(file.path, file.version, seen));
  return Math.max(0, leftOut - before.leftOut);
}

async function each<T>(items: readonly T[], act: (item: T) => Promise<unknown>): Promise<void> {
  const rest = [...items];
  const work = async () => {
    for (let next = rest.shift(); next !== undefined; next = rest.shift()) await act(next);
  };
  await Promise.all(Array.from({ length: AT_ONCE }, work));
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
  // Not of the state of now: another device may have done something to it since, and that must stay.
  const { id, seen } = asked;
  const back = async (): Promise<Outcome | undefined> => {
    const why = await current.move(entry, id, entry.name, { id: into.id, seen });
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

/** `seen` is that of the list it was chosen from. */
export async function putBack(place: Place, file: api.Deleted, seen: string): Promise<void> {
  const name = shown(file.path.split("/").at(-1) ?? "");
  place.busy(String(file.version), true);
  const why = await place.current.all(() => api.restore(file.path, file.version, seen));
  place.busy(String(file.version), false);
  if (api.isOut(why)) return;
  place.refresh(why);
  if (why) warn(words.why[why]);
  else did(words.restored(name));
}

/** A folder that is gone. `parent` is the one it was in, which is still there, and `files` are in the trash. */
export interface Gone {
  path: string;
  parent: string;
  files: api.Deleted[];
}

export async function putBackFolder(
  place: Place,
  row: string,
  { path, parent, files }: Gone,
  seen: string,
): Promise<void> {
  const name = shown(path.split("/").at(-1) ?? "");
  place.busy(row, true);
  const why = await place.current.all(async () => {
    const ids = new Map<string, string>();
    const folders = files.map((file) => file.path.split("/").slice(0, -1));
    // First the folders, one level after the other. Two files at once would each make the one they are in.
    for (let depth = path.split("/").length; folders.some(({ length }) => length >= depth); depth += 1) {
      const level = new Set(folders.filter(({ length }) => length >= depth).map((names) => names.slice(0, depth).join("/")));
      await each([...level], async (one) => {
        const at = one.lastIndexOf("/");
        const id = api.newId();
        await api.createFolder({ id, parent: ids.get(one.slice(0, Math.max(0, at))) ?? parent, name: one.slice(at + 1) });
        ids.set(one, id);
      });
    }
    await each(files, (file) => api.restore(file.path, file.version, seen));
  });
  place.busy(row, false);
  if (api.isOut(why)) return;
  place.refresh(why);
  if (why) warn(words.why[why]);
  else did(words.restoredFiles(name));
}

/**
 * What there is right after an older version has become the current one, so that taking that back does not
 * replace what another device saves later. Nothing if one has been faster: then only `last` is not enough.
 */
async function afterwards(id: string, last: number | undefined): Promise<api.Versions | undefined> {
  let now: api.Versions | undefined;
  await failure(async () => (now = await api.versions(id)));
  const [newest, before] = now?.versions ?? [];
  return newest?.current && before?.version === last ? now : undefined;
}

/** An older version is the current one again. `time` is how its user knows it. */
export async function bringBack(
  place: Place,
  id: string,
  { path, seen, versions }: api.Versions,
  version: number,
  time: string,
): Promise<api.Why | undefined> {
  const last = versions.find(({ current }) => current)?.version;
  const why = await place.current.all(() => api.restore(path, version, seen));
  if (api.isOut(why)) return why;
  place.refresh(why);
  if (why) {
    warn(words.why[why]);
    return why;
  }
  const after = await afterwards(id, last);
  const back = async (): Promise<Outcome | undefined> => {
    if (!after || last === undefined) return { text: words.why.changed, kind: "over" };
    const why = await place.current.all(() => api.restore(after.path, last, after.seen));
    return came(place, why, words.takenBack);
  };
  did(words.broughtBack(time), after ? { back } : {});
  return undefined;
}
