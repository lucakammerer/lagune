// The search window. Before anything is typed, it has what people do most often.

import * as api from "./api.ts";
import { key, sorted } from "./names.ts";
import { create, type Icon, icon, newName, openDialog, shown, shut, windowOf } from "./page.ts";
import { language, words } from "./words.ts";

export interface Hit {
  text: string;
  icon: Icon;
  /** Quiet, at the end of the line. */
  where: string;
  act: () => void;
}

/** In milliseconds. Nobody asks for every single letter. */
const PAUSE = 120;

/** In milliseconds. What comes sooner does not have to say that it is on its way. */
const PATIENCE = 300;

/** Where something is, without its own name. */
export function folderOf(path: string): string {
  const name = path.split("/").at(-2);
  return name === undefined ? words.files : shown(name);
}

/** Those that begin with `text` first, and then as in a folder. */
function inOrder(found: api.Found[], text: string): api.Found[] {
  // As the server compares them.
  const plain = (text: string) => key(text).toLowerCase().replaceAll("ß", "ss");
  const begins = ({ name }: api.Found) => plain(name).startsWith(plain(text));
  // Those with the same name stay in the order of their folders.
  const all = sorted(found.toSorted((a, b) => (a.path < b.path ? -1 : 1)), "name", "up", language);
  return [...all.filter(begins), ...all.filter((one) => !begins(one))];
}

/** The same for a list of what is gone, with the whole way to it. */
export function wayOf(path: string): string {
  return path.split("/").slice(0, -1).map(shown).join(" / ") || words.files;
}

/** `first` is what is there without a text, `recent` below a heading of its own. */
export function search(first: Hit[], recent: Hit[], open: (found: api.Found) => void): void {
  let asking = new AbortController();
  let hits: { hit: Hit; element: HTMLElement }[] = [];
  let at = 0;
  /** Whether the list is the one that is there without a text. */
  let isFirst = true;
  const thumb = create("div", { className: "thumb" });
  const list = create("div", { className: "res", id: newName(), role: "listbox", ariaLabel: words.search });
  const said = create("p", { className: "sr", role: "status" });
  const input = create("input", { type: "search", role: "combobox", placeholder: words.searchFor });
  input.ariaLabel = words.searchFor;
  input.ariaAutoComplete = "list";
  input.autocomplete = "off";
  input.spellcheck = false;
  input.setAttribute("aria-controls", list.id);
  const line = create("label", {}, icon("search"), input, create("kbd", { textContent: "esc", ariaHidden: "true" }));
  const dialog = windowOf("pal", line, list, said);
  dialog.ariaLabel = words.search;

  const mark = (index: number, isScrolled = true) => {
    hits[at]?.element.setAttribute("aria-selected", "false");
    hits[at]?.element.classList.remove("on");
    at = index;
    const element = hits[at]?.element;
    thumb.hidden = !element;
    if (!element) return void input.removeAttribute("aria-activedescendant");
    element.setAttribute("aria-selected", "true");
    element.classList.add("on");
    input.setAttribute("aria-activedescendant", element.id);
    thumb.style.transform = `translateY(${element.offsetTop}px)`;
    if (isScrolled) element.scrollIntoView({ block: "nearest" });
  };

  const choose = (hit: Hit) => {
    shut(dialog);
    hit.act();
  };

  const show = (groups: { label?: string; hits: Hit[] }[]) => {
    hits = [];
    isFirst = false;
    const parts: HTMLElement[] = [];
    for (const { label, hits: some } of groups) {
      if (some.length === 0) continue;
      if (label) parts.push(create("div", { className: "lab", role: "presentation", textContent: label }));
      for (const hit of some) {
        const element = create("div", { className: "hit", id: newName(), role: "option", ariaSelected: "false" });
        element.append(icon(hit.icon), create("div", { className: "cut", textContent: hit.text }));
        if (hit.where) element.append(create("span", { className: "cut", textContent: hit.where }));
        element.addEventListener("click", () => choose(hit));
        const index = hits.length;
        element.addEventListener("pointermove", () => {
          if (index !== at) mark(index, false);
        });
        hits.push({ hit, element });
        parts.push(element);
      }
    }
    input.ariaExpanded = String(hits.length > 0);
    list.replaceChildren(...(hits.length > 0 ? [thumb] : []), ...parts);
    // It does not glide there from a list that is gone.
    thumb.style.transition = "none";
    mark(0);
    list.scrollTop = 0;
    void thumb.offsetTop;
    thumb.style.transition = "";
  };

  const showNone = (text: string) => {
    show([]);
    // An option, because a list for a screen reader has nothing else.
    list.append(create("div", { className: "none", role: "option", ariaDisabled: "true", textContent: text }));
    said.textContent = text;
  };

  const showFirst = () => {
    show([{ hits: first }, { label: words.recent, hits: recent }]);
    isFirst = true;
    said.textContent = "";
  };

  const ask = async (text: string) => {
    asking.abort();
    asking = new AbortController();
    const { signal } = asking;
    if (!text) return showFirst();
    // Nothing of what is there without a text is an answer to it.
    if (isFirst) mark(-1);
    const waiting = isFirst ? setTimeout(() => showNone(words.loading), PATIENCE) : undefined;
    signal.addEventListener("abort", () => clearTimeout(waiting));
    await new Promise((resolve) => setTimeout(resolve, PAUSE));
    if (signal.aborted) return;
    let found: api.Found[];
    try {
      found = inOrder(await api.search(text, signal), text);
    } catch (error) {
      clearTimeout(waiting);
      if (!signal.aborted) showNone(words.why[error instanceof api.Failed ? error.why : "server"]);
      return;
    }
    clearTimeout(waiting);
    if (signal.aborted) return;
    if (found.length === 0) return showNone(words.nothingFound);
    show([
      {
        hits: found.map((one) => ({
          text: shown(one.name),
          icon: one.folder ? "folder" : "file",
          where: folderOf(one.path),
          act: () => open(one),
        })),
      },
    ]);
    said.textContent = words.found(found.length);
  };

  /** Whoever presses Enter means what they have typed, also if its answer is still on its way. */
  let answer: Promise<void> = Promise.resolve();
  input.addEventListener("input", () => (answer = ask(input.value.trim())));
  input.addEventListener("keydown", (event) => {
    const { length } = hits;
    if (event.isComposing) return;
    if (event.key === "Enter") {
      const { signal } = asking;
      void answer.then(() => {
        const chosen = hits[at];
        if (chosen && dialog.open && !signal.aborted) choose(chosen.hit);
      });
    } else if (event.key === "ArrowDown" && length > 0) mark((at + 1) % length);
    else if (event.key === "ArrowUp" && length > 0) mark((at - 1 + length) % length);
    // Alone, the browser would only empty the field at first.
    else if (event.key === "Escape") shut(dialog);
    else if (!(event.key === "ArrowDown" || event.key === "ArrowUp")) return;
    event.preventDefault();
  });
  dialog.addEventListener("close", () => asking.abort());
  openDialog(dialog);
  showFirst();
  input.focus();
}
