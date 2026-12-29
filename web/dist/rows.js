// The files of a list. A row stays the same element as long as it says the same, so that the focus, the
// pictures and whatever is just done to it stay, and so that a new order can be seen as a movement.
import { enter, flip, leave, lookOf, places, toPixels } from "./motion.js";
import { date, size } from "./names.js";
import { button, create, drawing, icon, iconButton, newName, refocus, ring, shown } from "./page.js";
import { isImage, showThumb } from "./thumbs.js";
import { language, words } from "./words.js";
/** More rows at once are too slow for the browser. The next ones come when their user gets there. */
const ROWS = 150;
/** So many get another shape at once without holding anybody up. */
const PART = 750;
/** All that can be seen of it, besides how much of it has arrived and whether it is unfolded. */
const saysOf = ({ sent, gone, ...row }) => JSON.stringify([row, sent !== undefined, gone?.deletion]);
export class List {
    element = create("div", { role: "table", className: "table" });
    #head = create("div", { className: "fh", role: "row" });
    #rows = create("div", { className: "fs", role: "rowgroup" });
    #ghosts = create("div", { className: "ghosts", ariaHidden: "true" });
    #more;
    #seen;
    #handlers;
    #shown = new Map();
    #all = [];
    #most = ROWS;
    #editing;
    /** Ends that, because its row or, with `isLeft`, its user goes. */
    #stop = (_isLeft) => { };
    /** The name that was typed is on its way. */
    #sending;
    #settling;
    /** The row that stays where it is in the other view, and where that is. */
    #first;
    constructor(label, heads, handlers, sort) {
        this.#handlers = handlers;
        this.element.ariaLabel = label;
        for (const { by, text } of heads) {
            const cell = create("div", { role: "columnheader", className: by });
            cell.append(sort ? button("", text, () => sort(by)) : text);
            this.#head.append(cell);
        }
        this.#head.append(create("div", { role: "columnheader" }, create("span", { className: "sr", textContent: words.actions })));
        this.#more = button("btn q more", words.showMore, () => this.#showMore());
        const box = create("div", { className: "box", role: "presentation" }, this.#ghosts, this.#rows);
        this.element.append(this.#head, box);
        this.element.addEventListener("keydown", (event) => this.#step(event));
    }
    /** How many rows are made at most, because somebody has scrolled so far. */
    get most() {
        return this.#most;
    }
    /** The next time that it shows something. */
    reach(most) {
        this.#most = Math.max(this.#most, most);
    }
    /** In another order the rows far below the window are not worth making anew. They come again when somebody gets there. */
    forgetFar() {
        let seen = 0;
        for (const { element } of this.#shown.values()) {
            if (element.getBoundingClientRect().top >= innerHeight)
                break;
            seen += 1;
        }
        this.#most = Math.min(this.#most, seen + ROWS);
    }
    /** Which column decides about the order. */
    mark({ by, direction }) {
        for (const cell of this.#head.querySelectorAll("[role=columnheader]")) {
            const isOn = cell.classList.contains(by);
            cell.ariaSort = isOn ? (direction === "up" ? "ascending" : "descending") : null;
            cell.querySelector("svg")?.remove();
            const path = direction === "up" ? "M5 15l7-7 7 7" : "M5 9l7 7 7-7";
            if (isOn)
                cell.querySelector("button")?.append(drawing("0 0 24 24", "", ["path", { d: path }]));
        }
    }
    /** The rows that somebody can see come from where they were. `near` is one that has to be there. */
    show(rows, isMoving, near) {
        // Another device has deleted it. Nobody could end that later.
        if (this.#editing !== undefined && !rows.some(({ id }) => id === this.#editing))
            this.#stop(false);
        const focused = this.#focused();
        const before = isMoving ? this.#places() : new Map();
        const at = near === undefined ? -1 : rows.findIndex(({ id }) => id === near);
        this.#most = Math.max(this.#most, at + 1);
        this.#all = rows;
        const next = new Map();
        for (const row of rows.slice(0, this.#most)) {
            const old = this.#shown.get(row.id);
            next.set(row.id, this.#update(row, old));
        }
        const order = [...this.#shown.keys()];
        const going = new Map();
        for (const [id, old] of this.#shown) {
            if (next.get(id)?.element === old.element)
                continue;
            const place = before.get(id);
            // The new one of the same file takes its place at once.
            if (place && !next.has(id))
                going.set(old.element, place);
            old.element.remove();
        }
        this.#shown = next;
        let cursor = this.#rows.firstChild;
        for (const [id, { element }] of next) {
            // A field that is moved loses the focus, so the others go around it.
            while (id === this.#editing && cursor && cursor !== element) {
                const other = cursor;
                cursor = other.nextSibling;
                this.#rows.append(other);
            }
            if (element === cursor)
                cursor = cursor.nextSibling;
            else
                this.#rows.insertBefore(element, cursor);
        }
        this.#fade(going);
        this.#count();
        this.#watch();
        if (isMoving) {
            const now = places([...next.values()].map(({ element }) => element));
            for (const { row, element } of next.values()) {
                if (!now.has(element))
                    continue;
                const place = before.get(row.id);
                if (place)
                    flip(element, place);
                else
                    enter(element, { opacity: 0, transform: "scale(.94)" }, { time: 400 });
            }
        }
        if (focused)
            this.#giveFocus(focused, order);
    }
    /** For a file that has another name for itself now, because it has arrived. */
    rename(before, now) {
        const shown = this.#shown.get(before);
        if (!shown || this.#shown.has(now))
            return;
        this.#shown = new Map([...this.#shown].map(([id, one]) => [id === before ? now : id, one]));
        shown.element.dataset["id"] = now;
    }
    progress(id, part) {
        this.#shown.get(id)?.show?.(part);
    }
    /** Something is being done to it on the server. */
    busy(id, isBusy) {
        this.#shown.get(id)?.element.classList.toggle("busy", isBusy);
    }
    /** Those that are in the document now. */
    get elements() {
        return [...this.#shown.values()].map(({ element }) => element);
    }
    /** The picture of a file, as long as somebody can see it. */
    thumb(id) {
        const thumb = this.#shown.get(id)?.element.querySelector(".th");
        const place = thumb?.getBoundingClientRect();
        return place && place.bottom > 0 && place.top < innerHeight ? (thumb ?? undefined) : undefined;
    }
    scrollTo(id) {
        this.#shown.get(id)?.element.scrollIntoView({ block: "nearest" });
    }
    /** The pictures and the names go from where they are to where they are in the other view. */
    setMode(mode, isMoving) {
        // All places before anything moves, because Safari arranges the whole list again for each one that is asked later.
        const parts = () => new Map(this.#bringSeen().map((element) => {
            const [thumb, name] = [element.querySelector(".th"), element.querySelector(".go .cut")];
            const [from, text] = [thumb?.getBoundingClientRect(), name?.getBoundingClientRect()];
            return [element, { thumb, name, from, text, picture: thumb?.firstElementChild?.getBoundingClientRect() }];
        }));
        const before = isMoving ? parts() : undefined;
        const hold = this.#hold([...(before?.keys() ?? [])]);
        // Whoever comes with the keyboard, from above or from below, finds the first one and the last one.
        const far = this.elements
            .slice(1, -1)
            .filter((element) => before && !before.has(element) && !element.contains(document.activeElement));
        if (far.length > PART)
            for (const element of far)
                element.classList.add("far");
        const isTiles = mode === "tiles";
        this.#rows.classList.toggle("g", isTiles);
        this.#ghosts.classList.toggle("g", isTiles);
        this.#head.hidden = isTiles;
        if (!before)
            return;
        hold();
        for (const [element, { thumb, name, from, text, picture }] of parts()) {
            const old = before.get(element);
            if (!old?.from || !old.text) {
                enter(element, { opacity: 0 }, { time: 300, easing: "ease-out" });
                continue;
            }
            // On the way into a list the small picture is out of the way before the name comes.
            const time = isTiles ? 520 : 400;
            if (thumb && from && picture) {
                enter(thumb, { transform: between(old.from, from, true) }, { time, to: `${toPixels(picture)} scale(1)` });
            }
            if (name && text)
                enter(name, { transform: between(old.text, text, false) }, { time: 520 });
            for (const other of element.querySelectorAll(".dt, .sz, .where")) {
                enter(other, { opacity: 0 }, { time: 300, easing: "ease-out", delay: 140 });
            }
        }
        this.#settle();
    }
    /** Thousands of rows in another shape would hold the browser up, so those that nobody saw get it part by part. */
    #settle() {
        clearTimeout(this.#settling);
        this.#settling = setTimeout(() => {
            const far = [...this.#rows.querySelectorAll(".far")];
            if (far.length === 0)
                return;
            const hold = this.#hold([...places(this.elements).keys()]);
            this.#bringSeen();
            for (const element of far.slice(0, PART))
                element.classList.remove("far");
            hold();
            this.#settle();
        }, 16);
    }
    /** Those that somebody can see are never empty. */
    #bringSeen() {
        const seen = [...places(this.elements).keys()];
        for (const element of seen)
            element.classList.remove("far");
        return seen;
    }
    /**
     * What this gives back brings the first whole row of `seen` to where it is now, however high those above it have
     * become. Whoever has not scrolled since the last time keeps the row and the place of that time: a line of tiles
     * has several rows, and what is left of a pixel would add up.
     */
    #hold(seen) {
        const view = this.element.closest(".view");
        if (!view || view.scrollTop <= 0)
            return () => { };
        const top = (element) => element.getBoundingClientRect().top;
        const old = this.#first;
        if (!old || !seen.includes(old.element) || Math.abs(top(old.element) - old.place) > 2) {
            const edge = top(view) - 1;
            const element = seen.find((one) => top(one) >= edge);
            this.#first = element && { element, place: top(element) };
        }
        const first = this.#first;
        if (!first)
            return () => { };
        const go = () => {
            const by = top(first.element) - first.place;
            // Safari forgets a turn of the wheel that comes at the same time, so only if it is needed.
            if (Math.abs(by) >= 1)
                view.scrollBy(0, by);
        };
        return () => {
            go();
            this.#bringSeen();
            go();
            // At the end of the list there is nothing left to scroll.
            if (Math.abs(top(first.element) - first.place) > 2)
                first.place = top(first.element);
        };
    }
    /** Its user goes somewhere else, which means the same for a name as doing that in the list. */
    leave() {
        this.#stop(true);
    }
    /**
     * The name becomes a field in its place, until it has worked. Whoever goes somewhere else in the list means
     * the same as with Enter, so another name may still be on its way.
     */
    async edit(id, value, end, { act, lost, done, drop }) {
        await this.#sending;
        const shownRow = this.#shown.get(id);
        if (!shownRow || !this.element.isConnected)
            return drop();
        if (this.#editing !== undefined) {
            // That one was refused, and says why.
            this.#shown.get(this.#editing)?.element.querySelector("input")?.focus();
            return drop();
        }
        const { element, link } = shownRow;
        const input = create("input", { className: "ren", value, autocomplete: "off", ariaLabel: words.name });
        input.spellcheck = false;
        const wrong = create("p", { className: "wrong bad", id: newName(), role: "alert" });
        input.setAttribute("aria-describedby", wrong.id);
        const place = create("div", { className: "go" });
        const thumb = link.querySelector(".th");
        if (thumb)
            place.append(thumb);
        place.append(create("div", { className: "edit" }, input, wrong));
        link.hidden = true;
        link.before(place);
        const wasMovable = element.draggable;
        element.draggable = false;
        this.#editing = id;
        let isRunning = false;
        let isOver = false;
        const over = () => {
            const hadFocus = place.contains(document.activeElement);
            isOver = true;
            this.#editing = undefined;
            this.#stop = () => { };
            if (thumb)
                link.prepend(thumb);
            link.hidden = false;
            element.draggable = wasMovable;
            if (hadFocus)
                link.focus({ preventScroll: true });
            place.remove();
        };
        this.#stop = (isLeft) => {
            const [name, problem] = [input.value, wrong.textContent];
            over();
            if (isRunning)
                return;
            if (problem)
                lost(name, problem);
            else if (isLeft)
                begin();
            else if (name !== value)
                lost(name, words.notHere);
        };
        const send = async () => {
            isRunning = true;
            input.readOnly = true;
            const name = input.value;
            const problem = await act(name).finally(() => {
                isRunning = false;
                input.readOnly = false;
            });
            if (isOver)
                return problem ? lost(name, problem) : done();
            if (problem === undefined) {
                over();
                return done();
            }
            wrong.textContent = problem;
            input.ariaInvalid = "true";
        };
        const begin = () => {
            const mine = send().finally(() => {
                if (this.#sending === mine)
                    this.#sending = undefined;
            });
            this.#sending = mine;
        };
        const start = () => {
            if (!isRunning && !isOver)
                begin();
        };
        input.addEventListener("input", () => {
            wrong.textContent = "";
            input.ariaInvalid = null;
        });
        input.addEventListener("keydown", (event) => {
            event.stopPropagation();
            if (event.isComposing)
                return;
            if (event.key === "Enter")
                start();
            else if (event.key === "Escape" && !isRunning) {
                over();
                // The others may have changed while this one had to stay.
                this.show(this.#all, false);
                drop();
            }
        });
        input.addEventListener("blur", () => {
            // The whole window is behind another one, and its user comes back to it.
            if (document.activeElement !== input && element.isConnected)
                start();
        });
        input.focus({ preventScroll: true });
        input.setSelectionRange(0, end);
        element.scrollIntoView({ block: "nearest" });
    }
    get editing() {
        return this.#editing;
    }
    #update(row, old) {
        const says = saysOf(row);
        if (old && (old.says === says || this.#editing === row.id)) {
            old.row = row;
            if (row.sent !== undefined)
                old.show?.(row.sent);
            if (row.gone)
                old.link.ariaExpanded = String(row.gone.isOpen);
            return old;
        }
        const made = this.#make(row, says);
        // Its picture is the same one as before, so nobody sees that the row is new.
        if (old && isSamePicture(old.row, row)) {
            const [before, now] = [old.element.querySelector(".th"), made.element.querySelector(".th")];
            if (before && now)
                now.replaceWith(before);
        }
        return made;
    }
    #make(row, says) {
        const { entry, where } = row;
        const name = shown(entry.name);
        const link = create("a", { className: "go", href: row.href, draggable: false });
        link.append(thumbOf(row), create("span", { className: "cut", textContent: name }));
        const names = create("div", { className: "nm", role: "cell" }, link);
        if (where !== undefined)
            names.append(create("span", { className: "where cut", textContent: where }));
        const time = entry.changed === null ? "" : date(entry.changed, language);
        const bytes = entry.folder
            ? entry.files === undefined ? "" : words.fileCount(entry.files)
            : entry.size === null ? "" : size(entry.size, language);
        const sent = row.sent === undefined ? undefined : ring();
        sent?.show(row.sent ?? 0);
        const amount = create("div", { className: "sz", role: "cell" }, sent?.image ?? bytes);
        // On a phone, there is no room for it beside the name.
        const below = [row.gone ? bytes : "", row.gone && where === words.files ? "" : where].filter(Boolean);
        const element = create("div", { className: "f", role: "row" }, names, create("div", { className: "dt", role: "cell" }, time, create("span", { className: "at", textContent: below.map((text) => ` · ${text}`).join("") })), amount, create("div", { className: "mo", role: "cell" }, ...(row.act.kind === "none" ? [] : [this.#button(row, name)])));
        if (sent)
            element.classList.add("up");
        if (row.isInside)
            element.classList.add("inside");
        if (row.gone) {
            link.role = "button";
            link.ariaExpanded = String(row.gone.isOpen);
            link.ariaLabel = words.showInside(name);
            if (entry.files)
                link.append(icon("right"));
        }
        element.dataset["id"] = row.id;
        const made = { row, element, link, says, show: sent?.show };
        link.addEventListener("click", (event) => {
            // It gets a tab or a window of its own.
            if (event.metaKey || event.ctrlKey || event.shiftKey)
                return;
            event.preventDefault();
            if (row.act.kind !== "stop")
                this.#handlers.open(made.row, event);
        });
        // The whole row can be pressed, not only the name.
        element.addEventListener("click", (event) => {
            if (event.target instanceof Element && event.target.closest("a, button, input"))
                return;
            if (!link.hidden)
                link.click();
        });
        if (row.act.kind === "menu") {
            element.addEventListener("contextmenu", (event) => {
                if (event.target instanceof HTMLInputElement)
                    return;
                event.preventDefault();
                // It gets the focus back when the menu is closed.
                link.focus({ preventScroll: true });
                this.#handlers.act(made.row, event);
            });
        }
        let waiting;
        element.addEventListener("pointerenter", () => {
            waiting = setTimeout(() => this.#handlers.expect?.(made.row), 80);
        });
        element.addEventListener("pointerleave", () => clearTimeout(waiting));
        element.addEventListener("pointerdown", () => this.#handlers.expect?.(made.row));
        if (row.isMovable)
            this.#handlers.letDrag?.(element, row);
        return made;
    }
    #button(row, name) {
        const act = () => this.#handlers.act(this.#shown.get(row.id)?.row ?? row, made);
        const { kind } = row.act;
        const made = kind === "menu"
            ? iconButton("ib", words.more(name), "more", act)
            : kind === "put back"
                ? iconButton("ib always", words.putBackThis(name), "undo", act)
                : kind === "download"
                    ? iconButton("ib always", words.downloadThis(name), "down", act)
                    : iconButton("ib always", words.stopThis(name), "close", act);
        if (kind === "menu")
            made.ariaHasPopup = "menu";
        if (kind === "put back")
            made.title = words.putBack;
        if (kind === "download")
            made.title = words.download;
        if (kind === "stop")
            made.title = words.stop;
        return made;
    }
    #places() {
        const found = places(this.elements);
        return new Map([...this.#shown].flatMap(([id, { element }]) => {
            const place = found.get(element);
            return place ? [[id, place]] : [];
        }));
    }
    /**
     * They stay where they were until nobody sees them any more, below the others that take their place. All of them
     * at once, or the browser would arrange the whole list again for each one.
     */
    #fade(going) {
        if (going.size === 0)
            return;
        const box = this.#ghosts.getBoundingClientRect();
        for (const [element, place] of going) {
            for (const one of [element, ...element.querySelectorAll("[data-id]")])
                delete one.dataset["id"];
            element.classList.remove("moving", "busy");
            Object.assign(element.style, {
                left: `${place.left - box.left}px`,
                top: `${place.top - box.top}px`,
                width: `${place.width}px`,
                height: `${place.height}px`,
            });
            this.#ghosts.append(element);
        }
        const looks = [...going.keys()].map((element) => [element, lookOf(element)]);
        for (const [element, look] of looks)
            leave(element, { opacity: 0, transform: "scale(.96)" }, 180, undefined, false, look);
    }
    #watch() {
        this.#seen?.disconnect();
        const isAll = this.#most >= this.#all.length;
        if (isAll)
            this.#more.remove();
        else {
            if (this.#more.parentNode !== this.element)
                this.element.append(this.#more);
            this.#seen ??= new IntersectionObserver((entries) => {
                const isThere = entries.some(({ isIntersecting }) => isIntersecting);
                if (isThere && this.#more !== document.activeElement)
                    this.#showMore();
            }, { root: this.element.closest(".view"), rootMargin: "1000px" });
            // Beginning anew, it also says so if the end is still there.
            this.#seen.observe(this.#more);
        }
    }
    /** A screen reader hears how many there are, also those that are not made yet. The head is one too. */
    #count() {
        this.element.setAttribute("aria-rowcount", String(this.#all.length + 1));
        let index = 1;
        for (const element of [this.#head, ...this.elements]) {
            if (element.ariaRowIndex !== String(index))
                element.ariaRowIndex = String(index);
            index += 1;
        }
    }
    #showMore() {
        const from = this.#most;
        const hadFocus = this.#more === document.activeElement;
        this.#most += ROWS;
        for (const row of this.#all.slice(from, this.#most)) {
            const made = this.#make(row, saysOf(row));
            this.#shown.set(row.id, made);
            this.#rows.append(made.element);
        }
        this.#count();
        this.#watch();
        if (hadFocus)
            this.#shown.get(this.#all[from]?.id ?? "")?.link.focus();
    }
    #focused() {
        const element = document.activeElement;
        const id = element && this.#rows.contains(element) ? element.closest("[data-id]")?.dataset["id"] : undefined;
        return element && id ? { id, isButton: element.matches(".mo button"), element } : undefined;
    }
    /** To the same place in the same row, or in the one that is now where that was. */
    #giveFocus({ id, isButton, element }, order) {
        if (document.activeElement === element)
            return;
        // Somebody may be somewhere else already.
        if (document.activeElement && document.activeElement !== document.body)
            return;
        const at = order.indexOf(id);
        const near = [id, ...order.slice(at + 1), ...order.slice(0, Math.max(0, at)).reverse()];
        const next = this.#shown.get(near.find((one) => this.#shown.has(one)) ?? "");
        const target = isButton ? next?.element.querySelector(".mo button") : next?.link;
        if (target)
            target.focus({ preventScroll: true });
        else
            refocus();
    }
    #step(event) {
        const by = event.key === "ArrowDown" ? 1 : event.key === "ArrowUp" ? -1 : 0;
        const { target } = event;
        // Tab goes there too, and skips a row that is empty.
        const from = target instanceof Element ? target.closest(".f") : null;
        for (const one of [from?.previousElementSibling, from?.nextElementSibling])
            one?.classList.remove("far");
        if (by === 0 || event.metaKey || event.ctrlKey || event.altKey || !(target instanceof HTMLElement))
            return;
        const row = target.closest(".f");
        if (!row || target instanceof HTMLInputElement)
            return;
        const next = by > 0 ? row.nextElementSibling : row.previousElementSibling;
        event.preventDefault();
        next?.querySelector(target.matches("button") ? ".mo button" : ".go")?.focus();
    }
}
/** What has just arrived was another entry before, and nobody has asked for a picture of that. */
const isSamePicture = (a, b) => a.entry.id === b.entry.id &&
    a.entry.folder === b.entry.folder &&
    isImage(a.entry) === isImage(b.entry) &&
    a.sent === undefined &&
    a.entry.size === b.entry.size &&
    a.entry.changed === b.entry.changed;
function between(from, to, isScaled) {
    if (!isScaled)
        return `translate(${from.left - to.left}px, ${from.top - to.top}px)`;
    const x = from.left + from.width / 2 - to.left - to.width / 2;
    const y = from.top + from.height / 2 - to.top - to.height / 2;
    return `translate(${x}px, ${y}px) scale(${from.width / to.width})`;
}
function thumbOf({ entry, version, sent }) {
    const place = create("span", { className: "th" });
    if (entry.folder) {
        const back = { d: "M2 7.5A2.5 2.5 0 014.5 5h5.7c.7 0 1.3.3 1.8.8L13.7 7.5h9.8A2.5 2.5 0 0126 10v11a2.5 2.5 0 01-2.5 2.5h-19A2.5 2.5 0 012 21z" };
        const edge = { d: "M2 11h24", stroke: "#fff", "stroke-opacity": ".35", "stroke-width": "1" };
        place.append(drawing("0 0 28 28", "fo", ["path", back], ["path", edge]));
    }
    else if (isImage(entry)) {
        const picture = create("span", { className: "ph" });
        place.append(picture);
        const { id, name, size, changed } = entry;
        if (sent === undefined)
            showThumb(picture, { id, name, size, changed, ...(version === undefined ? {} : { version }) });
    }
    else {
        place.append(create("span", { className: "pg" }, create("i"), create("i"), create("i"), create("i")));
    }
    return place;
}
