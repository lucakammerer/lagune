// The line above the list: back and forward, the way to where its user is, and what can be done there. It
// is always made the same way, so that nothing in it is somewhere else in another folder.
import * as api from "./api.js";
import { crumbs, writeAddress } from "./folder.js";
import { enter } from "./motion.js";
import { button, create, element, icon, iconButton, openMenu, segments, shown } from "./page.js";
import { keyName } from "./settings.js";
import { words } from "./words.js";
/** So many folders above the one that is shown fit in nearly every window. */
const STEPS = 3;
export class Bar {
    #handlers;
    #back = iconButton("ib", words.back, "back", () => history.back());
    #forward = iconButton("ib desk", words.forward, "right", () => history.forward());
    #way = create("nav", { className: "cr", ariaLabel: words.path });
    #mode;
    #create;
    #says = "";
    constructor(handlers, mode, isWide) {
        this.#handlers = handlers;
        const toggle = iconButton("ib desk", words.toggleSide, "side", () => {
            handlers.toggleSide();
            toggle.ariaExpanded = String(toggle.ariaExpanded !== "true");
        });
        toggle.title = `${words.toggleSide} (${keyName(".")})`;
        toggle.ariaExpanded = String(!isWide);
        toggle.id = "toggle";
        this.#mode = segments(words.view, [
            { value: "list", text: words.list, icon: "list" },
            { value: "tiles", text: words.tiles, icon: "grid" },
        ], mode, handlers.setMode);
        this.#mode.element.classList.add("desk");
        // On a phone, there is only room for their signs.
        const label = (text) => create("span", { className: "lb", textContent: text });
        const folder = button("ib", "", handlers.newFolder, "plus");
        folder.append(label(words.newFolder));
        folder.ariaLabel = words.newFolder;
        const upload = button("btn low", "", handlers.upload, "up");
        upload.append(label(words.upload));
        upload.ariaLabel = words.upload;
        this.#create = [folder, upload];
        const open = iconButton("ib phone", words.settings, "settings", handlers.settings);
        const acts = create("div", {}, this.#mode.element, folder, upload, open);
        acts.id = "act";
        element("bar", HTMLElement).replaceChildren(toggle, this.#back, this.#forward, this.#way, acts);
    }
    setMode(mode) {
        this.#mode.set(mode);
    }
    show(address, path, history) {
        this.#back.disabled = !history.hasBack;
        this.#forward.disabled = !history.hasForward;
        this.#mode.element.hidden = address.view === "deleted";
        for (const one of this.#create)
            one.hidden = address.view !== "folder";
        this.#showWay(path);
    }
    #showWay(path) {
        const says = JSON.stringify(path);
        if (says === this.#says)
            return;
        const isFirst = this.#says === "";
        this.#says = says;
        const last = path.at(-1);
        const { hidden, shown: near } = crumbs(path.slice(0, -1), STEPS);
        const parts = [];
        const add = (part) => parts.push(...(parts.length > 0 ? [icon("right")] : []), part);
        const name = (step) => (step.id === api.ROOT ? step.name : shown(step.name));
        if (hidden.length > 0) {
            const rest = button("", "…", () => {
                const steps = hidden.map((step) => {
                    return { text: name(step), icon: "folder", act: () => this.#handlers.go({ view: "folder", id: step.id }) };
                });
                openMenu(rest, words.path, steps);
            });
            rest.ariaLabel = hidden.map(name).join(" / ");
            rest.ariaHasPopup = "menu";
            add(rest);
        }
        for (const step of near) {
            const address = { view: "folder", id: step.id };
            const link = create("a", { className: "cut", href: writeAddress(address), textContent: name(step), draggable: false });
            link.addEventListener("click", (event) => {
                if (event.metaKey || event.ctrlKey || event.shiftKey)
                    return;
                event.preventDefault();
                this.#handlers.go(address);
            });
            this.#handlers.letDrop(link, { id: step.id, name: name(step) });
            add(link);
        }
        if (last)
            add(create("b", { className: "cut", textContent: name(last), ariaCurrent: "location" }));
        const hadFocus = this.#way.contains(document.activeElement);
        this.#way.replaceChildren(...parts);
        if (hadFocus)
            this.#way.querySelector("a:last-of-type")?.focus();
        if (!isFirst)
            enter(this.#way, { opacity: 0, transform: "translateY(4px)" }, { time: 320, easing: "sm" });
    }
}
