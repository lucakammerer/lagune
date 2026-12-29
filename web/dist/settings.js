// The settings, and the question for a new password.
import * as api from "./api.js";
import { failure } from "./folder.js";
import { ago } from "./names.js";
import { ask, button, create, newName, openDialog, say, segments, shown, shut, topOf, warn, windowOf } from "./page.js";
import { chosenTheme, chooseTheme } from "./theme.js";
import { language, website, words } from "./words.js";
/** A new password has at least so many characters. The server counts them too. */
const SHORTEST = 12;
const isApple = /Mac|iPhone|iPad/.test(navigator.platform);
/** As the keyboard in front of its user says it. */
export const keyName = (key) => (isApple ? `⌘${key}` : `Ctrl ${key}`);
/** `ago` has no good words for that. */
export const isNow = (seconds) => Date.now() / 1000 - seconds < 60;
const seenText = (seen) => seen === null ? words.neverSeen : isNow(seen) ? words.seenNow : words.seen(ago(seen, language));
/** One line for each device: only what the server knows, and never more. */
export function deviceLines(devices) {
    return devices.map(({ name, seen, current }) => {
        const state = current === true ? words.isCurrent : current === false ? words.behind : undefined;
        const isLate = current === false && seen !== null && !isNow(seen);
        return [shown(name), isLate ? seenText(seen) : (state ?? seenText(seen))];
    });
}
function rowOf(label, ...rest) {
    return create("div", { className: "sr-row" }, create("div", {}, label), ...rest);
}
/** As the README says it, with this server and this account in it. */
function connecting() {
    const { account = "" } = api;
    // A shell would read the rest as something else.
    const name = /^[\w.@-]+$/.test(account) ? account : `'${account.replaceAll("'", "'\\''")}'`;
    const get = "https://github.com/lucakammerer/lagune/releases/latest/download/lagune-linux-$(uname -m).tar.gz";
    const folder = document.documentElement.dataset["name"] ?? "";
    const steps = [
        [words.connectGet, `curl -fsSL "${get}" | tar xz lagune\nsudo mv lagune /usr/local/bin/`],
        [words.connectSignIn, `lagune login ${location.origin} ${name} laptop`, words.connectSignInText],
        [words.connectSync, `mkdir -p ~/${folder}\nlagune sync ~/${folder}`],
    ];
    const items = steps.map(([title, command, text]) => {
        const copy = button("link", words.copy, async () => {
            // Without TLS the browser does not have it.
            const isCopied = await (async () => navigator.clipboard.writeText(command))().then(() => true, () => false);
            if (isCopied)
                say(words.copied);
            else
                warn(words.notCopied);
        });
        copy.ariaLabel = words.copyThis(title);
        const code = create("pre", { tabIndex: 0, textContent: command });
        const parts = [create("div", { className: "sr-row" }, create("b", { textContent: title }), copy), code];
        if (text)
            parts.push(create("p", { className: "m s", textContent: text }));
        return create("li", {}, ...parts);
    });
    return create("div", {}, create("p", { className: "m", textContent: words.connectText }), create("ol", { className: "steps", role: "list" }, ...items));
}
/** How a computer gets the folder. */
export function connect() {
    const { top, title } = topOf(words.connect, () => shut(dialog));
    const dialog = windowOf("win set", top, connecting());
    dialog.setAttribute("aria-labelledby", title.id);
    openDialog(dialog);
}
export function settings(options) {
    const { isDemo, devices } = options;
    const closing = new AbortController();
    const { top, title } = topOf(words.settings, () => shut(dialog));
    const themes = [
        { value: "light", text: words.light },
        { value: "dark", text: words.dark },
        { value: "system", text: words.system },
    ];
    const languages = [
        { value: "de", text: "Deutsch" },
        { value: "en", text: "English" },
    ];
    const theme = segments(words.appearance, themes, chosenTheme(), chooseTheme);
    const spoken = segments(words.language, languages, language, (value) => {
        localStorage.setItem("language", value);
        // All texts are there from the beginning. The address and the files stay.
        location.reload();
    });
    const heading = (textContent) => create("h3", { textContent });
    const parts = [
        create("div", {}, rowOf(words.appearance, theme.element), rowOf(words.language, spoken.element)),
    ];
    if (isDemo && !options.isFramed) {
        // On a phone there is no side bar, and this is the only way out.
        const end = create("a", { className: "link", href: website, textContent: words.endDemo });
        parts[0]?.append(rowOf(words.demo, end));
    }
    if (!isDemo) {
        const browsers = create("div");
        const known = deviceLines(devices).map(([name, state]) => rowOf(name, create("span", { className: "m", textContent: state })));
        if (known.length === 0)
            known.push(rowOf(create("span", { className: "m", textContent: words.noDevices })), connecting());
        else
            known.push(rowOf(button("link", words.connect, connect)));
        parts.push(heading(words.account), create("div", {}, rowOf(words.signedInAs(shown(api.account ?? "")), button("link", words.signOut, () => {
            shut(dialog);
            options.signOut();
        })), rowOf(words.password, button("link", words.changePassword, () => changePassword(() => void showBrowsers(browsers, closing.signal))))), heading(words.browsers), browsers, heading(words.devices), create("div", {}, ...known));
        void showBrowsers(browsers, closing.signal);
    }
    const keys = [
        [words.search, keyName("K")],
        [words.sidebar, keyName(".")],
        [words.takeBack, keyName("Z")],
        [words.openFile, words.enterKey],
        [words.previousAndNext, "← →"],
    ];
    const shortcuts = keys.map(([text, key]) => rowOf(text, create("kbd", { textContent: key })));
    parts.push(create("div", { className: "keys" }, heading(words.shortcuts), ...shortcuts));
    const dialog = windowOf("win set", top, ...parts);
    dialog.setAttribute("aria-labelledby", title.id);
    dialog.addEventListener("close", () => closing.abort());
    openDialog(dialog);
}
async function showBrowsers(place, signal) {
    let found = [];
    const why = await failure(async () => (found = await api.browsers(signal))).catch(() => { });
    if (signal.aborted)
        return;
    if (why) {
        place.replaceChildren(rowOf(create("span", { className: "m", textContent: words.why[why] })));
        return;
    }
    const out = async (which, done) => {
        const why = await failure(() => api.signOutBrowser(which));
        if (api.isOut(why))
            return;
        // Somebody else may have been faster, and then it is what they wanted.
        if (why && why !== "gone")
            return warn(words.why[why]);
        say(done);
        if (signal.aborted)
            return;
        await showBrowsers(place, signal);
        // The button is gone with its line.
        if (document.activeElement === document.body || document.activeElement?.matches("dialog")) {
            place.closest("dialog")?.querySelector(".top button")?.focus();
        }
    };
    const lines = found.map(({ id, name, seen, current }) => {
        // Its time is the one of the sign-in, and only there to tell two of the same kind from each other.
        const label = shown(name.replace(/^Web browser, /, "").replace(/, \d{4}-\d\d-\d\d \d\d:\d\d$/, ""));
        const text = create("span", { className: "m s", textContent: current ? words.thisBrowser : seenText(seen) });
        const name_ = create("div", {}, label, text);
        if (current)
            return rowOf(name_);
        const act = button("link", words.signOut, () => out({ id }, words.browserOut(label)));
        act.ariaLabel = words.signOutThis(label);
        return rowOf(name_, act);
    });
    const others = found.filter(({ current }) => !current);
    if (others.length > 1) {
        lines.push(rowOf(button("link", words.signOutOthers, () => out({ others: true }, words.othersOut))));
    }
    place.replaceChildren(...lines);
}
function changePassword(done) {
    const field = (label, autocomplete) => {
        const input = create("input", { type: "password", id: newName(), autocomplete, required: true });
        return { input, label: create("label", { className: "field" }, label, input) };
    };
    const old = field(words.oldPassword, "current-password");
    const fresh = field(words.newPassword, "new-password");
    const rule = create("p", { className: "s", id: newName(), textContent: words.newPasswordRule });
    const isSeen = create("input", { type: "checkbox" });
    isSeen.addEventListener("change", () => {
        for (const { input } of [old, fresh])
            input.type = isSeen.checked ? "text" : "password";
    });
    // So that a password manager knows whose it is.
    const user = create("input", { type: "text", autocomplete: "username", value: api.account ?? "", hidden: true });
    fresh.input.setAttribute("aria-describedby", rule.id);
    const { wrong } = ask({
        title: words.changePassword,
        text: words.changePasswordText,
        content: [user, old.label, fresh.label, rule, create("label", { className: "check" }, isSeen, words.showPasswords)],
        action: words.changePassword,
        act: async () => {
            const bad = (input, why) => {
                // What went wrong says it already.
                rule.hidden = why === "short";
                input.ariaInvalid = "true";
                input.focus();
                input.select();
                return words.why[why];
            };
            if (!old.input.value)
                return bad(old.input, "password");
            if ([...fresh.input.value].length < SHORTEST)
                return bad(fresh.input, "short");
            const why = await failure(() => api.changePassword(old.input.value, fresh.input.value));
            if (api.isOut(why))
                return undefined;
            if (why === "password")
                return bad(old.input, why);
            if (why === "short")
                return bad(fresh.input, why);
            if (why)
                return words.why[why];
            say(words.passwordChanged);
            done();
            return undefined;
        },
    });
    for (const { input } of [old, fresh]) {
        input.setAttribute("aria-errormessage", wrong.id);
        input.addEventListener("input", () => {
            input.ariaInvalid = null;
            rule.hidden = false;
        });
    }
    old.input.focus();
}
