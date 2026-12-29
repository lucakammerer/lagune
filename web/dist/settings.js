// The settings, and the questions for a password.
import * as api from "./api.js";
import { failure } from "./folder.js";
import { ago, date } from "./names.js";
import { afterwards, ask, button, copyable, create, newName, openDialog, rowOf, say, segments, shown, shut, topOf, windowOf } from "./page.js";
import { codeField, isAboutCode, secondFactor } from "./second-factor.js";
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
    return devices.map(({ id, name, seen, current }) => {
        const state = current === true ? words.isCurrent : current === false ? words.behind : undefined;
        const isLate = current === false && seen !== null && !isNow(seen);
        return { id, name: shown(name), state: isLate ? seenText(seen) : (state ?? seenText(seen)) };
    });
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
        const parts = copyable(title, command, words.copyThis(title));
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
    const { isDemo } = options;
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
        const devices = create("div");
        const links = create("div");
        const reload = async () => {
            const found = await options.reload();
            if (closing.signal.aborted)
                return;
            showDevices(devices, found, reload);
            keepFocus(devices);
        };
        const lookAgain = () => {
            void showBrowsers(browsers, closing.signal);
            void reload();
        };
        const factor = button("link", words.manage, () => {
            let next = () => { };
            const look = async (password) => {
                const found = await api.secondFactor(password);
                next = () => secondFactor(password, found);
            };
            askPassword(words.secondFactor, words.factorText, words.goOn, look, (dialog) => afterwards(dialog, next));
        });
        factor.ariaLabel = words.manageFactor;
        parts.push(heading(words.account), create("div", {}, rowOf(words.signedInAs(shown(api.account ?? "")), button("link", words.signOut, () => {
            shut(dialog);
            options.signOut();
        })), rowOf(words.password, button("link", words.changePassword, () => changePassword(lookAgain))), rowOf(words.secondFactor, factor)), heading(words.browsers), browsers, heading(words.devices), devices, heading(words.links), links);
        void showLinks(links, closing.signal);
        // Until the answer is there, which may have one that has just signed in.
        showDevices(devices, options.devices, reload);
        lookAgain();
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
/** Whatever had the focus may be gone with its line. */
function keepFocus(place) {
    if (document.activeElement === document.body || document.activeElement?.matches("dialog")) {
        place.closest("dialog")?.querySelector(".top button")?.focus();
    }
}
/** One that is signed in, with what is known of it. */
function signedIn(name, state, out) {
    const label = create("div", {}, name, create("span", { className: "m s", textContent: state }));
    if (!out)
        return rowOf(label);
    const act = button("link", words.signOut, out);
    act.ariaLabel = words.signOutThis(name);
    return rowOf(label, act);
}
function showDevices(place, devices, reload) {
    const out = (which, title, done) => {
        const text = "others" in which ? `${words.deviceOutText} ${words.linksStay}` : words.deviceOutText;
        signOut(title, text, (password) => api.signOutDevice(which, password), () => {
            say(done);
            void reload();
        });
    };
    const lines = deviceLines(devices).map(({ id, name, state }) => signedIn(name, state, () => out({ id }, words.signOutThis(name), words.isOut(name))));
    if (lines.length === 0) {
        lines.push(rowOf(create("span", { className: "m", textContent: words.noDevices })), connecting());
    }
    else {
        const all = button("link", words.signOutDevices, () => out({ others: true }, words.signOutDevices, words.devicesOut));
        lines.push(rowOf(button("link", words.connect, connect), ...(lines.length > 1 ? [all] : [])));
    }
    place.replaceChildren(...lines);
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
    const out = (which, title, done) => {
        signOut(title, "others" in which ? words.linksStay : undefined, (password) => api.signOutBrowser(which, password), async () => {
            say(done);
            if (signal.aborted)
                return;
            await showBrowsers(place, signal);
            keepFocus(place);
        });
    };
    const lines = found.map(({ id, name, seen, current }) => {
        // Its time is the one of the sign-in, and only there to tell two of the same kind from each other.
        const label = shown(name.replace(/^Web browser, /, "").replace(/, \d{4}-\d\d-\d\d \d\d:\d\d$/, ""));
        if (current)
            return signedIn(label, words.thisBrowser);
        return signedIn(label, seenText(seen), () => out({ id }, words.signOutThis(label), words.isOut(label)));
    });
    const others = found.filter(({ current }) => !current);
    if (others.length > 1) {
        lines.push(rowOf(button("link", words.signOutOthers, () => out({ others: true }, words.signOutOthers, words.othersOut))));
    }
    place.replaceChildren(...lines);
}
async function showLinks(place, signal) {
    let found = [];
    const why = await failure(async () => (found = await api.links(signal))).catch(() => { });
    if (signal.aborted)
        return;
    const lines = found.map(({ id, path, hasPassword, ends }) => {
        const label = path === null ? words.goneItem : shown(path);
        const act = button("link", words.endLink, () => {
            endLink(id, label, async () => {
                await showLinks(place, signal);
                keepFocus(place);
            });
        });
        act.ariaLabel = words.endLinkTo(label);
        const until = words.linkUntil(date(ends, language), hasPassword);
        return rowOf(create("div", {}, label, create("span", { className: "m s", textContent: until })), act);
    });
    const none = why ? words.why[why] : words.noLinks;
    if (lines.length === 0)
        lines.push(rowOf(create("span", { className: "m", textContent: none })));
    place.replaceChildren(...lines);
}
function endLink(id, label, done) {
    ask({
        title: words.endLinkTitle(label),
        text: words.endLinkText,
        action: words.endLink,
        isDangerous: true,
        act: async () => {
            const why = await failure(() => api.endLink(id));
            if (api.isOut(why))
                return undefined;
            if (why)
                return words.why[why];
            say(words.linkEnded);
            void done();
            return undefined;
        },
    });
}
function passwordField(label, autocomplete) {
    const input = create("input", { type: "password", id: newName(), autocomplete, required: true });
    return { input, label: create("label", { className: "field" }, label, input) };
}
/** So that a password manager knows whose password it is. */
const user = () => create("input", { type: "text", autocomplete: "username", value: api.account ?? "", hidden: true });
/** Asks for the password first. */
function signOut(title, text, act, done) {
    askPassword(title, text, words.signOut, act, done);
}
function askPassword(title, text, action, act, done) {
    const { input, label } = passwordField(words.password, "current-password");
    const { dialog, wrong } = ask({
        title,
        ...(text && { text }),
        content: [user(), label],
        action,
        act: async () => {
            const why = input.value ? await failure(() => act(input.value)) : "password";
            if (api.isOut(why))
                return undefined;
            if (why === "password") {
                input.ariaInvalid = "true";
                input.focus();
                input.select();
                return words.passwordIsWrong;
            }
            if (why)
                return words.why[why];
            done(dialog);
            return undefined;
        },
    });
    input.setAttribute("aria-errormessage", wrong.id);
    input.addEventListener("input", () => (input.ariaInvalid = null));
    input.focus();
}
function changePassword(done) {
    const old = passwordField(words.oldPassword, "current-password");
    const fresh = passwordField(words.newPassword, "new-password");
    // Until the server asks for one.
    const code = codeField();
    code.place.hidden = true;
    const rule = create("p", { className: "s", id: newName(), textContent: words.newPasswordRule });
    const isSeen = create("input", { type: "checkbox" });
    isSeen.addEventListener("change", () => {
        for (const { input } of [old, fresh])
            input.type = isSeen.checked ? "text" : "password";
    });
    // Whoever thinks that somebody knows the old one must not have to think of these too.
    const withDevices = create("input", { type: "checkbox", checked: true });
    fresh.input.setAttribute("aria-describedby", rule.id);
    const { wrong } = ask({
        title: words.changePassword,
        text: `${words.changePasswordText} ${words.linksStay}`,
        content: [
            user(),
            old.label,
            fresh.label,
            rule,
            code.place,
            create("label", { className: "check" }, isSeen, words.showPasswords),
            create("label", { className: "check" }, withDevices, words.devicesToo),
        ],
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
            const devices = withDevices.checked;
            const why = await failure(() => api.changePassword(old.input.value, fresh.input.value, devices, code.input.value));
            if (api.isOut(why))
                return undefined;
            if (why === "password")
                return bad(old.input, why);
            if (why === "short")
                return bad(fresh.input, why);
            if (why === "code needed" && code.place.hidden) {
                code.place.hidden = false;
                code.input.focus();
                // Nothing is wrong yet.
                return "";
            }
            if (isAboutCode(why))
                return bad(code.input, why);
            if (why)
                return words.why[why];
            say(words.passwordChanged(devices));
            done();
            return undefined;
        },
    });
    for (const { input } of [old, fresh, code]) {
        input.setAttribute("aria-errormessage", wrong.id);
        input.addEventListener("input", () => {
            input.ariaInvalid = null;
            rule.hidden = false;
        });
    }
    old.input.focus();
}
