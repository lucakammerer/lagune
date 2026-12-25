// What the app and the server say to each other. The other side is crates/server/src/web.rs.

/** The id of the folder that has everything in it. */
export const ROOT = "0".repeat(32);

export interface Entry {
  id: string;
  name: string;
  folder: boolean;
}

export interface Folder {
  /** The way to it, itself included, without the root. */
  path: Entry[];
  entries: Entry[];
}

/** The server answered, but did not do it. */
export class Refused extends Error {
  readonly status: number;

  constructor(status: number) {
    super(`The server answered ${status}`);
    this.status = status;
  }
}

/** The connection broke, and nobody knows on which side of the answer. */
export class Unsure extends Error {}

/** The cookie with the token comes with the answer. No script can read it, this one included. */
export async function login(name: string, password: string): Promise<void> {
  const headers = { "content-type": "application/json" };
  // Every login is a device of its own. With the time, its user knows which one to lock out.
  const now = new Date();
  const local = new Date(now.getTime() - now.getTimezoneOffset() * 60_000).toISOString();
  const device = `Web browser, ${local.slice(0, 16).replace("T", " ")}`;
  const body = JSON.stringify({ name, password, device });
  await ask("/web/login", { method: "POST", headers, body });
}

export async function logout(): Promise<void> {
  await ask("/web/logout", { method: "POST" });
}

export async function folder(id: string, signal: AbortSignal): Promise<Folder> {
  return parseFolder(await (await ask(`/web/folder/${id}`, { signal })).json());
}

export function fileUrl(id: string): string {
  return `/web/file/${id}`;
}

/** The first bytes of a file, and whether that is all of it. */
export async function start(
  id: string,
  limit: number,
  signal: AbortSignal,
): Promise<{ bytes: Uint8Array<ArrayBuffer>; whole: boolean }> {
  const answer = await ask(fileUrl(id), { signal });
  const parts: Uint8Array<ArrayBuffer>[] = [];
  let length = 0;
  const reader = answer.body?.getReader();
  while (reader && length <= limit) {
    const { done, value } = await reader.read();
    if (done) break;
    parts.push(value);
    length += value.length;
  }
  if (length > limit) await reader?.cancel();
  const bytes = new Uint8Array(await new Blob(parts).arrayBuffer());
  return { bytes: bytes.subarray(0, limit), whole: length <= limit };
}

/** Never replaces anything: if the name is taken, the server refuses with 409. */
export async function upload(parent: string, file: File, signal: AbortSignal): Promise<void> {
  const id = newId();
  const headers = { "cloud-file": place(id, parent, file.name) };
  try {
    await ask("/web/upload", { method: "POST", headers, body: file, signal });
  } catch (error) {
    if (error instanceof Refused && error.status < 500) throw error;
    // Maybe only the answer was lost. The id is new, so nobody else has made a file with it.
    if (await isThere(parent, id, signal)) return;
    // 500 is from our server, but others may be from a proxy that did not want to wait for it.
    throw error instanceof Refused && error.status === 500 ? error : new Unsure();
  }
}

async function isThere(parent: string, id: string, signal: AbortSignal): Promise<boolean> {
  try {
    return (await folder(parent, signal)).entries.some((entry) => entry.id === id);
  } catch {
    return false;
  }
}

/** Where an uploaded file goes. A header can only have ASCII. */
export function place(id: string, parent: string, name: string): string {
  return JSON.stringify({ id, parent, name }).replace(
    /[^\x20-\x7e]/g,
    (unit) => `\\u${unit.charCodeAt(0).toString(16).padStart(4, "0")}`,
  );
}

/** The app may be older than the server, if it has been open for long. */
export function parseFolder(value: unknown): Folder {
  const { path, entries } = Object(value);
  return { path: parseEntries(path), entries: parseEntries(entries) };
}

function parseEntries(value: unknown): Entry[] {
  if (!Array.isArray(value)) throw new Error("The server said something unknown");
  return value.map((entry: unknown) => {
    const { id, name, folder } = Object(entry);
    if (!isId(id) || typeof name !== "string" || typeof folder !== "boolean") {
      throw new Error("The server said something unknown");
    }
    return { id, name, folder };
  });
}

export function isId(value: unknown): value is string {
  return typeof value === "string" && /^[0-9a-f]{32}$/.test(value);
}

function newId(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
}

async function ask(url: string, request: RequestInit): Promise<Response> {
  const answer = await fetch(url, { ...request, redirect: "error" });
  if (!answer.ok) throw new Refused(answer.status);
  return answer;
}
