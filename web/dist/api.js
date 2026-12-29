// What the app and the server say to each other. The other side is crates/server/src/web.rs. All
// addresses are relative to the page, because it may live anywhere.
/** The id of the folder that has everything in it. */
export const ROOT = "0".repeat(32);
export class Failed extends Error {
    why;
    /** So many files have no content any more, so nothing has come back. */
    missing;
    /** What is in the way. */
    path;
    /** The number of the answer, if there was one. */
    status;
    constructor(why, cause, { missing = 0, path, status } = {}) {
        super(why, { cause });
        this.why = why;
        this.missing = missing;
        this.path = path;
        this.status = status;
    }
}
/**
 * For whom this window works, or nobody. All windows share one cookie, and another one can change it. So
 * every request says for whom it is, and the server does nothing if the cookie is of somebody else.
 */
export let account;
/** Another one for everybody who signs in here. */
let session = 0;
let signedOut = (_why) => { };
/** In the demo nobody signs in, so nobody can have tried that too often. */
let isForVisitors = false;
/** In milliseconds. The clock of this computer may be wrong, and the server says with every answer how late it is. */
let ahead = 0;
/** The time of the server. */
export const now = () => Date.now() - ahead;
/** Nothing can be asked for any more until somebody is let in again. */
export const isOut = (why) => why === "signed out" || why === "over";
export function workAs(name, isDemo = false) {
    account = name;
    isForVisitors = isDemo;
    session += 1;
}
/** Where the files are. The page of a link has an address of its own, and they are right below that. */
let place = "web/";
/** For the page of a link. The server asks for the cookie of the link, and for no account. */
export function workAsVisitor() {
    place = "";
    workAs("");
}
/** What the link is for. From then on a cookie lets this browser in, so the token is in no address. */
export async function openLink(token, password) {
    const answer = password === undefined ? send("open", { token }) : send("password", { token, password });
    return parseEntry(await jsonOf(await answer));
}
/** `callback` hears that this window is not let in any more, whatever has asked the server. */
export function onSignedOut(callback) {
    signedOut = callback;
}
/** The cookie with the token comes with the answer. No script can read it, this one included. */
export async function login(name, password, code) {
    // Every login is a device of its own. With the time, its user knows which one to lock out.
    const now = new Date();
    const local = new Date(now.getTime() - now.getTimezoneOffset() * 60_000).toISOString();
    const device = ["Web browser", browserName(navigator.userAgent), local.slice(0, 16).replace("T", " ")];
    // On the home screen of an iPhone, the app is closed again and again, and with it goes what is only for a session.
    const stays = matchMedia("(display-mode: standalone)").matches;
    await send("web/login", { name, password, code, stays, device: device.filter((part) => part).join(", ") });
    workAs(name);
}
/** `Chrome, macOS`, or less if it is not one of the known ones. Only so that its user knows it again. */
export function browserName(agent) {
    const first = (names) => names.find(([pattern]) => pattern.test(agent))?.[1];
    // Most of them say that they are Safari and Chrome too.
    const browser = first([
        [/Edg/, "Edge"],
        [/OPR\//, "Opera"],
        [/Firefox|FxiOS/, "Firefox"],
        [/Chrome|CriOS/, "Chrome"],
        [/Safari/, "Safari"],
    ]);
    const system = first([
        [/iPhone/, "iPhone"],
        [/iPad/, "iPad"],
        [/Android/, "Android"],
        [/Mac OS X/, "macOS"],
        [/Windows/, "Windows"],
        [/Linux/, "Linux"],
    ]);
    return [browser, system].filter((part) => part).join(", ");
}
export async function logout() {
    await ask("web/logout", { method: "POST" });
}
export async function folder(id, signal) {
    return parseFolder(await read(`${place}folder/${id}`, signal));
}
/** All versions of a file that is there, newest first, and the path under which they are kept. */
export async function versions(id, signal) {
    return parseVersions(await read(`web/versions/${id}`, signal));
}
/** What was deleted last comes first. */
export async function deleted(signal) {
    return parseDeleted(await read("web/deleted", signal));
}
/** The files that were changed last, newest first. */
export async function recent(signal) {
    return list(Object(await read("web/recent", signal)).files).map(parseFound);
}
export async function search(text, signal) {
    const url = `web/search?q=${encodeURIComponent(text)}`;
    return list(Object(await read(url, signal)).found).map(parseFound);
}
export async function devices(signal) {
    return list(Object(await read("web/devices", signal)).devices).map((value) => {
        const { id, name, seen, current = null } = Object(value);
        if (typeof id !== "string" || typeof name !== "string" || (current !== null && typeof current !== "boolean")) {
            throw unknown();
        }
        return { id, name, seen: count(seen), current };
    });
}
export async function folders(signal) {
    return parseBranches(await read("web/folders", signal));
}
export async function browsers(signal) {
    return list(Object(await read("web/browsers", signal)).browsers).map((value) => {
        const { id, name, seen, current } = Object(value);
        if (typeof id !== "string" || typeof name !== "string" || typeof current !== "boolean")
            throw unknown();
        return { id, name, seen: count(seen), current };
    });
}
/** They get nothing any more from then on. The server wants the password, so that no thief can do it. */
export async function signOutBrowser(which, password) {
    await send("web/browsers/out", { ...which, password });
}
export async function signOutDevice(which, password) {
    await send("web/devices/out", { ...which, password });
}
/** All other browsers are signed out by that, and with `devices` also all devices that sync. */
export async function changePassword(old, fresh, devices, code) {
    await send("web/password", { old, new: fresh, devices, code });
}
export async function secondFactor(password) {
    const { codes, wrong, key, size, path } = Object(await jsonOf(await send("web/second-factor", { password })));
    if (typeof codes === "number")
        return { codes, wrong: Number(wrong) || 0 };
    if (typeof key !== "string" || typeof size !== "number" || typeof path !== "string")
        throw unknown();
    return { key, size, path };
}
/** The answer has the codes for an emergency, which the server never says again. */
export async function turnOnSecondFactor(password, key, code) {
    return codesOf(await send("web/second-factor/on", { password, key, code }));
}
/** Those from before are worth nothing then. */
export async function renewCodes(password, code) {
    return codesOf(await send("web/second-factor/codes", { password, code }));
}
export async function turnOffSecondFactor(password, code) {
    await send("web/second-factor/off", { password, code });
}
async function codesOf(answer) {
    return list(Object(await jsonOf(answer)).codes).map(String);
}
/** Those that still work, the one that ends first before the others. */
export async function links(signal) {
    return list(Object(await read("web/shares", signal)).links).map((value) => {
        const { id, path, password, ends } = Object(value);
        if (typeof id !== "string" || typeof password !== "boolean" || typeof ends !== "number")
            throw unknown();
        return { id, path: text(path), hasPassword: password, ends };
    });
}
/** The server keeps no copy of the token, so nobody can see it again. */
export async function makeLink(item, days, password) {
    const body = { id: item, days, ...(password && { password }) };
    const { id, token } = Object(await jsonOf(await send("web/share", body)));
    if (typeof id !== "string" || typeof token !== "string")
        throw unknown();
    return { id, token };
}
export async function endLink(id) {
    await send("web/share/end", { id });
}
export async function createFolder(place) {
    await send("web/create", place);
}
/** Gives a file or a folder another name, another folder, or both. */
export async function move(place, seen) {
    await send("web/move", { ...place, seen });
}
/** A folder goes with all that is in it. The answer says which deletion that was, for `undelete`. */
export async function remove(id, seen) {
    const { deletion } = Object(await jsonOf(await send("web/delete", { id, seen })));
    if (typeof deletion !== "string")
        throw unknown();
    return deletion;
}
/**
 * Brings back all that went with it, or nothing: into the same folder as before, whatever its name is now.
 * Never replaces anything. The same request twice brings it back once.
 */
export async function undelete(deletion, name) {
    const value = await jsonOf(await send("web/undelete", { deletion, ...(name === undefined ? {} : { name }) }));
    const { id, parent, name: now, path, made } = Object(value);
    if (!isId(id) || !isId(parent) || typeof now !== "string" || typeof path !== "string")
        throw unknown();
    return { id, parent, name: now, path, made: count(made) ?? 0 };
}
/** Also replaces what is at `path` now, as its newest version. */
export async function restore(path, version, seen) {
    await send("web/restore", { path, version, seen });
}
export function fileUrl(id, version) {
    return `${place}file/${id}${version === undefined ? "" : `?version=${version}`}`;
}
/** With so many bytes, everybody can tell what kind of file it is. A PDF has the most time for that. */
export const HEAD = 1024;
/** The first bytes of a file, and whether that is all of it. The first few say how many. */
export async function start(url, limitOf, signal) {
    const answer = await ask(url, { signal });
    const parts = [];
    let length = 0;
    let limit;
    const join = async () => new Uint8Array(await new Blob(parts).arrayBuffer());
    const reader = answer.body?.getReader();
    try {
        while (reader && length <= (limit ?? HEAD)) {
            const { done, value } = await reader.read();
            if (done)
                break;
            parts.push(value);
            length += value.length;
            if (length >= HEAD)
                limit ??= limitOf(await join());
        }
    }
    catch (error) {
        signal.throwIfAborted();
        throw new Failed("offline", error);
    }
    const bytes = await join();
    limit ??= limitOf(bytes);
    if (length > limit)
        await reader?.cancel();
    return { bytes: bytes.subarray(0, limit), whole: length <= limit };
}
/**
 * In milliseconds. If no byte leaves for so long and no answer comes, the connection is gone, also if the
 * browser has not noticed. The server may need longer for the end of a very large file, but then the app only
 * asks again.
 */
const STILL = 5 * 60_000;
/**
 * Sends a whole file, or a `part` of it. Says how much of the file has arrived, and there the next part
 * begins: the server may keep less than it got. When it has all of them, the file is where it should be.
 *
 * Never replaces anything that its user has not seen. With the same target it can be sent again, also
 * if the first try has arrived. Only this old way tells how much was sent; `fetch` does not.
 */
export function upload(target, bytes, signal, progress, part) {
    return new Promise((resolve, reject) => {
        signal.throwIfAborted();
        const url = new URL(part ? "web/part" : "web/upload", location.href).href;
        const request = new XMLHttpRequest();
        const stop = () => request.abort();
        const begin = performance.now();
        request.open("POST", url);
        request.timeout = STILL;
        for (const [name, value] of Object.entries(sender()))
            request.setRequestHeader(name, value);
        request.setRequestHeader("lagune-file", ascii(target));
        if (part)
            request.setRequestHeader("lagune-part", JSON.stringify(part));
        request.upload.onprogress = ({ loaded }) => {
            request.timeout = performance.now() - begin + STILL;
            progress?.(loaded);
        };
        request.onload = () => {
            // Behind a redirect, something else has answered, and the file is nowhere.
            if (request.responseURL !== url)
                reject(new Failed("offline"));
            else if (request.status !== 200) {
                // The server has kept nothing of it, unless it is a proxy that says so. Whoever is signed out by this
                // counts what is missing at once.
                if (request.status < 500)
                    progress?.(0);
                reject(refusal(request.status, request.responseText));
            }
            else if (!part)
                resolve(bytes.size);
            else {
                try {
                    resolve(parseArrived(JSON.parse(request.responseText)));
                }
                catch (error) {
                    reject(new Failed("server", error));
                }
            }
        };
        request.onerror = request.ontimeout = () => reject(new Failed("offline"));
        request.onabort = () => reject(signal.reason);
        request.onloadend = () => signal.removeEventListener("abort", stop);
        signal.addEventListener("abort", stop);
        request.send(bytes);
    });
}
export function parseArrived(value) {
    const arrived = count(Object(value).arrived);
    if (arrived === null)
        throw unknown();
    return arrived;
}
/** The server forgets the parts that it has. Also while the page closes. */
export async function endParts(upload) {
    await send("web/part/end", { upload }, true);
}
/** A header can only have ASCII. */
export function ascii(target) {
    return JSON.stringify(target).replace(/[^\x20-\x7e]/g, (unit) => `\\u${unit.charCodeAt(0).toString(16).padStart(4, "0")}`);
}
/** The page may be older than the server, if it has been open for long. */
export function parseFolder(value) {
    const { path, entries } = Object(value);
    return { path: list(path).map(parseEntry), entries: list(entries).map(parseEntry), seen: seenOf(value) };
}
export function parseBranches(value) {
    const { folders, cut = false } = Object(value);
    const parsed = list(folders).map((value) => {
        const { id, parent, name } = Object(value);
        if (!isId(id) || !isId(parent) || typeof name !== "string")
            throw unknown();
        return { id, parent, name };
    });
    return { folders: parsed, cut: cut === true };
}
/** Whatever is missing or strange in it is asked for later, or the sign-in comes. */
export function parseStart(json) {
    const part = (value, parse) => {
        try {
            return value === null || value === undefined ? undefined : parse(value);
        }
        catch {
            return undefined;
        }
    };
    const { demo, account, root, folders, until } = Object(part(json, (text) => JSON.parse(String(text))));
    return {
        isDemo: demo === true,
        account: typeof account === "string" ? account : demo === true ? "demo" : undefined,
        root: part(root, parseFolder),
        branches: part(folders, parseBranches),
        until: part(until, count) ?? null,
    };
}
function seenOf(value) {
    const { seen = "" } = Object(value);
    if (typeof seen !== "string")
        throw unknown();
    return seen;
}
function parseEntry(value) {
    const { id, name, folder, size, changed, files } = Object(value);
    if (!isId(id) || typeof name !== "string" || typeof folder !== "boolean")
        throw unknown();
    const entry = { id, name, folder, size: count(size), changed: count(changed) };
    const inside = count(files);
    return inside === null ? entry : { ...entry, files: inside };
}
function parseFound(value) {
    const { parent, path } = Object(value);
    if (!isId(parent) || typeof path !== "string")
        throw unknown();
    return { ...parseEntry(value), parent, path };
}
export function parseVersions(value) {
    const { path, versions } = Object(value);
    if (typeof path !== "string")
        throw unknown();
    return {
        path,
        seen: seenOf(value),
        versions: list(versions).map((value) => {
            const { version, size, changed, device, current } = Object(value);
            if (!Number.isSafeInteger(version) || typeof current !== "boolean")
                throw unknown();
            const known = { size: count(size), changed: count(changed), device: text(device) };
            return { version, ...known, current };
        }),
    };
}
export function parseDeleted(value) {
    const folders = list(Object(value).folders).map((value) => {
        const { deletion, path, files, changed, device } = Object(value);
        if (typeof deletion !== "string" || typeof path !== "string")
            throw unknown();
        return { deletion, path, files: count(files) ?? 0, changed: count(changed), device: text(device) };
    });
    const files = list(Object(value).files).map((value) => {
        const { deletion, path, version, size, changed, device, folder } = Object(value);
        if (typeof deletion !== "string" || typeof path !== "string" || !Number.isSafeInteger(version))
            throw unknown();
        const file = { deletion, path, version, size: count(size), changed: count(changed), device: text(device) };
        if (folder === undefined)
            return file;
        // Otherwise nobody would find it.
        if (typeof folder !== "number" || !folders[folder])
            throw unknown();
        return { ...file, folder };
    });
    return { files, folders, leftOut: count(Object(value).left_out) ?? 0, seen: seenOf(value) };
}
function list(value) {
    if (!Array.isArray(value))
        throw unknown();
    return value;
}
function count(value) {
    if (value === undefined || value === null)
        return null;
    if (typeof value !== "number" || !Number.isFinite(value) || value < 0)
        throw unknown();
    return value;
}
function text(value) {
    if (value === undefined || value === null)
        return null;
    if (typeof value !== "string")
        throw unknown();
    return value;
}
function unknown() {
    return new Failed("server");
}
export function isId(value) {
    return typeof value === "string" && /^[0-9a-f]{32}$/.test(value);
}
export function newId() {
    const bytes = crypto.getRandomValues(new Uint8Array(16));
    return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
}
async function send(url, body, keepalive = false) {
    const headers = { "content-type": "application/json" };
    return ask(url, { method: "POST", headers, body: JSON.stringify(body), keepalive });
}
async function read(url, signal) {
    return jsonOf(await ask(url, signal ? { signal } : {}), signal);
}
async function jsonOf(answer, signal) {
    const from = session;
    let json;
    try {
        json = await answer.text();
    }
    catch (error) {
        signal?.throwIfAborted();
        throw new Failed("offline", error);
    }
    await stillIn(from);
    try {
        return JSON.parse(json);
    }
    catch (error) {
        throw new Failed("server", error);
    }
}
async function ask(url, request) {
    const from = session;
    let answer;
    let body = "";
    try {
        answer = await fetch(url, { ...request, headers: { ...request.headers, ...sender() }, redirect: "error" });
        const date = Date.parse(answer.headers.get("date") ?? "");
        if (!Number.isNaN(date))
            ahead = Date.now() - date;
        if (!answer.ok)
            body = await answer.text().catch(() => "");
    }
    catch (error) {
        request.signal?.throwIfAborted();
        await stillIn(from);
        throw new Failed("offline", error);
    }
    request.signal?.throwIfAborted();
    await stillIn(from);
    if (!answer.ok)
        throw refusal(answer.status, body);
    return answer;
}
/** A header can only have ASCII. */
function sender() {
    return account === undefined ? {} : { "lagune-account": encodeURIComponent(account) };
}
/** Never comes back if another session has begun here. Its user must not hear of what the last one did. */
async function stillIn(from) {
    if (session !== from)
        await new Promise(() => { });
}
function refusal(status, body) {
    const why = whyOf(status, body, isForVisitors);
    // Without an account it is only a wrong password.
    if (isOut(why) && account !== undefined)
        signedOut(why);
    try {
        const { missing, path } = Object(JSON.parse(body));
        const inTheWay = typeof path === "string" ? path : undefined;
        return new Failed(why, undefined, { missing: count(missing) ?? 0, path: inTheWay, status });
    }
    catch {
        // Most of them say no more than that.
        return new Failed(why, undefined, { status });
    }
}
export function whyOf(status, body, isDemo = false) {
    switch (status) {
        case 400:
            if (/"short"/.test(body))
                return "short";
            return /"itself"/.test(body) ? "inside itself" : "name";
        // Nobody is signed in, or somebody else.
        case 401:
            return /"demo_over"/.test(body) ? "over" : "signed out";
        case 403:
            if (/"two_codes"/.test(body))
                return "two codes";
            if (/"code"/.test(body))
                return "code";
            return /"password"/.test(body) ? "password" : "server";
        case 404:
            return "gone";
        case 409:
            if (/"links"/.test(body))
                return "too many links";
            return /"changed"/.test(body) ? "changed" : "taken";
        case 422:
            return /"code_needed"/.test(body) ? "code needed" : "outdated";
        case 429:
            return isDemo ? "too many here" : "too often";
        case 503:
            if (/"demo_busy"/.test(body))
                return "crowded";
            return /"busy"/.test(body) ? "busy" : "offline";
        // A proxy says that it has got no answer, or that it took too long, with the one above too.
        case 408:
        case 502:
        case 504:
            return "offline";
        case 507:
            return /"demo_full"/.test(body) ? "demo full" : "full";
        default:
            // Cloudflare says all of these if it does not reach the server.
            return status >= 520 && status <= 530 ? "offline" : "server";
    }
}
