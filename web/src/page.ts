// The pieces of which every view is made. Names of files only ever become text here, never HTML.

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
  back: "M15 5l-7 7 7 7",
  clock: "M12 4a8 8 0 100 16 8 8 0 000-16zM12 8v4l3 2",
  close: "M6 6l12 12M18 6L6 18",
  device: "M4 5h16v11H4zM2 20h20",
  down: "M12 5v11M7 11l5 5 5-5M5 20h14",
  file: "M6 3h9l4 4v14H6zM9 11h7M9 15h5",
  folder: "M3 6h6l2 2h10v11H3z",
  image: "M4 5h16v14H4zM4 16l5-5 4 4 3-3 4 4",
  left: "M19 12H5M11 6l-6 6 6 6",
  look: "M2 12c3-5 6-7 10-7s7 2 10 7c-3 5-6 7-10 7s-7-2-10-7zM12 9a3 3 0 100 6 3 3 0 000-6z",
  menu: "M4 7h16M4 12h16M4 17h16",
  more: "M5 12h.01M12 12h.01M19 12h.01",
  move: "M3 6h6l2 2h10v11H3zM9 13.5h6M12.5 11l2.5 2.5-2.5 2.5",
  out: "M14 4H5v16h9M10 12h11M17 8l4 4-4 4",
  pin: "M9 4h6l-1 6 3 3v2H7v-2l3-3zM12 15v6",
  plus: "M12 5v14M5 12h14",
  rename: "M4 20l1-4L16 5l3 3L8 19zM13 8l3 3",
  restore: "M4 5v5h5M4.6 10A8 8 0 114 13",
  right: "M5 12h14M13 6l6 6-6 6",
  search: "M11 4a7 7 0 100 14 7 7 0 000-14zM16 16l4 4",
  settings: "M4 7h10M18 7h2M4 17h2M10 17h10M16 5v4M8 15v4",
  trash: "M5 7h14M9 7V4h6v3M7 7l1 13h8l1-13",
  up: "M12 16V5M7 10l5-5 5 5M5 20h14",
};

export type Icon = keyof typeof ICONS;

/** Only for the eye. What it means always stands beside it, or is the name of its button. */
export function icon(name: Icon, className = ""): SVGElement {
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  const path = document.createElementNS("http://www.w3.org/2000/svg", "path");
  for (const [key, value] of Object.entries({
    class: `icon ${className}`.trim(),
    viewBox: "0 0 24 24",
    fill: "none",
    stroke: "currentColor",
    "stroke-linecap": "round",
    "stroke-linejoin": "round",
    "aria-hidden": "true",
  })) {
    svg.setAttribute(key, value);
  }
  path.setAttribute("d", ICONS[name]);
  svg.append(path);
  return svg;
}

export function button(
  className: string,
  text: string,
  act: (event: MouseEvent) => void,
  image?: Icon,
): HTMLButtonElement {
  const created = create("button", { type: "button", className, onclick: act });
  if (image) created.append(icon(image));
  created.append(text);
  return created;
}

/** With a name for a screen reader, and as a hint for the mouse. */
export function iconButton(
  className: string,
  label: string,
  image: Icon,
  act: (event: MouseEvent) => void,
): HTMLButtonElement {
  const created = button(className, "", act, image);
  created.ariaLabel = label;
  created.title = label;
  return created;
}

export function shown(name: string): string {
  return visible(name) ?? words.noName;
}

let hiding: ReturnType<typeof setTimeout> | undefined;

/** Says that something worked. A screen reader reads it, wherever the focus is. */
export function say(text: string): void {
  const toast = element("toast", HTMLElement);
  element("said", HTMLElement).textContent = text;
  toast.textContent = text;
  toast.hidden = text === "";
  clearTimeout(hiding);
  hiding = setTimeout(() => (toast.hidden = true), 5000);
}

/**
 * For a list that will be made anew. The result gives the focus back to where `from` was: the same
 * button beside the list, or the same row, or the one that has taken its place. It is false if
 * nothing of that is there.
 */
export function keepFocus(from: Element | null): () => boolean {
  const id = from?.closest<HTMLElement>("[data-id]")?.dataset["id"];
  if (!from || !id) return () => false;
  const find = (place: string, id: string) =>
    document.querySelector<HTMLElement>(`#view ${place}[data-id="${id}"]`);
  const row = find(".in ", id);
  const rows = [row, row?.nextElementSibling, row?.previousElementSibling].map((one) =>
    one instanceof HTMLElement ? one.dataset["id"] : undefined,
  );
  const isBeside = from.closest(".insp") !== null;
  const nameOf = (one: Element) => one.ariaLabel ?? one.textContent;
  return () => {
    const column = isBeside ? find(".insp", id) : null;
    const same = [...(column?.querySelectorAll<HTMLElement>("a, button") ?? [])];
    const targets = [
      same.find((one) => nameOf(one) === nameOf(from)),
      column?.querySelector("h3"),
      ...rows.map((id) => id && find(".in ", id)?.querySelector(from.matches("a") ? "a" : ".more, .again")),
    ];
    return targets.some((target) => {
      if (!(target instanceof HTMLElement)) return false;
      target.focus({ preventScroll: true });
      return document.activeElement === target;
    });
  };
}

/** Gives the focus back afterwards, also if the list has been made anew meanwhile. */
export function openDialog(dialog: HTMLDialogElement): void {
  const before = document.activeElement;
  const again = keepFocus(before);
  dialog.addEventListener("close", () => {
    dialog.remove();
    if (document.querySelector("dialog[open]")) return;
    const isThere = before instanceof HTMLElement && before.isConnected && before !== document.body;
    if (isThere) before.focus();
    if (isThere && document.activeElement === before) return;
    if (!again()) document.getElementById("heading")?.focus();
  });
  document.body.append(dialog);
  dialog.showModal();
}

/** A press beside it closes it too. */
export function closeOutside(dialog: HTMLDialogElement): void {
  dialog.addEventListener("pointerdown", (event) => {
    if (event.target !== dialog) return;
    const { left, right, top, bottom } = dialog.getBoundingClientRect();
    const { clientX: x, clientY: y } = event;
    if (x < left || x > right || y < top || y > bottom) dialog.close();
  });
}

let ids = 0;

/** An id for something that a label or a description has to name. */
export function newName(): string {
  ids += 1;
  return `made-${ids}`;
}

/**
 * A question with one thing to do. `act` says what went wrong, and then the dialog stays with
 * everything that was typed, or nothing if it is done.
 */
export function ask(question: {
  title: string;
  text?: string;
  content?: HTMLElement[];
  action: string;
  isDangerous?: boolean;
  act: () => Promise<string | undefined>;
}): { dialog: HTMLDialogElement; submit: HTMLButtonElement; wrong: HTMLElement } {
  const title = create("h2", { id: newName(), textContent: question.title });
  const wrong = create("p", { id: newName(), className: "bad wrong", role: "alert" });
  const submit = create("button", {
    className: question.isDangerous ? "btn del" : "btn",
    textContent: question.action,
  });
  const cancel = button("btn alt", words.cancel, () => dialog.close());
  const form = create("form", { noValidate: true }, title);
  if (question.text) form.append(create("p", { textContent: question.text }));
  form.append(...(question.content ?? []), wrong, create("div", { className: "acts" }, cancel, submit));
  const dialog = create("dialog", { className: "dialog" }, form);
  dialog.setAttribute("aria-labelledby", title.id);
  // What was wrong with the last name says nothing about the next one.
  form.addEventListener("input", () => (wrong.textContent = ""));
  let isRunning = false;
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    if (isRunning) return;
    isRunning = true;
    submit.ariaDisabled = "true";
    wrong.textContent = "";
    const problem = await question.act().finally(() => {
      isRunning = false;
      submit.ariaDisabled = null;
    });
    if (problem === undefined) dialog.close();
    else wrong.textContent = problem;
  });
  openDialog(dialog);
  return { dialog, submit, wrong };
}

export interface Action {
  text: string;
  icon: Icon;
  act: () => void;
  isDangerous?: boolean;
}

/** Where a menu belongs: a button, or the place that was pressed. */
export type Place = Element | MouseEvent;

/** Below `place`, or above it if there is no room. A line separates groups. */
export function openMenu(place: Place, label: string, ...groups: Action[][]): void {
  const list = create("div", { role: "menu", ariaLabel: label });
  const dialog = create("dialog", { className: "menu", ariaLabel: label }, list);
  for (const group of groups.filter((group) => group.length > 0)) {
    if (list.childElementCount > 0) list.append(create("hr"));
    for (const { text, icon, act, isDangerous } of group) {
      const className = isDangerous ? "bad" : "";
      const choose = () => {
        dialog.close();
        act();
      };
      const item = button(className, text, choose, icon);
      item.role = "menuitem";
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
    if (event.key === "Tab") dialog.close();
    if (next === undefined && event.key !== "Tab") return;
    event.preventDefault();
    if (next !== undefined) items[next]?.focus();
  });
  closeOutside(dialog);
  openDialog(dialog);
  items[0]?.focus();
  const { left, right, top, bottom } =
    place instanceof Element ? place.getBoundingClientRect() : new DOMRect(place.clientX, place.clientY);
  const { width, height } = dialog.getBoundingClientRect();
  const room = 8;
  const x = left + width + room > innerWidth ? right - width : left;
  const y = bottom + height + room > innerHeight ? top - height - 4 : bottom + 4;
  dialog.style.left = `${Math.max(room, Math.min(x, innerWidth - width - room))}px`;
  dialog.style.top = `${Math.max(room, y)}px`;
}
