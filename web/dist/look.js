// One file, as large as the window allows: what is in it, what is known about it, and its versions. It has
// an address of its own, so going back closes it, as people expect of what fills a phone.
import * as api from "./api.js";
import { failure } from "./folder.js";
import { enter, leave } from "./motion.js";
import { date, size } from "./names.js";
import { button, create, icon, iconButton, newName, openDialog, shown, shut, windowOf } from "./page.js";
import { isPdf, load } from "./preview.js";
import { language, words } from "./words.js";
/** In milliseconds. What is there sooner does not have to say that it comes. */
const PATIENCE = 300;
/**
 * In milliseconds, from when a PDF is in its frame. Chrome does not say when its viewer has drawn the page:
 * `load` comes long before, no message is answered, and nothing can be measured. It took 160 ms at most,
 * and 500 ms for the first one, for which the viewer has to start. Until then the viewer is dark, so
 * something else lies above it.
 */
const DRAWN = 320;
const DRAWN_FIRST = 800;
let hasViewer = false;
/** Those that look like a page of a book, and not like a program. */
const PROSE = /\.(md|txt|markdown|text)$/i;
export function downloadLink(id, name, version) {
    // Where it is saved, it should not look like something else either.
    return create("a", { href: api.fileUrl(id, version), download: shown(name) });
}
export class Look {
    #handlers;
    #item;
    #dialog;
    #loading = new AbortController();
    #versions;
    /** The one that is shown, or nothing for that of now. */
    #version;
    #title = create("h2", { id: newName(), className: "cut" });
    #before;
    #after;
    #stage = create("div", { className: "pv" });
    #side = create("aside", { className: "qi" });
    #facts = create("dl", { className: "kv" });
    #list = create("div", { className: "vs" });
    constructor(item, handlers, isAnimated) {
        this.#handlers = handlers;
        this.#item = item;
        this.#before = iconButton("ib", words.previous, "back", () => this.#step(-1));
        this.#after = iconButton("ib", words.next, "right", () => this.#step(1));
        const header = create("header", {}, iconButton("ib", words.close, "close", () => handlers.close()), this.#title, this.#before, this.#after);
        const dialog = windowOf("win ql", header, create("div", { className: "qb" }, this.#stage, this.#side));
        this.#dialog = dialog;
        // Closing is going back, and the address does the rest.
        dialog.dataset["stays"] = "true";
        dialog.tabIndex = -1;
        dialog.setAttribute("aria-labelledby", this.#title.id);
        dialog.addEventListener("cancel", () => handlers.close());
        dialog.addEventListener("close", () => {
            this.#loading.abort();
            // The browser itself has closed it.
            if (this.isOpen)
                handlers.close();
        });
        dialog.addEventListener("keydown", (event) => this.#press(event));
        this.#fill();
        openDialog(dialog, isAnimated ? () => handlers.thumb(this.#item.id) : undefined);
        dialog.focus();
        if (!isAnimated)
            for (const one of dialog.getAnimations({ subtree: true }))
                one.cancel();
        void this.#show(0);
        void this.#loadVersions();
    }
    #isShut = false;
    get isOpen() {
        return !this.#isShut;
    }
    shut() {
        if (this.#isShut)
            return;
        this.#isShut = true;
        this.#loading.abort();
        shut(this.#dialog);
    }
    /** Its version alone says which one it is if it is deleted. */
    get #file() {
        return this.#item.deleted ? api.ROOT : this.#item.id;
    }
    /** Another file, or the same one in a new state. */
    show(item) {
        const before = this.#item;
        const isSame = before.id === item.id;
        const next = this.#handlers.beside(before, 1);
        this.#item = item;
        if (isSame && before.name === item.name && before.changed === item.changed && before.size === item.size) {
            this.#arrows();
            return;
        }
        this.#loading.abort();
        this.#loading = new AbortController();
        this.#version = undefined;
        this.#versions = undefined;
        this.#showBack();
        const hadFocus = this.#side.contains(document.activeElement);
        this.#fill();
        // The keys go on working, whatever was pressed last.
        if (hadFocus)
            this.#dialog.focus();
        void this.#show(isSame ? 0 : next?.id === item.id ? 1 : -1);
        void this.#loadVersions();
    }
    /** The files around it may be others now. */
    #arrows() {
        const hadFocus = [this.#before, this.#after].find((one) => one === document.activeElement);
        this.#before.disabled = !this.#handlers.beside(this.#item, -1);
        this.#after.disabled = !this.#handlers.beside(this.#item, 1);
        if (hadFocus?.disabled)
            this.#dialog.focus();
    }
    #step(by) {
        const next = this.#handlers.beside(this.#item, by);
        if (next)
            this.#handlers.go(next);
    }
    #press(event) {
        if (event.metaKey || event.ctrlKey || event.altKey || !(event.target instanceof HTMLElement))
            return;
        const isInText = event.target.matches(".sheet");
        const by = new Map([
            ["ArrowRight", 1],
            ["ArrowLeft", -1],
            ...(isInText ? [] : [["ArrowDown", 1], ["ArrowUp", -1]]),
        ]).get(event.key);
        if (by)
            this.#step(by);
        else if (event.key === " " && event.target === this.#dialog)
            this.#handlers.close();
        else
            return;
        event.preventDefault();
    }
    /** Everything around the file itself. */
    #fill() {
        const { name, deleted } = this.#item;
        this.#title.textContent = shown(name);
        this.#arrows();
        this.#showFacts();
        const { owner } = this.#handlers;
        const parts = [this.#facts, this.#download()];
        if (owner && deleted) {
            parts.push(button("btn q", words.putBack, () => owner.putBack(this.#item), "undo"));
        }
        else if (owner) {
            const remove = button("btn q r", words.remove, () => owner.remove(this.#item), "trash");
            parts.push(remove, create("h3", { textContent: words.versions }), this.#list);
            this.#showVersions();
        }
        this.#side.replaceChildren(...parts);
    }
    #download() {
        const { name, deleted } = this.#item;
        const link = downloadLink(this.#file, name, deleted?.version ?? this.#version);
        link.className = "btn q";
        link.append(icon("down"), words.download);
        return link;
    }
    #showFacts() {
        const { deleted } = this.#item;
        const chosen = this.#versions?.versions.find(({ version, current }) => this.#version === undefined ? current : version === this.#version);
        const { changed, size: bytes } = chosen ?? this.#item;
        const device = deleted ? deleted.device : chosen?.device;
        // As api.ts names those that sign in here.
        const from = /^Web browser(,|$)/.test(device ?? "") ? words.browser : device && shown(device);
        const facts = [
            [deleted ? words.deleted : words.changed, changed === null ? words.unknown : date(changed, language)],
            [words.size, bytes === null ? words.unknown : size(bytes, language)],
        ];
        // The server does not say who has brought a version back. The line keeps its place, so that nothing jumps.
        if (this.#handlers.owner)
            facts.push([words.device, from || ""]);
        this.#facts.replaceChildren(...facts.flatMap(([term, text]) => {
            const className = text ? "" : "unseen";
            return [create("dt", { className, textContent: term }), create("dd", { className, textContent: text || "\u00a0" })];
        }));
    }
    async #loadVersions() {
        if (this.#item.deleted || !this.#handlers.owner)
            return;
        const { signal } = this.#loading;
        let found;
        const why = await failure(async () => (found = await api.versions(this.#item.id, signal))).catch(() => { });
        if (signal.aborted)
            return;
        this.#versions = found;
        this.#showVersions(why ?? undefined);
        this.#showFacts();
    }
    /** Of the current one, the time is known before the server says anything. */
    #showVersions(why) {
        const all = this.#versions?.versions ?? [];
        const old = all.filter(({ current }) => !current);
        const now = all.find(({ current }) => current)?.changed ?? this.#item.changed;
        const had = this.#list.querySelectorAll("button").length;
        const row = (changed, version, at) => {
            const time = changed === null ? words.unknownDate : date(changed, language, true);
            const choose = button("", time, () => this.#choose(version, at));
            if (version === undefined)
                choose.append(create("span", { textContent: words.current }));
            choose.ariaPressed = String(version === this.#version);
            return choose;
        };
        const rows = [row(now, undefined, 0), ...old.map(({ changed, version }, at) => row(changed, version, at + 1))];
        const thumb = create("div", { className: "thumb" });
        const hadFocus = this.#list.contains(document.activeElement);
        this.#list.replaceChildren(thumb, ...rows);
        if (why)
            this.#list.append(create("p", { className: "m s", textContent: words.why[why] }));
        if (hadFocus)
            rows[0]?.focus();
        for (const [at, one] of rows.slice(had).entries()) {
            if (had > 0)
                enter(one, { opacity: 0, transform: "translateY(6px)" }, { time: 320, easing: "sm", delay: at * 22 });
        }
    }
    #choose(version, at) {
        if (version === this.#version)
            return;
        const buttons = [...this.#list.querySelectorAll("button")];
        const before = buttons.findIndex(({ ariaPressed }) => ariaPressed === "true");
        this.#version = version;
        buttons.forEach((one, index) => (one.ariaPressed = String(index === at)));
        const [thumb, chosen] = [this.#list.querySelector(".thumb"), buttons[at]];
        if (thumb && chosen)
            thumb.style.transform = `translateY(${chosen.offsetTop}px)`;
        this.#showFacts();
        this.#side.querySelector("a.btn")?.replaceWith(this.#download());
        this.#loading.abort();
        this.#loading = new AbortController();
        void this.#show(0, at > before ? -1 : 1);
        this.#showBack();
    }
    /** The button that brings an older version back, only while one is shown. */
    #showBack() {
        const old = this.#stage.querySelector(".back:not(.gone)");
        if (this.#version === undefined) {
            if (old)
                old.remove();
            return;
        }
        if (old)
            return;
        const { owner } = this.#handlers;
        const back = button("btn back", words.bringBack, async () => {
            const [versions, version] = [this.#versions, this.#version];
            if (!owner || !versions || version === undefined)
                return;
            const changed = versions.versions.find((one) => one.version === version)?.changed ?? null;
            const time = changed === null ? words.unknownDate : date(changed, language, true);
            const why = await owner.bringBack(this.#item, versions, version, time);
            if (!this.isOpen)
                return;
            // Whether it worked or not, what is there now is something else than what is shown.
            this.#loading.abort();
            this.#loading = new AbortController();
            this.#version = undefined;
            this.#showBack();
            this.#fill();
            if (why !== "gone")
                void this.#show(0);
            void this.#loadVersions();
            this.#dialog.focus();
        });
        this.#stage.append(back);
        enter(back, { opacity: 0, transform: "translateY(24px)" }, { time: 420 });
    }
    /**
     * What is in the file. Until that is known, what was there stays for a moment, so that nothing flashes.
     * `direction` is where it comes from, `depth` whether it is older or newer.
     */
    async #show(direction, depth = 0) {
        const { signal } = this.#loading;
        const { name, deleted } = this.#item;
        const version = deleted?.version ?? this.#version;
        const bytes = this.#versions?.versions.find((one) => one.version === version)?.size ?? this.#item.size;
        // Another version takes the place of the one that is shown, and that stays until it can.
        const stays = direction === 0 && this.#stage.querySelector(".sheet") !== null;
        const clear = () => {
            for (const old of this.#stage.querySelectorAll(".sheet, .wait"))
                old.remove();
        };
        const put = (className, ...content) => {
            const sheet = create("div", { className: `sheet ${className}`.trim() }, ...content);
            clear();
            this.#stage.prepend(sheet);
            if (direction !== 0)
                enter(sheet, { opacity: 0, transform: `translateX(${direction * 60}px)` }, { time: 420, easing: "sm" });
            else if (depth !== 0)
                enter(sheet, { opacity: 0.2, transform: `scale(${1 + depth * 0.025})` }, { time: 380, easing: "sm" });
            else
                enter(sheet, { opacity: 0 }, { time: 200, easing: "ease-out" });
            return sheet;
        };
        const note = (text, ...more) => put("mid", create("p", { className: "m", role: "status", textContent: text }), ...more);
        // The page of a PDF is white, and there from the beginning.
        const paper = !stays && isPdf(name) && navigator.pdfViewerEnabled ? create("div", { className: "paper" }) : undefined;
        const page = paper && put("whole", paper);
        const waiting = setTimeout(() => {
            const text = create("p", { className: "wait", role: "status", textContent: words.loading });
            if (stays || paper)
                this.#stage.append(text);
            else
                note(words.loading);
        }, PATIENCE);
        signal.addEventListener("abort", () => clearTimeout(waiting));
        let preview;
        try {
            const file = { id: this.#file, name, size: bytes, ...(version === undefined ? {} : { version }) };
            preview = await load(file, signal);
        }
        catch (error) {
            if (signal.aborted)
                return;
            clearTimeout(waiting);
            const why = error instanceof api.Failed ? error.why : "server";
            if (why === "gone" || api.isOut(why))
                return void note(words.why[why]);
            const again = button("btn q", words.again, () => {
                // This button goes, and the focus must not go with it.
                this.#dialog.focus();
                void this.#show(0);
            });
            return void note(words.why[why], again);
        }
        if (signal.aborted)
            return;
        if (preview.kind === "text") {
            clearTimeout(waiting);
            const { text, whole } = preview;
            const paper = create("pre", { className: PROSE.test(name) ? "pp" : "pp code", textContent: text });
            const sheet = put("", ...(whole ? [] : [create("p", { className: "m s", textContent: words.onlyBeginning })]), paper);
            // So that the keyboard can scroll it.
            sheet.tabIndex = 0;
            sheet.role = "region";
            sheet.ariaLabel = words.preview(shown(name));
            return;
        }
        if (preview.kind !== "image" && preview.kind !== "pdf") {
            clearTimeout(waiting);
            const texts = { none: words.noPreview, "no viewer": words.noViewer, large: words.tooLarge };
            return void note(texts[preview.kind]);
        }
        const url = URL.createObjectURL(preview.blob);
        signal.addEventListener("abort", () => URL.revokeObjectURL(url));
        if (preview.kind === "pdf") {
            clearTimeout(waiting);
            this.#stage.querySelector(".wait")?.remove();
            // The viewer of the browser. The policy lets nothing but our own bytes into a frame.
            // Its own buttons would do the same as ours beside it.
            const src = `${url}#toolbar=0&navpanes=0&view=FitH`;
            const frame = create("iframe", { src, title: words.preview(shown(name)) });
            // Chrome draws a dark edge around the page, which is out of sight then. A scrollbar must not be.
            frame.classList.toggle("edge", "userAgentData" in navigator && !hasWideScrollbars());
            const sheet = page ?? create("div", { className: "sheet whole" });
            const isDrawn = drawn(frame);
            // The first one in it is the lowest.
            sheet.prepend(frame);
            if (!page)
                this.#stage.prepend(sheet);
            // Chrome does not draw what is all covered, and then it would be dark for a moment when it is seen.
            const above = paper ? [paper] : [...this.#stage.querySelectorAll(".sheet")].filter((one) => one !== sheet);
            for (const one of above)
                one.classList.add("veil");
            await isDrawn;
            frame.classList.add("drawn");
            if (signal.aborted) {
                // Nobody has seen it.
                if (!page)
                    sheet.remove();
                return;
            }
            if (paper)
                leave(paper, { opacity: 0 }, 140);
            else
                for (const old of above)
                    leave(old, { opacity: 0 }, 1);
            return;
        }
        const image = create("img", { src: url, alt: shown(name) });
        const isFine = await image.decode().then(() => true, () => false);
        if (signal.aborted)
            return;
        clearTimeout(waiting);
        if (isFine)
            put("pic", image);
        else
            note(words.damaged);
    }
}
/** When a page can be seen in it, as well as that can be known. */
function drawn(frame) {
    return new Promise((resolve) => {
        // The browser may never say it, if it does not like the file.
        const late = setTimeout(resolve, 2 * DRAWN_FIRST);
        const loaded = () => {
            clearTimeout(late);
            setTimeout(resolve, hasViewer ? DRAWN : DRAWN_FIRST);
            hasViewer = true;
            try {
                // In Chrome, this is what is there before the viewer, and it is dark too.
                const body = frame.contentDocument?.body;
                if (body)
                    body.style.backgroundColor = "#fff";
            }
            catch {
                // In other browsers, the viewer is not ours.
            }
        };
        frame.addEventListener("load", loaded, { once: true });
    });
}
/** Whether they take a place of their own, as with a mouse on most systems, and do not lie above what is scrolled. */
function hasWideScrollbars() {
    const probe = create("div");
    probe.style.overflow = "scroll";
    document.body.append(probe);
    const isWide = probe.offsetWidth > probe.clientWidth;
    probe.remove();
    return isWide;
}
