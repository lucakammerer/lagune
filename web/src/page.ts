// The pieces of which every view is made. Names of files only ever become text here, never HTML.

import { enter, leave, type Look } from "./motion.ts";
import { visible } from "./names.ts";
import { words } from "./words.ts";

type Properties<T> = Partial<Omit<T, "style" | "dataset" | "children">>;

export function element<T extends HTMLElement>(id: string, type: new () => T): T {
  const found = document.getElementById(id);
  if (!(found instanceof type)) throw new Error(`no ${id} in the page`);
  return found;
}

export function create<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  properties: Properties<HTMLElementTagNameMap[K]> = {},
  ...children: (Node | string)[]
): HTMLElementTagNameMap[K] {
  const created = Object.assign(document.createElement(tag), properties);
  created.append(...children);
  return created;
}

const ICONS = {
  back: "M15 5.5L8.5 12l6.5 6.5",
  clock: "M12 4a8 8 0 100 16 8 8 0 000-16zM12 8v4.5l3 1.5",
  close: "M6.5 6.5l11 11M17.5 6.5l-11 11",
  device: "M5 6h14v9.5H5zM3 18.5h18",
  down: "M12 5v11M7.5 11.5L12 16l4.5-4.5M5 19.5h14",
  file: "M6 3.5h8.5L18.5 7.5V20.5H6zM9.5 11.5h5.5M9.5 15.5h5.5",
  folder: "M3.5 6h6l2 2.5h9V19h-17z",
  grid: "M5 5h5.5v5.5H5zM13.5 5H19v5.5h-5.5zM5 13.5h5.5V19H5zM13.5 13.5H19V19h-5.5z",
  link: "M10 14a4 4 0 005.7 0l3-3A4 4 0 0013 5.3l-1 1M14 10a4 4 0 00-5.7 0l-3 3a4 4 0 005.7 5.7l1-1",
  list: "M9 7h11M9 12h11M9 17h11M4.5 7h.01M4.5 12h.01M4.5 17h.01",
  more: "M6 12h.01M12 12h.01M18 12h.01",
  move: "M3.5 6h6l2 2.5h9V19h-17zM9 13.75h6M12.5 11.25l2.5 2.5-2.5 2.5",
  ok: "M5.5 12.5l4.5 4.5 9-10",
  out: "M14 4.5H5.5v15H14M10 12h10.5M17 8.5l3.5 3.5-3.5 3.5",
  plus: "M12 5v14M5 12h14",
  rename: "M5 19l1-4L16 5l3 3L9 18z",
  right: "M9 5.5l6.5 6.5L9 18.5",
  search: "M11 4.5a6.5 6.5 0 100 13 6.5 6.5 0 000-13zM16 16l4.5 4.5",
  settings: "M4 7.5h9M18 7.5h2M4 16.5h2M11 16.5h9M15.5 5v5M8.5 14v5",
  side: "M4 5h16v14H4zM9.5 5v14",
  sort: "M8 9.5L12 5.5l4 4M8 14.5l4 4 4-4",
  trash: "M5 7h14M9.5 7V4.5h5V7M7 7l.8 12.5h8.4L17 7",
  undo: "M8.5 5L4.5 9l4 4M5 9h9a5 5 0 010 10h-3",
  up: "M12 16V5M7.5 9.5L12 5l4.5 4.5M5 19.5h14",
};

export type Icon = keyof typeof ICONS;

const SVG = "http://www.w3.org/2000/svg";

export function drawing(viewBox: string, className: string, ...parts: [string, Record<string, string>][]): SVGElement {
  const svg = document.createElementNS(SVG, "svg");
  svg.setAttribute("viewBox", viewBox);
  svg.setAttribute("aria-hidden", "true");
  if (className) svg.setAttribute("class", className);
  for (const [tag, attributes] of parts) {
    const part = document.createElementNS(SVG, tag);
    for (const [key, value] of Object.entries(attributes)) part.setAttribute(key, value);
    svg.append(part);
  }
  return svg;
}

/** Only for the eye. What it means always stands beside it, or is the name of its button. */
export function icon(name: Icon, className = ""): SVGElement {
  // Its dots are as thick as they are wide.
  const width: Record<string, string> = name === "more" ? { "stroke-width": "2.6" } : {};
  return drawing("0 0 24 24", className, ["path", { d: ICONS[name], ...width }]);
}

/** As in icons/icon.svg, in the colours of `.mark`. */
export function mark(): SVGElement {
  const d =
    "M8 13.2A3.2 3.2 0 0111.2 10h6.9c.9 0 1.7.4 2.3 1l2.5 2.7h13.9A3.2 3.2 0 0140 16.9v5.3c-8 0-8-4.5-16-4.5S16 22.2 8 22.2z" +
    "M8 26.2c8 0 8-4.5 16-4.5s8 4.5 16 4.5v8.6a3.2 3.2 0 01-3.2 3.2H11.2A3.2 3.2 0 018 34.8z";
  return drawing("0 0 48 48", "", ["path", { d }]);
}

/** How much of something has arrived. */
export function ring(): { image: SVGElement; show: (part: number) => void } {
  const circle = { cx: "12", cy: "12", r: "9" };
  const image = drawing("0 0 24 24", "pr", ["circle", circle], ["circle", circle]);
  const line = image.lastElementChild;
  const show = (part: number) => {
    if (line instanceof SVGElement) line.style.strokeDashoffset = String(56.5 * (1 - part));
  };
  return { image, show };
}

/** If `act` takes its time and gives a promise, the button does nothing until that is done. */
export function button(
  className: string,
  text: string,
  act: (event: MouseEvent) => unknown,
  image?: Icon,
): HTMLButtonElement {
  let isRunning = false;
  const onclick = async (event: MouseEvent) => {
    if (isRunning) return;
    isRunning = true;
    try {
      const done = act(event);
      if (done instanceof Promise) await done;
    } finally {
      isRunning = false;
    }
  };
  const created = create("button", { type: "button", className, onclick });
  if (image) created.append(icon(image));
  created.append(text);
  return created;
}

/** With a name for a screen reader, and as a hint for the mouse. */
export function iconButton(
  className: string,
  label: string,
  image: Icon,
  act: (event: MouseEvent) => unknown,
): HTMLButtonElement {
  const created = button(className, "", act, image);
  created.ariaLabel = label;
  created.title = label;
  return created;
}

export function shown(name: string): string {
  return visible(name) ?? words.noName;
}

// Messages

/** What came of taking something back. */
export interface Outcome {
  text: string;
  /**
   * - `seen`: it is there again, and everybody sees that.
   * - `done`: it is there again, somewhere else than on the screen.
   * - `failed`: nothing has changed, and trying again can help.
   * - `over`: it cannot be taken back any more.
   */
  kind: "seen" | "done" | "failed" | "over";
}

/** Nothing if its user has been signed out. */
export type Undo = () => Promise<Outcome | undefined>;

interface Toast {
  element: HTMLElement;
  timer?: ReturnType<typeof setTimeout>;
}

/** Of the last change, until there is another one. It counts longer than its message can be seen. */
let undo: Undo | undefined;
/** Those that are being taken back, one after the other. */
let undoing = new Set<Undo>();
let lastUndo = Promise.resolve();
/** Says what was done, with a button that takes it back. Other messages stand above it. */
let offer: Toast | undefined;
let message: Toast | undefined;
let telling: ReturnType<typeof setTimeout> | undefined;

/** The messages are always in the highest window. Nobody could see, press or hear them behind it. */
function raise(): void {
  const [notes, said] = [element("notes", HTMLElement), element("said", HTMLElement)];
  const open = [...document.querySelectorAll<HTMLDialogElement>("dialog[open]")];
  const place = open.findLast((dialog) => dialog.matches(".lay")) ?? document.body;
  if (notes.parentElement !== place) place.append(notes);
  // A menu is too small for them, but a screen reader hears nothing of what is behind it either.
  const highest = open.at(-1);
  const near = highest?.matches(".menu") ? highest : notes;
  if (said.parentElement !== near) near.append(said);
}

/** Only for a screen reader, which reads it wherever the focus is. */
export function tell(text: string): void {
  const said = element("said", HTMLElement);
  said.textContent = "";
  clearTimeout(telling);
  // Most windows close now, and nothing is read in one that does.
  if (text) telling = setTimeout(() => (said.textContent = text), 100);
}

/** Stays for `time`, and with `isWaiting` then until its user does something. */
function show(text: string, time: number, { act, isWaiting = false }: { act?: HTMLElement; isWaiting?: boolean } = {}): Toast {
  const made: Toast = { element: create("div", { className: "toast" }, create("span", { textContent: text })) };
  const { element: toast } = made;
  if (act) toast.append(act);
  element("notes", HTMLElement).append(toast);
  enter(toast, { opacity: 0, transform: "translateY(24px) scale(.95)" }, { time: 420 });
  const end = (event?: Event) => {
    if (!toast.isConnected || toast.inert) return;
    // It is pressed itself.
    if (event?.target instanceof Node && toast.contains(event.target)) return listen();
    if (offer === made) offer = hide(offer);
    if (message === made) message = hide(message);
  };
  const listen = () => {
    const ending = new AbortController();
    const done = (event: Event) => {
      ending.abort();
      end(event);
    };
    for (const type of ["pointerdown", "keydown"]) addEventListener(type, done, { signal: ending.signal });
  };
  const wait = () => {
    made.timer = setTimeout(() => {
      // Whoever is just about to press it gets the time for that.
      if (toast.matches(":hover, :focus-within")) return wait();
      if (isWaiting) listen();
      else end();
    }, time);
  };
  wait();
  return made;
}

function hide(shown: Toast | undefined): undefined {
  if (!shown) return;
  clearTimeout(shown.timer);
  const hadFocus = shown.element.contains(document.activeElement);
  leave(shown.element, { opacity: 0, transform: "translateY(12px)" }, 180);
  if (hadFocus) refocus();
}

/** Says what has happened. An empty text takes the last message away. */
export function say(text: string): void {
  message = hide(message);
  tell(text);
  if (text) message = show(text, 3200);
}

/** Says what nobody should miss, mostly that something did not work. It stays until its user does something. */
export function warn(text: string): void {
  say("");
  tell(text);
  message = show(text, 5000, { isWaiting: true });
}

/**
 * Says what its user has just changed. `back` takes that back until they change something else, wherever
 * they go meanwhile and whatever else is said. With `isSeen`, everybody who can see has seen it.
 */
export function did(text: string, { back, isSeen = false }: { back?: Undo; isSeen?: boolean } = {}): void {
  forgetUndo();
  if (!back && !isSeen) return say(text);
  tell(text);
  if (!back) return;
  undo = back;
  offer = show(text, 10_000, { act: button("", words.undo, takeBack) });
}

export function forgetUndo(): void {
  undo = undefined;
  offer = hide(offer);
  message = hide(message);
}

/** For signing out: the next one here must not hear what somebody else has done, or take it back. */
export function endMessages(): void {
  forgetUndo();
  tell("");
  undoing = new Set();
  lastUndo = Promise.resolve();
  // Not even while they fade out.
  for (const toast of document.querySelectorAll(".toast")) toast.remove();
}

/** The last change, also for the keyboard. False if there is nothing to take back. */
export function takeBack(): boolean {
  const back = undo;
  if (!back) return false;
  // Pressed twice, it is still one.
  if (undoing.has(back)) return true;
  undoing.add(back);
  offer = hide(offer);
  message = hide(message);
  lastUndo = lastUndo.then(() => run(back, undoing));
  return true;
}

/** Closing the page now could leave it half done. */
export const isTakingBack = () => undoing.size > 0;

/** `mine` are those of whoever was here when it was pressed. */
async function run(back: Undo, mine: Set<Undo>): Promise<void> {
  const timer = setTimeout(() => {
    if (undo !== back) return;
    tell(words.takingBack);
    offer = show(words.takingBack, 60_000, { isWaiting: true });
  }, 400);
  const outcome = await back().finally(() => {
    clearTimeout(timer);
    mine.delete(back);
  });
  // Something else was done meanwhile, and the offer is about that. Or somebody else is here.
  const isLast = undo === back;
  if (isLast) offer = hide(offer);
  if (isLast && outcome?.kind !== "failed") undo = undefined;
  if (!outcome) return;
  const { text, kind } = outcome;
  if (kind === "seen") tell(text);
  else if (kind === "done") say(text);
  else if (kind === "over" || !isLast) warn(words.notTakenBack(text));
  else {
    const says = words.notTakenBack(text);
    tell(says);
    offer = show(says, 10_000, { act: button("", words.again, takeBack), isWaiting: true });
  }
}

/** Nothing changes for anybody who watches if it says that already. */
export function write(element: Element, text: string): void {
  if (element.textContent !== text) element.textContent = text;
}

/** In milliseconds. Nobody has read anything and decided in a shorter time. */
const SETTLE = 500;

/**
 * One press only does something to what was there when it began. The list or the dialog can be another
 * one before the second half of a double click comes, or while somebody still holds Enter. So a press
 * at the same place as the last one is ignored if something else has just come there. All presses go
 * through here before the app hears of them.
 */
export function guardPresses(): void {
  let last: { key: string; x: number; y: number; on: Element; name: string; dialog: Element | null } | undefined;
  let changed = -Infinity;
  let isIgnored = false;
  new MutationObserver((records) => {
    // These change all the time, and are never where somebody has pressed something else.
    const isElsewhere = ({ target }: MutationRecord) =>
      target instanceof Element && target.closest("#uploads, #notes, #sync, .th, .sz, .ghosts");
    // What is below a window or an old view is there as soon as that begins to go, and not only when it is gone.
    const isGone = (one: Node) =>
      one instanceof HTMLDialogElement ? one.inert : one instanceof Element && one.matches(".view.gone");
    const hasGone = ({ type, addedNodes, removedNodes }: MutationRecord) =>
      type === "childList" && addedNodes.length === 0 && [...removedNodes].every(isGone);
    if (!records.every((record) => isElsewhere(record) || hasGone(record))) changed = performance.now();
  }).observe(document.body, { childList: true, subtree: true, attributeFilter: ["open"] });

  const check = (event: Event, key: string, x = 0, y = 0) => {
    const { target } = event;
    isIgnored = false;
    // Whoever has closed a menu by pressing beside it has seen what is there.
    if (!(target instanceof Element) || target instanceof HTMLDialogElement) {
      last = undefined;
      return;
    }
    const on = target.closest("a, button, input, label, .f") ?? target;
    // The list may be made anew with the same rows.
    const name = `${on.closest<HTMLElement>("[data-id]")?.dataset["id"]} ${on.ariaLabel ?? on.textContent}`;
    const dialog = on.closest("dialog");
    const isSamePlace = last?.key === key && Math.hypot(last.x - x, last.y - y) < 10;
    const isSame = last?.on === on || (last?.name === name && last.dialog === dialog);
    isIgnored = isSamePlace && !isSame && performance.now() - changed < SETTLE;
    if (isIgnored) stop(event);
    else last = { key, x, y, on, name, dialog };
  };
  const stop = (event: Event) => {
    event.preventDefault();
    event.stopImmediatePropagation();
  };
  // Only what comes from its user, and not what the app does itself.
  addEventListener("pointerdown", (event) => {
    if (event.isTrusted) check(event, "", event.clientX, event.clientY);
  }, { capture: true });
  // Whoever has dragged something comes back to the place on purpose.
  addEventListener("dragstart", () => (last = undefined), { capture: true });
  addEventListener("click", (event) => {
    // That of a key has no place, and has been here already.
    if (event.isTrusted && event.detail > 0 && isIgnored) stop(event);
    // The next one may come without a press before it, from a screen reader.
    isIgnored = false;
  }, { capture: true });
  addEventListener("keydown", (event) => {
    if (!event.isTrusted) return;
    const { key, repeat } = event;
    // Whoever goes somewhere with the keyboard sees what is there.
    if (key === "Tab" || key.startsWith("Arrow")) last = undefined;
    if (key === "Enter" && repeat) stop(event);
    else if (key === "Enter" || key === " ") check(event, key);
    else last = undefined;
  }, { capture: true });
}

/** For a question that comes by itself, maybe just when somebody presses something else. */
export function settle(dialog: HTMLElement): void {
  const buttons = dialog.querySelectorAll("button");
  for (const button of buttons) button.disabled = true;
  setTimeout(() => {
    for (const button of buttons) button.disabled = false;
  }, SETTLE);
}

/** In a frame, the keys belong to the page around it until somebody has pressed something in here. */
export const hasKeys = () => self === top || document.hasFocus();

/** If what had the focus is gone. `near` is the row that it was in, or nothing. */
export function refocus(near?: string): void {
  if (!hasKeys()) return;
  const view = document.querySelector<HTMLElement>("#stage > .view:not(.gone)");
  const row = near && view?.querySelector<HTMLElement>(`[data-id="${near}"] .go`);
  (row || view?.querySelector("h1") || document.querySelector<HTMLElement>("#login input"))?.focus({
    preventScroll: !row,
  });
}

const closing = new WeakSet<HTMLDialogElement>();

/** `from` is where it comes out of and goes back to, looked for anew each time. */
export function openDialog(dialog: HTMLDialogElement, from?: () => Element | undefined): void {
  const before = document.activeElement;
  const near = before?.closest<HTMLElement>("[data-id]")?.dataset["id"];
  const [content, scrim] = partsOf(dialog);
  const start = (): Look => outOf(content, from?.());
  dialog.addEventListener("cancel", (event) => {
    event.preventDefault();
    if (!dialog.dataset["stays"]) shut(dialog);
  });
  dialog.addEventListener("close", () => {
    // The browser can close it by itself, and then nothing of it is left to see.
    if (!closing.has(dialog)) {
      raise();
      dialog.remove();
    }
    if (document.querySelector("dialog[open]")) return;
    // Somebody may be somewhere else already, and must not be taken back.
    if (document.activeElement === document.body || document.activeElement === null) refocus(near);
  });
  ends.set(dialog, start);
  document.body.append(dialog);
  dialog.showModal();
  raise();
  if (scrim) enter(scrim, { opacity: 0 }, { time: 240, easing: "ease-out" });
  const [isFrom, isMenu] = [from?.() !== undefined, dialog.matches(".menu")];
  enter(content, start(), isFrom ? { time: 500, easing: "sm", fade: 90 } : { time: isMenu ? 300 : 380, fade: 70 });
}

/** For signing out. */
export function dropDialogs(): void {
  const notes = element("notes", HTMLElement);
  notes.append(element("said", HTMLElement));
  document.body.append(notes);
  for (const dialog of document.querySelectorAll("dialog")) dialog.remove();
}

const ends = new WeakMap<HTMLDialogElement, () => Look>();

function partsOf(dialog: HTMLDialogElement): [HTMLElement, HTMLElement | undefined] {
  const [scrim, content] = dialog.children;
  const isWindow = scrim instanceof HTMLElement && content instanceof HTMLElement && scrim.matches(".scrim");
  return isWindow ? [content, scrim] : [dialog, undefined];
}

function outOf(content: HTMLElement, from: Element | undefined): Look {
  if (!from) return { opacity: 0, transform: `scale(${content.matches(".menu") ? 0.92 : 0.96})` };
  const { left, top, width, height } = from.getBoundingClientRect();
  // Without what is still moving in it, so without its own place on the screen.
  const [x, y] = [left + width / 2 - innerWidth / 2, top + height / 2 - innerHeight / 2];
  const scale = Math.max(0.06, width / content.offsetWidth);
  return { opacity: 0, transform: `translate(${x}px, ${y}px) scale(${scale})` };
}

/** At once for whoever uses it: the page below can be pressed while it is still seen for a moment. */
export function shut(dialog: HTMLDialogElement): void {
  if (!dialog.open) return;
  const [content, scrim] = partsOf(dialog);
  const to = ends.get(dialog)?.() ?? { opacity: 0 };
  closing.add(dialog);
  dialog.classList.add("leaving");
  dialog.inert = true;
  dialog.close();
  raise();
  const isMenu = content === dialog;
  const isBack = /translate/.test(to.transform ?? "");
  if (scrim) leave(scrim, { opacity: 0 }, 200, () => {});
  leave(content, to, isMenu ? 110 : isBack ? 280 : 150, () => dialog.remove(), isBack);
}

/** With what makes everything behind it darker. A press on that closes it. */
export function windowOf(className: string, ...content: (Node | string)[]): HTMLDialogElement {
  const scrim = create("div", { className: "scrim" });
  const dialog = create("dialog", { className: "lay" }, scrim, create("div", { className }, ...content));
  scrim.addEventListener("click", () => {
    // What was typed is not lost by a press that missed.
    if (!dialog.querySelector(".ask")) dialog.dispatchEvent(new Event("cancel", { cancelable: true }));
  });
  return dialog;
}

let ids = 0;

/** An id for something that a label or a description has to name. */
export function newName(): string {
  ids += 1;
  return `made-${ids}`;
}

/** A title with a button that closes the window it is in. */
export function topOf(text: string, close: () => void): { top: HTMLElement; title: HTMLElement } {
  const title = create("h2", { id: newName(), textContent: text });
  const top = create("div", { className: "top" }, title, iconButton("ib", words.close, "close", close));
  return { top, title };
}

/**
 * A question with one thing to do. `act` says what went wrong, and then the dialog stays with
 * everything that was typed, or nothing if it is done. What is on its way cannot be taken back, but
 * after `signal` nothing more should be sent.
 */
export function ask(question: {
  title: string;
  text?: string;
  content?: HTMLElement[];
  action: string;
  isDangerous?: boolean;
  act: (signal: AbortSignal) => Promise<string | undefined>;
}): { dialog: HTMLDialogElement; submit: HTMLButtonElement; wrong: HTMLElement } {
  const title = create("h2", { id: newName(), tabIndex: -1, textContent: question.title });
  const wrong = create("p", { id: newName(), className: "wrong", role: "alert" });
  const submit = create("button", {
    className: question.isDangerous ? "btn q r" : "btn",
    textContent: question.action,
  });
  const cancel = button("btn q", words.cancel, () => {
    dialog.dispatchEvent(new Event("cancel", { cancelable: true }));
  });
  const form = create("form", { noValidate: true, className: "win set ask" }, title);
  if (question.text) form.append(create("p", { textContent: question.text }));
  form.append(...(question.content ?? []), wrong, create("div", { className: "acts" }, cancel, submit));
  const dialog = windowOf("");
  dialog.lastElementChild?.replaceWith(form);
  dialog.setAttribute("aria-labelledby", title.id);
  // What was wrong with the last name says nothing about the next one.
  form.addEventListener("input", () => (wrong.textContent = ""));
  let isRunning = false;
  dialog.addEventListener("cancel", () => {
    if (isRunning) say(words.stillRunning);
  });
  const ending = new AbortController();
  dialog.addEventListener("close", () => ending.abort());
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    if (isRunning || submit.disabled) return;
    isRunning = true;
    submit.ariaDisabled = "true";
    cancel.textContent = words.close;
    wrong.textContent = "";
    const problem = await question.act(ending.signal).finally(() => {
      isRunning = false;
      submit.ariaDisabled = null;
      cancel.textContent = words.cancel;
    });
    if (problem === undefined) shut(dialog);
    else if (dialog.open) wrong.textContent = problem;
    // Nobody has asked the server again, so nobody knows.
    else warn(problem === words.why.offline ? words.maybeDone : words.notDone(problem));
  });
  openDialog(dialog);
  return { dialog, submit, wrong };
}

export interface Action {
  text: string;
  icon: Icon;
  act: () => void;
  isDangerous?: boolean;
  /** One of several, and the one that counts now. */
  isOn?: boolean;
}

/** Something to do as soon as `dialog` is gone, because the next window has the focus only then. */
export function afterwards(dialog: HTMLDialogElement, act: () => void): void {
  if (dialog.open) dialog.addEventListener("close", act, { once: true });
  else act();
}

/** One line in a window. */
export function rowOf(label: Node | string, ...rest: (Node | string)[]): HTMLElement {
  return create("div", { className: "sr-row" }, create("div", {}, label), ...rest);
}

/** A text to take elsewhere, below a line with a button for that. `label` is what a screen reader says of it. */
export function copyable(title: string, text: string, label: string): HTMLElement[] {
  const copy = button("link", words.copy, async () => {
    // Without TLS the browser does not have it.
    const isCopied = await (async () => navigator.clipboard.writeText(text))().then(() => true, () => false);
    if (isCopied) say(words.copied);
    else warn(words.notCopied);
  });
  copy.ariaLabel = label;
  const row = create("div", { className: "sr-row" }, create("b", { textContent: title }), copy);
  return [row, create("pre", { tabIndex: 0, textContent: text })];
}

/** Where a menu belongs: a button, or the place that was pressed. */
export type Place = Element | MouseEvent;

/** Below `place`, or above it if there is no room. A line separates groups. */
export function openMenu(place: Place, label: string, ...groups: Action[][]): void {
  const list = create("div", { role: "menu", ariaLabel: label });
  const dialog = create("dialog", { className: "menu", ariaLabel: label }, list);
  for (const group of groups.filter((group) => group.length > 0)) {
    if (list.childElementCount > 0) list.append(create("hr"));
    for (const { text, icon: image, act, isDangerous, isOn } of group) {
      const choose = () => {
        shut(dialog);
        act();
      };
      const item = button(isDangerous ? "r" : "", text, choose, image);
      item.role = isOn === undefined ? "menuitem" : "menuitemradio";
      if (isOn !== undefined) item.ariaChecked = String(isOn);
      if (isOn) item.append(icon("ok", "on"));
      item.tabIndex = -1;
      list.append(item);
    }
  }
  const items = [...list.querySelectorAll("button")];
  dialog.addEventListener("keydown", (event) => {
    const { length } = items;
    const at = items.findIndex((item) => item === document.activeElement);
    const next = new Map([
      ["ArrowDown", (at + 1) % length],
      ["ArrowUp", (at - 1 + length) % length],
      ["Home", 0],
      ["End", length - 1],
    ]).get(event.key);
    if (event.key === "Tab") shut(dialog);
    if (next === undefined && event.key !== "Tab") return;
    event.preventDefault();
    if (next !== undefined) items[next]?.focus();
  });
  openBeside(dialog, place);
  items[0]?.focus({ preventScroll: true });
}

/** It grows out of the corner that is next to `place`. A press beside it closes it. */
export function openBeside(dialog: HTMLDialogElement, place: Place): void {
  dialog.addEventListener("pointerdown", (event) => {
    if (event.target !== dialog) return;
    const { left, right, top, bottom } = dialog.getBoundingClientRect();
    const { clientX: x, clientY: y } = event;
    if (x < left || x > right || y < top || y > bottom) shut(dialog);
  });
  if (place instanceof Element) {
    place.ariaExpanded = "true";
    dialog.addEventListener("close", () => (place.ariaExpanded = "false"));
  }
  const { left, right, top, bottom } =
    place instanceof Element ? place.getBoundingClientRect() : new DOMRect(place.clientX, place.clientY);
  // Its size is only known when it is there.
  dialog.classList.add("measured");
  document.body.append(dialog);
  const { offsetWidth: width, offsetHeight: height } = dialog;
  dialog.classList.remove("measured");
  const room = 8;
  const gap = place instanceof Element ? 6 : 0;
  const isLeft = left + width + room > innerWidth;
  const isAbove = bottom + gap + height + room > innerHeight;
  const x = isLeft ? right - width : left;
  const y = isAbove ? top - height - gap : bottom + gap;
  dialog.style.left = `${Math.max(room, Math.min(x, innerWidth - width - room))}px`;
  dialog.style.top = `${Math.max(room, y)}px`;
  dialog.style.transformOrigin = `${isLeft ? "100%" : "0"} ${isAbove ? "100%" : "0"}`;
  openDialog(dialog);
}

/** Some choices of which one counts, with a knob that glides to it. */
export function segments<T extends string>(
  label: string,
  choices: { value: T; text: string; icon?: Icon }[],
  now: T,
  act: (value: T) => void,
): { element: HTMLElement; set: (value: T) => void } {
  const knob = create("i");
  knob.style.width = `calc((100% - 4px) / ${choices.length})`;
  const element = create("div", { className: "seg", role: "group", ariaLabel: label }, knob);
  const buttons = choices.map(({ value, text, icon: image }) => {
    const choice = image
      ? iconButton("", text, image, () => choose(value))
      : button("", text, () => choose(value));
    element.append(choice);
    return choice;
  });
  let chosen = now;
  const set = (value: T) => {
    chosen = value;
    const at = choices.findIndex((choice) => choice.value === value);
    knob.style.transform = `translateX(${at * 100}%)`;
    buttons.forEach((choice, index) => (choice.ariaPressed = String(index === at)));
  };
  const choose = (value: T) => {
    if (value === chosen) return;
    set(value);
    act(value);
  };
  set(now);
  return { element, set };
}
