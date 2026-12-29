// What the app and the server say to each other. The other side is crates/server/src/web.rs. All
// addresses are relative to the page, because it may live anywhere.

/** The id of the folder that has everything in it. */
export const ROOT = "0".repeat(32);

export interface Entry {
  id: string;
  name: string;
  folder: boolean;
  /** In bytes. Nothing if it is a folder. */
  size: number | null;
  /** In seconds since 1970, or nothing if the server does not know it. */
  changed: number | null;
  /** How many files are in a folder, on all levels. The server may not say it. */
  files?: number;
}

/** With the folder it is in, for a list of files from everywhere. */
export interface Found extends Entry {
  parent: string;
  /** The names on the way, its own included, separated by `/`. */
  path: string;
}

export interface Device {
  id: string;
  name: string;
  /** When the server last heard of it, in seconds since 1970. */
  seen: number | null;
  /** Whether it has confirmed the newest state. Nothing if the server cannot tell. */
  current: boolean | null;
}

export interface Folder {
  /** The way to it, itself included, without the root. */
  path: Entry[];
  entries: Entry[];
  /** What the server had at that moment. It refuses to change what somebody else has changed since. */
  seen: string;
}

export interface Version {
  version: number;
  size: number | null;
  changed: number | null;
  /** Nothing if it was restored, or if nobody knows. */
  device: string | null;
  current: boolean;
}

/** `seen` is that of a folder, for whoever restores something out of this list. */
export interface Versions {
  path: string;
  versions: Version[];
  seen: string;
}

export interface Trash {
  /** Every one of them, also those that went with a folder. */
  files: Deleted[];
  /** Each was deleted with all that was in it, the last one first. */
  folders: GoneFolder[];
  /** So many more are missing, because the list would be too long with them. */
  leftOut: number;
  seen: string;
}

export interface Deleted {
  /** Says which one, for `undelete`. */
  deletion: string;
  path: string;
  /** The one that was there last. */
  version: number;
  size: number | null;
  /** When it was deleted. */
  changed: number | null;
  device: string | null;
  /** Which one of `folders` it went with. */
  folder?: number;
}

export interface GoneFolder {
  /** Says which one, for `undelete`. */
  deletion: string;
  path: string;
  /** So many were in it, also deeper. */
  files: number;
  changed: number | null;
  device: string | null;
}

/** What has come back. */
export interface Restored {
  /** A new one. The old one is gone for good. */
  id: string;
  parent: string;
  name: string;
  path: string;
  /** So many folders above it were gone too, and are there again without what was in them. */
  made: number;
}

/** A folder as the sidebar needs it. */
export interface Branch {
  id: string;
  parent: string;
  name: string;
}

export interface Branches {
  folders: Branch[];
  /** There are more of them, further from the root. */
  cut: boolean;
}

/** One that is signed in as the same account. */
export interface Browser {
  id: string;
  name: string;
  /** In seconds since 1970. */
  seen: number | null;
  /** The one that asks. */
  current: boolean;
}

/** For people without an account, to a file or a folder. Its address is only known when it is made. */
export interface Link {
  id: string;
  /** Where the file or folder is now. Nothing if it was deleted. */
  path: string | null;
  hasPassword: boolean;
  /** In seconds since 1970. */
  ends: number;
}

/** What the page has in it already, so that its first frame needs no request. */
export interface Start {
  isDemo: boolean;
  /** Nobody is signed in without it. */
  account: string | undefined;
  root: Folder | undefined;
  branches: Branches | undefined;
  /** When this copy of the demo ends, in seconds since 1970. */
  until: number | null;
}

/** A new file or folder, or a new place for one. */
export interface Place {
  id: string;
  parent: string;
  name: string;
}

/** Where the bytes of an upload go: into a new file, or on top of one as its newest version. */
export type Target = Place | { id: string; seen: string };

/**
 * - `name`: the server does not take this name.
 * - `inside itself`: a folder should go into itself, or into one of its own.
 * - `taken`: something else has this name.
 * - `changed`: another device was faster. Nothing was done, because nobody has seen that here.
 * - `too many links`: the account cannot have another one.
 * - `gone`: it is not there any more.
 * - `over`: the copy of the demo is gone, and the page has to make a new one.
 * - `password`: the one that the account has now is wrong.
 * - `short`: the new password is.
 * - `code needed`: the password is right, but the account has a second factor.
 * - `code`: the one of the second factor is wrong, or somebody has used it before.
 * - `two codes`: there were so many wrong ones that only two in a row count now.
 * - `too often`: the server does not try any more passwords from here for ten minutes, or the demo has
 *   got too many requests.
 * - `busy`: so many files are being loaded, or so many sign in, that the server begins with no other one.
 * - `crowded`: the demo has no place for another visitor now.
 * - `full`: the disk of the server.
 * - `demo full`: one visitor of the demo may not have more.
 * - `offline`: no answer came. What was asked for may have been done all the same.
 * - `outdated`: this page is older than the server, which asks for more than it knows.
 * - `too many here`: too many from the same address use the demo.
 * - `server`: it could not do it, or it said something that nobody understands.
 */
export type Why =
  | "name"
  | "inside itself"
  | "taken"
  | "changed"
  | "too many links"
  | "gone"
  | "signed out"
  | "over"
  | "password"
  | "short"
  | "code needed"
  | "code"
  | "two codes"
  | "too often"
  | "too many here"
  | "busy"
  | "crowded"
  | "full"
  | "demo full"
  | "offline"
  | "outdated"
  | "server";

export class Failed extends Error {
  readonly why: Why;
  /** So many files have no content any more, so nothing has come back. */
  readonly missing: number;
  /** What is in the way. */
  readonly path: string | undefined;
  /** The number of the answer, if there was one. */
  readonly status: number | undefined;

  constructor(why: Why, cause?: unknown, { missing = 0, path, status }: Details = {}) {
    super(why, { cause });
    this.why = why;
    this.missing = missing;
    this.path = path;
    this.status = status;
  }
}

interface Details {
  missing?: number;
  path?: string | undefined;
  status?: number;
}

/**
 * For whom this window works, or nobody. All windows share one cookie, and another one can change it. So
 * every request says for whom it is, and the server does nothing if the cookie is of somebody else.
 */
export let account: string | undefined;
/** Another one for everybody who signs in here. */
let session = 0;
let signedOut = (_why: Why) => {};
/** In the demo nobody signs in, so nobody can have tried that too often. */
let isForVisitors = false;

/** In milliseconds. The clock of this computer may be wrong, and the server says with every answer how late it is. */
let ahead = 0;
/** The time of the server. */
export const now = () => Date.now() - ahead;

/** Nothing can be asked for any more until somebody is let in again. */
export const isOut = (why: Why | undefined) => why === "signed out" || why === "over";

export function workAs(name: string | undefined, isDemo = false): void {
  account = name;
  isForVisitors = isDemo;
  session += 1;
}

/** Where the files are. The page of a link has an address of its own, and they are right below that. */
let place = "web/";

/** For the page of a link. The server asks for the cookie of the link, and for no account. */
export function workAsVisitor(): void {
  place = "";
  workAs("");
}

/** What the link is for. From then on a cookie lets this browser in, so the token is in no address. */
export async function openLink(token: string, password?: string): Promise<Entry> {
  const answer = password === undefined ? send("open", { token }) : send("password", { token, password });
  return parseEntry(await jsonOf(await answer));
}

/** `callback` hears that this window is not let in any more, whatever has asked the server. */
export function onSignedOut(callback: (why: Why) => void): void {
  signedOut = callback;
}

/** The cookie with the token comes with the answer. No script can read it, this one included. */
export async function login(name: string, password: string, code: string): Promise<void> {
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
export function browserName(agent: string): string {
  const first = (names: [RegExp, string][]) => names.find(([pattern]) => pattern.test(agent))?.[1];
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

export async function logout(): Promise<void> {
  await ask("web/logout", { method: "POST" });
}

export async function folder(id: string, signal?: AbortSignal): Promise<Folder> {
  return parseFolder(await read(`${place}folder/${id}`, signal));
}

/** All versions of a file that is there, newest first, and the path under which they are kept. */
export async function versions(id: string, signal?: AbortSignal): Promise<Versions> {
  return parseVersions(await read(`web/versions/${id}`, signal));
}

/** What was deleted last comes first. */
export async function deleted(signal?: AbortSignal): Promise<Trash> {
  return parseDeleted(await read("web/deleted", signal));
}

/** The files that were changed last, newest first. */
export async function recent(signal?: AbortSignal): Promise<Found[]> {
  return list(Object(await read("web/recent", signal)).files).map(parseFound);
}

export async function search(text: string, signal?: AbortSignal): Promise<Found[]> {
  const url = `web/search?q=${encodeURIComponent(text)}`;
  return list(Object(await read(url, signal)).found).map(parseFound);
}

export async function devices(signal?: AbortSignal): Promise<Device[]> {
  return list(Object(await read("web/devices", signal)).devices).map((value) => {
    const { id, name, seen, current = null } = Object(value);
    if (typeof id !== "string" || typeof name !== "string" || (current !== null && typeof current !== "boolean")) {
      throw unknown();
    }
    return { id, name, seen: count(seen), current };
  });
}

export async function folders(signal?: AbortSignal): Promise<Branches> {
  return parseBranches(await read("web/folders", signal));
}

export async function browsers(signal?: AbortSignal): Promise<Browser[]> {
  return list(Object(await read("web/browsers", signal)).browsers).map((value) => {
    const { id, name, seen, current } = Object(value);
    if (typeof id !== "string" || typeof name !== "string" || typeof current !== "boolean") throw unknown();
    return { id, name, seen: count(seen), current };
  });
}

/** One of a list, or all others in it. */
export type Which = { id: string } | { others: true };

/** They get nothing any more from then on. The server wants the password, so that no thief can do it. */
export async function signOutBrowser(which: Which, password: string): Promise<void> {
  await send("web/browsers/out", { ...which, password });
}

export async function signOutDevice(which: Which, password: string): Promise<void> {
  await send("web/devices/out", { ...which, password });
}

/** All other browsers are signed out by that, and with `devices` also all devices that sync. */
export async function changePassword(old: string, fresh: string, devices: boolean, code: string): Promise<void> {
  await send("web/password", { old, new: fresh, devices, code });
}

/** Nothing of it counts before `turnOnSecondFactor`. */
export interface NewFactor {
  key: string;
  /** Of the picture for the camera of a phone: how many squares it is wide, and the path of the dark ones. */
  size: number;
  path: string;
}

/** If it is on, only how many codes for an emergency are left, and how many wrong ones came with the password today. */
export type Factor = NewFactor | { codes: number; wrong: number };

export async function secondFactor(password: string): Promise<Factor> {
  const { codes, wrong, key, size, path } = Object(await jsonOf(await send("web/second-factor", { password })));
  if (typeof codes === "number") return { codes, wrong: Number(wrong) || 0 };
  if (typeof key !== "string" || typeof size !== "number" || typeof path !== "string") throw unknown();
  return { key, size, path };
}

/** The answer has the codes for an emergency, which the server never says again. */
export async function turnOnSecondFactor(password: string, key: string, code: string): Promise<string[]> {
  return codesOf(await send("web/second-factor/on", { password, key, code }));
}

/** Those from before are worth nothing then. */
export async function renewCodes(password: string, code: string): Promise<string[]> {
  return codesOf(await send("web/second-factor/codes", { password, code }));
}

export async function turnOffSecondFactor(password: string, code: string): Promise<void> {
  await send("web/second-factor/off", { password, code });
}

async function codesOf(answer: Response): Promise<string[]> {
  return list(Object(await jsonOf(answer)).codes).map(String);
}

/** Those that still work, the one that ends first before the others. */
export async function links(signal?: AbortSignal): Promise<Link[]> {
  return list(Object(await read("web/shares", signal)).links).map((value) => {
    const { id, path, password, ends } = Object(value);
    if (typeof id !== "string" || typeof password !== "boolean" || typeof ends !== "number") throw unknown();
    return { id, path: text(path), hasPassword: password, ends };
  });
}

/** The server keeps no copy of the token, so nobody can see it again. */
export async function makeLink(item: string, days: number, password: string): Promise<{ id: string; token: string }> {
  const body = { id: item, days, ...(password && { password }) };
  const { id, token } = Object(await jsonOf(await send("web/share", body)));
  if (typeof id !== "string" || typeof token !== "string") throw unknown();
  return { id, token };
}

export async function endLink(id: string): Promise<void> {
  await send("web/share/end", { id });
}

export async function createFolder(place: Place): Promise<void> {
  await send("web/create", place);
}

/** Gives a file or a folder another name, another folder, or both. */
export async function move(place: Place, seen: string): Promise<void> {
  await send("web/move", { ...place, seen });
}

/** A folder goes with all that is in it. The answer says which deletion that was, for `undelete`. */
export async function remove(id: string, seen: string): Promise<string> {
  const { deletion } = Object(await jsonOf(await send("web/delete", { id, seen })));
  if (typeof deletion !== "string") throw unknown();
  return deletion;
}

/**
 * Brings back all that went with it, or nothing: into the same folder as before, whatever its name is now.
 * Never replaces anything. The same request twice brings it back once.
 */
export async function undelete(deletion: string, name?: string): Promise<Restored> {
  const value = await jsonOf(await send("web/undelete", { deletion, ...(name === undefined ? {} : { name }) }));
  const { id, parent, name: now, path, made } = Object(value);
  if (!isId(id) || !isId(parent) || typeof now !== "string" || typeof path !== "string") throw unknown();
  return { id, parent, name: now, path, made: count(made) ?? 0 };
}

/** Also replaces what is at `path` now, as its newest version. */
export async function restore(path: string, version: number, seen: string): Promise<void> {
  await send("web/restore", { path, version, seen });
}

export function fileUrl(id: string, version?: number): string {
  return `${place}file/${id}${version === undefined ? "" : `?version=${version}`}`;
}

/** With so many bytes, everybody can tell what kind of file it is. A PDF has the most time for that. */
export const HEAD = 1024;

/** The first bytes of a file, and whether that is all of it. The first few say how many. */
export async function start(
  url: string,
  limitOf: (head: Uint8Array) => number,
  signal: AbortSignal,
): Promise<{ bytes: Uint8Array<ArrayBuffer>; whole: boolean }> {
  const answer = await ask(url, { signal });
  const parts: Uint8Array<ArrayBuffer>[] = [];
  let length = 0;
  let limit: number | undefined;
  const join = async () => new Uint8Array(await new Blob(parts).arrayBuffer());
  const reader = answer.body?.getReader();
  try {
    while (reader && length <= (limit ?? HEAD)) {
      const { done, value } = await reader.read();
      if (done) break;
      parts.push(value);
      length += value.length;
      if (length >= HEAD) limit ??= limitOf(await join());
    }
  } catch (error) {
    signal.throwIfAborted();
    throw new Failed("offline", error);
  }
  const bytes = await join();
  limit ??= limitOf(bytes);
  if (length > limit) await reader?.cancel();
  return { bytes: bytes.subarray(0, limit), whole: length <= limit };
}

/** Says which part of a file some bytes are. */
export interface Part {
  /** A new id, the same for all of them. */
  upload: string;
  /** How many bytes come before it. */
  start: number;
  /** That of the whole file. */
  size: number;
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
export function upload(
  target: Target,
  bytes: Blob,
  signal: AbortSignal,
  progress?: (sent: number) => void,
  part?: Part,
): Promise<number> {
  return new Promise((resolve, reject) => {
    signal.throwIfAborted();
    const url = new URL(part ? "web/part" : "web/upload", location.href).href;
    const request = new XMLHttpRequest();
    const stop = () => request.abort();
    const begin = performance.now();
    request.open("POST", url);
    request.timeout = STILL;
    for (const [name, value] of Object.entries(sender())) request.setRequestHeader(name, value);
    request.setRequestHeader("lagune-file", ascii(target));
    if (part) request.setRequestHeader("lagune-part", JSON.stringify(part));
    request.upload.onprogress = ({ loaded }) => {
      request.timeout = performance.now() - begin + STILL;
      progress?.(loaded);
    };
    request.onload = () => {
      // Behind a redirect, something else has answered, and the file is nowhere.
      if (request.responseURL !== url) reject(new Failed("offline"));
      else if (request.status !== 200) {
        // The server has kept nothing of it, unless it is a proxy that says so. Whoever is signed out by this
        // counts what is missing at once.
        if (request.status < 500) progress?.(0);
        reject(refusal(request.status, request.responseText));
      } else if (!part) resolve(bytes.size);
      else {
        try {
          resolve(parseArrived(JSON.parse(request.responseText)));
        } catch (error) {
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

export function parseArrived(value: unknown): number {
  const arrived = count(Object(value).arrived);
  if (arrived === null) throw unknown();
  return arrived;
}

/** The server forgets the parts that it has. Also while the page closes. */
export async function endParts(upload: string): Promise<void> {
  await send("web/part/end", { upload }, true);
}

/** A header can only have ASCII. */
export function ascii(target: Target): string {
  return JSON.stringify(target).replace(
    /[^\x20-\x7e]/g,
    (unit) => `\\u${unit.charCodeAt(0).toString(16).padStart(4, "0")}`,
  );
}

/** The page may be older than the server, if it has been open for long. */
export function parseFolder(value: unknown): Folder {
  const { path, entries } = Object(value);
  return { path: list(path).map(parseEntry), entries: list(entries).map(parseEntry), seen: seenOf(value) };
}

export function parseBranches(value: unknown): Branches {
  const { folders, cut = false } = Object(value);
  const parsed = list(folders).map((value) => {
    const { id, parent, name } = Object(value);
    if (!isId(id) || !isId(parent) || typeof name !== "string") throw unknown();
    return { id, parent, name };
  });
  return { folders: parsed, cut: cut === true };
}

/** Whatever is missing or strange in it is asked for later, or the sign-in comes. */
export function parseStart(json: string): Start {
  const part = <T>(value: unknown, parse: (value: unknown) => T): T | undefined => {
    try {
      return value === null || value === undefined ? undefined : parse(value);
    } catch {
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

function seenOf(value: unknown): string {
  const { seen = "" } = Object(value);
  if (typeof seen !== "string") throw unknown();
  return seen;
}

function parseEntry(value: unknown): Entry {
  const { id, name, folder, size, changed, files } = Object(value);
  if (!isId(id) || typeof name !== "string" || typeof folder !== "boolean") throw unknown();
  const entry = { id, name, folder, size: count(size), changed: count(changed) };
  const inside = count(files);
  return inside === null ? entry : { ...entry, files: inside };
}

function parseFound(value: unknown): Found {
  const { parent, path } = Object(value);
  if (!isId(parent) || typeof path !== "string") throw unknown();
  return { ...parseEntry(value), parent, path };
}

export function parseVersions(value: unknown): Versions {
  const { path, versions } = Object(value);
  if (typeof path !== "string") throw unknown();
  return {
    path,
    seen: seenOf(value),
    versions: list(versions).map((value) => {
      const { version, size, changed, device, current } = Object(value);
      if (!Number.isSafeInteger(version) || typeof current !== "boolean") throw unknown();
      const known = { size: count(size), changed: count(changed), device: text(device) };
      return { version, ...known, current };
    }),
  };
}

export function parseDeleted(value: unknown): Trash {
  const folders = list(Object(value).folders).map((value) => {
    const { deletion, path, files, changed, device } = Object(value);
    if (typeof deletion !== "string" || typeof path !== "string") throw unknown();
    return { deletion, path, files: count(files) ?? 0, changed: count(changed), device: text(device) };
  });
  const files = list(Object(value).files).map((value) => {
    const { deletion, path, version, size, changed, device, folder } = Object(value);
    if (typeof deletion !== "string" || typeof path !== "string" || !Number.isSafeInteger(version)) throw unknown();
    const file = { deletion, path, version, size: count(size), changed: count(changed), device: text(device) };
    if (folder === undefined) return file;
    // Otherwise nobody would find it.
    if (typeof folder !== "number" || !folders[folder]) throw unknown();
    return { ...file, folder };
  });
  return { files, folders, leftOut: count(Object(value).left_out) ?? 0, seen: seenOf(value) };
}

function list(value: unknown): unknown[] {
  if (!Array.isArray(value)) throw unknown();
  return value;
}

function count(value: unknown): number | null {
  if (value === undefined || value === null) return null;
  if (typeof value !== "number" || !Number.isFinite(value) || value < 0) throw unknown();
  return value;
}

function text(value: unknown): string | null {
  if (value === undefined || value === null) return null;
  if (typeof value !== "string") throw unknown();
  return value;
}

function unknown(): Failed {
  return new Failed("server");
}

export function isId(value: unknown): value is string {
  return typeof value === "string" && /^[0-9a-f]{32}$/.test(value);
}

export function newId(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
}

async function send(url: string, body: object, keepalive = false): Promise<Response> {
  const headers = { "content-type": "application/json" };
  return ask(url, { method: "POST", headers, body: JSON.stringify(body), keepalive });
}

async function read(url: string, signal: AbortSignal | undefined): Promise<unknown> {
  return jsonOf(await ask(url, signal ? { signal } : {}), signal);
}

async function jsonOf(answer: Response, signal?: AbortSignal): Promise<unknown> {
  const from = session;
  let json: string;
  try {
    json = await answer.text();
  } catch (error) {
    signal?.throwIfAborted();
    throw new Failed("offline", error);
  }
  await stillIn(from);
  try {
    return JSON.parse(json);
  } catch (error) {
    throw new Failed("server", error);
  }
}

interface Question extends RequestInit {
  headers?: Record<string, string>;
}

async function ask(url: string, request: Question): Promise<Response> {
  const from = session;
  let answer: Response;
  let body = "";
  try {
    answer = await fetch(url, { ...request, headers: { ...request.headers, ...sender() }, redirect: "error" });
    const date = Date.parse(answer.headers.get("date") ?? "");
    if (!Number.isNaN(date)) ahead = Date.now() - date;
    if (!answer.ok) body = await answer.text().catch(() => "");
  } catch (error) {
    request.signal?.throwIfAborted();
    await stillIn(from);
    throw new Failed("offline", error);
  }
  request.signal?.throwIfAborted();
  await stillIn(from);
  if (!answer.ok) throw refusal(answer.status, body);
  return answer;
}

/** A header can only have ASCII. */
function sender(): Record<string, string> {
  return account === undefined ? {} : { "lagune-account": encodeURIComponent(account) };
}

/** Never comes back if another session has begun here. Its user must not hear of what the last one did. */
async function stillIn(from: number): Promise<void> {
  if (session !== from) await new Promise(() => {});
}

function refusal(status: number, body: string): Failed {
  const why = whyOf(status, body, isForVisitors);
  // Without an account it is only a wrong password.
  if (isOut(why) && account !== undefined) signedOut(why);
  try {
    const { missing, path } = Object(JSON.parse(body));
    const inTheWay = typeof path === "string" ? path : undefined;
    return new Failed(why, undefined, { missing: count(missing) ?? 0, path: inTheWay, status });
  } catch {
    // Most of them say no more than that.
    return new Failed(why, undefined, { status });
  }
}

export function whyOf(status: number, body: string, isDemo = false): Why {
  switch (status) {
    case 400:
      if (/"short"/.test(body)) return "short";
      return /"itself"/.test(body) ? "inside itself" : "name";
    // Nobody is signed in, or somebody else.
    case 401:
      return /"demo_over"/.test(body) ? "over" : "signed out";
    case 403:
      if (/"two_codes"/.test(body)) return "two codes";
      if (/"code"/.test(body)) return "code";
      return /"password"/.test(body) ? "password" : "server";
    case 404:
      return "gone";
    case 409:
      if (/"links"/.test(body)) return "too many links";
      return /"changed"/.test(body) ? "changed" : "taken";
    case 422:
      return /"code_needed"/.test(body) ? "code needed" : "outdated";
    case 429:
      return isDemo ? "too many here" : "too often";
    case 503:
      if (/"demo_busy"/.test(body)) return "crowded";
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
