// The sidebar with the tree of the folders, and on a phone the bar below. The highlight glides to where its
// user is now.

import * as api from "./api.ts";
import { placeOf, type Address, writeAddress } from "./folder.ts";
import { enter, glide } from "./motion.ts";
import { button, create, element, type Icon, icon, ring, shown, write } from "./page.ts";
import { keyName } from "./settings.ts";
import { sorted } from "./names.ts";
import { language, website, words } from "./words.ts";

export interface Handlers {
  go(address: Address): void;
  /** Somebody is about to go there. */
  expect(id: string): void;
  search(): void;
  settings(): void;
  devices(button: HTMLElement): void;
  /** For what is dragged onto a folder, or onto all files. */
  letDrop(element: HTMLElement, folder: { id: string; name: string }): void;
}

interface Node_ {
  element: HTMLElement;
  link: HTMLAnchorElement;
  text: HTMLElement;
  fold: HTMLButtonElement | undefined;
  list: HTMLUListElement | undefined;
}

const PLACES: { place: Address; icon: Icon; text: string; short: string }[] = [
  { place: { view: "folder", id: api.ROOT }, icon: "folder", text: words.allFiles, short: words.files },
  { place: { view: "recent" }, icon: "clock", text: words.recent, short: words.recent },
  { place: { view: "deleted" }, icon: "trash", text: words.trash, short: words.trash },
];

/** In milliseconds, a little longer than a folder needs to open in style.css. */
const FOLDING = 460;

export class Side {
  readonly #handlers: Handlers;
  readonly #thumb = create("div", { className: "thumb" });
  readonly #tree = create("nav", { className: "tree", ariaLabel: words.menu });
  readonly #folders = create("ul", { role: "list" });
  readonly #label = create("h2", { className: "lab", textContent: words.folders });
  readonly #cut = create("p", { className: "m s cut-off", textContent: words.moreFolders });
  readonly #status: HTMLButtonElement;
  readonly #statusText = create("span", { className: "cut", id: "sync" });
  readonly #ring = ring();
  #statusIcon: Icon | "ring" | undefined;
  readonly #links = new Map<string, HTMLAnchorElement[]>();
  #nodes = new Map<string, Node_>();
  #parents = new Map<string, string>();
  #children = new Map<string, api.Branch[]>();
  #open = new Set<string>();
  readonly #isDemo: boolean;
  /** The first visit of the demo begins with the folders open that have others in them. */
  #isFirstVisit = false;
  #place = "";
  /** Until when the rows of the tree move by themselves. */
  #following = 0;
  /** Where the highlight is, in pixels. */
  #at = 0;

  constructor(handlers: Handlers, isDemo: boolean, isFramed: boolean, brand: HTMLElement) {
    this.#handlers = handlers;
    const find = button("find", words.search, () => handlers.search(), "search");
    find.append(create("kbd", { textContent: keyName("K"), ariaHidden: "true" }));
    find.setAttribute("aria-keyshortcuts", "Meta+K Control+K");
    this.#status = button("nv", "", () => handlers.devices(this.#status));
    this.#status.append(this.#statusText);
    this.#status.ariaHasPopup = "dialog";
    this.#isDemo = isDemo;
    this.#status.hidden = isDemo;
    const open = button("nv", words.settings, () => handlers.settings(), "settings");
    const main = PLACES.map(({ place, icon: image, text }) => {
      const link = this.#link(place, image, text);
      if (place.view === "folder") handlers.letDrop(link, { id: place.id, name: words.files });
      return link;
    });
    this.#tree.append(this.#thumb, ...main, this.#label, this.#folders, this.#cut);
    const inner = create("div", { className: "inner" }, brand, find, this.#tree, this.#status, open);
    if (isDemo) {
      const end = create("a", { className: "nv", href: website }, icon("back"), words.endDemo);
      // On the website there is nothing to leave. Its place stays free, because this window becomes the whole page.
      end.classList.toggle("unseen", isFramed);
      inner.append(end);
    }
    element("side", HTMLElement).replaceChildren(inner);
    const tabs = PLACES.map(({ place, icon: image, short }) => {
      const link = create("a", { href: writeAddress(place) }, icon(image), short);
      this.#know(place, link);
      return link;
    });
    const search = button("", words.search, () => handlers.search(), "search");
    const bar = element("tabs", HTMLElement);
    bar.ariaLabel = words.menu;
    bar.replaceChildren(...tabs, search);
    addEventListener("resize", () => this.#glide(false));
    this.#cut.hidden = true;
  }

  #know(place: Address, link: HTMLAnchorElement): void {
    const id = placeOf(place);
    this.#links.set(id, [...(this.#links.get(id) ?? []), link]);
    link.addEventListener("click", (event) => {
      if (event.metaKey || event.ctrlKey || event.shiftKey) return;
      event.preventDefault();
      this.#handlers.go(place);
    });
    if (place.view !== "folder") return;
    for (const type of ["pointerenter", "pointerdown"] as const) {
      link.addEventListener(type, () => this.#handlers.expect(id));
    }
  }

  #link(place: Address, image: Icon, text: string): HTMLAnchorElement {
    const link = create("a", { className: "nv", href: writeAddress(place), draggable: false });
    link.append(icon(image), create("span", { className: "cut", textContent: text }));
    this.#know(place, link);
    return link;
  }

  /** Before anything of the last account is on the screen again. */
  recall(): void {
    const open = localStorage.getItem(`open ${api.account}`);
    this.#open = new Set(open?.split(" ").filter(api.isId) ?? []);
    this.#isFirstVisit = this.#isDemo && open === null;
  }

  #remember(): void {
    localStorage.setItem(`open ${api.account}`, [...this.#open].slice(-200).join(" "));
  }

  // The tree

  /** `isKnown` if some of it has been there before, so that what is new can be seen to come. */
  show({ folders, cut }: api.Branches, isMoving: boolean): void {
    this.#children = Map.groupBy(folders, ({ parent }) => parent);
    this.#parents = new Map(folders.map(({ id, parent }) => [id, parent]));
    this.#cut.hidden = !cut;
    if (this.#isFirstVisit) {
      this.#isFirstVisit = false;
      for (const { id } of this.#children.get(api.ROOT) ?? []) if (this.#children.has(id)) this.#open.add(id);
    }
    this.#build(isMoving);
  }

  /** What a folder says about itself and those in it is newer than the tree. */
  learn(id: string, folder: api.Folder): void {
    const inside = folder.entries.filter(({ folder }) => folder).map(({ id: child, name }) => ({ id: child, name, parent: id }));
    let parent = api.ROOT;
    let isNew = !this.#isSame(id, inside);
    if (isNew) this.#children.set(id, inside);
    for (const { id, name } of folder.path) {
      const siblings = this.#children.get(parent) ?? [];
      const known = siblings.find((one) => one.id === id);
      if (known?.name !== name) {
        isNew = true;
        this.#children.set(parent, [...siblings.filter((one) => one !== known), { id, name, parent }]);
      }
      this.#parents.set(id, parent);
      parent = id;
    }
    for (const { id: child } of inside) this.#parents.set(child, id);
    if (isNew) this.#build(true);
  }

  #isSame(id: string, now: api.Branch[]): boolean {
    const before = this.#children.get(id) ?? [];
    const names = new Map(before.map(({ id, name }) => [id, name]));
    return before.length === now.length && now.every(({ id, name }) => names.get(id) === name);
  }

  /** What it is called, if the tree knows it. */
  nameOf(id: string): string | undefined {
    return this.#children.get(this.#parents.get(id) ?? "")?.find((one) => one.id === id)?.name;
  }

  /** How far it is from the root. */
  depthOf(id: string): number {
    let depth = 0;
    for (let at = this.#parents.get(id); at !== undefined && depth < 100; at = this.#parents.get(at)) depth += 1;
    return depth;
  }

  #build(isMoving: boolean): void {
    const active = document.activeElement;
    const focused = this.#folders.contains(active) ? active : undefined;
    const id = focused?.closest<HTMLElement>("[data-folder]")?.dataset["folder"];
    const nodes = new Map<string, Node_>();
    const isFirst = this.#nodes.size === 0;
    this.#fill(this.#folders, api.ROOT, 0, nodes, isMoving && !isFirst);
    for (const [id, { element }] of this.#nodes) {
      if (nodes.has(id)) continue;
      element.remove();
      this.#links.delete(id);
    }
    this.#nodes = nodes;
    this.#label.hidden = (this.#children.get(api.ROOT) ?? []).length === 0;
    if (focused && document.activeElement !== focused) (id ? nodes.get(id)?.link : undefined)?.focus();
    this.#mark();
    this.#glide(isMoving);
  }

  #fill(list: HTMLElement, parent: string, level: number, nodes: Map<string, Node_>, isMoving: boolean): void {
    const branches = this.#children.get(parent) ?? [];
    const all = sorted(branches.map((one) => ({ ...one, folder: true, size: null, changed: null })), "name", "up", language);
    let cursor = list.firstChild;
    for (const branch of all) {
      // A folder that says it is in itself would never end.
      if (nodes.has(branch.id)) continue;
      const isNew = !this.#nodes.has(branch.id);
      const node = this.#nodes.get(branch.id) ?? this.#make(branch);
      nodes.set(branch.id, node);
      write(node.text, shown(branch.name));
      node.element.style.setProperty("--level", String(level));
      this.#fold(node, branch, level, nodes, isMoving);
      if (node.element === cursor) cursor = cursor.nextSibling;
      else list.insertBefore(node.element, cursor);
      if (isNew && isMoving) enter(node.link, { opacity: 0, transform: "translateX(-12px)" });
    }
  }

  #make(branch: api.Branch): Node_ {
    const link = this.#link({ view: "folder", id: branch.id }, "folder", shown(branch.name));
    const made = create("li", { className: "br" }, link);
    made.dataset["folder"] = branch.id;
    const text = link.querySelector<HTMLElement>(".cut") ?? link;
    this.#handlers.letDrop(link, {
      id: branch.id,
      get name() {
        return text.textContent;
      },
    });
    return { element: made, link, text, fold: undefined, list: undefined };
  }

  /** Those inside are only made when somebody opens it for the first time. */
  #fold(node: Node_, { id, name }: api.Branch, level: number, nodes: Map<string, Node_>, isMoving: boolean): void {
    const hasChildren = (this.#children.get(id) ?? []).length > 0;
    if (!hasChildren) {
      node.fold?.remove();
      node.list?.parentElement?.remove();
      node.fold = node.list = undefined;
      node.element.classList.remove("open");
      return;
    }
    if (!node.fold) {
      node.fold = button("ch", "", () => this.#toggle(id), "right");
      node.list = create("ul", { role: "list" });
      node.link.after(node.fold, create("div", { className: "kids" }, node.list));
    }
    const isOpen = this.#open.has(id);
    node.fold.ariaLabel = words.unfold(shown(name));
    node.fold.ariaExpanded = String(isOpen);
    if (node.list && (isOpen || node.list.childElementCount > 0)) {
      this.#fill(node.list, id, level + 1, nodes, isMoving);
    }
    if (node.element.classList.contains("open") !== isOpen) {
      if (isMoving) void node.element.offsetTop;
      node.element.classList.toggle("open", isOpen);
      if (isMoving) this.#follow();
    }
  }

  #toggle(id: string): void {
    if (!this.#open.delete(id)) this.#open.add(id);
    this.#remember();
    this.#build(true);
    this.#follow();
  }

  /**
   * What its user is in now. Its folders above are open, so that it can be seen. With `hasCome` it is open
   * itself, if there is something in it. Whoever closes it then has it closed.
   */
  goTo(address: Address, isMoving: boolean, hasCome = false): void {
    this.#place = placeOf(address);
    const lowest = hasCome && this.#children.get(this.#place)?.length ? this.#place : this.#parents.get(this.#place);
    let isNew = false;
    for (let at = lowest, left = 100; at !== undefined && at !== api.ROOT && left > 0; at = this.#parents.get(at)) {
      left -= 1;
      if (this.#open.has(at)) continue;
      this.#open.add(at);
      isNew = true;
    }
    if (isNew) {
      this.#remember();
      this.#build(isMoving);
    }
    this.#mark();
    this.#glide(isMoving);
    const [link] = this.#links.get(this.#place) ?? [];
    link?.scrollIntoView({ block: "nearest" });
  }

  #mark(): void {
    for (const [id, links] of this.#links) {
      // On a phone, every folder belongs to the files.
      const isOn = (link: Element) =>
        id === this.#place || (link.parentElement?.id === "tabs" && id === api.ROOT && api.isId(this.#place));
      for (const link of links) {
        link.classList.toggle("on", isOn(link));
        if (id === this.#place) link.setAttribute("aria-current", "page");
        else link.removeAttribute("aria-current");
      }
    }
  }

  /** To the row itself, or to the folder in which it is hidden. */
  #glide(isMoving: boolean): void {
    let target: HTMLElement | undefined = this.#links.get(this.#place)?.[0];
    for (let kids = target?.closest(".kids"); kids; kids = kids.parentElement?.closest(".kids")) {
      const above = kids.parentElement;
      if (above && !above.classList.contains("open")) target = above.querySelector<HTMLElement>(".nv") ?? undefined;
    }
    const { style } = this.#thumb;
    const wasHidden = style.opacity !== "1";
    if (!target || target.offsetParent === null) {
      style.opacity = "0";
      return;
    }
    const y = target.getBoundingClientRect().top - this.#tree.getBoundingClientRect().top + this.#tree.scrollTop;
    const by = this.#at - y;
    this.#at = y;
    style.opacity = "1";
    style.transform = `translateY(${y}px)`;
    if (isMoving && !wasHidden) glide(this.#thumb, by);
  }

  /** While a folder opens, the rows below it move, and the highlight stays with its own. */
  #follow(): void {
    const isRunning = performance.now() < this.#following;
    this.#following = performance.now() + FOLDING;
    if (isRunning) return;
    const step = () => {
      this.#glide(false);
      if (performance.now() < this.#following) requestAnimationFrame(step);
    };
    requestAnimationFrame(step);
  }

  // The line at the bottom

  /** Always there, so that nothing jumps, except in the demo: that has no devices. */
  status(text: string, image: Icon | "ring", part = 0, isShown = true): void {
    this.#status.hidden = !isShown;
    this.#statusText.textContent = text;
    this.#ring.show(part);
    if (image === this.#statusIcon) return;
    this.#statusIcon = image;
    this.#status.querySelector("svg")?.remove();
    this.#status.prepend(image === "ring" ? this.#ring.image : icon(image));
  }
}
