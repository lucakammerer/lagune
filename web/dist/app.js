// The app: who is signed in, where its user is, and what is on the screen there. Names and files can be
// from somebody who wants to attack whoever looks at them. So they only ever become text, or an image or a
// PDF that the browser shows by itself. The rules in crates/server/src/web.rs let the browser refuse
// everything else, should there be a mistake here.
import * as actions from "./actions.js";
import * as api from "./api.js";
import { Bar } from "./bar.js";
import { letDrag, letDrop, letDropFiles } from "./drag.js";
import { Current, failure, parseAddress, placeOf, writeAddress } from "./folder.js";
import { share } from "./links.js";
import { hideLogin, isSigningIn, showLogin } from "./login.js";
import { downloadLink, Look } from "./look.js";
import { enter, leave, rise } from "./motion.js";
import { ago, sorted } from "./names.js";
import { ask, button, create, dropDialogs, element, endMessages, guardPresses, iconButton, isTakingBack, mark, openBeside, openMenu, hasKeys, refocus, say, shown, shut, takeBack, warn, write, } from "./page.js";
import { List } from "./rows.js";
import { folderOf, search, wayOf } from "./search.js";
import { connect, deviceLines, isNow, settings } from "./settings.js";
import { Side } from "./side.js";
import { followTheme } from "./theme.js";
import { forgetThumbs, recallThumbs, saveThumbs } from "./thumbs.js";
import { asking, endUploads, forgetLost, leaveUploads, lose, onUploads, pendingIn, upload, uploaded, uploading } from "./transfer.js";
import { language, words } from "./words.js";
const NAME = document.documentElement.dataset["name"] ?? "";
const ROOT = { view: "folder", id: api.ROOT };
/** In milliseconds. What comes sooner does not have to say that it is on its way. */
const PATIENCE = 300;
const given = element("start", HTMLElement);
const start = api.parseStart(given.textContent);
// Names of one account do not stay in the page for the next one.
given.remove();
const { isDemo } = start;
const isFramed = self !== top;
const app = element("app", HTMLElement);
const stage = element("stage", HTMLElement);
const current = new Current();
let address = ROOT;
let sorting = { by: "name", direction: "up" };
let mode = localStorage.getItem("view") === "tiles" ? "tiles" : "list";
let devices = [];
/** The other lists, as long as nothing has changed since they were loaded. */
let recent;
let trash;
/** A folder that has no name yet. */
let draft;
/** What is on the screen now, also what is further down than anybody has scrolled. */
let rows = [];
let look;
/** The next address ends everything that still loads for this one. */
let showing = new AbortController();
/** One for each change, so that an old answer does not count as a new one. */
let changes = 0;
let view;
const scrolled = new Map();
// The frame
const drop = (element, folder) => letDrop(element, folder, (entry, into) => void actions.drop(place, entry, into));
let side;
let bar;
function brand(tag) {
    const sign = create("span", { className: "mark" }, mark());
    const made = create(tag, { className: "brand" }, sign, create("span", { textContent: NAME }));
    if (made instanceof HTMLAnchorElement) {
        made.href = writeAddress(ROOT);
        made.addEventListener("click", (event) => {
            if (event.metaKey || event.ctrlKey || event.shiftKey)
                return;
            event.preventDefault();
            go(ROOT);
        });
    }
    return made;
}
function makeFrame() {
    const isWide = localStorage.getItem("side") === "hidden";
    app.classList.toggle("wide", isWide);
    side = new Side({
        go: (address) => go(address),
        expect,
        search: openSearch,
        settings: openSettings,
        devices: openDevices,
        letDrop: drop,
    }, isDemo, isFramed, brand("a"));
    bar = new Bar({
        go: (address) => go(address),
        toggleSide,
        setMode,
        newFolder,
        upload: choose,
        settings: openSettings,
        letDrop: drop,
    }, mode, isWide);
}
function toggleSide() {
    const isWide = app.classList.toggle("wide");
    localStorage.setItem("side", isWide ? "hidden" : "shown");
}
function showBar() {
    const { hasBack, hasForward } = way();
    bar.show(address, stepsTo(address), { hasBack, hasForward });
    const title = titleOf(address);
    document.title = title ? `${title} · ${NAME}` : NAME;
}
/** From the files to the list that is shown, itself included. */
function stepsTo(address) {
    if (address.view === "recent")
        return [{ id: "", name: words.recent }];
    if (address.view === "deleted")
        return [{ id: "", name: words.trash }];
    const { id } = address;
    const path = current.id === id ? current.folder?.path : undefined;
    if (path || id === api.ROOT)
        return [{ id: api.ROOT, name: words.files }, ...(path ?? [])];
    return [{ id: api.ROOT, name: words.files }, { id, name: side.nameOf(id) ?? "" }];
}
function titleOf(address) {
    const last = stepsTo(address).at(-1);
    return !last?.name ? "" : address.view === "folder" && last.id !== api.ROOT ? shown(last.name) : last.name;
}
/** What the server says about the devices, and nothing else. It never says that all is synced. */
function showStatus() {
    const number = uploading();
    const open = asking();
    // Those that wait for an answer have a window of their own, which says so.
    if (number > open)
        return side.status(words.uploadingNow(number - open), "ring", uploaded());
    const late = devices.find(({ current, seen }) => current === false && seen !== null && !isNow(seen));
    const text = late?.seen ? words.deviceSeen(shown(late.name), ago(late.seen, language)) : words.devices;
    side.status(text, "device", 0, !isDemo);
}
async function loadDevices() {
    if (isDemo)
        return;
    const { account } = api;
    let found = [];
    const why = await failure(async () => (found = await api.devices()));
    if (api.account !== account || why)
        return;
    devices = found;
    showStatus();
}
function openDevices(at) {
    if (isDemo)
        return;
    void loadDevices();
    const lines = deviceLines(devices).map(({ name, state }) => create("div", { className: "dv", role: "listitem" }, create("span", { className: "cut", textContent: name }), create("span", { className: "m", textContent: state })));
    const content = lines.length > 0
        ? create("div", { role: "list" }, ...lines)
        : create("p", { className: "dv m", textContent: words.noDevices });
    const more = button("", words.connect, () => {
        shut(dialog);
        connect();
    });
    const dialog = create("dialog", { className: "menu", ariaLabel: words.devices, tabIndex: -1 }, content, more);
    openBeside(dialog, at);
}
function openSettings() {
    const reload = async () => {
        await loadDevices();
        return devices;
    };
    settings({ isDemo, isFramed, devices, reload, signOut: wantSignOut });
}
function openSearch() {
    if (app.hidden || document.querySelector("dialog[open]"))
        return;
    const first = [
        { text: words.upload, icon: "up", where: "", act: () => inFolder(choose) },
        { text: words.newFolder, icon: "plus", where: "", act: () => inFolder(newFolder) },
    ];
    const last = (recent ?? []).slice(0, 5).map((file) => ({
        text: shown(file.name),
        icon: "file",
        where: folderOf(file.path),
        act: () => openFound(file),
    }));
    search(first, last, openFound);
}
/** Somewhere else than in a folder, there is no place for something new. */
function inFolder(act) {
    if (isReturning)
        return void afterReturning.push(() => inFolder(act));
    if (address.view !== "folder")
        go(ROOT);
    act();
}
function openFound(found) {
    if (found.folder)
        return go({ view: "folder", id: found.id });
    const list = { view: "folder", id: found.parent };
    go(list);
    // Its own entry in the history, so that closing the file leads to the folder.
    go({ ...list, file: found.id }, "over");
}
// Going somewhere
/** Where this page is in the history of the browser. `over` is a file that was opened from its list. */
const stateNow = () => {
    const { at, over } = Object(history.state);
    return { at: typeof at === "number" ? at : 0, over: over === true };
};
let farthest = 0;
function way() {
    const { at } = stateNow();
    return { hasBack: at > 0, hasForward: at < farthest };
}
/**
 * The browser needs a moment to go back from a file that was just closed, and would take back whatever is
 * done to the history before that.
 */
let isReturning = false;
let afterReturning = [];
function go(next, how = "next") {
    if (isReturning)
        return void afterReturning.push(() => go(next, how));
    const target = writeAddress(next);
    if (target === writeAddress(address) && how === "next")
        return;
    const { at, over } = stateNow();
    if (how === "instead")
        history.replaceState({ at, over }, "", target);
    else {
        farthest = at + 1;
        history.pushState({ at: at + 1, over: how === "over" }, "", target);
    }
    arrive(next);
}
/** For going back and forward, and for what somebody types into the address. */
function onPop() {
    isReturning = false;
    if (app.hidden)
        return;
    if (typeof Object(history.state).at !== "number") {
        farthest += 1;
        history.replaceState({ at: farthest, over: false }, "");
    }
    // They are about what was there before.
    for (const dialog of document.querySelectorAll("dialog[open]")) {
        if (!dialog.querySelector(".ql"))
            shut(dialog);
    }
    const next = parseAddress(location.hash);
    if (writeAddress(next) !== writeAddress(address))
        arrive(next, true);
    else
        showBar();
    const waiting = afterReturning;
    afterReturning = [];
    for (const act of waiting)
        act();
}
/** Whoever goes back or forward was there already, and finds it as it was. */
function arrive(next, wasThere = false) {
    const before = address;
    address = next;
    if (view && view.place === placeOf(next)) {
        showBar();
        const isHere = !isElsewhere();
        showFile(true);
        // It may be another one than the one that was opened first.
        if (before.file && !next.file && isHere)
            refocus(before.file);
        return;
    }
    if (view)
        scrolled.set(view.place, { top: view.element.scrollTop, most: view.list?.most ?? 0 });
    // It is about what was there before.
    say("");
    view?.list?.leave();
    draft = undefined;
    look?.shut();
    look = undefined;
    const change = depthOf(next) - depthOf(before);
    side.goTo(next, true, true);
    opened = open(change > 0 ? "deeper" : change < 0 ? "higher" : "beside", before);
    isFresh ||= wasThere;
}
/** The list of the address, or why there is none, is on the screen. */
let opened = Promise.resolve();
const depthOf = (address) => (address.view === "folder" ? side.depthOf(address.id) : 0);
/** Shows the list of the address: at once if it is known, and in any case what the server says then. */
async function open(how, before) {
    showing.abort();
    showing = new AbortController();
    const { signal } = showing;
    const from = before?.view === "folder" ? before.id : undefined;
    if (isKnown(address)) {
        put(how);
        render(false, from);
        showFile(how !== "first");
        settle(how, from);
        // The page has just brought it along.
        if (how === "first" && address.view === "folder" && address.id === api.ROOT && start.root)
            return;
        const why = await load(address);
        if (signal.aborted || api.isOut(why))
            return;
        if (why === "gone")
            return showNothing(why);
        if (why)
            return warn(words.why[why]);
        render(true);
        showFile(true);
        return;
    }
    // A page without anything would be worse than one that says where its user is.
    if (how === "first")
        put(how);
    // Until the answer comes, what was there stays, but not for so long that nothing seems to happen.
    const waiting = setTimeout(() => {
        if (!isPut())
            put(how);
        if (view)
            write(view.heading, titleOf(address));
        view?.inside.append(create("p", { className: "none", role: "status", textContent: words.loading }));
        showBar();
    }, PATIENCE);
    signal.addEventListener("abort", () => clearTimeout(waiting));
    const why = await load(address);
    clearTimeout(waiting);
    if (signal.aborted || api.isOut(why))
        return;
    const wasPut = isPut();
    if (!wasPut)
        put(how);
    if (why)
        showNothing(why);
    else
        render(false, from);
    if (wasPut && how !== "first" && view)
        rise(view.inside.querySelectorAll(".fh, .f, .none"));
    showFile(how !== "first");
    settle(how, from);
}
const isPut = () => view?.place === placeOf(address);
/** A screen reader says where its user is now: at the beginning, or in the row they come from. */
function settle(how, from) {
    if (look)
        return;
    if (how === "higher" && from && view?.list?.elements.some((row) => row.dataset["id"] === from))
        refocus(from);
    else if (hasKeys())
        view?.heading.focus({ preventScroll: true });
}
function isKnown(address) {
    if (address.view === "folder")
        return current.recall(address.id);
    return (address.view === "recent" ? recent : trash) !== undefined;
}
/** Asks the server for the list of `address`, and says why there is none. */
async function load(address) {
    const { signal } = showing;
    return failure(async () => {
        try {
            if (address.view === "folder") {
                if ((await current.open(address.id)) && current.folder)
                    side.learn(address.id, current.folder);
            }
            else if (address.view === "recent")
                recent = await api.recent(signal);
            else
                trash = await api.deleted(signal);
        }
        catch (error) {
            // An error is no news if nobody waits for the answer any more.
            if (!signal.aborted)
                throw error;
        }
    });
}
const expected = new Set();
/** Somebody is about to open it, so it can be there when they do. */
function expect(id) {
    const isThere = id === "recent" ? recent : id === "deleted" ? trash : current.known.has(id) || !api.isId(id);
    if (isThere || expected.has(id))
        return;
    expected.add(id);
    const at = changes;
    const { account } = api;
    void failure(async () => {
        const isStill = () => at === changes && account === api.account;
        if (id === "recent") {
            const found = await api.recent();
            if (isStill())
                recent ??= found;
        }
        else if (id === "deleted") {
            const found = await api.deleted();
            if (isStill())
                trash ??= found;
        }
        else {
            const found = await api.folder(id);
            if (isStill() && !current.known.has(id))
                current.learn(id, found);
        }
    }).finally(() => expected.delete(id));
}
/** A new view in the place of the one that is there, which goes. */
function put(how) {
    const heading = create("h1", { tabIndex: -1 });
    const order = iconButton("ib phone", words.viewAndOrder, "sort", () => orderMenu(order));
    order.ariaHasPopup = "menu";
    const head = create("div", { className: "hd" }, heading, order);
    const inside = create("div", { className: "in" }, head);
    const element = create("div", { className: "view" }, inside);
    const old = [...stage.querySelectorAll(".view:not(.gone)")];
    const away = how === "deeper" ? -36 : how === "higher" ? 36 : 0;
    const isMoving = how === "deeper" || how === "higher";
    for (const one of old) {
        leave(one, { opacity: 0, transform: isMoving ? `translateX(${away}px)` : "none" }, 110);
    }
    stage.append(element);
    view = { place: placeOf(address), element, inside, heading, list: undefined };
    rows = [];
    element.addEventListener("scroll", () => showScrolled(element), { passive: true });
    if (isMoving) {
        const from = { opacity: 0, transform: `translateX(${how === "deeper" ? 44 : -44}px)` };
        enter(element, from, { time: 480, easing: "sm" });
    }
    else if (how === "beside") {
        enter(element, { opacity: 0 }, { time: 200, easing: "ease-out" });
        // As soon as the list is in it, still before anybody sees it.
        queueMicrotask(() => rise(inside.querySelectorAll(".hd, .fh, .f, .none")));
    }
    isFresh = how !== "deeper";
}
/** The view has just been made, and is to begin where its user was the last time. */
let isFresh = false;
/** The title is only above as long as it is not in the view. */
function showScrolled(element) {
    if (element === view?.element)
        element.closest(".main")?.classList.toggle("sc", element.scrollTop > 64);
}
/** Shows what is known now of the list of the address. `near` is a row that has to be there. */
function render(isMoving, near) {
    if (!view || !isPut())
        return;
    rows = rowsOf(address);
    write(view.heading, titleOf(address));
    showBar();
    for (const old of view.inside.querySelectorAll(":scope > .none, :scope > .foot"))
        old.remove();
    const isEmpty = rows.length === 0;
    view.element.querySelector(".hd .phone")?.toggleAttribute("hidden", isEmpty || address.view === "deleted");
    if (view.list && isEmpty) {
        view.list.show([], isMoving);
        view.list.element.remove();
        view.list = undefined;
    }
    if (!isEmpty) {
        const isNew = !view.list;
        view.list ??= makeList();
        if (isNew)
            view.inside.append(view.list.element);
        if (isFresh)
            view.list.reach(scrolled.get(view.place)?.most ?? 0);
        view.list.show(rows, isMoving && !isNew, near ?? address.file);
    }
    const { inside } = view;
    if (isEmpty) {
        const none = noneOf(address);
        inside.append(none);
        if (isMoving)
            enter(none, { opacity: 0, transform: "translateY(10px)" }, { time: 460, easing: "sm" });
    }
    if (address.view === "deleted" && trash && trash.leftOut > 0) {
        inside.append(create("p", { className: "foot m s", textContent: words.leftOut(trash.leftOut) }));
    }
    if (isFresh) {
        isFresh = false;
        view.element.scrollTop = scrolled.get(view.place)?.top ?? 0;
    }
    showScrolled(view.element);
}
/** As in style.css. The button for uploads is only an arrow there. */
const isPhone = matchMedia("(max-width: 820px), (max-height: 500px) and (pointer: coarse)");
function noneOf({ view }) {
    const [title, text] = {
        folder: [words.empty, isPhone.matches ? words.emptyFolderPhone : words.emptyFolder],
        recent: [words.empty, words.emptyRecent],
        deleted: [words.emptyTrash, words.emptyTrashText],
    }[view];
    return create("div", { className: "none" }, create("h2", { textContent: title }), create("p", { textContent: text }));
}
/** Without the folder there is still a way to the others. */
function showNothing(why) {
    if (!view)
        return;
    view.list?.leave();
    view.list?.element.remove();
    view.list = undefined;
    for (const old of view.inside.querySelectorAll(":scope > .none, :scope > .foot"))
        old.remove();
    rows = [];
    view.heading.textContent = titleOf(address) || words.notShown;
    view.element.querySelector(".hd .phone")?.setAttribute("hidden", "");
    const act = why === "gone" ? button("btn", words.toFiles, () => go(ROOT)) : button("btn", words.again, again);
    view.inside.append(create("div", { className: "none" }, create("h2", { textContent: words.why[why] }), act));
    showBar();
}
function again() {
    if (!view)
        return;
    for (const old of view.inside.querySelectorAll(":scope > .none"))
        old.remove();
    void open("first");
}
// The list
function makeList() {
    const isTrash = address.view === "deleted";
    const heads = [
        { by: "name", text: words.name },
        { by: "changed", text: isTrash ? words.deleted : words.changed },
        { by: "size", text: words.size },
    ];
    const isFolder = address.view === "folder";
    const list = new List(titleOf(address), heads, {
        open: (row) => openRow(row),
        act: (row, place) => actOn(row, place),
        expect: ({ entry }) => {
            if (entry.folder)
                expect(entry.id);
        },
        letDrag: (element, { entry }) => {
            letDrag(element, entry);
            if (entry.folder)
                drop(element, { id: entry.id, name: shown(entry.name) });
        },
    }, isFolder ? sortBy : undefined);
    if (isFolder)
        list.mark(sorting);
    // The trash is only a list: where something was says more there than its picture.
    if (!isTrash)
        list.setMode(mode, false);
    return list;
}
function sortBy(by) {
    // The newest and the largest are what people look for.
    const first = by === "name" ? "up" : "down";
    const other = sorting.direction === "up" ? "down" : "up";
    sortAs({ by, direction: sorting.by === by ? other : first });
}
function sortAs(next) {
    sorting = next;
    view?.list?.mark(sorting);
    view?.list?.forgetFar();
    render(true);
}
function setMode(next) {
    if (mode === next)
        return;
    mode = next;
    localStorage.setItem("view", mode);
    bar.setMode(mode);
    view?.list?.setMode(mode, true);
}
/** On a phone, there is no room for the names of the columns. */
function orderMenu(place) {
    const modes = [
        { text: words.list, icon: "list", isOn: mode === "list", act: () => setMode("list") },
        { text: words.tiles, icon: "grid", isOn: mode === "tiles", act: () => setMode("tiles") },
    ];
    const names = [
        ["name", words.name],
        ["changed", words.changed],
        ["size", words.size],
    ];
    const orders = names.map(([by, text]) => {
        return { text, icon: "sort", isOn: sorting.by === by, act: () => sortBy(by) };
    });
    openMenu(place, words.viewAndOrder, modes, address.view === "folder" ? orders : []);
}
function rowsOf(address) {
    if (address.view === "recent") {
        return (recent ?? []).map((entry) => ({
            id: entry.id,
            entry,
            href: writeAddress({ view: "recent", file: entry.id }),
            where: folderOf(entry.path),
            act: { kind: "menu" },
        }));
    }
    if (address.view === "deleted") {
        return trashRows();
    }
    const { id, folder } = current;
    if (!folder || id !== address.id)
        return [];
    const known = new Map(folder.entries.map((entry) => [entry.id, entry]));
    const sent = new Map();
    const coming = [];
    for (const pending of pendingIn(id)) {
        if (pending.id && known.has(pending.id)) {
            view?.list?.rename(pending.key, pending.id);
            if (pending.sent !== undefined)
                sent.set(pending.id, pending.sent);
            continue;
        }
        sent.set(pending.key, pending.sent);
        const { key, name, size } = pending;
        coming.push({ id: key, name, folder: false, size, changed: Math.floor(Date.now() / 60_000) * 60 });
    }
    if (draft && !known.has(draft.id))
        coming.push(draft);
    const all = sorted([...folder.entries, ...coming], sorting.by, sorting.direction, language);
    return all.map((entry) => {
        const part = sent.get(entry.id);
        const isHere = known.has(entry.id);
        return {
            id: entry.id,
            entry,
            href: writeAddress(entry.folder ? { view: "folder", id: entry.id } : { view: "folder", id, file: entry.id }),
            act: { kind: part === undefined ? "menu" : "stop" },
            ...(part === undefined ? {} : { sent: part }),
            ...(isHere ? { isMovable: true } : {}),
        };
    });
}
/** What went with a folder is in that one, as it was before. The last one that was deleted comes first. */
function trashRows() {
    if (!trash)
        return [];
    const { files, folders } = trash;
    const alone = files.filter(({ folder }) => folder === undefined).map((file) => ({ time: file.changed, rows: [deletedRow(file)] }));
    const together = folders.map((folder, index) => {
        const { deletion, path, changed } = folder;
        const its = files.filter((file) => file.folder === index);
        const isOpen = unfolded.has(deletion) || its.some(({ version }) => String(version) === address.file);
        const entry = { id: api.ROOT, name: path.split("/").at(-1) ?? "", folder: true, size: null, changed, files: folder.files };
        const row = {
            id: `in-${deletion}`,
            entry,
            href: writeAddress({ view: "deleted" }),
            where: wayOf(path),
            act: { kind: "put back" },
            gone: { deletion, isOpen },
        };
        return { time: changed, rows: isOpen ? [row, ...its.map((file) => ({ ...deletedRow(file), isInside: true }))] : [row] };
    });
    return [...together, ...alone].sort((a, b) => (b.time ?? 0) - (a.time ?? 0)).flatMap(({ rows }) => rows);
}
function deletedRow({ path, version, size, changed }) {
    return {
        id: String(version),
        entry: { id: api.ROOT, name: path.split("/").at(-1) ?? "", folder: false, size, changed },
        version,
        href: writeAddress({ view: "deleted", file: String(version) }),
        where: wayOf(path),
        act: { kind: "put back" },
    };
}
/** The folders in the trash whose files are shown. */
const unfolded = new Set();
function openRow({ id, entry, gone }) {
    if (gone) {
        if (!unfolded.delete(gone.deletion))
            unfolded.add(gone.deletion);
        return render(true);
    }
    if (entry.folder)
        return go({ view: "folder", id: entry.id });
    // It is not on the server yet, or only just.
    if (address.view !== "deleted" && !api.isId(id))
        return;
    go({ ...address, file: id }, address.file ? "instead" : "over");
}
function actOn(row, at) {
    const { entry, act } = row;
    if (act.kind === "stop") {
        const pending = pendingIn(current.id).find(({ id, key }) => key === row.id || id === row.id);
        return pending?.stop();
    }
    if (act.kind === "put back") {
        const folder = row.gone && trash?.folders.find(({ deletion }) => deletion === row.gone?.deletion);
        return folder ? actions.putBack(place, row.id, folder) : putBack(row.id);
    }
    if (!api.isId(row.id) || row.id === draft?.id)
        return undefined;
    // The list below the menu can be another one before something in it is chosen.
    const { asked, folder } = current;
    const open = { text: words.open, icon: entry.folder ? "folder" : "file", act: () => openRow(row) };
    const load = { text: words.download, icon: "down", act: () => downloadLink(entry.id, entry.name).click() };
    const groups = [[open, ...(entry.folder ? [] : [load])]];
    if (!isDemo)
        groups[0]?.push({ text: words.makeLink, icon: "link", act: () => share(entry) });
    const found = address.view === "recent" ? recent?.find(({ id }) => id === row.id) : undefined;
    if (found) {
        groups[0]?.push({ text: words.openFolder, icon: "folder", act: () => go({ view: "folder", id: found.parent }) });
    }
    else {
        groups.push([
            { text: words.rename, icon: "rename", act: () => view?.list && actions.rename(place, view.list, entry, asked) },
            { text: words.move, icon: "move", act: () => actions.move(place, entry, asked) },
        ]);
    }
    groups.push([{ text: words.remove, icon: "trash", isDangerous: true, act: () => remove(row.id, folder) }]);
    openMenu(at, words.more(shown(entry.name)), ...groups);
    return undefined;
}
function remove(id, folder = current.folder) {
    const found = address.view === "recent" ? recent?.find((file) => file.id === id) : undefined;
    if (found)
        return void actions.removeFound(place, found);
    const entry = folder?.entries.find((one) => one.id === id);
    if (folder && entry)
        void actions.remove(place, entry, current.id, folder);
}
function putBack(id) {
    const file = trash?.files.find(({ version }) => String(version) === id);
    return file && actions.putBack(place, id, file);
}
async function newFolder() {
    // The folder may still be on its way.
    if (!isHere()) {
        const mine = address;
        await opened;
        if (mine !== address)
            return;
    }
    const { folder } = current;
    if (draft || !folder || !isHere())
        return;
    draft = actions.draftFolder(folder);
    const mine = draft;
    render(true, mine.id);
    if (!view?.list)
        return;
    actions.newFolder(place, view.list, mine, () => {
        if (draft === mine)
            draft = undefined;
    });
}
/** What the actions need of all this. */
const place = {
    current,
    refresh,
    isShown: (id) => address.view === "folder" && address.id === id && isPut(),
    busy: (id, isBusy) => view?.list?.busy(id, isBusy),
};
/** Shows what is there now, after a change of its own. */
function refresh(why) {
    if (api.isOut(why))
        return;
    changed();
    void loadBranches();
    if (address.view !== "folder")
        return void lookQuietly();
    // What comes next shows it anyway.
    if (current.isLeaving || !current.folder || !isPut())
        return;
    if (current.id !== address.id) {
        // The folder itself is gone, and this is the next one above it.
        const before = address;
        address = { view: "folder", id: current.id };
        history.replaceState({ ...stateNow(), over: false }, "", writeAddress(address));
        look?.shut();
        look = undefined;
        side.goTo(address, true);
        view?.list?.leave();
        put("higher");
        render(false);
        settle("higher", before.id);
        // Whatever was being typed in it is gone too, so nothing else says why.
        return warn(words.why.gone);
    }
    side.learn(current.id, current.folder);
    render(true);
    showFile(true);
}
/** The other lists are not true any more. */
function changed() {
    changes += 1;
    if (address.view !== "recent")
        recent = undefined;
    if (address.view !== "deleted")
        trash = undefined;
}
/** What is on the screen, quietly: nothing happens unless there is something new. */
async function lookQuietly() {
    const mine = address;
    const { signal } = showing;
    const why = await load(mine);
    if (signal.aborted || api.isOut(why) || placeOf(mine) !== placeOf(address))
        return;
    if (why === "gone")
        return showNothing(why);
    if (why)
        return;
    render(true);
    showFile(true);
}
let asked = 0;
async function loadBranches() {
    const mine = (asked += 1);
    let found;
    await failure(async () => (found = await api.folders()));
    // A newer answer is on its way.
    if (!found || mine !== asked)
        return;
    side.show(found, true);
    side.goTo(address, true);
    showBar();
}
// The open file
/** The one that the address names, or none. */
function showFile(isMoving) {
    const { file } = address;
    if (!file) {
        look?.shut();
        look = undefined;
        return;
    }
    const item = itemOf(rows.find(({ id, entry }) => id === file && !entry.folder));
    if (!item) {
        // It is still loading, or the server is not there.
        if (!isPut() || rows.length === 0 && !view?.inside.querySelector(".none"))
            return;
        closeFile();
        return warn(words.why.gone);
    }
    view?.list?.scrollTo(file);
    if (look?.isOpen)
        return look.show(item);
    look = new Look(item, {
        close: closeFile,
        beside,
        go: ({ id }) => go({ ...address, file: id }, "instead"),
        thumb: (id) => view?.list?.thumb(id),
        owner: {
            remove: ({ id }) => {
                closeFile();
                remove(id);
            },
            putBack: ({ id }) => {
                closeFile();
                void putBack(id);
            },
            bringBack: (item, versions, version, time) => actions.bringBack(place, item.id, versions, version, { name: item.name, time }),
        },
    }, isMoving);
}
function itemOf(row) {
    if (!row)
        return undefined;
    const { id, entry, version } = row;
    const { name, size, changed } = entry;
    const device = trash?.files.find((file) => file.version === version)?.device ?? null;
    return { id, name, size, changed, ...(version === undefined ? {} : { deleted: { version, device } }) };
}
function beside(item, by) {
    const files = rows.filter(({ entry, sent, id }) => !entry.folder && sent === undefined && !id.startsWith("up-"));
    const at = files.findIndex(({ id }) => id === item.id);
    return at < 0 ? undefined : itemOf(files[at + by]);
}
const listOf = (address) => address.view === "folder" ? { view: "folder", id: address.id } : { view: address.view };
/** Going back closes it, however many files were open there one after the other. */
/** The browser may have closed the window of a file, and its user may be somewhere else already. */
function isElsewhere() {
    const { activeElement } = document;
    return activeElement !== document.body && !activeElement?.closest("dialog");
}
function closeFile() {
    const { file } = address;
    if (!file)
        return;
    address = listOf(address);
    const isHere = !isElsewhere();
    look?.shut();
    look = undefined;
    if (isHere)
        refocus(file);
    const { at, over } = stateNow();
    if (over) {
        isReturning = true;
        history.back();
    }
    else
        history.replaceState({ at, over: false }, "", writeAddress(address));
    showBar();
}
// Uploading
/** Whether the folder that the address names is the one on the screen. Before that, its name is there alone. */
const isHere = () => address.view === "folder" && isPut() && current.id === address.id && current.folder !== undefined;
/** So many files are chosen, but their folder has not answered yet. */
let coming = 0;
/** How many would be lost if the page was closed now. */
const notThere = () => uploading() + coming;
/** Into the folder whose name is on the screen now, also if its user goes elsewhere while they choose. */
function choose() {
    if (address.view !== "folder")
        return;
    const { id } = address;
    const { account } = api;
    let folder = current.id === id ? current.folder : undefined;
    document.getElementById("chosen")?.remove();
    const chosen = create("input", { type: "file", id: "chosen", multiple: true, hidden: true });
    chosen.addEventListener("change", async () => {
        const files = [...(chosen.files ?? [])];
        // The window of the system stays open, whoever signs in meanwhile.
        if (api.account !== account)
            return lose(files.length);
        if (!folder) {
            coming += files.length;
            const why = await failure(async () => (folder = await api.folder(id)));
            // Then `quit` has counted them.
            if (api.account !== account)
                return;
            coming -= files.length;
            if (api.isOut(why))
                return;
            if (why)
                return warn(`${words.uploadOpen(files.length)} ${words.why[why]}`);
        }
        if (folder)
            upload(files, id, folder);
    });
    // Safari can forget one that is nowhere in the page while its user still looks for photos.
    document.body.append(chosen);
    chosen.click();
}
const canUpload = () => !app.hidden && isHere() && !document.querySelector("dialog[open]");
function watchUploads() {
    onUploads({
        changed: () => {
            if (app.hidden)
                return;
            showStatus();
            if (address.view === "folder" && !current.isLeaving)
                render(true);
        },
        progressed: () => {
            if (app.hidden)
                return;
            showStatus();
            const known = new Set(current.folder?.entries.map(({ id }) => id));
            for (const { id, key, sent } of pendingIn(current.id)) {
                if (sent !== undefined)
                    view?.list?.progress(id && known.has(id) ? id : key, sent);
            }
        },
        arrived: async (parents) => {
            current.forget();
            changed();
            const isHere = address.view !== "folder" || parents.has(address.id);
            if (isHere)
                await lookQuietly();
        },
        isSeen: (parent) => address.view === "folder" && address.id === parent && !document.hidden,
    });
}
// Signing in and out
/** Who is signed in in this browser, as the window knows it in which that happened last. */
const signedIn = () => localStorage.getItem("account") ?? undefined;
/** Who has worked here last. */
let last;
/** Nothing of whoever has worked here stays, neither on the screen nor on its way to the server. */
function quit() {
    current.close();
    // The next one to sign in here may be somebody else, who must not get the rest of the files.
    endUploads();
    if (coming > 0)
        lose(coming);
    coming = 0;
    showing.abort();
    look = undefined;
    if (signedIn() === api.account)
        localStorage.removeItem("account");
    last = api.account ?? last;
    api.workAs(undefined);
    dropDialogs();
    stage.replaceChildren();
    element("side", HTMLElement).replaceChildren();
    element("bar", HTMLElement).replaceChildren();
    element("tabs", HTMLElement).replaceChildren();
    view = undefined;
    draft = recent = trash = undefined;
    unfolded.clear();
    rows = [];
    devices = [];
    scrolled.clear();
    forgetThumbs();
    changes += 1;
    asked += 1;
    endMessages();
    document.title = NAME;
    app.hidden = true;
}
/**
 * All windows of a browser are signed in as the same account. If another one has signed out or somebody
 * else in, this one follows. `isOut` if the server has said that it is not signed in as it was. False if
 * nothing has changed.
 */
function follow(isOut = false) {
    if (isDemo)
        return false;
    const before = api.account;
    const now = signedIn();
    if (now === before && !isOut)
        return false;
    // Whoever has just signed in here is told there why it did not last. What they typed stays.
    if (isOut && isSigningIn()) {
        if (now === before)
            localStorage.removeItem("account");
        api.workAs(undefined);
        return true;
    }
    quit();
    if (now === undefined || now === before)
        signIn(words.signedOut);
    else {
        history.replaceState(null, "", writeAddress(ROOT));
        void begin(now).then(() => say(words.nowSignedIn(shown(now))));
    }
    return true;
}
function signIn(message = "") {
    document.title = `${words.signIn} · ${NAME}`;
    showLogin(brand("div"), message, async (name) => {
        localStorage.setItem("account", name);
        say("");
        forgetLost();
        // Nobody is sent to a folder of somebody else.
        if (last !== undefined && last !== name)
            history.replaceState(null, "", writeAddress(ROOT));
        await begin(name, "signed in");
        return !isSigningIn();
    });
}
/** What is still on its way would be lost, as when the page is closed. */
function wantSignOut() {
    const number = notThere();
    if (number === 0)
        return void signOut();
    ask({
        title: words.signOutTitle,
        text: words.signOutText(number),
        action: words.signOut,
        isDangerous: true,
        act: async () => void (await signOut()),
    });
}
async function signOut() {
    const why = await failure(() => api.logout());
    // Then `follow` has done the rest.
    if (api.isOut(why))
        return;
    if (why)
        return warn(`${words.stillSignedIn} ${words.why[why]}`);
    quit();
    signIn();
    // The next one here must not be sent to a folder of somebody else.
    history.replaceState(null, "", writeAddress(ROOT));
}
const MINUTE = 60_000;
/** So long before the end of a demo its visitor hears of it, in time to take something along. */
const NOTICE = 5 * MINUTE;
/** `until` is when it ends, in milliseconds. Whether it really has, only the server knows. */
function watchEnd(until) {
    let isSaid = false;
    const look = () => {
        if (document.querySelector(".over"))
            return;
        const left = until - api.now();
        // On the website, somebody may just be reading what is around it.
        if (hasKeys() && left <= 0)
            void lookQuietly();
        else if (hasKeys() && left <= NOTICE && !isSaid) {
            isSaid = true;
            warn(words.demoEnds(Math.ceil(left / MINUTE)));
        }
        // The computer may sleep meanwhile, and the first answer may say that its clock is wrong.
        setTimeout(look, left > NOTICE ? Math.min(left - NOTICE, MINUTE) : Math.min(Math.max(left, 5000), MINUTE));
    };
    // Then the first answer of the server has come.
    setTimeout(look, 2000);
}
/** The copy of this visitor is gone, and only a new page makes a new one. */
function showOver() {
    if (document.querySelector(".over"))
        return;
    endUploads();
    forgetLost();
    // That it ends soon is no news any more, and there is nothing to take back.
    endMessages();
    sessionStorage.removeItem("demo");
    const { dialog } = ask({
        title: words.demoOver,
        text: words.demoOverText,
        action: words.startAnew,
        act: async () => {
            // Without the folder, which has another id in the next one.
            location.replace(location.pathname + location.search);
            return "";
        },
    });
    dialog.classList.add("over");
    dialog.dataset["stays"] = "true";
    dialog.querySelector(".acts .q")?.remove();
}
// The first frame
/** What the next page of the demo can show at once: the website has one in it, which then fills the window. */
function saveDemo() {
    if (api.account === undefined || document.querySelector(".over"))
        return;
    const folders = [...current.known].slice(-20);
    try {
        sessionStorage.setItem("demo", JSON.stringify({ folders, recent, thumbs: saveThumbs(8) }));
    }
    catch {
        // It has no room, and then the next page asks.
    }
}
function recallDemo() {
    try {
        const saved = Object(JSON.parse(sessionStorage.getItem("demo") ?? "{}"));
        for (const [id, folder] of Array.isArray(saved.folders) ? saved.folders : []) {
            if (api.isId(id))
                current.learn(id, api.parseFolder(folder));
        }
        recallThumbs(saved.thumbs);
    }
    catch {
        // It is of another version of the app.
    }
}
/** Shows the app to `name`. With what the page has brought along, that is done before the first frame. */
async function begin(name, how) {
    const isFirst = how === "at once";
    api.workAs(name, isDemo);
    address = parseAddress(location.hash);
    const { at, over } = stateNow();
    farthest = Math.max(farthest, at);
    history.replaceState({ at, over: over && address.file !== undefined }, "", location.hash || writeAddress(address));
    let root;
    let branches;
    ({ root, branches } = isFirst ? start : { root: undefined, branches: undefined });
    if (!root || !branches) {
        const why = await failure(async () => {
            [root, branches] = await Promise.all([api.folder(api.ROOT), api.folders()]);
        });
        if (api.isOut(why) || api.account !== name)
            return;
    }
    // The address may still be that of a folder of somebody else, if this page has never heard of them.
    if (how === "signed in" && address.view === "folder" && branches && !branches.cut) {
        const { id } = address;
        if (id !== api.ROOT && !branches.folders.some((folder) => folder.id === id)) {
            address = ROOT;
            history.replaceState({ at, over: false }, "", writeAddress(ROOT));
        }
    }
    makeFrame();
    side.recall();
    if (isDemo)
        recallDemo();
    if (root)
        current.learn(api.ROOT, root);
    // From the other lists something can be done too, and all of that belongs to a folder.
    if (address.view !== "folder")
        current.recall(api.ROOT);
    hideLogin();
    app.hidden = false;
    if (branches)
        side.show(branches, false);
    showStatus();
    side.goTo(address, false);
    opened = open("first");
    (window.requestIdleCallback ?? setTimeout)(() => {
        if (api.account !== name)
            return;
        void loadDevices();
        expect("recent");
        if (current.folder?.path.length)
            expect(current.folder.path.at(-2)?.id ?? api.ROOT);
    });
    await (isFirst ? undefined : opened);
}
/** Another window or another device may have changed something while this window was behind others. */
function lookAgain() {
    if (follow() || app.hidden || document.hidden || document.querySelector("dialog[open]"))
        return;
    if (view?.list?.editing || !isPut())
        return;
    void lookQuietly();
    void loadBranches();
    void loadDevices();
}
/** Nothing moves in the first frame: what is there does not come from anywhere. */
function beStill() {
    const { classList } = document.documentElement;
    classList.add("first");
    requestAnimationFrame(() => requestAnimationFrame(() => classList.remove("first")));
}
function setUp() {
    beStill();
    document.documentElement.lang = language;
    followTheme();
    guardPresses();
    element("side", HTMLElement).ariaLabel = words.menu;
    element("uploads", HTMLElement).ariaLabel = words.uploads;
    const skip = element("skip", HTMLAnchorElement);
    skip.textContent = words.skip;
    element("notes", HTMLElement).ariaLabel = words.notes;
    skip.addEventListener("click", (event) => {
        // The address is for the folder.
        event.preventDefault();
        view?.heading.focus();
    });
    letDropFiles(canUpload, (files) => {
        if (current.folder)
            upload(files, current.id, current.folder);
    });
    watchUploads();
    document.addEventListener("keydown", (event) => {
        if (!(event.metaKey || event.ctrlKey) || event.altKey || app.hidden)
            return;
        const key = event.key.toLowerCase();
        if (key === "k")
            openSearch();
        else if (key === "." && !document.querySelector("dialog[open]"))
            document.getElementById("toggle")?.click();
        else if (key === "z" && !event.shiftKey) {
            // In a field, it is about what was typed there. In a window, only what that says can be taken back.
            const isBehind = document.querySelector("dialog[open]") && !document.querySelector("dialog .toast:not(.gone) button");
            if (event.target instanceof HTMLInputElement || isBehind || !takeBack())
                return;
        }
        else
            return;
        event.preventDefault();
    });
    addEventListener("popstate", onPop);
    addEventListener("focus", lookAgain);
    document.addEventListener("visibilitychange", lookAgain);
    // Going back from another page can bring this one back as it was.
    addEventListener("pageshow", ({ persisted }) => {
        if (persisted)
            lookAgain();
    });
    // Nothing if somebody has deleted all of it.
    addEventListener("storage", ({ key }) => {
        if (key === "account" || key === null)
            follow();
    });
    api.onSignedOut((why) => (why === "over" ? showOver() : void follow(true)));
    addEventListener("beforeunload", (event) => {
        if (notThere() > 0 || isTakingBack())
            event.preventDefault();
    });
    addEventListener("pagehide", leaveUploads);
    if (isDemo)
        addEventListener("pagehide", saveDemo);
    if (isDemo && start.until !== null)
        watchEnd(start.until * 1000);
}
setUp();
const known = signedIn();
if (start.account !== undefined) {
    if (!isDemo)
        localStorage.setItem("account", start.account);
    void begin(start.account, "at once");
}
else if (known !== undefined) {
    // Whoever comes by a link on another site is not known to the server until this page asks itself.
    void begin(known);
}
else
    signIn();
