// What the app and the server say to each other. The other side is crates/server/src/web.rs.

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
  files: Deleted[];
  /** So many more are missing, because their path is too long for the list. */
  leftOut: number;
  seen: string;
}

export interface Deleted {
  path: string;
  /** The one that was there last. */
  version: number;
  size: number | null;
  changed: number | null;
  device: string | null;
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
 * - `name`: the server does not take this name, or a folder should go into itself.
 * - `taken`: something else has this name.
 * - `changed`: another device was faster. Nothing was done, because nobody has seen that here.
 * - `gone`: it is not there any more.
 * - `too often`: the server does not try any more passwords from here for ten minutes.
 * - `busy`: so many files are being loaded that the server begins with no other one.
 * - `full`: the disk of the server.
 * - `offline`: no answer came. What was asked for may have been done all the same.
 * - `outdated`: this page is older than the server, which asks for more than it knows.
 * - `server`: it could not do it, or it said something that nobody understands.
 */
export type Why =
  | "name"
  | "taken"
  | "changed"
  | "gone"
  | "signed out"
  | "too often"
  | "busy"
  | "full"
  | "offline"
  | "outdated"
  | "server";

export class Failed extends Error {
  readonly why: Why;

  constructor(why: Why, cause?: unknown) {
    super(why, { cause });
    this.why = why;
  }
}

/**
 * For whom this window works, or nobody. All windows share one cookie, and another one can change it. So
 * every request says for whom it is, and the server does nothing if the cookie is of somebody else.
 */
export let account: string | undefined;
/** Another one for everybody who signs in here. */
let session = 0;
let signedOut = () => {};

export function workAs(name: string | undefined): void {
  account = name;
  session += 1;
}

/** `callback` hears that this window is not signed in any more, whatever has asked the server. */
export function onSignedOut(callback: () => void): void {
  signedOut = callback;
}

/** The cookie with the token comes with the answer. No script can read it, this one included. */
export async function login(name: string, password: string): Promise<void> {
  // Every login is a device of its own. With the time, its user knows which one to lock out.
  const now = new Date();
  const local = new Date(now.getTime() - now.getTimezoneOffset() * 60_000).toISOString();
  const device = `Web browser, ${local.slice(0, 16).replace("T", " ")}`;
  await send("/web/login", { name, password, device });
  workAs(name);
}

export async function logout(): Promise<void> {
  await ask("/web/logout", { method: "POST" });
}

export async function folder(id: string, signal?: AbortSignal): Promise<Folder> {
  return parseFolder(await read(`/web/folder/${id}`, signal));
}

/** All versions of a file that is there, newest first, and the path under which they are kept. */
export async function versions(id: string, signal?: AbortSignal): Promise<Versions> {
  return parseVersions(await read(`/web/versions/${id}`, signal));
}

/** What was deleted last comes first. */
export async function deleted(signal?: AbortSignal): Promise<Trash> {
  return parseDeleted(await read("/web/deleted", signal));
}

/** The files that were changed last, newest first. */
export async function recent(signal?: AbortSignal): Promise<Found[]> {
  return list(Object(await read("/web/recent", signal)).files).map(parseFound);
}

export async function search(text: string, signal?: AbortSignal): Promise<Found[]> {
  const url = `/web/search?q=${encodeURIComponent(text)}`;
  return list(Object(await read(url, signal)).found).map(parseFound);
}

export async function devices(signal?: AbortSignal): Promise<Device[]> {
  return list(Object(await read("/web/devices", signal)).devices).map((value) => {
    const { name, seen, current = null } = Object(value);
    if (typeof name !== "string" || (current !== null && typeof current !== "boolean")) {
      throw unknown();
    }
    return { name, seen: count(seen), current };
  });
}

export async function createFolder(place: Place): Promise<void> {
  await send("/web/create", place);
}

/** Gives a file or a folder another name, another folder, or both. */
export async function move(place: Place, seen: string): Promise<void> {
  await send("/web/move", { ...place, seen });
}

/** A folder goes with all that is in it. */
export async function remove(id: string, seen: string): Promise<void> {
  await send("/web/delete", { id, seen });
}

/** Also replaces what is at `path` now, as its newest version. */
export async function restore(path: string, version: number, seen: string): Promise<void> {
  await send("/web/restore", { path, version, seen });
}

export function fileUrl(id: string, version?: number): string {
  return `/web/file/${id}${version === undefined ? "" : `?version=${version}`}`;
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

/**
 * Never replaces anything that its user has not seen. With the same target it can be sent again, also
 * if the first try has arrived. Only this old way tells how much was sent; `fetch` does not.
 */
export function upload(
  target: Target,
  file: Blob,
  signal: AbortSignal,
  progress?: (sent: number) => void,
): Promise<void> {
  return new Promise((resolve, reject) => {
    signal.throwIfAborted();
    const url = new URL("/web/upload", location.href).href;
    const request = new XMLHttpRequest();
    const stop = () => request.abort();
    request.open("POST", url);
    for (const [name, value] of Object.entries(sender())) request.setRequestHeader(name, value);
    request.setRequestHeader("lagune-file", ascii(target));
    request.upload.onprogress = ({ loaded }) => progress?.(loaded);
    request.onload = () => {
      // Behind a redirect, something else has answered, and the file is nowhere.
      if (request.responseURL !== url) reject(new Failed("offline"));
      else if (request.status === 200) resolve();
      else {
        // The server has kept nothing of it.
        progress?.(0);
        reject(refusal(request.status, request.responseText));
      }
    };
    request.onerror = () => reject(new Failed("offline"));
    request.onabort = () => reject(signal.reason);
    request.onloadend = () => signal.removeEventListener("abort", stop);
    signal.addEventListener("abort", stop);
    request.send(file);
  });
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
  const files = list(Object(value).files).map((value) => {
    const { path, version, size, changed, device } = Object(value);
    if (typeof path !== "string" || !Number.isSafeInteger(version)) throw unknown();
    return { path, version, size: count(size), changed: count(changed), device: text(device) };
  });
  return { files, leftOut: count(Object(value).left_out) ?? 0, seen: seenOf(value) };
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

async function send(url: string, body: object): Promise<void> {
  const headers = { "content-type": "application/json" };
  await ask(url, { method: "POST", headers, body: JSON.stringify(body) });
}

async function read(url: string, signal: AbortSignal | undefined): Promise<unknown> {
  const from = session;
  const answer = await ask(url, signal ? { signal } : {});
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
  const why = whyOf(status, body);
  // Without an account it is only a wrong password.
  if (why === "signed out" && account !== undefined) signedOut();
  return new Failed(why);
}

export function whyOf(status: number, body: string): Why {
  switch (status) {
    case 400:
      // The app does not offer that, so another device has just moved one of the two.
      return /"itself"/.test(body) ? "changed" : "name";
    // Nobody is, or somebody else.
    case 401:
      return "signed out";
    case 404:
      return "gone";
    case 409:
      return /"changed"/.test(body) ? "changed" : "taken";
    case 422:
      return "outdated";
    case 429:
      return "too often";
    case 503:
      return /"busy"/.test(body) ? "busy" : "offline";
    // A proxy says that it has got no answer, with the one above too.
    case 502:
    case 504:
      return "offline";
    case 507:
      return "full";
    default:
      return "server";
  }
}
