// Names and files can be from somebody who wants to attack whoever looks at them. So they only ever
// become text, or an image without scripts. The rules in crates/server/src/web.rs let the browser
// refuse everything else, should there be a mistake here.
import * as api from "./api.js";
const TEXT_LIMIT = 1024 * 1024;
const IMAGE_LIMIT = 32 * 1024 * 1024;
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
/** Some characters change the order of the others, so `exe.png` could be a program. */
function visible(name) {
    return name.replace(/[\p{Cc}\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]/gu, "\ufffd");
}
function here() {
    const id = location.hash.slice(1);
    return api.isId(id) ? id : api.ROOT;
}
/** Shows the folder that the address names. */
async function show() {
    looking.abort();
    looking = new AbortController();
    const { signal } = looking;
    try {
        const folder = await api.folder(here(), signal);
        if (!signal.aborted)
            showFolder(folder);
    }
    catch (error) {
        if (!signal.aborted)
            failed(error, "This folder cannot be shown");
    }
}
function showFolder(folder) {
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
    const sorted = folder.entries.toSorted((a, b) => Number(b.folder) - Number(a.folder) || compare(a.name, b.name));
    entries.replaceChildren(...sorted.map(row));
    entries.hidden = sorted.length === 0;
    empty.hidden = sorted.length > 0;
    login.hidden = true;
    files.hidden = false;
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
    download.download = entry.name;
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
        if (error instanceof api.Refused && error.status === 401)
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
/** Also shows the login again if the browser was logged out meanwhile. */
function failed(error, what) {
    if (error instanceof api.Refused && error.status === 401) {
        showLogin();
    }
    else {
        status.textContent = `${what}: ${reason(error)}`;
    }
}
function reason(error) {
    if (!(error instanceof api.Refused))
        return "there is no connection to the server.";
    switch (error.status) {
        case 400:
            return "the server does not accept this name.";
        case 404:
            return "it does not exist any more.";
        case 409:
            return "there is something with this name already. Nothing was replaced.";
        default:
            return "the server has a problem.";
    }
}
function showLogin() {
    files.hidden = true;
    entries.replaceChildren();
    path.replaceChildren();
    login.hidden = false;
    document.title = "Sign in – Cloud";
    loginName.focus();
}
async function uploadAll(all) {
    const parent = here();
    const failures = [];
    let done = 0;
    upload.disabled = true;
    for (const file of all) {
        status.textContent = `Uploading ${done + failures.length + 1} of ${all.length}: ${visible(file.name)}`;
        try {
            await api.upload(parent, file);
            done += 1;
        }
        catch (error) {
            failures.push(`${visible(file.name)} was not uploaded: ${reason(error)}`);
            if (error instanceof api.Refused && error.status === 401)
                break;
        }
    }
    upload.disabled = false;
    // So that the same file can be chosen again.
    chosen.value = "";
    // The browser took the focus away. Give it back, unless it is somewhere else by now.
    if (document.activeElement === document.body)
        upload.focus();
    const success = done === 1 ? "1 file uploaded." : `${done} files uploaded.`;
    await show();
    status.textContent = [success, ...failures].join("\n");
}
loginForm.addEventListener("submit", async (event) => {
    event.preventDefault();
    loginError.textContent = "";
    try {
        await api.login(loginName.value, loginPassword.value);
    }
    catch (error) {
        const isWrong = error instanceof api.Refused && error.status === 401;
        loginError.textContent = isWrong
            ? "The name or the password is wrong."
            : `You are not signed in: ${reason(error)}`;
        return;
    }
    loginForm.reset();
    status.textContent = "";
    await show();
    heading.focus();
});
element("logout", HTMLButtonElement).addEventListener("click", async () => {
    try {
        await api.logout();
        status.textContent = "";
        showLogin();
    }
    catch (error) {
        failed(error, "You are still signed in");
    }
});
// The browser would write its own words on the input, in its own language.
upload.addEventListener("click", () => chosen.click());
chosen.addEventListener("change", () => void uploadAll([...(chosen.files ?? [])]));
addEventListener("hashchange", async () => {
    preview.close();
    status.textContent = "";
    await show();
    // A screen reader says where we are now.
    if (!files.hidden)
        heading.focus();
});
element("close", HTMLButtonElement).addEventListener("click", () => preview.close());
preview.addEventListener("close", () => {
    reading.abort();
    URL.revokeObjectURL(previewImage.src);
    previewImage.removeAttribute("src");
    previewImage.hidden = true;
    previewText.textContent = "";
    previewText.hidden = true;
});
await show();
