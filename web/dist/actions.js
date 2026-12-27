// What can be done to a file or a folder. Each one is a small dialog that keeps what was typed until
// it has worked.
import * as api from "./api.js";
import { failure, whyNotInto } from "./folder.js";
import { problem, sorted, visible } from "./names.js";
import { ask, button, create, icon, newName, say, shown } from "./page.js";
import { language, words } from "./words.js";
/** What to say, or nothing if it is done. */
async function result(why, render, done) {
    render(why);
    if (why)
        return words.why[why];
    say(done);
    return undefined;
}
/** A name in which nobody sees anything is no name for somebody who types it. */
function wrongName(name, parent) {
    const wrong = visible(name) === undefined ? "empty" : problem(name, parent);
    return wrong && words.problem[wrong];
}
function nameField(label, value) {
    const input = create("input", { className: "input", id: newName(), value, autocomplete: "off" });
    input.spellcheck = false;
    const field = create("label", { className: "field" }, create("span", { textContent: label }), input);
    return { field, input };
}
export function newFolder(current, render) {
    const { field, input } = nameField(words.name, "");
    ask({
        title: words.newFolder,
        content: [field],
        action: words.create,
        act: async () => {
            const name = input.value;
            const wrong = wrongName(name, current.id);
            input.focus();
            if (wrong)
                return wrong;
            return result(await current.createFolder(name), render, words.created(shown(name)));
        },
    });
    input.focus();
}
export function rename(current, entry, render) {
    const { field, input } = nameField(words.newName, entry.name);
    const { id } = current;
    ask({
        title: words.renameTitle(shown(entry.name)),
        content: [field],
        action: words.rename,
        act: async () => {
            const name = input.value;
            if (name === entry.name)
                return undefined;
            const wrong = wrongName(name, id);
            input.focus();
            if (wrong)
                return wrong;
            return result(await current.move(entry, id, name), render, words.renamed(shown(name)));
        },
    });
    input.focus();
    // The end says what kind of file it is, and most people want to keep that.
    const dot = entry.name.lastIndexOf(".");
    input.setSelectionRange(0, !entry.folder && dot > 0 ? dot : entry.name.length);
}
export function remove(current, entry, render) {
    const name = shown(entry.name);
    ask({
        title: words.removeTitle(name),
        text: entry.folder ? words.removeFolder : words.removeFile,
        action: words.remove,
        isDangerous: true,
        act: async () => {
            const why = await current.remove(entry);
            // Nobody should delete by pressing the same button again what they have not seen.
            if (why !== "changed" && why !== "gone")
                return result(why, render, words.removed(name));
            render(why);
            say(words.why[why]);
            return undefined;
        },
    });
}
/** For a file or a folder that was dropped on `folder`. */
export async function moveInto(current, entry, folder, render) {
    const why = await current.move(entry, folder.id, entry.name);
    const name = shown(folder.name);
    render(why);
    if (why === "signed out")
        return;
    say(why === "taken" ? words.takenIn(name) : why ? words.why[why] : words.moved(shown(entry.name), name));
}
/** Its user walks through the folders, one at a time, and says when they are there. */
export function move(current, entry, render) {
    const from = current.id;
    const way = create("nav", { className: "crumbs", ariaLabel: words.path });
    const list = create("ul", { className: "plain folders", role: "list" });
    const reason = create("p", { className: "m fine reason", role: "status" });
    let into;
    let loading = new AbortController();
    const { submit, wrong, dialog } = ask({
        title: words.moveTitle(shown(entry.name)),
        content: [way, list, reason],
        action: words.moveHere,
        act: async () => {
            if (!into || whyNotInto(entry, from, into))
                return "";
            const folder = shown(into.folder.path.at(-1)?.name ?? words.files);
            const why = await current.move(entry, into.id, entry.name);
            return result(why, render, words.moved(shown(entry.name), folder));
        },
    });
    dialog.classList.add("big");
    dialog.addEventListener("close", () => loading.abort());
    const open = async (id, isFirst = false) => {
        loading.abort();
        loading = new AbortController();
        const { signal } = loading;
        let folder;
        const why = await failure(async () => (folder = await api.folder(id, signal))).catch(() => { });
        if (signal.aborted)
            return;
        wrong.textContent = why ? words.why[why] : "";
        if (!folder)
            return;
        into = { id, folder };
        const parents = [{ id: api.ROOT, name: words.files }, ...folder.path];
        const steps = parents.map((step, index, all) => {
            const name = index === 0 ? step.name : shown(step.name);
            const crumb = button("crumb", name, () => void open(step.id));
            if (index === all.length - 1)
                crumb.ariaCurrent = "location";
            return crumb;
        });
        way.replaceChildren(...steps);
        const all = sorted(folder.entries, "name", "up", language);
        const folders = all.filter((child) => child.folder && child.id !== entry.id);
        const rows = folders.map((child) => {
            const row = button("hit", "", () => void open(child.id));
            row.append(icon("folder", "ic"), create("span", { className: "cut", textContent: shown(child.name) }));
            return create("li", {}, row);
        });
        if (rows.length === 0)
            rows.push(create("li", { className: "m none", textContent: words.noFolders }));
        // Most people look for the way up in the list, not above it.
        const above = parents.at(-2);
        if (above) {
            const row = button("hit", "", () => void open(above.id));
            const text = words.backTo(above.id === api.ROOT ? above.name : shown(above.name));
            row.append(icon("left"), create("span", { className: "cut", textContent: text }));
            rows.unshift(create("li", {}, row));
        }
        list.replaceChildren(...rows);
        const not = whyNotInto(entry, from, into);
        submit.disabled = not !== undefined;
        reason.textContent = not ? words.whyNotInto[not] : "";
        if (!isFirst)
            (list.querySelector("button:has(.ic)") ?? list.querySelector("button"))?.focus();
    };
    submit.disabled = true;
    void open(from, true);
}
