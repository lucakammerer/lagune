// Names and files can be from somebody who wants to attack whoever looks at them. So they only ever
// become text, or an image without scripts. The rules in crates/server/src/web.rs let the browser
// refuse everything else, should there be a mistake here.
import * as api from "./api.js";
const TEXT_LIMIT = 1024 * 1024;
const IMAGE_LIMIT = 32 * 1024 * 1024;
/** No file system has longer names, so only somebody who wants to do harm sends one. */
const LONGEST_NAME = 255;
/** Not the two joiners (U+200C and U+200D), which some languages and emojis need. */
const HIDDEN = /[\p{Cc}\p{Zl}\p{Zp}\u00ad\u061c\u180e\u200b\u200e\u200f\u202a-\u202e\u2060-\u206f\ufeff]/gu;
const EMPTY = /^[\p{Z}\p{M}\u115f\u1160\u200c\u200d\u2800\u3164\uffa0]*$/u;
/** More rows are too slow for the browser, and too many for a keyboard. */
const PAGE_LENGTH = 1000;
/** An SVG is shown as text. It can have scripts, which run if somebody opens it in a tab of its own. */
const IMAGES = new Map([
    ["avif", "image/avif"],
    ["gif", "image/gif"],
    ["jpeg", "image/jpeg"],
    ["jpg", "image/jpeg"],
    ["png", "image/png"],
    ["webp", "image/webp"],
]);
const status = element("status", HTMLElement);
const login = element("login", HTMLElement);
const loginForm = element("login-form", HTMLFormElement);
const loginName = element("login-name", HTMLInputElement);
const loginPassword = element("login-password", HTMLInputElement);
const loginError = element("login-error", HTMLElement);
const files = element("files", HTMLElement);
const path = element("path", HTMLElement);
const heading = element("heading", HTMLElement);
const upload = element("upload", HTMLButtonElement);
const chosen = element("chosen", HTMLInputElement);
const pages = element("pages", HTMLElement);
const previous = element("previous", HTMLAnchorElement);
const range = element("range", HTMLElement);
const next = element("next", HTMLAnchorElement);
const entries = element("entries", HTMLElement);
const empty = element("empty", HTMLElement);
const preview = element("preview", HTMLDialogElement);
const previewName = element("preview-name", HTMLElement);
const previewNote = element("preview-note", HTMLElement);
const previewText = element("preview-text", HTMLElement);
const previewImage = element("preview-image", HTMLImageElement);
const download = element("download", HTMLAnchorElement);
/** Whoever goes elsewhere does not want the last answer any more. */
let looking = new AbortController();
let reading = new AbortController();
let sending = new AbortController();
/** The whole folder, also what is on other pages. */
let shown;
let isSigningIn = false;
/** Why an upload ends if its user wanted that, so nobody has to be told. */
const SIGN_OUT = "sign out";
function element(id, type) {
    const found = document.getElementById(id);
    if (!(found instanceof type))
        throw new Error(`no ${id} in the page`);
    return found;
}
function create(tag, properties, ...children) {
    const created = Object.assign(document.createElement(tag), properties);
    created.append(...children);
    return created;
}
/**
 * What a name looks like in the app. Some characters change the order of the others, so a program
 * could look like `exe.png`. Others cannot be seen, so two names could look the same, or a name could
 * look like several lines. Both ends of a very long one stay, because the last one says what it is.
 */
function visible(name) {
    if (EMPTY.test(name))
        return "Name without visible characters";
    const characters = Array.from(name.replace(HIDDEN, "\ufffd"));
    if (characters.length <= LONGEST_NAME)
        return characters.join("");
    return [...characters.slice(0, 200), " … ", ...characters.slice(-50)].join("");
}
/** A name in a sentence. The quotes and the isolation keep it from looking like the rest of it. */
function quoted(name) {
    return `“\u2068${visible(name)}\u2069”`;
}
/** The folder and the page that the address names, for example `#<id>/2`. */
function here() {
    const [id, page = ""] = location.hash.slice(1).split("/");
    return { id: api.isId(id) ? id : api.ROOT, page: /^[1-9]\d{0,5}$/.test(page) ? Number(page) : 1 };
}
async function show() {
    looking.abort();
    looking = new AbortController();
    const { signal } = looking;
    try {
        const { id } = here();
        const folder = await api.folder(id, signal);
        if (!signal.aborted)
            showFolder(id, folder);
    }
    catch (error) {
        if (signal.aborted)
            return;
        failed(error, "This folder cannot be shown");
        if (!isSignedOut(error))
            showNothing();
    }
}
/** Without the folder there is still a way to the others. */
function showNothing() {
    showFolder(api.ROOT, { path: [], entries: [] });
    shown = undefined;
    heading.textContent = "Not available";
    document.title = "Not available – Cloud";
    path.querySelector("a")?.removeAttribute("aria-current");
    empty.hidden = true;
    upload.hidden = true;
}
function showFolder(id, folder) {
    const way = [{ id: api.ROOT, name: "Files" }, ...folder.path];
    const last = way.length - 1;
    path.replaceChildren(...way.map(({ id, name }, index) => {
        const link = create("a", { href: `#${id}`, textContent: visible(name) });
        if (index === last)
            link.ariaCurrent = "page";
        return create("li", {}, link);
    }));
    const name = visible(way[last]?.name ?? "");
    heading.textContent = name;
    document.title = `${name} – Cloud`;
    const { compare } = new Intl.Collator(undefined, { numeric: true });
    folder.entries.sort((a, b) => Number(b.folder) - Number(a.folder) || compare(a.name, b.name));
    shown = { id, folder };
    showPage();
    entries.hidden = folder.entries.length === 0;
    empty.hidden = folder.entries.length > 0;
    upload.hidden = false;
    login.hidden = true;
    files.hidden = false;
}
/** One part of a long list. The pages are links, so going back and bookmarks work. */
function showPage() {
    if (!shown)
        return;
    const { id, folder } = shown;
    const { length } = folder.entries;
    const last = Math.max(1, Math.ceil(length / PAGE_LENGTH));
    const page = Math.min(here().page, last);
    const start = (page - 1) * PAGE_LENGTH;
    const end = Math.min(start + PAGE_LENGTH, length);
    entries.replaceChildren(...folder.entries.slice(start, end).map(row));
    pages.hidden = last === 1;
    previous.hidden = page === 1;
    previous.href = `#${id}/${page - 1}`;
    next.hidden = page === last;
    next.href = `#${id}/${page + 1}`;
    const [from, to, all] = [start + 1, end, length].map((number) => number.toLocaleString("en"));
    // It also describes the heading, so it has to be empty if there is only one page.
    range.textContent = last === 1 ? "" : `${from} to ${to} of ${all}`;
}
function row(entry) {
    const textContent = visible(entry.name);
    if (entry.folder) {
        const link = create("a", { href: `#${entry.id}`, textContent });
        return create("li", {}, link, create("span", { textContent: "Folder" }));
    }
    const button = create("button", { type: "button", textContent });
    button.addEventListener("click", () => void showFile(entry));
    return create("li", {}, button);
}
async function showFile(entry) {
    reading = new AbortController();
    const { signal } = reading;
    previewName.textContent = visible(entry.name);
    previewNote.textContent = "Loading…";
    download.href = api.fileUrl(entry.id);
    // Where it is saved, it should not look like something else either.
    download.download = visible(entry.name);
    preview.showModal();
    try {
        const type = IMAGES.get(entry.name.split(".").at(-1)?.toLowerCase() ?? "");
        const limit = type ? IMAGE_LIMIT : TEXT_LIMIT;
        const { bytes, whole } = await api.start(entry.id, limit, signal);
        if (signal.aborted)
            return;
        if (!type) {
            showText(bytes, whole);
        }
        else if (whole) {
            await showImage(new Blob([bytes], { type }), entry.name, signal);
        }
        else {
            previewNote.textContent = "This image is too large for a preview.";
        }
    }
    catch (error) {
        if (signal.aborted)
            return;
        if (isSignedOut(error))
            preview.close();
        failed(error, "This file cannot be shown");
        previewNote.textContent = status.textContent;
    }
}
function showText(bytes, whole) {
    const text = decode(bytes, whole);
    if (text === undefined) {
        previewNote.textContent = "There is no preview for this kind of file.";
        return;
    }
    previewText.textContent = text;
    previewText.hidden = false;
    previewNote.textContent = whole ? "" : "Only the beginning is shown.";
}
/** Nothing if it is not text. The last character may be cut in half if the file goes on. */
function decode(bytes, whole) {
    try {
        const text = new TextDecoder("utf-8", { fatal: true }).decode(bytes, { stream: !whole });
        return text.includes("\0") ? undefined : text;
    }
    catch {
        return undefined;
    }
}
async function showImage(image, name, signal) {
    previewImage.src = URL.createObjectURL(image);
    previewImage.alt = visible(name);
    try {
        await previewImage.decode();
    }
    catch {
        if (!signal.aborted)
            previewNote.textContent = "This file is not an image, or it is damaged.";
        return;
    }
    if (signal.aborted)
        return;
    previewImage.hidden = false;
    previewNote.textContent = "";
}
function isSignedOut(error) {
    return error instanceof api.Refused && error.status === 401;
}
/** Also shows the login again if somebody signed this browser out meanwhile. */
function failed(error, what) {
    if (!isSignedOut(error)) {
        status.textContent = `${what}: ${reason(error)}`;
        return;
    }
    // Who only opens the page does not need to be told.
    if (!files.hidden)
        status.textContent = "You were signed out. Please sign in again.";
    showLogin();
}
function reason(error) {
    if (!(error instanceof api.Refused))
        return "there is no connection to the server.";
    switch (error.status) {
        case 400:
            return "the server does not accept this name.";
        case 401:
            return "you were signed out.";
        case 404:
            return "it does not exist any more.";
        case 409:
            return "there is something with this name already. Nothing was replaced.";
        default:
            return "the server has a problem.";
    }
}
/** Nothing of what was there before may stay in the page, or come later. */
function showLogin() {
    looking.abort();
    // The next one to sign in here may be somebody else, who must not get the rest of the files.
    sending.abort();
    preview.close();
    files.hidden = true;
    shown = undefined;
    entries.replaceChildren();
    path.replaceChildren();
    heading.textContent = "";
    range.textContent = "";
    login.hidden = false;
    document.title = "Sign in – Cloud";
    loginName.focus();
}
async function uploadAll(all) {
    if (!shown)
        return;
    // Not the one in the address: its answer may still be on the way.
    const { id: parent, folder } = shown;
    const taken = new Set(folder.entries.map((entry) => entry.name));
    const failures = [];
    let done = 0;
    sending = new AbortController();
    const { signal } = sending;
    upload.disabled = true;
    for (const [index, file] of all.entries()) {
        status.textContent = `Uploading ${index + 1} of ${all.length}: ${quoted(file.name)}`;
        try {
            // The server would refuse it too, but only after all of it was sent.
            if (taken.has(file.name))
                throw new api.Refused(409);
            await api.upload(parent, file, signal);
            done += 1;
        }
        catch (caught) {
            const error = signal.aborted ? new api.Refused(401) : caught;
            if (error instanceof api.Unsure) {
                failures.push(`The connection broke while ${quoted(file.name)} was sent. It may still arrive, so look into the folder before you try again.`);
                continue;
            }
            failures.push(`${quoted(file.name)} was not uploaded: ${reason(error)}`);
            if (!isSignedOut(error))
                continue;
            const others = all.slice(index + 1).map((other) => quoted(other.name));
            if (others.length > 0)
                failures.push(`Nor were ${others.join(", ")}.`);
            break;
        }
    }
    upload.disabled = false;
    // The browser took the focus away. Give it back, unless it is somewhere else by now.
    if (document.activeElement === document.body)
        upload.focus();
    const success = done === 1 ? "1 file uploaded." : `${done} files uploaded.`;
    if (signal.reason === SIGN_OUT)
        return;
    if (!signal.aborted)
        await show();
    status.textContent = [success, ...failures].join("\n");
}
loginForm.addEventListener("submit", async (event) => {
    event.preventDefault();
    // Every login adds a device, so pressing Enter twice must not add two.
    if (isSigningIn)
        return;
    isSigningIn = true;
    loginError.textContent = "";
    loginPassword.ariaInvalid = null;
    status.textContent = "Signing in…";
    try {
        await api.login(loginName.value, loginPassword.value);
    }
    catch (error) {
        status.textContent = "";
        if (isSignedOut(error))
            loginPassword.ariaInvalid = "true";
        loginError.textContent = isSignedOut(error)
            ? "The name or the password is wrong."
            : `You are not signed in: ${reason(error)}`;
        return;
    }
    finally {
        isSigningIn = false;
    }
    loginForm.reset();
    status.textContent = "";
    await show();
    heading.focus();
});
element("logout", HTMLButtonElement).addEventListener("click", async () => {
    try {
        await api.logout();
        sending.abort(SIGN_OUT);
        status.textContent = "";
        showLogin();
    }
    catch (error) {
        failed(error, "You are still signed in");
    }
});
// The browser would write its own words on the input, in its own language.
upload.addEventListener("click", () => chosen.click());
chosen.addEventListener("change", () => {
    const all = [...(chosen.files ?? [])];
    // So that the same file can be chosen again.
    chosen.value = "";
    void uploadAll(all);
});
addEventListener("hashchange", async () => {
    preview.close();
    status.textContent = "";
    // Another page of the same folder is here already.
    if (shown?.id === here().id)
        showPage();
    else
        await show();
    // A screen reader says where we are now.
    if (!files.hidden)
        heading.focus();
});
addEventListener("beforeunload", (event) => {
    if (upload.disabled)
        event.preventDefault();
});
element("close", HTMLButtonElement).addEventListener("click", () => preview.close());
preview.addEventListener("close", () => {
    reading.abort();
    URL.revokeObjectURL(previewImage.src);
    previewImage.removeAttribute("src");
    previewImage.hidden = true;
    previewText.textContent = "";
    previewText.hidden = true;
    previewName.textContent = "";
    download.removeAttribute("download");
    download.removeAttribute("href");
});
await show();
