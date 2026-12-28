// The search window and the settings.
import * as api from "./api.js";
import { fileIcon } from "./file.js";
import { writeAddress } from "./folder.js";
import { key, sorted } from "./names.js";
import { button, closeOutside, create, icon, newName, openDialog, shown } from "./page.js";
import { language, words } from "./words.js";
/** Those that begin with `text` first, and then as in a folder. */
function inOrder(found, text) {
    // As the server compares them.
    const plain = (text) => key(text).toLowerCase().replaceAll("ß", "ss");
    const begins = ({ name }) => plain(name).startsWith(plain(text));
    // Those with the same name stay in the order of their folders.
    const all = sorted(found.toSorted((a, b) => (a.path < b.path ? -1 : 1)), "name", "up", language);
    return [...all.filter(begins), ...all.filter((one) => !begins(one))];
}
/** `isNew` if the hit gets a tab of its own, with Cmd or Ctrl. */
export function search(go) {
    let asking = new AbortController();
    let hits = [];
    let at = 0;
    const list = create("ul", { id: newName(), role: "listbox", ariaLabel: words.search });
    const said = create("p", { className: "sr", role: "status" });
    const input = create("input", { type: "search", role: "combobox", placeholder: words.searchFor });
    input.ariaLabel = words.searchFor;
    input.ariaAutoComplete = "list";
    input.autocomplete = "off";
    input.setAttribute("aria-controls", list.id);
    input.ariaExpanded = "false";
    const line = create("div", { className: "find-in" }, icon("search"), input);
    line.append(button("link fine", words.close, () => dialog.close()));
    const dialog = create("dialog", { className: "find", ariaLabel: words.search }, line, list, said);
    const mark = (index) => {
        hits[at]?.setAttribute("aria-selected", "false");
        at = index;
        const hit = hits[at];
        hit?.setAttribute("aria-selected", "true");
        hit?.scrollIntoView({ block: "nearest" });
        if (hit)
            input.setAttribute("aria-activedescendant", hit.id);
        else
            input.removeAttribute("aria-activedescendant");
    };
    const ask = async (text) => {
        asking.abort();
        asking = new AbortController();
        const { signal } = asking;
        let found = [];
        let problem = "";
        if (text.trim()) {
            // Not for every single letter.
            await new Promise((resolve) => setTimeout(resolve, 150));
            if (signal.aborted)
                return;
            try {
                found = inOrder(await api.search(text.trim(), signal), text.trim());
            }
            catch (error) {
                if (signal.aborted)
                    return;
                problem = words.why[error instanceof api.Failed ? error.why : "server"];
            }
            if (signal.aborted)
                return;
        }
        hits = found.map((entry) => {
            const hit = create("li", { id: newName(), className: "hit", role: "option" });
            const folder = entry.path.split("/").slice(0, -1).map(shown).join(" / ") || words.files;
            hit.append(entry.folder ? icon("folder", "ic") : fileIcon(entry.name), create("span", { className: "cut", textContent: shown(entry.name) }), create("small", { className: "cut", textContent: folder }));
            const address = entry.folder
                ? writeAddress({ view: "folder", id: entry.id })
                : writeAddress({ view: "folder", id: entry.parent, file: entry.id });
            hit.ariaSelected = "false";
            hit.addEventListener("click", ({ metaKey, ctrlKey }) => {
                dialog.close();
                go(address, metaKey || ctrlKey);
            });
            return hit;
        });
        input.ariaExpanded = String(hits.length > 0);
        const none = problem || (text.trim() ? words.nothingFound : "");
        list.replaceChildren(...hits);
        if (hits.length === 0 && none) {
            list.append(create("li", { className: "hit m", role: "option", ariaDisabled: "true", textContent: none }));
        }
        said.textContent = hits.length > 0 ? words.found(hits.length) : none;
        mark(0);
    };
    input.addEventListener("input", () => void ask(input.value));
    input.addEventListener("keydown", (event) => {
        const { metaKey, ctrlKey } = event;
        if (event.key === "Enter")
            hits[at]?.dispatchEvent(new MouseEvent("click", { metaKey, ctrlKey }));
        else if (event.key === "ArrowDown")
            mark(Math.min(at + 1, hits.length - 1));
        else if (event.key === "ArrowUp")
            mark(Math.max(at - 1, 0));
        // Alone, the browser would only empty the field at first.
        else if (event.key === "Escape")
            dialog.close();
        else
            return;
        event.preventDefault();
    });
    dialog.addEventListener("close", () => asking.abort());
    closeOutside(dialog);
    openDialog(dialog);
    input.focus();
}
/** Light, dark, or nothing for that of the system. */
export function applyTheme() {
    const theme = localStorage.getItem("theme");
    if (theme === "light" || theme === "dark")
        document.documentElement.dataset["theme"] = theme;
    else
        delete document.documentElement.dataset["theme"];
}
export function settings(signOut) {
    const title = create("h2", { id: newName(), textContent: words.settings });
    const pick = (label, choices, now, act) => {
        const name = create("span", { id: newName(), textContent: label });
        const group = create("div", { className: "pick", role: "group" });
        group.setAttribute("aria-labelledby", name.id);
        for (const [value, text] of choices) {
            const choice = button("", text, () => {
                for (const other of group.children)
                    other.ariaPressed = String(other === choice);
                act(value);
            });
            choice.ariaPressed = String(value === now);
            group.append(choice);
        }
        return create("div", { className: "row" }, name, group);
    };
    const languages = [
        ["de", "Deutsch"],
        ["en", "English"],
    ];
    const themes = [
        ["system", words.system],
        ["light", words.light],
        ["dark", words.dark],
    ];
    const dialog = create("dialog", { className: "dialog" }, title, pick(words.language, languages, language, (value) => {
        if (value === language)
            return;
        localStorage.setItem("language", value);
        location.reload();
    }), pick(words.appearance, themes, localStorage.getItem("theme") ?? "system", (value) => {
        localStorage.setItem("theme", value);
        applyTheme();
    }), create("div", { className: "acts" }, button("btn alt", words.signOut, () => {
        dialog.close();
        signOut();
    }, "out"), button("btn", words.close, () => dialog.close())));
    dialog.setAttribute("aria-labelledby", title.id);
    closeOutside(dialog);
    openDialog(dialog);
}
