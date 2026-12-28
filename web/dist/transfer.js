// The small window with the files that are on their way, and the question if a name is taken.
import { date, size } from "./names.js";
import { button, create, element, newName, openDialog, say, settle, shown } from "./page.js";
import { Queue } from "./upload.js";
import { language, words } from "./words.js";
/** More rows at once help nobody. The number above counts all of them. */
const MOST = 50;
const place = element("uploads", HTMLElement);
const title = create("h2", { id: newName() });
const bar = create("progress", { ariaLabel: words.uploads });
const stopAll = button("btn alt", words.stopAll, () => queue.stopAll());
const close = button("btn alt", words.close, () => {
    forgetLost();
    queue.clear();
    // The button is gone with the window.
    (document.getElementById("heading") ?? document.querySelector("input"))?.focus();
});
const list = create("ul", { className: "plain", role: "list" });
/** Of an account that is not here any more. Only how many, because somebody else may read it. */
const lost = { missing: 0, unsure: 0 };
const lostText = create("p", { className: "m fine", role: "status" });
place.setAttribute("aria-labelledby", title.id);
place.append(create("div", { className: "uploads-head" }, title, stopAll, close), bar, lostText, list);
// After any dialog, there is room for the next question.
document.addEventListener("close", () => setTimeout(askNext), true);
/** Its user has closed the question about these. The button in the row opens it again. */
const postponed = new WeakSet();
const rows = new Map();
let isPlanned = false;
/** Those that have arrived and were said to have. */
const told = new WeakSet();
let arrived = () => { };
const queue = new Queue(() => {
    // Many files are done in a second, but the screen shows only so many of them.
    if (isPlanned)
        return;
    isPlanned = true;
    setTimeout(update, 50);
});
/** `callback` hears into which folders something came, each time nothing more is on its way. */
export function onArrival(callback) {
    arrived = callback;
}
export function upload(files, parent, folder) {
    queue.add(files, parent, folder);
}
/** How many are on their way or wait for an answer. */
export const uploading = () => queue.items.filter(({ state }) => isMoving({ state }) || state === "asking").length;
/** Nothing of them stays, except how many have not arrived, until somebody has read that. */
export function endUploads() {
    const { missing, unsure } = queue.end();
    lose(missing, unsure);
}
export function lose(missing, unsure = 0) {
    lost.missing += missing;
    lost.unsure += unsure;
    update();
}
export function forgetLost() {
    lose(-lost.missing, -lost.unsure);
}
const isMoving = ({ state }) => state === "waiting" || state === "sending";
function update() {
    isPlanned = false;
    const hadFocus = place.contains(document.activeElement);
    const { items } = queue;
    const done = items.filter(({ state }) => state === "done");
    const open = items.filter(({ state }) => state !== "done" && state !== "left out");
    const isBusy = items.some(isMoving);
    const news = done.filter((item) => !told.has(item));
    if (!isBusy && news.length > 0) {
        for (const item of news)
            told.add(item);
        arrived(new Set(news.map(({ parent }) => parent)));
        say(words.uploaded(news.length));
    }
    // Nothing is left to say.
    if (!isBusy && open.length === 0 && items.length > 0) {
        queue.clear();
        return;
    }
    const { missing, unsure } = lost;
    lostText.textContent = [missing > 0 && words.uploadsLost(missing), unsure > 0 && words.uploadsUnsure(unsure)]
        .filter((text) => text)
        .join(" ");
    place.hidden = items.length === 0 && missing + unsure === 0;
    const { sent, all } = queue.progress;
    const isUndecided = open.every(({ state }) => state === "asking");
    const text = isBusy
        ? words.uploading(done.length, done.length + open.length)
        : isUndecided
            ? words.uploadAsks(open.length)
            : words.uploadOpen(open.length);
    title.textContent = items.length === 0 ? words.uploads : text;
    bar.hidden = !isBusy;
    bar.max = Math.max(1, all);
    bar.value = sent;
    stopAll.hidden = !isBusy;
    close.hidden = queue.isBusy;
    showRows(open.slice(0, MOST));
    // What had the focus may be gone or hidden now.
    const { activeElement } = document;
    if (hadFocus && !(place.contains(activeElement) && activeElement?.checkVisibility())) {
        const next = place.hidden ? null : place.querySelector("button:not([hidden])");
        (next ?? document.getElementById("heading"))?.focus();
    }
    askNext();
}
/** Only touches a row if something in it changes, so that the focus stays where it is. */
function showRows(items) {
    for (const [item, { row }] of rows) {
        if (items.includes(item))
            continue;
        row.remove();
        rows.delete(item);
    }
    for (const item of items) {
        const state = [item.state, item.why, item.name].join();
        const old = rows.get(item);
        if (old?.state === state)
            continue;
        const row = old?.row ?? create("li", { className: "row" });
        const hadFocus = row.contains(document.activeElement);
        fill(row, item);
        if (!old)
            list.append(row);
        if (hadFocus)
            row.querySelector("button")?.focus();
        rows.set(item, { row, state });
    }
}
function fill(row, item) {
    const { state, why } = item;
    const name = shown(item.name);
    const said = state === "failed"
        ? why === "unreadable" || why === undefined
            ? words.unreadable
            : words.why[why]
        : state === "stopped"
            ? why === "offline"
                ? words.maybeArrived
                : words.stopped
            : state === "asking"
                ? words.asking
                : state === "waiting"
                    ? words.waiting
                    : words.sending;
    const act = state === "asking"
        ? button("btn alt", words.decide, () => decide(item))
        : isMoving(item)
            ? button("link m", words.stop, () => queue.stop(item))
            : why === "signed out" || why === "name"
                ? undefined
                : button("link m", words.again, () => queue.retry(item));
    if (act)
        act.setAttribute("aria-label", `${act.textContent}: ${name}`);
    const text = create("div", {}, create("div", { className: "cut", textContent: name, title: name }), create("div", { className: state === "failed" ? "bad fine" : "m fine", textContent: said }));
    row.replaceChildren(text, ...(act ? [act] : []));
}
/** The next question, but never on top of something else that is open. */
function askNext() {
    if (document.querySelector("dialog[open]"))
        return;
    const next = queue.items.find((item) => item.state === "asking" && !postponed.has(item));
    if (next)
        decide(next);
}
function decide(item) {
    const { there } = item;
    if (!there)
        return;
    const others = queue.items.filter((other) => other !== item && other.state === "asking");
    // With `tabIndex`, it gets the focus and not an answer, so that nobody gives one who only wanted to
    // finish the last question.
    const heading = create("h2", { id: newName(), tabIndex: -1, textContent: words.takenTitle(shown(item.file.name)) });
    const facts = (label, bytes, seconds) => {
        const known = [
            bytes === null ? there.folder && words.folder : size(bytes, language),
            seconds !== null && date(seconds, language, true),
        ];
        const text = known.filter((fact) => fact).join(", ");
        return create("div", { className: "row" }, create("span", { textContent: label }), create("span", { className: "m", textContent: text }));
    };
    const all = create("input", { type: "checkbox", id: newName() });
    const forAll = create("label", { className: "check" }, all, words.forAll(others.length));
    const choose = (choice) => {
        const chosen = all.checked ? [item, ...others] : [item];
        dialog.close();
        for (const one of chosen) {
            if (choice !== "new version" || !one.there?.folder)
                queue.decide(one, choice);
        }
    };
    const isChanged = item.why === "changed";
    const acts = create("div", { className: "acts stack" }, button("btn alt", words.leaveOut, () => choose("leave out")), button(there.folder ? "btn" : "btn alt", words.keepBoth, () => choose("keep both")));
    if (!there.folder)
        acts.append(button("btn", words.newVersion, () => choose("new version")));
    const dialog = create("dialog", { className: "dialog big" }, heading, create("p", { textContent: isChanged ? words.changedText : words.takenText }), create("div", { className: "facts" }, facts(words.there, there.size, there.changed), facts(words.yours, item.file.size, item.file.lastModified / 1000)), ...(others.length > 0 ? [forAll] : []), acts);
    dialog.setAttribute("aria-labelledby", heading.id);
    dialog.addEventListener("cancel", () => postponed.add(item));
    openDialog(dialog);
    settle(dialog);
}
