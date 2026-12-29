// The page of a link: one file or one folder, for whoever has the link. They can look and download, and
// nothing else. As in app.ts, names and files can be from somebody who wants to attack whoever looks at them.
import * as api from "./api.js";
import { crumbs, failure } from "./folder.js";
import { downloadLink, Look } from "./look.js";
import { rise } from "./motion.js";
import { sorted } from "./names.js";
import { button, create, dropDialogs, element, guardPresses, icon, mark, newName, refocus, shown } from "./page.js";
import { List } from "./rows.js";
import { followTheme } from "./theme.js";
import { forgetThumbs } from "./thumbs.js";
import { language, words } from "./words.js";
const NAME = document.documentElement.dataset["name"] ?? "";
/** So many folders above the one that is shown fit in nearly every window. */
const STEPS = 3;
const card = element("login", HTMLElement);
const app = element("app", HTMLElement);
const stage = element("stage", HTMLElement);
const way = element("way", HTMLElement);
/** What the link is for, as soon as the server has let this browser in. */
let item;
/** The folder that is on the screen, or the file if the link is for one. */
let place = "";
let list;
let rows = [];
let look;
let loading = new AbortController();
// The address
/**
 * `#<token>`, `#<token>/<folder>` or `#<token>/<folder>/<file>`. The token stays in it, so that loading the
 * page again and copying its address work.
 */
const parts = () => location.hash.slice(1).split("/");
let token = "";
const write = (folder, file) => `#${[token, folder, ...(file ? [file] : [])].join("/")}`;
/** The browser needs a moment to go back from a file that was just closed. */
let returning = Promise.resolve();
async function go(address, isFile = false) {
    await returning;
    history.pushState({ over: isFile }, "", address);
    await open();
}
/** Somebody may also have put the whole link into the address, after a part of it did not work. */
function onPop() {
    if (parts()[0] === token)
        void open();
    else
        void begin();
}
// Getting in
async function begin() {
    leave();
    api.workAsVisitor();
    [token = ""] = parts();
    const why = await enter();
    if (why === "password")
        askPassword();
    else if (why && !api.isOut(why))
        showCard(words.notShown, words.why[why], button("btn", words.again, begin));
}
async function enter(password) {
    const why = await failure(async () => (item = await api.openLink(token, password)));
    if (why)
        return why;
    card.hidden = true;
    card.replaceChildren();
    app.hidden = false;
    await open();
    return undefined;
}
/** Nothing of it stays, neither on the screen nor on its way. */
function leave() {
    loading.abort();
    item = look = list = undefined;
    place = "";
    rows = [];
    api.workAs(undefined);
    dropDialogs();
    forgetThumbs();
    stage.replaceChildren();
    way.replaceChildren();
    app.hidden = true;
    document.title = NAME;
}
function showCard(title, text, ...content) {
    const brand = create("div", { className: "brand" }, create("span", { className: "mark" }, mark()), NAME);
    const heading = create("h1", { tabIndex: -1, textContent: title });
    card.replaceChildren(create("div", { className: "card" }, brand, heading, create("p", { className: "m", textContent: text }), ...content));
    card.hidden = false;
    heading.focus();
}
function askPassword() {
    // Not the one of an account, which the browser may know for the same server.
    const input = create("input", { id: newName(), type: "password", autocomplete: "off", required: true });
    const wrong = create("p", { className: "wrong bad", id: newName(), role: "alert" });
    input.setAttribute("aria-describedby", wrong.id);
    const submit = create("button", { className: "btn", textContent: words.open });
    const form = create("form", {}, create("label", { className: "field" }, words.password, input), wrong, submit);
    let isRunning = false;
    form.addEventListener("submit", async (event) => {
        event.preventDefault();
        if (isRunning)
            return;
        isRunning = true;
        submit.ariaDisabled = "true";
        wrong.textContent = "";
        input.ariaInvalid = null;
        const why = await enter(input.value);
        isRunning = false;
        submit.ariaDisabled = null;
        if (!why || api.isOut(why))
            return;
        wrong.textContent = why === "password" ? words.passwordIsWrong : words.why[why];
        if (why !== "password")
            return;
        input.ariaInvalid = "true";
        input.focus();
        input.select();
    });
    showCard(words.enterPassword, words.enterPasswordText, form);
    input.focus();
}
// What is in it
/** The list that the address names, and the file in it. */
async function open() {
    if (!item)
        return;
    const [, folder, file] = parts();
    const id = item.folder && folder ? folder : item.id;
    if (id !== place) {
        loading.abort();
        loading = new AbortController();
        const { signal } = loading;
        look?.shut();
        look = undefined;
        let found = { path: [], entries: [item] };
        const load = async () => (found = await api.folder(id, signal));
        const why = item.folder ? await failure(load).catch(() => { }) : undefined;
        if (signal.aborted || api.isOut(why ?? undefined))
            return;
        const from = place;
        // Whatever went wrong, the same address asks again.
        place = why ? "" : id;
        if (why)
            showNothing(why, item.id);
        else
            show(id, found);
        refocus(from);
    }
    showFile(file);
}
function show(id, { path, entries }) {
    rows = sorted(entries, "name", "up", language).map((entry) => ({
        id: entry.id,
        entry,
        href: entry.folder ? write(entry.id) : write(id, entry.id),
        act: { kind: entry.folder ? "none" : "download" },
    }));
    const last = path.at(-1);
    const title = last ? shown(last.name) : words.forYou;
    const inside = put(title);
    showWay(path);
    list = undefined;
    if (rows.length === 0)
        inside.append(create("div", { className: "none" }, create("h2", { textContent: words.emptyShared })));
    else {
        list = new List(title, [
            { by: "name", text: words.name },
            { by: "changed", text: words.changed },
            { by: "size", text: words.size },
        ], {
            open: ({ href, entry }) => void go(href, !entry.folder),
            act: ({ entry }) => downloadLink(entry.id, entry.name).click(),
        });
        inside.append(list.element);
        list.show(rows, false);
    }
    rise(inside.querySelectorAll(".hd, .fh, .f, .none"));
}
function showNothing(why, first) {
    rows = [];
    list = undefined;
    const isGone = why === "gone";
    const act = button("btn", isGone ? words.toFiles : words.again, () => (isGone ? go(write(first)) : open()));
    put(words.notShown).append(create("div", { className: "none" }, create("h2", { textContent: words.why[why] }), act));
    showWay([]);
}
/** A new view with this title. */
function put(title) {
    const heading = create("h1", { tabIndex: -1, textContent: title });
    const inside = create("div", { className: "in" }, create("div", { className: "hd" }, heading));
    const view = create("div", { className: "view" }, inside);
    // The title is only above as long as it is not in the view.
    const scrolled = () => stage.parentElement?.classList.toggle("sc", view.scrollTop > 64);
    view.addEventListener("scroll", scrolled, { passive: true });
    stage.replaceChildren(view);
    scrolled();
    document.title = `${title} · ${NAME}`;
    return inside;
}
/** From what the link is for to the folder on the screen. */
function showWay(path) {
    const links = crumbs(path.slice(0, -1), STEPS).shown.map(({ id, name }) => {
        const link = create("a", { className: "cut", href: write(id), textContent: shown(name) });
        link.addEventListener("click", (event) => {
            if (event.metaKey || event.ctrlKey || event.shiftKey)
                return;
            event.preventDefault();
            void go(link.hash);
        });
        return link;
    });
    const last = path.slice(-1).map(({ name }) => create("b", { className: "cut", textContent: shown(name), ariaCurrent: "location" }));
    way.replaceChildren(...[...links, ...last].flatMap((one, at) => (at > 0 ? [icon("right"), one] : [one])));
}
// The open file
const files = () => rows.filter(({ entry }) => !entry.folder).map(({ entry }) => entry);
function showFile(id) {
    const file = files().find((one) => one.id === id);
    if (!file) {
        look?.shut();
        look = undefined;
    }
    else if (look?.isOpen)
        look.show(file);
    else {
        look = new Look(file, { close: closeFile, beside, go: change, thumb: (id) => list?.thumb(id) }, true);
    }
}
function beside(item, by) {
    const all = files();
    const at = all.findIndex(({ id }) => id === item.id);
    return at < 0 ? undefined : all[at + by];
}
function change({ id }) {
    history.replaceState(history.state, "", write(place, id));
    showFile(id);
}
/** Going back closes it, however many files were open there one after the other. */
function closeFile() {
    if (!look)
        return;
    look.shut();
    look = undefined;
    if (Object(history.state).over === true) {
        returning = new Promise((resolve) => addEventListener("popstate", () => resolve(), { once: true }));
        history.back();
    }
    else
        history.replaceState(null, "", write(place));
}
document.documentElement.lang = language;
followTheme();
guardPresses();
element("notes", HTMLElement).ariaLabel = words.notes;
way.ariaLabel = words.path;
element("bar", HTMLElement).prepend(create("span", { className: "mark" }, mark()));
addEventListener("popstate", onPop);
api.onSignedOut(() => {
    leave();
    showCard(words.linkOver, words.linkOverText);
});
void begin();
