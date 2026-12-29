// The files that are on their way: what the rows of a folder say about them, the small window for those
// that need an answer or longer than a moment, and the question if a name is taken.

import type { Folder } from "./api.ts";
import { enter } from "./motion.ts";
import { date, size } from "./names.ts";
import { button, create, element, newName, openDialog, refocus, say, settle, shown, shut, tell, topOf, windowOf } from "./page.ts";
import { type Choice, type Item, Queue } from "./upload.ts";
import { language, words } from "./words.ts";

/** More rows at once help nobody. The number above counts all of them. */
const MOST = 50;

/** In milliseconds. What is done sooner does not need a window. */
const SOON = 1000;

const place = element("uploads", HTMLElement);
const title = create("h2", { id: newName(), tabIndex: -1 });
const bar = create("progress", { ariaLabel: words.uploads });
const stopAll = button("link", words.stopAll, () => queue.stopAll());
const close = button("link", words.close, () => {
  forgetLost();
  queue.clear();
  // The button is gone with the window.
  refocus();
});
const stay = create("p", { className: "m s", textContent: words.keepOpen });
const list = create("ul", { role: "list" });
/** Of an account that is not here any more. Only how many, because somebody else may read it. */
const lost = { missing: 0, unsure: 0 };
const lostText = create("p", { className: "m s", role: "status" });
place.setAttribute("aria-labelledby", title.id);
place.append(create("div", { className: "uh" }, title, stopAll, close), bar, stay, lostText, list);

/** A phone stops an app that is not on its screen. */
const isPhone = matchMedia("(pointer: coarse), (max-width: 820px)");
/** Keeps the screen on. The browser itself lets go of it when the app is not there any more. */
let awake: Promise<WakeLockSentinel | void> | undefined;

document.addEventListener("visibilitychange", () => {
  if (document.hidden) awake = undefined;
  queue.see(!document.hidden);
});

/** Without TLS, no browser does this. */
function stayAwake(isBusy: boolean): void {
  if (!isBusy) {
    void awake?.then((lock) => lock?.release());
    awake = undefined;
  } else if (isPhone.matches && !document.hidden) awake ??= navigator.wakeLock?.request("screen").catch(() => {});
}

// After any dialog, there is room for the next question.
document.addEventListener("close", () => setTimeout(askNext), true);

/** Its user has closed the question about these. The button in the row opens it again. */
const postponed = new WeakSet<Item>();
const rows = new Map<Item, { row: HTMLElement; state: string }>();
let isPlanned = false;
/** Those that have arrived and were said to have. */
const told = new WeakSet<Item>();
/** Those that the list of their folder has itself now. */
const settled = new WeakSet<Item>();
const keys = new WeakMap<Item, string>();
let made = 0;
let since: number | undefined;
let said = "";

/** What the rest of the app does about them. */
let listener = {
  /** Others are on their way than before, or one has another name. */
  changed: () => {},
  progressed: (_row: string, _part: number) => {},
  /** Something came into these folders. When that is done, the lists have it. */
  arrived: async (_parents: Set<string>) => {},
  isSeen: (_parent: string): boolean => false,
};

const queue = new Queue(() => {
  // Many files are done in a second, but the screen shows only so many of them.
  if (isPlanned) return;
  isPlanned = true;
  setTimeout(update, 50);
});

export function onUploads(callbacks: typeof listener): void {
  listener = callbacks;
}

export function upload(files: Iterable<File>, parent: string, folder: Folder): void {
  queue.add(files, parent, folder);
  update();
}

/** One that belongs into the list of a folder, but is not on the server yet, or only just. */
export interface Pending {
  key: string;
  name: string;
  size: number;
  /** From 0 to 1, or nothing if it has arrived. */
  sent: number | undefined;
  /** What it is on the server, as soon as that is known. */
  id: string | undefined;
  stop: () => void;
}

export function pendingIn(parent: string): Pending[] {
  return queue.items.flatMap((item) => {
    if (item.parent !== parent || settled.has(item) || !(isMoving(item) || item.state === "done")) return [];
    const { name, target, file } = item;
    const sent = item.state === "done" ? undefined : partOf(item);
    return [{ key: keyOf(item), name, size: file.size, sent, id: target?.id, stop: () => queue.stop(item) }];
  });
}

function keyOf(item: Item): string {
  const key = keys.get(item) ?? `up-${(made += 1)}`;
  keys.set(item, key);
  return key;
}

const partOf = ({ sent, file }: Item) => (file.size === 0 ? 0 : sent / file.size);

/** How much of all of them has arrived, from 0 to 1. */
export const uploaded = () => queue.progress.sent / Math.max(1, queue.progress.all);

/** How many are on their way or wait for an answer. */
export const uploading = () => queue.items.filter(({ state }) => isMoving({ state }) || state === "asking").length;

/** How many of these are not on their way, because nobody has decided yet. */
export const asking = () => queue.items.filter(({ state }) => state === "asking").length;

/** Nothing of them stays, except how many have not arrived, until somebody has read that. */
export function endUploads(): void {
  const { missing, unsure } = queue.end();
  lose(missing, unsure);
}

export const leaveUploads = () => queue.leave();

export function lose(missing: number, unsure = 0): void {
  lost.missing += missing;
  lost.unsure += unsure;
  update();
}

export function forgetLost(): void {
  lose(-lost.missing, -lost.unsure);
}

const isMoving = ({ state }: Pick<Item, "state">): boolean => state === "waiting" || state === "sending";

function update(): void {
  isPlanned = false;
  const hadFocus = place.contains(document.activeElement);
  const { items } = queue;
  const done = items.filter(({ state }) => state === "done");
  const open = items.filter(({ state }) => state !== "done" && state !== "left out");
  const isBusy = items.some(isMoving);
  stayAwake(isBusy);
  const news = done.filter((item) => !told.has(item));
  const now = items.map((item) => [keyOf(item), item.state, item.name, item.target?.id].join()).join("\n");
  if (now !== said) listener.changed();
  said = now;
  for (const item of items) if (item.state === "sending") listener.progressed(keyOf(item), partOf(item));
  if (!isBusy && news.length > 0) void arrive(news);
  // Nothing is left to say, and the lists have all of them.
  if (!isBusy && open.length === 0 && items.length > 0 && done.every((item) => settled.has(item))) {
    since = undefined;
    queue.clear();
    return;
  }
  const { missing, unsure } = lost;
  lostText.textContent = [missing > 0 && words.uploadsLost(missing), unsure > 0 && words.uploadsUnsure(unsure)]
    .filter((text) => text)
    .join(" ");
  const isQuiet = open.every(isMoving);
  if (isBusy) since ??= performance.now();
  const isLong = isBusy && performance.now() - (since ?? 0) >= SOON;
  if (isBusy && isQuiet && !isLong) setTimeout(update, SOON);
  const wasHidden = place.hidden;
  place.hidden = missing + unsure === 0 && (isQuiet ? !isLong : false);
  if (wasHidden && !place.hidden) enter(place, { opacity: 0, transform: "translateY(24px) scale(.97)" });
  const { sent, all } = queue.progress;
  const isUndecided = open.every(({ state }) => state === "asking");
  const text = isBusy
    ? words.uploading(done.length, done.length + open.length)
    : isUndecided
      ? words.uploadAsks(open.length)
      : words.uploadOpen(open.length);
  title.textContent = open.length === 0 ? words.uploads : text;
  bar.hidden = !isBusy;
  bar.max = Math.max(1, all);
  bar.value = sent;
  stay.hidden = !isBusy || !isPhone.matches;
  stopAll.hidden = !isBusy;
  close.hidden = queue.isBusy;
  showRows(open.slice(0, MOST));
  // What had the focus may be gone or hidden now.
  const { activeElement } = document;
  if (hadFocus && !(place.contains(activeElement) && activeElement?.checkVisibility())) {
    const next = place.hidden ? null : place.querySelector<HTMLElement>("button:not([hidden])");
    if (next) next.focus();
    else refocus();
  }
  askNext();
}

async function arrive(news: Item[]): Promise<void> {
  for (const item of news) told.add(item);
  const parents = new Set(news.map(({ parent }) => parent));
  const text = words.uploaded(news.length);
  // Whoever sees them in their list does not have to be told that they are there.
  if ([...parents].every((parent) => listener.isSeen(parent))) tell(text);
  else say(text);
  await listener.arrived(parents);
  for (const item of news) settled.add(item);
  listener.changed();
  update();
}

/** Only touches a row if something in it changes, so that the focus stays where it is. */
function showRows(items: Item[]): void {
  for (const [item, { row }] of rows) {
    if (items.includes(item)) continue;
    row.remove();
    rows.delete(item);
  }
  for (const item of items) {
    const state = [item.state, item.why, item.name, item.isChecking].join();
    const old = rows.get(item);
    if (old?.state === state) continue;
    const row = old?.row ?? create("li", { className: "ur" });
    const hadFocus = row.contains(document.activeElement);
    fill(row, item);
    if (!old) list.append(row);
    if (hadFocus) row.querySelector("button")?.focus();
    rows.set(item, { row, state });
  }
}

function fill(row: HTMLElement, item: Item): void {
  const { state, why } = item;
  const name = shown(item.name);
  const said =
    state === "failed"
      ? why === "unreadable" || why === undefined
        ? words.unreadable
        : why === "edited"
          ? words.edited
          : words.why[why]
      : state === "stopped"
        ? why === "offline"
          ? words.maybeArrived
          : words.stopped
        : state === "asking"
          ? words.asking
          : state === "waiting"
            ? words.waiting
            : item.isChecking
              ? words.checking
              : words.sending;
  const act =
    state === "asking"
      ? button("link", words.decide, () => decide(item))
      : isMoving(item)
        ? button("link", words.stop, () => queue.stop(item))
        : why === "signed out" || why === "over" || why === "name" || why === "demo full"
          ? undefined
          : button("link", words.again, () => queue.retry(item));
  if (act) act.setAttribute("aria-label", `${act.textContent}: ${name}`);
  const text = create(
    "div",
    {},
    create("div", { className: "cut", textContent: name, title: name }),
    create("div", { className: state === "failed" ? "bad s" : "m s", textContent: said }),
  );
  row.replaceChildren(text, ...(act ? [act] : []));
}

/** The next question, but never on top of something else that is open. */
function askNext(): void {
  if (document.querySelector("dialog[open]")) return;
  if (document.querySelector(".edit")) return;
  const next = queue.items.find((item) => item.state === "asking" && !postponed.has(item));
  if (next) decide(next);
}

function decide(item: Item): void {
  const { there } = item;
  if (!there) return;
  const others = queue.items.filter((other) => other !== item && other.state === "asking");
  // With `tabIndex`, it gets the focus and not an answer, so that nobody gives one who only wanted to
  // finish the last question.
  const { top, title: heading } = topOf(words.takenTitle(shown(item.file.name)), () => later());
  heading.tabIndex = -1;
  const facts = (label: string, bytes: number | null, seconds: number | null) => {
    const known = [
      bytes === null ? there.folder && words.folder : size(bytes, language),
      seconds !== null && date(seconds, language, true),
    ];
    const text = known.filter((fact) => fact).join(", ");
    return create("div", { className: "sr-row" }, create("span", { textContent: label }), create("span", { className: "m", textContent: text }));
  };
  const all = create("input", { type: "checkbox", id: newName() });
  const forAll = create("label", { className: "check" }, all, words.forAll(others.length));
  const choose = (choice: Choice) => {
    const chosen = all.checked ? [item, ...others] : [item];
    shut(dialog);
    for (const one of chosen) {
      if (choice !== "new version" || !one.there?.folder) queue.decide(one, choice);
    }
  };
  const isChanged = item.why === "changed";
  const acts = create(
    "div",
    { className: "acts" },
    button("btn q", words.leaveOut, () => choose("leave out")),
    button(there.folder ? "btn" : "btn q", words.keepBoth, () => choose("keep both")),
  );
  if (!there.folder) acts.append(button("btn", words.newVersion, () => choose("new version")));
  const later = () => {
    postponed.add(item);
    shut(dialog);
  };
  const dialog = windowOf(
    "win set ask",
    top,
    create("p", { textContent: isChanged ? words.changedText : words.takenText }),
    create(
      "div",
      {},
      facts(words.there, there.size, there.changed),
      facts(words.yours, item.file.size, item.file.lastModified / 1000),
    ),
    ...(others.length > 0 ? [forAll] : []),
    acts,
  );
  dialog.setAttribute("aria-labelledby", heading.id);
  dialog.addEventListener("cancel", () => postponed.add(item));
  openDialog(dialog);
  heading.focus();
  settle(dialog);
}
