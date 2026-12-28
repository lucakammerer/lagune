// What can be done to a file or a folder. Each one is a small dialog that keeps what was typed until
// it has worked.

import * as api from "./api.ts";
import { type Asked, type Current, failure, whyNotInto } from "./folder.ts";
import { problem, sorted, visible } from "./names.ts";
import { ask, button, create, icon, newName, say, shown, warn } from "./page.ts";
import { language, words } from "./words.ts";

/** Shows what is there now, or the sign-in if that is why nothing was done. */
type Render = (why: api.Why | undefined) => void;

/** What to say, or nothing if it is done. */
async function result(
  why: api.Why | undefined,
  render: Render,
  done: string,
): Promise<string | undefined> {
  render(why);
  // Then the sign-in says so.
  if (why === "signed out") return undefined;
  if (why) return words.why[why];
  say(done);
  return undefined;
}

/** Its user has to look at the new state before they decide again, and not only press the same button. */
function askAnew(why: api.Why, render: Render): undefined {
  render(why);
  warn(words.why[why]);
}

/**
 * What its user sees when a question is opened counts until it is answered. If another device was faster,
 * they are told and see the new state, and what they see then counts for the next try.
 */
function fromNow(current: Current) {
  let { asked } = current;
  return async (
    act: (asked: Asked) => Promise<api.Why | undefined>,
    signal: AbortSignal,
  ): Promise<api.Why | undefined> => {
    const why = await act({ ...asked, signal });
    if (why === "changed") asked = { ...asked, seen: current.asked.seen };
    return why;
  };
}

/** A name in which nobody sees anything is no name for somebody who types it. */
function wrongName(name: string, parent: string): string | undefined {
  const wrong = visible(name) === undefined ? "empty" : problem(name, parent);
  return wrong && words.problem[wrong];
}

function nameField(label: string, value: string): { field: HTMLElement; input: HTMLInputElement } {
  const input = create("input", { className: "input", id: newName(), value, autocomplete: "off" });
  input.spellcheck = false;
  const field = create("label", { className: "field" }, create("span", { textContent: label }), input);
  return { field, input };
}

export function newFolder(current: Current, render: Render): void {
  const { field, input } = nameField(words.name, "");
  const { id } = current;
  const change = fromNow(current);
  ask({
    title: words.newFolder,
    content: [field],
    action: words.create,
    act: async (signal) => {
      const name = input.value;
      const wrong = wrongName(name, id);
      input.focus();
      if (wrong) return wrong;
      const why = await change((asked) => current.createFolder(name, asked), signal);
      return result(why, render, words.created(shown(name)));
    },
  });
  input.focus();
}

export function rename(current: Current, entry: api.Entry, render: Render): void {
  const { field, input } = nameField(words.newName, entry.name);
  const { id } = current;
  const change = fromNow(current);
  ask({
    title: words.renameTitle(shown(entry.name)),
    content: [field],
    action: words.rename,
    act: async (signal) => {
      const name = input.value;
      if (name === entry.name) return undefined;
      const wrong = wrongName(name, id);
      input.focus();
      if (wrong) return wrong;
      const why = await change((asked) => current.move(entry, id, name, asked), signal);
      return result(why, render, words.renamed(shown(name)));
    },
  });
  input.focus();
  // The end says what kind of file it is, and most people want to keep that.
  const dot = entry.name.lastIndexOf(".");
  input.setSelectionRange(0, !entry.folder && dot > 0 ? dot : entry.name.length);
}

export function remove(current: Current, entry: api.Entry, render: Render): void {
  const name = shown(entry.name);
  const change = fromNow(current);
  // The trash only has files.
  const isEmpty = entry.files === 0;
  ask({
    title: words.removeTitle(name),
    text: !entry.folder ? words.removeFile : isEmpty ? words.removeEmpty : words.removeFolder,
    action: words.remove,
    isDangerous: true,
    act: async (signal) => {
      const why = await change((asked) => current.remove(entry, asked), signal);
      if (why === "changed" || why === "gone") return askAnew(why, render);
      return result(why, render, entry.folder ? words.removedFolder(name) : words.removed(name));
    },
  });
}

/** For a file or a folder that was dropped on `folder`. */
export async function moveInto(
  current: Current,
  entry: api.Entry,
  folder: api.Entry,
  render: Render,
): Promise<void> {
  const why = await current.move(entry, folder.id, entry.name);
  const name = shown(folder.name);
  render(why);
  if (why === "signed out") return;
  if (why) warn(why === "taken" ? words.takenIn(name) : words.why[why]);
  else say(words.moved(shown(entry.name), name));
}

/** Its user walks through the folders, one at a time, and says when they are there. */
export function move(current: Current, entry: api.Entry, render: Render): void {
  const from = current.id;
  const way = create("nav", { className: "crumbs", ariaLabel: words.path });
  const list = create("ul", { className: "plain folders", role: "list" });
  const reason = create("p", { className: "m fine reason", role: "status" });
  let into: { id: string; folder: api.Folder } | undefined;
  let loading = new AbortController();
  const change = fromNow(current);

  const { submit, wrong, dialog } = ask({
    title: words.moveTitle(shown(entry.name)),
    content: [way, list, reason],
    action: words.moveHere,
    act: async (signal) => {
      if (!into || whyNotInto(entry, from, into)) return "";
      const { id } = into;
      const folder = shown(into.folder.path.at(-1)?.name ?? words.files);
      const why = await change((asked) => current.move(entry, id, entry.name, asked), signal);
      // It may have another name now.
      if (why === "changed") return askAnew(why, render);
      return result(why, render, words.moved(shown(entry.name), folder));
    },
  });
  dialog.classList.add("big");
  dialog.addEventListener("close", () => loading.abort());

  const open = async (id: string, isFirst = false): Promise<void> => {
    loading.abort();
    loading = new AbortController();
    const { signal } = loading;
    let folder: api.Folder | undefined;
    const why = await failure(async () => (folder = await api.folder(id, signal))).catch(() => {});
    if (signal.aborted) return;
    wrong.textContent = why ? words.why[why] : "";
    if (!folder) return;
    into = { id, folder };
    const parents = [{ id: api.ROOT, name: words.files }, ...folder.path];
    const steps = parents.map((step, index, all) => {
      const name = index === 0 ? step.name : shown(step.name);
      const crumb = button("crumb", name, () => void open(step.id));
      if (index === all.length - 1) crumb.ariaCurrent = "location";
      return crumb;
    });
    way.replaceChildren(...steps);
    const all = sorted(folder.entries, "name", "up", language);
    const folders = all.filter((child) => child.folder && child.id !== entry.id);
    const rows = folders.map((child) => {
      const row = button("hit", "", () => void open(child.id));
      row.append(icon("folder", "ic"), create("span", { className: "cut", textContent: shown(child.name) }));
      return create("li", {}, row);
    });
    if (rows.length === 0) rows.push(create("li", { className: "m none", textContent: words.noFolders }));
    // Most people look for the way up in the list, not above it.
    const above = parents.at(-2);
    if (above) {
      const row = button("hit", "", () => void open(above.id));
      const text = words.backTo(above.id === api.ROOT ? above.name : shown(above.name));
      row.append(icon("left"), create("span", { className: "cut", textContent: text }));
      rows.unshift(create("li", {}, row));
    }
    list.replaceChildren(...rows);
    const not = whyNotInto(entry, from, into);
    submit.disabled = not !== undefined;
    reason.textContent = not ? words.whyNotInto[not] : "";
    if (!isFirst) (list.querySelector<HTMLElement>("button:has(.ic)") ?? list.querySelector("button"))?.focus();
  };
  submit.disabled = true;
  void open(from, true);
}
