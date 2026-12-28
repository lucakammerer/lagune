// The frame of the app: signing in, the sidebar, the tabs, and the view of the address. Names and
// files can be from somebody who wants to attack whoever looks at them. So they only ever become text,
// or an image or a PDF that the browser shows by itself. The rules in crates/server/src/web.rs let the
// browser refuse everything else, should there be a mistake here.
import * as actions from "./actions.js";
import * as api from "./api.js";
import { downloadLink, fileColumn, fileIcon, look } from "./file.js";
import { crumbs, Current, failure, parseAddress, writeAddress } from "./folder.js";
import { applyTheme, search, settings } from "./find.js";
import { ago, date, size, sorted } from "./names.js";
import { ask, button, closeOutside, create, element, guardPresses, icon, iconButton, keepFocus, newName, openDialog, openMenu, say, shown, warn, } from "./page.js";
import { Tabs } from "./tabs.js";
import { endUploads, forgetLost, lose, onArrival, upload, uploading } from "./transfer.js";
import { language, words } from "./words.js";
/** More rows at once are too slow for the browser. The next ones come when their user gets there. */
const ROWS = 150;
const NAME = document.documentElement.dataset["name"] ?? "";
const HOME = writeAddress({ view: "folder", id: api.ROOT });
const login = element("login", HTMLElement);
const app = element("app", HTMLElement);
const side = element("side", HTMLElement);
const strip = element("tabs", HTMLElement);
const view = element("view", HTMLElement);
const current = new Current();
let tabs = new Tabs(HOME);
let pins = [];
let devices = [];
let sorting = { by: "name", direction: "up" };
/** What is on the screen. The next address ends everything that still loads for it. */
let showing = new AbortController();
/** The preview and the versions of the open file. */
let reading = new AbortController();
/** The list on the screen, if it is not a folder, to see whether another answer says something new. */
let listed = "";
// What stays in this browser. The names of files go when somebody signs out, because the next one may
// be somebody else. Pinned folders stay for the same account, but only as ids.
const pinsOf = () => `pinned ${api.account}`;
const tabsOf = () => `tabs ${api.account}`;
/** Who is signed in in this browser, as the window knows it in which that happened last. */
const signedIn = () => localStorage.getItem("account") ?? undefined;
function remember() {
    // Another window has forgotten it already.
    if (signedIn() !== api.account)
        return;
    localStorage.setItem(tabsOf(), String(tabs));
    localStorage.setItem(pinsOf(), JSON.stringify(pins));
}
function savedPins() {
    const found = [];
    try {
        const saved = JSON.parse(localStorage.getItem(pinsOf()) ?? "[]");
        for (const { id, name } of Array.isArray(saved) ? saved.map(Object) : []) {
            if (api.isId(id))
                found.push({ id, name: typeof name === "string" ? name : "" });
        }
    }
    catch {
        // Somebody has changed it by hand.
    }
    return found;
}
function recall() {
    tabs = new Tabs(HOME, localStorage.getItem(tabsOf()));
    pins = savedPins();
    for (const pin of pins.filter(({ name }) => !name)) {
        void failure(async () => {
            pin.name = (await api.folder(pin.id)).path.at(-1)?.name ?? "";
            showSide();
        });
    }
}
function forget() {
    if (api.account === undefined)
        return;
    localStorage.setItem(pinsOf(), JSON.stringify(savedPins().map(({ id }) => ({ id }))));
    localStorage.removeItem(tabsOf());
    if (signedIn() === api.account)
        localStorage.removeItem("account");
}
// Signing in and out
/** Who has worked here last. */
let last;
/** Nothing of whoever has worked here stays, neither on the screen nor on its way to the server. */
function leave() {
    current.close();
    // The next one to sign in here may be somebody else, who must not get the rest of the files.
    endUploads();
    showing.abort();
    reading.abort();
    forget();
    last = api.account ?? last;
    api.workAs(undefined);
    for (const dialog of document.querySelectorAll("dialog"))
        dialog.close();
    view.replaceChildren();
    side.replaceChildren();
    strip.replaceChildren();
    devices = [];
    say("");
    document.title = NAME;
    app.hidden = true;
}
/**
 * All windows of a browser are signed in as the same account. If another one has signed out or somebody
 * else in, this one follows. `isOut` if the server has said that it is not signed in as it was. False if
 * nothing has changed.
 */
function follow(isOut = false) {
    const before = api.account;
    const now = signedIn();
    if (now === before && !isOut)
        return false;
    // Whoever has just signed in here is told there why it did not last. What they typed stays.
    if (isOut && !login.hidden) {
        forget();
        api.workAs(undefined);
        return true;
    }
    const isFirst = app.hidden;
    leave();
    if (now === undefined || now === before) {
        // Who only opens the page does not need to be told.
        showLogin(isFirst ? "" : words.signedOut);
    }
    else {
        api.workAs(now);
        history.replaceState(null, "", HOME);
        void enter();
        say(words.nowSignedIn(shown(now)));
    }
    return true;
}
function showLogin(message = "") {
    const field = (label, type, autocomplete) => {
        const input = create("input", { className: "input", id: newName(), type, autocomplete });
        input.required = true;
        input.autocapitalize = "none";
        const text = create("span", { textContent: label });
        return { input, label: create("label", { className: "field" }, text, input) };
    };
    const user = field(words.user, "text", "username");
    const password = field(words.password, "password", "current-password");
    const wrong = create("p", { className: "bad wrong", id: newName(), role: "alert" });
    password.input.setAttribute("aria-describedby", wrong.id);
    const submit = create("button", { className: "btn wide", textContent: words.signIn });
    const form = create("form", {}, create("h1", { textContent: words.signIn }), user.label, password.label, wrong, submit);
    let isRunning = false;
    form.addEventListener("submit", async (event) => {
        event.preventDefault();
        // Every login adds a device, so pressing Enter twice must not add two.
        if (isRunning)
            return;
        isRunning = true;
        wrong.textContent = "";
        password.input.ariaInvalid = null;
        const name = user.input.value;
        const why = await failure(() => api.login(name, password.input.value));
        isRunning = false;
        if (why) {
            const isWrong = why === "signed out";
            if (isWrong)
                password.input.ariaInvalid = "true";
            const reason = why === "too often" ? words.why[why] : `${words.notSignedIn} ${words.why[why]}`;
            wrong.textContent = isWrong ? words.wrongPassword : reason;
            if (isWrong) {
                password.input.focus();
                password.input.select();
            }
            return;
        }
        localStorage.setItem("account", name);
        say("");
        forgetLost();
        // Nobody is sent to a folder of somebody else.
        if (last !== undefined && last !== name)
            history.replaceState(null, "", HOME);
        await enter();
        if (!login.hidden)
            wrong.textContent = words.notKept;
    });
    login.replaceChildren(create("div", { className: "login-in" }, brand(), form));
    login.hidden = false;
    document.title = `${words.signIn} · ${NAME}`;
    wrong.textContent = message;
    user.input.focus();
}
/** What is still on its way would be lost, as when the page is closed. */
function wantSignOut() {
    const number = uploading();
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
    if (why === "signed out")
        return;
    if (why)
        return warn(`${words.stillSignedIn} ${words.why[why]}`);
    leave();
    showLogin();
    // The next one here must not be sent to a folder of somebody else.
    history.replaceState(null, "", HOME);
}
// The frame
function brand() {
    return create("div", { className: "brand" }, create("span", { className: "mark" }, icon("folder")), NAME);
}
function navLink(image, text, address, isOn) {
    const link = create("a", { className: isOn ? "nav on" : "nav", href: address });
    link.append(icon(image), create("span", { className: "cut", textContent: text }));
    if (isOn)
        link.ariaCurrent = "page";
    return link;
}
function showSide() {
    const address = parseAddress(tabs.on.address);
    const isPinned = address.view === "folder" && pins.some(({ id }) => id === address.id);
    const find = button("search", words.search, () => openSearch(), "search");
    find.append(create("kbd", { textContent: /Mac|iPhone|iPad/.test(navigator.platform) ? "⌘K" : "Ctrl K" }));
    find.setAttribute("aria-keyshortcuts", "Meta+K Control+K");
    const label = (text) => create("h2", { className: "lab", textContent: text });
    const main = [
        navLink("folder", words.files, HOME, address.view === "folder" && !isPinned),
        navLink("clock", words.recent, "#recent", address.view === "recent"),
        navLink("trash", words.trash, "#deleted", address.view === "deleted"),
    ];
    const pinned = pins.map(({ id, name }) => {
        const isOn = address.view === "folder" && address.id === id;
        return navLink("folder", shown(name), writeAddress({ view: "folder", id }), isOn);
    });
    const known = devices.map(({ name, seen, current }) => {
        const text = create("span", { className: "cut", textContent: shown(name) });
        const row = create("li", { className: "nav still" }, icon("device"), text);
        if (current)
            row.append(create("small", { textContent: words.current }));
        else if (seen !== null) {
            const said = isNow(seen) ? words.seenNow : words.seen(ago(seen, language));
            // There is no room for this beside the name.
            row.append(create("div", {}, text, create("small", { textContent: said })));
        }
        return row;
    });
    const nav = create("nav", { ariaLabel: words.menu, className: "side-nav" }, ...main);
    if (pinned.length > 0)
        nav.append(label(words.pinned), ...pinned);
    const parts = [brand(), find, nav];
    if (known.length > 0) {
        parts.push(label(words.devices), create("ul", { className: "plain", role: "list" }, ...known));
    }
    const open = button("nav", words.settings, () => settings(wantSignOut), "settings");
    // The sidebar is made anew while its user may be in it.
    const all = () => [...side.querySelectorAll("a, button")];
    const at = all().findIndex((one) => one === document.activeElement);
    side.replaceChildren(...parts, create("div", { className: "foot" }, open));
    if (at >= 0)
        all()[at]?.focus();
}
/** `ago` has no good words for that. */
const isNow = (seconds) => Date.now() / 1000 - seconds < 60;
/** On a phone, the sidebar comes from the left, and goes with whatever is chosen in it. */
function openSide() {
    const dialog = create("dialog", { className: "sheet", ariaLabel: words.menu }, side);
    dialog.append(iconButton("sheet-close", words.close, "close", () => dialog.close()));
    const choose = (event) => {
        if (event.target instanceof Element && event.target.closest("a, button"))
            dialog.close();
    };
    // Before the button opens a dialog of its own.
    side.addEventListener("click", choose, { capture: true });
    dialog.addEventListener("close", () => {
        side.removeEventListener("click", choose, { capture: true });
        element("skip", HTMLElement).after(side);
    });
    closeOutside(dialog);
    openDialog(dialog);
}
function openSearch() {
    if (!app.hidden && !document.querySelector("dialog[open]")) {
        search((address, isNew) => (isNew ? openTab(address) : go(address)));
    }
}
// The tabs
const idOf = (tab) => `tab-${tab.key}`;
const isInTabs = () => document.activeElement?.role === "tab";
/** The row is one stop for the keyboard, and the focus stays in it while its keys are used. */
function showTabs(focus = tabs.all.find((tab) => idOf(tab) === document.activeElement?.id)) {
    const rows = tabs.all.map((tab) => {
        const isOn = tab === tabs.on;
        const { view } = parseAddress(tab.address);
        const image = view === "deleted" ? "trash" : view === "recent" ? "clock" : "folder";
        const name = tab.name || words.files;
        const select = button("", "", (event) => {
            // Not every browser says it. A screen reader may say nothing, also on a phone.
            const isMouse = "pointerType" in event ? event.pointerType === "mouse" : matchMedia("(pointer: fine)").matches;
            if (tab !== tabs.on) {
                // With a mouse, what comes next is in the view, for example scrolling it with the keyboard.
                if (event.detail > 0)
                    select.blur();
                selectTab(tab);
                // Without a mouse there is no other way to its menu.
            }
            else if (!isMouse)
                tabMenu(tab, select);
        }, image);
        select.append(create("span", { className: "cut", textContent: name }));
        select.id = idOf(tab);
        select.role = "tab";
        select.ariaSelected = String(isOn);
        select.tabIndex = isOn ? 0 : -1;
        select.setAttribute("aria-keyshortcuts", "Delete Shift+ArrowLeft Shift+ArrowRight");
        const row = create("div", { className: isOn ? "tab on" : "tab", role: "presentation", draggable: true }, select);
        if (canClose(tab)) {
            const shut = iconButton("shut", words.closeTab(name), "close", () => closeTab(tab));
            // Only for a mouse or a finger: nothing but tabs may be in a list of tabs, and Delete does the same.
            shut.tabIndex = -1;
            shut.ariaHidden = "true";
            row.append(shut);
        }
        row.addEventListener("contextmenu", (event) => {
            event.preventDefault();
            tabMenu(tab, event);
        });
        row.addEventListener("keydown", (event) => {
            if (event.ctrlKey || event.metaKey)
                return;
            const by = event.key === "ArrowLeft" ? -1 : event.key === "ArrowRight" ? 1 : 0;
            if (by !== 0 && (event.shiftKey || event.altKey))
                moveTab(tab, by);
            else if (by !== 0)
                selectTab(tabs.all.at((tabs.all.indexOf(tab) + by) % tabs.all.length) ?? tab);
            else if (event.key !== "Delete" && event.key !== "Backspace")
                return;
            // Whoever holds it does not want to lose all of them.
            else if (!event.repeat)
                closeTab(tab);
            event.preventDefault();
        });
        letDragTab(row, tab);
        // Closing with the mouse leaves the focus where it was. In this row, the next key would close one more.
        row.addEventListener("mousedown", (event) => {
            const isShut = event.target instanceof Element && event.target.closest(".shut");
            if (event.button === 1 || isShut)
                event.preventDefault();
        });
        // The middle button, as in a browser.
        row.addEventListener("auxclick", (event) => {
            if (event.button === 1)
                closeTab(tab);
        });
        return row;
    });
    strip.replaceChildren(iconButton("menu-open", words.openMenu, "menu", openSide), create("div", { className: "tab-list", role: "tablist", ariaLabel: words.tabs }, ...rows), iconButton("tab-new", words.newTab, "plus", () => openTab()));
    rows[tabs.all.indexOf(tabs.on)]?.scrollIntoView({ block: "nearest", inline: "nearest" });
    if (focus)
        document.getElementById(idOf(focus))?.focus();
}
const DRAGGED_TAB = "text/x-tab";
/** To the side of another one on which the pointer is, which has a line there meanwhile. */
function letDragTab(row, tab) {
    const isAfter = ({ clientX }) => {
        const { left, width } = row.getBoundingClientRect();
        return clientX > left + width / 2;
    };
    row.addEventListener("dragstart", (event) => event.dataTransfer?.setData(DRAGGED_TAB, String(tab.key)));
    // Takes the line away, wherever it was dropped.
    row.addEventListener("dragend", () => showTabs());
    row.addEventListener("dragover", (event) => {
        if (!event.dataTransfer?.types.includes(DRAGGED_TAB))
            return;
        event.preventDefault();
        for (const other of strip.querySelectorAll(".tab"))
            other.classList.remove("before", "after");
        row.classList.add(isAfter(event) ? "after" : "before");
    });
    row.addEventListener("drop", (event) => {
        const key = Number(event.dataTransfer?.getData(DRAGGED_TAB));
        const dragged = tabs.all.find((other) => other.key === key);
        if (!dragged)
            return;
        event.preventDefault();
        if (dragged === tab)
            return;
        const others = tabs.all.filter((other) => other !== dragged);
        moveTab(dragged, others.indexOf(tab) + Number(isAfter(event)) - tabs.all.indexOf(dragged));
    });
}
/** The last one that shows the start has nothing to give way to. */
const canClose = (tab) => tabs.all.length > 1 || tab.address !== HOME;
function tabMenu(tab, place) {
    if (!canClose(tab))
        return;
    const at = tabs.all.indexOf(tab);
    const closing = [{ text: words.close, icon: "close", act: () => closeTab(tab) }];
    if (tabs.all.length > 1) {
        closing.push({
            text: words.closeOthers,
            icon: "close",
            act: () => changeTabs(() => tabs.closeOthers(tab)),
        });
    }
    const moves = [];
    if (at > 0)
        moves.push({ text: words.moveLeft, icon: "left", act: () => moveTab(tab, -1) });
    if (at < tabs.all.length - 1) {
        moves.push({ text: words.moveRight, icon: "right", act: () => moveTab(tab, 1) });
    }
    openMenu(place, tab.name || words.files, closing, moves);
}
function moveTab(tab, by) {
    tabs.move(tab, by);
    remember();
    showTabs(tab);
}
/** Shows what is there after `act`, which may be another tab. */
function changeTabs(act) {
    const before = tabs.on;
    const hadFocus = isInTabs();
    act();
    const isSame = tabs.on === before;
    // At once, because the next key belongs to the next tab.
    showTabs(hadFocus ? tabs.on : undefined);
    if (isSame)
        remember();
    else
        go(tabs.on.address);
}
const selectTab = (tab) => changeTabs(() => (tabs.on = tab));
function closeTab(tab) {
    if (canClose(tab))
        changeTabs(() => tabs.close(tab));
}
function openTab(address) {
    tabs.open(address);
    go(tabs.on.address);
}
/** With Cmd, Ctrl or the middle button, a link gets a tab of its own behind this one, as in a browser. */
function openBehind(event) {
    if (event.button !== 1 && !event.metaKey && !event.ctrlKey)
        return;
    if (!(event.target instanceof Element))
        return;
    const link = event.target.closest('a[href^="#"]:not(.skip)');
    if (!link)
        return;
    event.preventDefault();
    // A file opens beside this list. Everything else has the name of its place.
    const name = link.matches(".name") ? tabs.on.name : (link.querySelector("b, .cut") ?? link).textContent;
    tabs.add(link.getAttribute("href") ?? HOME, name);
    remember();
    showTabs();
}
// Going somewhere
/**
 * In the tab that is shown. In the history of the browser, it is the next entry, or it takes the place
 * of the one that is there. `over` is for a file that is opened from its list: the entry before is
 * that list.
 */
function go(address, how = "next") {
    if (hasToWait(() => go(address, how)))
        return;
    tabs.on.address = address;
    const state = { tab: tabs.on.key, over: how === "over" };
    if (how === "instead")
        history.replaceState({ ...state, over: isOver() }, "", address);
    else
        history.pushState(state, "", address);
    void show();
}
const isOver = () => Object(history.state).over === true;
/**
 * Whether the browser is still on its way back from what was just closed, which takes it a moment.
 * It would take back whatever is done to the history before that, so `act` is called afterwards.
 */
function hasToWait(act) {
    if (!Object(history.state).passing)
        return false;
    addEventListener("popstate", act, { once: true });
    return true;
}
/** Beside its list. Going back closes it, however many files were open there one after the other. */
function openFile(address) {
    const { file } = { file: undefined, ...parseAddress(tabs.on.address) };
    go(address, file ? "instead" : "over");
}
function closeFile() {
    if (hasToWait(closeFile))
        return;
    const address = parseAddress(tabs.on.address);
    if (address.view === "deleted" || !address.file)
        return;
    const list = writeAddress(address.view === "recent" ? { view: "recent" } : { view: "folder", id: address.id });
    if (!isOver())
        return go(list, "instead");
    // Otherwise going back would open it again.
    tabs.on.address = list;
    history.replaceState({ ...Object(history.state), passing: true }, "");
    history.back();
    void show();
}
/** For going back and forward, for links, and for what somebody types into the address. */
function arrive() {
    if (app.hidden)
        return;
    const { tab: key, passing: isPassing } = Object(history.state);
    const address = location.hash || HOME;
    // Forward to what was closed.
    if (isPassing)
        return history.back();
    // Only the preview is gone, or `closeFile` has done the rest already.
    if (key === tabs.on.key && address === tabs.on.address) {
        document.querySelector("dialog.view")?.close();
        return;
    }
    // They are about what was there before.
    for (const dialog of document.querySelectorAll("dialog"))
        dialog.close();
    tabs.on = tabs.all.find((tab) => tab.key === key) ?? tabs.on;
    tabs.on.address = address;
    history.replaceState({ tab: tabs.on.key, over: isOver() }, "");
    void show();
}
/** Another window or another device may have changed something while this window was behind others. */
function lookAgain() {
    if (follow())
        return;
    const address = parseAddress(tabs.on.address);
    const place = address.view === "folder" ? address.id : address.view;
    if (app.hidden || document.hidden || view.dataset["place"] !== place)
        return;
    if (!document.querySelector("dialog[open]"))
        void show(true, true);
}
/**
 * Loads what the address of the tab names. `isSame` is for what its user already looks at. `isQuiet`
 * if they have not asked for it: then nothing happens unless there is something new.
 */
async function show(isSame = false, isQuiet = false) {
    // What it says is about the last view.
    if (!isSame)
        say("");
    const placeBefore = view.dataset["place"];
    const openBefore = view.querySelector(".insp")?.dataset["id"];
    const before = parseAddress(tabs.on.address).view === "folder" ? current.folder?.seen : listed;
    showing.abort();
    showing = new AbortController();
    const { signal } = showing;
    const address = parseAddress(tabs.on.address);
    let why;
    let render = () => { };
    if (address.view === "folder") {
        const { id, file } = address;
        // Opening or closing a file changes nothing in the list.
        const isHere = !isSame && current.folder && current.id === id && view.dataset["place"] === id;
        if (!isHere) {
            let isStill = true;
            why = await failure(async () => (isStill = await current.open(id)));
            if (!isStill)
                return;
        }
        render = () => showFolder(file, file ?? openBefore);
    }
    else if (address.view === "recent") {
        let files = [];
        why = await failure(async () => (files = await api.recent(signal))).catch(ended(signal));
        listed = JSON.stringify(files);
        render = () => showRecent(files, address.file);
    }
    else {
        let trash = { files: [], leftOut: 0, seen: "" };
        why = await failure(async () => (trash = await api.deleted(signal))).catch(ended(signal));
        listed = JSON.stringify({ ...trash, seen: "" });
        render = () => showTrash(trash);
    }
    if (signal.aborted || why === "signed out")
        return;
    const now = address.view === "folder" ? current.folder?.seen : listed;
    if (isQuiet && why !== "gone" && (why || now === before))
        return void showDevices();
    const isFirst = app.hidden;
    login.hidden = true;
    login.replaceChildren();
    app.hidden = false;
    if (why && isSame && !isQuiet)
        return warn(words.why[why]);
    if (why)
        showNothing(why);
    else
        render();
    tabs.on.name = why ? tabs.on.name : (view.querySelector("h1")?.textContent ?? "");
    showFrame();
    if ((!isSame || isFirst) && !isInTabs()) {
        // A screen reader says where its user is now: in the open file, in its row if it was closed, or
        // at the beginning.
        const isHere = view.dataset["place"] === placeBefore;
        const row = isHere && view.querySelector(`.in [data-id="${openBefore}"] a`);
        const column = view.querySelector(".insp h3");
        if (column)
            column.focus({ preventScroll: true });
        else if (row)
            row.focus();
        else
            document.getElementById("heading")?.focus({ preventScroll: true });
    }
    void showDevices();
}
function showFrame() {
    document.title = `${tabs.on.name || words.files} · ${NAME}`;
    const address = parseAddress(tabs.on.address);
    if (address.view === "folder") {
        const pin = pins.find(({ id }) => id === address.id);
        if (pin && current.id === pin.id)
            pin.name = current.folder?.path.at(-1)?.name ?? pin.name;
    }
    remember();
    showSide();
    showTabs();
}
/** An error is no news if nobody waits for the answer any more. */
function ended(signal) {
    return (error) => {
        if (!signal.aborted)
            throw error;
    };
}
/** What the server says about the devices, and nothing else, is what the line below the heading says. */
async function showDevices() {
    const { signal } = showing;
    const why = await failure(async () => (devices = await api.devices(signal))).catch(ended(signal));
    if (signal.aborted)
        return;
    if (why)
        devices = [];
    showSide();
    const line = document.getElementById("sync");
    if (line)
        line.textContent = syncText();
}
function syncText() {
    const late = devices.find(({ current }) => current !== true);
    if (devices.length === 0)
        return "";
    if (!late)
        return words.allSynced;
    // One that is there now is about to hear of the rest.
    if (late.current === null || late.seen === null || isNow(late.seen))
        return "";
    return words.deviceSeen(shown(late.name), ago(late.seen, language));
}
/** The place is empty at first, so that nothing of the last view stays. */
function page(place, { title, way, acts }, ...content) {
    reading.abort();
    const isSame = view.dataset["place"] === place;
    const { scrollTop } = view;
    const heading = create("h1", { id: "heading", tabIndex: -1, textContent: title });
    // What is known already, so that nothing jumps when the answer comes.
    const text = create("div", {}, heading, create("p", { id: "sync", textContent: syncText() }));
    if (way)
        text.prepend(way);
    const head = create("div", { className: "head" }, text);
    if (acts)
        head.append(create("div", { className: "acts" }, ...acts));
    const inside = create("div", { className: "in" }, head, ...content);
    const note = create("div", { className: "note" }, inside);
    const { activeElement } = document;
    const isInside = view.contains(activeElement);
    const again = keepFocus(isInside ? activeElement : null);
    const pressed = isInside && activeElement?.closest(".acts, .empty") ? activeElement.textContent : "";
    view.replaceChildren(note);
    view.dataset["place"] = place;
    view.scrollTop = isSame ? scrollTop : 0;
    // Whoever was in it stays where they were, as soon as all of it is there. Who goes somewhere else
    // gets another place from `show`.
    if (isInside) {
        queueMicrotask(() => {
            if (view.contains(document.activeElement) || again())
                return;
            const buttons = [...view.querySelectorAll(".acts button, .empty button")];
            const same = buttons.find(({ textContent }) => pressed && textContent === pressed);
            (same ?? heading).focus({ preventScroll: true });
        });
    }
    return note;
}
function empty(title, text, act) {
    const box = create("div", { className: "empty" }, create("h2", { textContent: title }));
    if (text)
        box.append(create("p", { textContent: text }));
    if (act)
        box.append(act);
    return box;
}
const toFiles = () => button("btn", words.toFiles, () => go(HOME), "folder");
/** Without the folder there is still a way to the others. */
function showNothing(why) {
    const again = why === "gone" ? toFiles() : button("btn", words.again, () => void show());
    page("", { title: words.notShown }, empty(words.why[why], undefined, again));
}
function wayTo(path) {
    if (path.length === 0)
        return undefined;
    const above = [{ id: api.ROOT, name: words.files }, ...path.slice(0, -1)];
    const { hidden, shown: near } = crumbs(above, 3);
    const nav = create("nav", { className: "crumbs", ariaLabel: words.path });
    const name = (step) => (step.id === api.ROOT ? step.name : shown(step.name));
    const address = ({ id }) => writeAddress({ view: "folder", id });
    if (hidden.length > 0) {
        const label = hidden.map(name).join(" / ");
        const rest = button("crumb", "…", () => {
            const steps = hidden.map((step) => {
                return { text: name(step), icon: "folder", act: () => go(address(step)) };
            });
            openMenu(rest, words.path, steps);
        });
        rest.ariaLabel = label;
        nav.append(rest);
    }
    for (const step of near) {
        nav.append(create("a", { className: "crumb", href: address(step), textContent: name(step) }));
    }
    return nav;
}
/** Shows some of the rows, and the next ones when somebody gets to the end of them. */
function inParts(place, items, make, atLeast = 0) {
    let from = 0;
    const add = (number) => {
        place.append(...items.slice(from, from + number).map(make));
        from += number;
    };
    add(Math.max(ROWS, atLeast + 1));
    if (from >= items.length)
        return [];
    const more = button("btn alt wide", words.showMore, () => {
        const first = place.children.length;
        const hadFocus = more === document.activeElement;
        add(ROWS);
        seen.disconnect();
        // Somebody may be at the end again before the browser has looked. Then nothing changes for it, and
        // it would never say so. When it begins anew, it always does.
        if (from < items.length)
            seen.observe(more);
        else
            more.remove();
        if (hadFocus)
            place.children[first]?.querySelector("a")?.focus();
    });
    const seen = new IntersectionObserver((entries) => {
        if (entries.some(({ isIntersecting }) => isIntersecting) && more !== document.activeElement) {
            more.click();
        }
    }, { root: view, rootMargin: "1000px" });
    seen.observe(more);
    return [more];
}
/** The right button of the mouse, or a finger that stays. */
function menuOf(row, more, open) {
    row.addEventListener("contextmenu", (event) => {
        event.preventDefault();
        // It gets the focus back when the menu is closed.
        more.focus({ preventScroll: true });
        open(event);
    });
}
const DRAGGED = "text/x-entry";
/** Only with a mouse. A finger that stays opens the menu. */
function letDrag(row, entry) {
    row.draggable = !matchMedia("(pointer: coarse)").matches;
    row.addEventListener("dragstart", (event) => {
        if (!event.dataTransfer)
            return;
        event.dataTransfer.setData(DRAGGED, entry.id);
        event.dataTransfer.effectAllowed = "move";
        row.classList.add("drag");
    });
    row.addEventListener("dragend", () => row.classList.remove("drag"));
}
function letDrop(row, folder) {
    row.addEventListener("dragover", (event) => {
        if (!event.dataTransfer?.types.includes(DRAGGED) || row.classList.contains("drag"))
            return;
        event.preventDefault();
        row.classList.add("drop");
    });
    row.addEventListener("dragleave", (event) => {
        if (!(event.relatedTarget instanceof Node && row.contains(event.relatedTarget)))
            row.classList.remove("drop");
    });
    row.addEventListener("drop", (event) => {
        row.classList.remove("drop");
        const id = event.dataTransfer?.getData(DRAGGED);
        const entry = current.folder?.entries.find((one) => one.id === id);
        if (!entry || entry.id === folder.id)
            return;
        event.preventDefault();
        void actions.moveInto(current, entry, folder, refresh);
    });
}
/** The whole row can be pressed, not only the name. */
function openByRow(row) {
    row.addEventListener("click", (event) => {
        if (event.target instanceof Element && event.target.closest("a, button"))
            return;
        if (getSelection()?.isCollapsed !== false)
            row.querySelector("a")?.click();
    });
}
function cell(text, className = "") {
    return create("td", { className, textContent: text });
}
const changedOf = ({ changed }) => changed === null ? "" : date(changed, language);
const sizeOf = ({ size: bytes }) => bytes === null ? "" : size(bytes, language);
function table(heads, body) {
    const head = create("thead", {}, create("tr", {}, ...heads));
    return create("table", { className: "table files" }, head, body);
}
function fileLink(entry, address, isOpen) {
    const link = create("a", { className: "name", href: address }, fileIcon(entry.name));
    link.append(create("span", { textContent: shown(entry.name) }));
    if (isOpen)
        link.ariaCurrent = "true";
    link.addEventListener("click", (event) => {
        // It gets a tab or a window of its own.
        if (event.metaKey || event.ctrlKey || event.shiftKey)
            return;
        event.preventDefault();
        openFile(address);
    });
    return link;
}
function moreButton(entry, act) {
    const more = iconButton("more show", words.more(shown(entry.name)), "more", () => act(more));
    more.ariaHasPopup = "menu";
    return more;
}
/** The rows go at least to the file `near`. */
function showFolder(open, near = open) {
    const { id, folder } = current;
    if (!folder)
        return;
    const isRoot = id === api.ROOT;
    const title = isRoot ? words.files : shown(folder.path.at(-1)?.name ?? "");
    const all = sorted(folder.entries, sorting.by, sorting.direction, language);
    const folders = all.filter((entry) => entry.folder);
    const files = all.filter((entry) => !entry.folder);
    const chosen = files.find((file) => file.id === open);
    const add = button("btn alt", words.folder, () => actions.newFolder(current, refresh), "plus");
    add.ariaLabel = words.newFolder;
    const send = button("btn", words.upload, choose, "up");
    const content = [];
    if (folders.length > 0) {
        const tiles = create("ul", { className: "g3 plain", role: "list" });
        content.push(tiles, ...inParts(tiles, folders, (entry) => tile(entry)));
    }
    if (files.length > 0) {
        const body = create("tbody");
        const rows = inParts(body, files, (entry) => fileRow(entry, entry === chosen), files.findIndex((file) => file.id === near));
        content.push(table([...sortHeads(), actionHead()], body), ...rows);
    }
    const way = wayTo(folder.path);
    if (folder.entries.length === 0)
        content.push(empty(words.emptyFolder, words.emptyFolderText));
    const head = { title, acts: [add, send], ...(way ? { way } : {}) };
    const note = page(id, head, ...content);
    if (chosen) {
        openColumn(note, chosen, {
            close: closeFile,
            openMenu: (anchor) => fileMenu(chosen, anchor),
            restore: async (path, version, seen) => {
                const why = await current.restore(path, version, seen);
                refresh(why);
                if (why === "signed out")
                    return;
                if (why)
                    warn(words.why[why]);
                else
                    say(words.restored(shown(chosen.name)));
            },
        });
    }
}
function openColumn(note, file, handlers) {
    reading = new AbortController();
    note.classList.add("open");
    note.append(fileColumn(file, handlers, reading.signal));
    // On a phone, the file is there instead of the list, and begins at its beginning.
    if (!note.querySelector(".in")?.checkVisibility())
        view.scrollTop = 0;
}
/** Shows what `current` has now, after a change of its own. */
function refresh(why) {
    if (why === "signed out")
        return;
    const address = parseAddress(tabs.on.address);
    // What comes next shows it anyway, and the address is already the one of that.
    if (address.view === "folder" && current.isLeaving)
        return;
    if (address.view !== "folder" || !current.folder) {
        if (address.view !== "folder")
            void show(true);
        return;
    }
    const { id, folder } = current;
    const { file } = address;
    const isThere = id === address.id && folder.entries.some((entry) => entry.id === file);
    // Its folder or the open file may be gone, or somewhere else.
    if (id !== address.id || (file && !isThere)) {
        tabs.on.address = writeAddress({ view: "folder", id });
        history.replaceState({ tab: tabs.on.key }, "", tabs.on.address);
    }
    showFolder(isThere ? file : undefined);
    tabs.on.name = view.querySelector("h1")?.textContent ?? "";
    showFrame();
    void showDevices();
}
function sortHeads() {
    const heads = [
        ["name", words.name],
        ["changed", words.changed],
        ["size", words.size],
    ];
    return heads.map(([by, text]) => {
        const isOn = sorting.by === by;
        const sort = button("sort", text, () => {
            // The newest and the largest are what people look for.
            const first = by === "name" ? "up" : "down";
            const other = sorting.direction === "up" ? "down" : "up";
            sorting = { by, direction: isOn ? other : first };
            const address = parseAddress(tabs.on.address);
            showFolder(address.view === "folder" ? address.file : undefined);
            view.querySelector(`th.${by} button`)?.focus();
            void showDevices();
        });
        const head = create("th", { className: by, scope: "col" }, sort);
        if (isOn)
            head.ariaSort = sorting.direction === "up" ? "ascending" : "descending";
        return head;
    });
}
function actionHead() {
    const text = create("span", { className: "sr", textContent: words.actions });
    return create("th", { className: "act", scope: "col" }, text);
}
function tile(entry) {
    const link = create("a", {
        className: "tile",
        href: writeAddress({ view: "folder", id: entry.id }),
    });
    link.append(icon("folder", "ic"), create("b", { textContent: shown(entry.name) }));
    if (entry.files !== undefined) {
        link.append(create("span", { className: "m", textContent: words.fileCount(entry.files) }));
    }
    const more = moreButton(entry, (at) => folderMenu(entry, at));
    const row = create("li", { className: "with" }, link, more);
    row.dataset["id"] = entry.id;
    menuOf(row, more, (place) => folderMenu(entry, place));
    letDrag(row, entry);
    letDrop(row, entry);
    return row;
}
function fileRow(entry, isOpen) {
    const address = writeAddress({ view: "folder", id: current.id, file: entry.id });
    const more = moreButton(entry, (at) => fileMenu(entry, at));
    const row = create("tr", { className: isOpen ? "go sel" : "go" }, create("td", {}, fileLink(entry, address, isOpen)), cell(changedOf(entry), "changed"), cell(sizeOf(entry), "size"), create("td", { className: "act" }, more));
    row.dataset["id"] = entry.id;
    openByRow(row);
    menuOf(row, more, (place) => fileMenu(entry, place));
    letDrag(row, entry);
    return row;
}
function changes(entry) {
    return [
        [
            { text: words.rename, icon: "rename", act: () => actions.rename(current, entry, refresh) },
            { text: words.move, icon: "move", act: () => actions.move(current, entry, refresh) },
        ],
        [
            {
                text: words.remove,
                icon: "trash",
                isDangerous: true,
                act: () => actions.remove(current, entry, refresh),
            },
        ],
    ];
}
function fileMenu(entry, place) {
    const open = writeAddress({ view: "folder", id: current.id, file: entry.id });
    const [first = [], last = []] = changes(entry);
    openMenu(place, words.more(shown(entry.name)), [
        { text: words.open, icon: "look", act: () => look(entry) },
        { text: words.download, icon: "down", act: () => downloadLink(entry.id, entry.name).click() },
        { text: words.older, icon: "clock", act: () => openFile(open) },
    ], first, last);
}
function folderMenu(entry, place) {
    const address = writeAddress({ view: "folder", id: entry.id });
    const isPinned = pins.some(({ id }) => id === entry.id);
    const pin = () => {
        pins = pins.filter(({ id }) => id !== entry.id);
        if (!isPinned)
            pins.push({ id: entry.id, name: entry.name });
        remember();
        showSide();
    };
    const [first = [], last = []] = changes(entry);
    openMenu(place, words.more(shown(entry.name)), [
        { text: words.open, icon: "folder", act: () => go(address) },
        { text: words.openInTab, icon: "plus", act: () => openTab(address) },
        { text: isPinned ? words.unpin : words.pin, icon: "pin", act: pin },
    ], first, last);
}
/** Where something is, without its own name. */
function placeOf(path) {
    return path.split("/").slice(0, -1).map(shown).join(" / ") || words.files;
}
function plainHeads(...texts) {
    return texts.map(([className, textContent]) => create("th", { className, scope: "col", textContent }));
}
function showRecent(files, open) {
    if (files.length === 0) {
        page("recent", { title: words.recent }, empty(words.emptyRecent, words.emptyRecentText, toFiles()));
        return;
    }
    const chosen = files.find((file) => file.id === open);
    const body = create("tbody");
    for (const file of files) {
        const address = writeAddress({ view: "recent", file: file.id });
        const more = moreButton(file, (anchor) => foundMenu(file, anchor));
        const row = create("tr", { className: file === chosen ? "go sel" : "go" }, create("td", {}, fileLink(file, address, file === chosen), create("div", { className: "m fine place", textContent: placeOf(file.path) })), cell(changedOf(file), "changed"), cell(sizeOf(file), "size"), create("td", { className: "act" }, more));
        row.dataset["id"] = file.id;
        openByRow(row);
        menuOf(row, more, (place) => foundMenu(file, place));
        body.append(row);
    }
    const heads = plainHeads(["name", words.name], ["changed", words.changed], ["size", words.size]);
    const note = page("recent", { title: words.recent }, table([...heads, actionHead()], body));
    if (!chosen)
        return;
    openColumn(note, chosen, {
        close: closeFile,
        openMenu: (anchor) => foundMenu(chosen, anchor),
        restore: (path, version, seen) => restore(path, version, seen, chosen.name),
    });
}
function foundMenu(file, place) {
    openMenu(place, words.more(shown(file.name)), [
        { text: words.open, icon: "look", act: () => look(file) },
        { text: words.download, icon: "down", act: () => downloadLink(file.id, file.name).click() },
        {
            text: words.openFolder,
            icon: "folder",
            act: () => go(writeAddress({ view: "folder", id: file.parent, file: file.id })),
        },
    ]);
}
/** From a list that is not a folder. */
async function restore(path, version, seen, name) {
    const why = await failure(() => api.restore(path, version, seen));
    if (why === "signed out")
        return;
    await show(true);
    if (why)
        warn(words.why[why]);
    else
        say(words.restored(shown(name)));
}
function showTrash({ files, leftOut, seen }) {
    const missing = leftOut > 0 ? [create("p", { className: "m missing", textContent: words.leftOut(leftOut) })] : [];
    if (files.length === 0 && leftOut === 0) {
        page("deleted", { title: words.trash }, empty(words.emptyTrash, undefined, toFiles()));
        return;
    }
    const body = create("tbody");
    const rows = inParts(body, files, (file) => {
        const name = file.path.split("/").at(-1) ?? "";
        const again = async () => {
            const next = keepFocus(back);
            back.disabled = true;
            await restore(file.path, file.version, seen, name);
            if (!next())
                document.getElementById("heading")?.focus();
        };
        const back = button("btn alt again", words.restore, again);
        back.ariaLabel = words.restoreThis(shown(name));
        // The version alone says which file it is, because a deleted one has no id any more.
        const { version, size, changed, device } = file;
        const entry = { id: api.ROOT, name, folder: false, size, changed };
        const time = changed === null ? words.unknownDate : date(changed, language, true);
        const old = { version, size, changed, device, current: false };
        const open = () => look(entry, { version: old, time, restore: again });
        const text = button("name", "", open);
        text.append(fileIcon(name), create("span", { textContent: shown(name) }));
        const place = create("div", { className: "m fine place", textContent: placeOf(file.path) });
        // On a phone, there is no room for a column.
        if (file.changed !== null)
            place.append(create("span", { className: "when", textContent: ` · ${changedOf(file)}` }));
        const row = create("tr", {}, create("td", {}, text, place), cell(changedOf(file), "changed"), cell(sizeOf(file), "size"), create("td", { className: "act wide" }, back));
        row.dataset["id"] = String(version);
        return row;
    });
    const heads = plainHeads(["name", words.name], ["changed", words.deleted], ["size", words.size]);
    const act = create("th", { className: "act wide", scope: "col" });
    act.append(create("span", { className: "sr", textContent: words.restore }));
    const all = table([...heads, act], body);
    all.classList.add("deleted");
    page("deleted", { title: words.trash }, ...(files.length > 0 ? [all] : []), ...rows, ...missing);
}
// Uploading
/** Into the folder that is shown now, also if its user goes elsewhere while they choose. */
function choose() {
    const { id, folder } = current;
    const { account } = api;
    if (!folder)
        return;
    const chosen = create("input", { type: "file", multiple: true });
    chosen.addEventListener("change", () => {
        const files = [...(chosen.files ?? [])];
        // The window of the system stays open, whoever signs in meanwhile.
        if (api.account === account)
            upload(files, id, folder);
        else
            lose(files.length);
    });
    chosen.click();
}
function canDrop(event) {
    const isFolder = view.dataset["place"] === current.id && current.folder !== undefined;
    return isFolder && event.dataTransfer?.types.includes("Files") === true;
}
let leaving;
function setUp() {
    document.documentElement.lang = language;
    applyTheme();
    guardPresses();
    strip.ariaLabel = words.tabs;
    side.ariaLabel = words.menu;
    const skip = element("skip", HTMLAnchorElement);
    skip.textContent = words.skip;
    skip.addEventListener("click", (event) => {
        // The address is for the folder.
        event.preventDefault();
        document.getElementById("heading")?.focus();
    });
    view.dataset["drop"] = words.drop;
    // Without this, the browser would open a file that misses its place, and the app would be gone.
    document.addEventListener("dragover", (event) => {
        if (!event.dataTransfer?.types.includes("Files"))
            return;
        event.preventDefault();
        const isPossible = canDrop(event) && !document.querySelector("dialog[open]");
        event.dataTransfer.dropEffect = isPossible ? "copy" : "none";
        view.classList.toggle("dropping", isPossible);
        // There is no event for all the ways in which it can end.
        clearTimeout(leaving);
        leaving = setTimeout(() => view.classList.remove("dropping"), 300);
    });
    document.addEventListener("drop", (event) => {
        if (!event.dataTransfer?.types.includes("Files"))
            return;
        event.preventDefault();
        view.classList.remove("dropping");
        if (canDrop(event) && current.folder)
            upload([...event.dataTransfer.files], current.id, current.folder);
    });
    // The name of a file gets the focus so that a screen reader says it. The frame around it is only for
    // whoever uses the keyboard. The browser also shows it after a reload, when it cannot know yet.
    const useKeys = (isOn) => document.documentElement.classList.toggle("by-keys", isOn);
    document.addEventListener("pointerdown", () => useKeys(false), { capture: true });
    document.addEventListener("keydown", ({ key, target }) => {
        // That of a phone types too.
        if (key === "Tab" || !(target instanceof HTMLInputElement))
            useKeys(true);
    }, { capture: true });
    document.addEventListener("keydown", (event) => {
        // One at a time: what lies above the file goes first.
        if (event.key === "Escape" && !event.repeat && !event.defaultPrevented) {
            if (!document.querySelector("dialog[open]"))
                closeFile();
            return;
        }
        if (event.key.toLowerCase() !== "k" || !(event.metaKey || event.ctrlKey) || event.altKey)
            return;
        event.preventDefault();
        openSearch();
    });
    for (const type of ["click", "auxclick"])
        document.addEventListener(type, openBehind);
    addEventListener("popstate", arrive);
    addEventListener("focus", lookAgain);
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
    api.onSignedOut(() => follow(true));
    document.addEventListener("visibilitychange", lookAgain);
    addEventListener("beforeunload", (event) => {
        if (uploading() > 0)
            event.preventDefault();
    });
    onArrival((parents) => {
        const address = parseAddress(tabs.on.address);
        if (address.view === "recent" || (address.view === "folder" && parents.has(address.id))) {
            void show(true);
        }
    });
}
/** With the tabs that were there, and in the place that the address of the page names. */
async function enter() {
    recall();
    const wanted = location.hash;
    if (wanted && !localStorage.getItem("tabs"))
        tabs.on.address = wanted;
    else if (wanted && wanted !== tabs.on.address) {
        tabs.on = tabs.all.find(({ address }) => address === wanted) ?? tabs.open(wanted);
    }
    // The tabs have new numbers now. If this one has kept its own, so has the entry before.
    const over = isOver() && Object(history.state).tab === tabs.on.key;
    history.replaceState({ tab: tabs.on.key, over }, "", tabs.on.address);
    await show();
}
setUp();
api.workAs(signedIn());
if (api.account === undefined)
    showLogin();
else
    await enter();
