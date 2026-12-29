// A small server that answers the app like the real one, refusals included, for tests that change
// something. contract.test.ts asks it and the real one the same things, so that it stays honest.

import { createHmac, randomBytes } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import type { AddressInfo } from "node:net";

export const ROOT = "0".repeat(32);
export const PASSWORD = "Ä long password";
/** The server takes no shorter ones, in characters. */
const SHORTEST = 12;

/** As in crates/server/src/web.rs. */
const POLICY =
  "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self' blob:; " +
  "manifest-src 'self'; frame-src blob:; base-uri 'none'; form-action 'none'; " +
  "require-trusted-types-for 'script'; trusted-types 'none'; frame-ancestors";
export const PAGE_POLICY = `${POLICY} 'none'`;
const DEMO_POLICY = `${POLICY} 'self'`;
const SITE_POLICY =
  "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; frame-src 'self'; base-uri 'none'; " +
  "form-action 'none'; frame-ancestors 'none'; require-trusted-types-for 'script'; trusted-types 'none'";
const FILE_POLICY = "default-src 'none'; frame-ancestors 'none'; sandbox";

const TYPES: Record<string, string> = {
  css: "text/css",
  html: "text/html",
  ico: "image/x-icon",
  jpg: "image/jpeg",
  js: "text/javascript",
  png: "image/png",
  svg: "image/svg+xml",
  webmanifest: "application/manifest+json",
  webp: "image/webp",
};

const WEB = new URL("../", import.meta.url);

/** Which of the files of the app has this name after `app/`, and what it is. */
function ownFile(name: string): { file: URL; type: string } | undefined {
  const type = TYPES[name.split(".").at(-1) ?? ""];
  if (!type || !/^[\w.-]+$/.test(name)) return undefined;
  const folder = name.endsWith(".js") ? "dist/" : name.endsWith(".css") ? "" : "icons/";
  const file = new URL(folder + name, WEB);
  return existsSync(file) ? { file, type } : undefined;
}

/** The same for the website, which is around the demo. */
function siteFile(path: string, site: URL): { file: URL; type: string } | undefined {
  const [, inside] = /^(?:\/site)?\/([\w-]+\.[\w.-]+)$/.exec(path) ?? [];
  const [, page = "index"] = /^\/([a-z]*)$/.exec(path) ?? (inside ? [] : [undefined, "?"]);
  const file = new URL(inside ?? `${page || "index"}.html`, site);
  const type = TYPES[file.pathname.split(".").at(-1) ?? ""];
  return type && existsSync(file) ? { file, type } : undefined;
}

export const NAME = readFileSync(new URL("../name.txt", import.meta.url), "utf8").trim();

interface Node {
  id: string;
  parent: string;
  name: string;
  /** Nothing for a folder. */
  bytes: Buffer | undefined;
  changed: number;
}

/** What an entry of the journal has done: how it is afterwards, or nothing if it was deleted. */
interface Entry {
  number: number;
  device: string | null;
  id: string;
  now: Node | undefined;
  /** Whether these bytes are new. */
  isVersion: boolean;
  time: number;
}

/** All that went at once. The first one is what somebody has deleted. */
interface Deletion {
  deletion: string;
  device: string | null;
  nodes: Node[];
  /** Each of them has a deletion of its own too, by its id. */
  own: Map<string, string>;
  /** The number of the last version of each file. */
  versions: Map<string, number>;
  path: string;
  time: number;
}

class Refusal {
  readonly status: number;
  readonly error: string | undefined;
  /** What else the answer says. */
  readonly more: object;

  constructor(status: number, error?: string, more: object = {}) {
    this.status = status;
    this.error = error;
    this.more = more;
  }
}

const seconds = () => Math.floor(Date.now() / 1000);

type Tree = Map<string, Node>;

/** The files of one account. */
export class Files {
  tree: Tree = new Map();
  journal: Entry[] = [];
  deletions: Deletion[] = [];
  /** What was deleted, as it was then. */
  readonly #gone: Tree = new Map();
  /** The folder that has come back, or was made anew, for one that was deleted. */
  readonly #now = new Map<string, string>();
  /** What came back, by its deletion. */
  readonly #back = new Map<string, string>();

  /** Any device can do this, also one without a browser. */
  put(device: string | null, node: Omit<Node, "changed">, isVersion = true): void {
    const now = { ...node, changed: Math.floor(Date.now() / 1000) };
    if (!isVersion) now.changed = this.tree.get(node.id)?.changed ?? now.changed;
    this.tree.set(node.id, now);
    const number = this.journal.length + 1;
    this.journal.push({ number, device, id: node.id, now, isVersion: isVersion && !!node.bytes, time: seconds() });
  }

  /** Says which deletion that was. */
  delete(device: string | null, id: string): string {
    const nodes: Node[] = [this.get(id)];
    for (const { id } of nodes) nodes.push(...[...this.tree.values()].filter(({ parent }) => parent === id));
    const versions = new Map(this.journal.filter(({ isVersion }) => isVersion).map(({ id, number }) => [id, number]));
    const path = this.path(id);
    const own = new Map<string, string>();
    for (const node of nodes.toReversed()) {
      const number = this.journal.length + 1;
      this.tree.delete(node.id);
      this.#gone.set(node.id, node);
      own.set(node.id, `${number}-9f`);
      this.journal.push({ number, device, id: node.id, now: undefined, isVersion: false, time: seconds() });
    }
    const deletion = own.get(id) ?? "";
    this.deletions.push({ deletion, device, nodes, own, versions, path, time: seconds() });
    return deletion;
  }

  /** All of it, or nothing. A file that went with its folder can also come back alone. */
  undelete(which: string, name?: string, parent?: string): object {
    const gone = this.deletions.find(({ own }) => [...own.values()].includes(which));
    const first = gone?.nodes.find(({ id }) => gone.own.get(id) === which);
    // The server was restored from a backup, and has never heard of it.
    if (!gone || !first) throw new Refusal(409, "changed");
    const nodes = gone.deletion === which ? gone.nodes : [first];
    let made = 0;
    const answer = () => {
      const { id, parent, name } = this.get(this.#back.get(which));
      const files = nodes.filter(({ bytes }) => bytes).length;
      return { id, parent, name, path: this.path(id), files, made };
    };
    if (this.#back.has(which)) return answer();
    const missing: Node[] = [];
    let into = parent ?? first.parent;
    if (parent !== undefined) this.folder(parent);
    while (into !== ROOT && !this.tree.has(into)) {
      const now = this.#now.get(into);
      const folder = this.#gone.get(into);
      if (now === undefined && folder) missing.unshift(folder);
      into = now ?? folder?.parent ?? ROOT;
    }
    while (missing[0]) {
      const there = this.at(into, missing[0].name);
      if (there?.bytes) throw new Refusal(409, "taken", { path: this.path(there.id) });
      if (!there) break;
      into = there.id;
      missing.shift();
    }
    const now = name ?? first.name;
    const other = missing.length > 0 ? undefined : this.at(into, now);
    if (other) throw new Refusal(409, "taken", { path: this.path(other.id) });
    this.place(into, now);
    for (const { id: before, name } of missing) {
      const id = newId();
      this.put(null, { id, parent: into, name, bytes: undefined });
      this.#now.set(before, id);
      into = id;
      made += 1;
    }
    const ids = new Map(nodes.map(({ id }) => [id, newId()]));
    for (const { id, parent, name, bytes, changed } of nodes) {
      const place = id === first.id ? { parent: into, name: now } : { parent: ids.get(parent) ?? "", name };
      this.put(null, { id: ids.get(id) ?? "", ...place, bytes });
      // It is as old as it was.
      this.get(ids.get(id)).changed = changed;
      if (!bytes) this.#now.set(id, ids.get(id) ?? "");
    }
    this.#back.set(which, ids.get(first.id) ?? "");
    return answer();
  }

  get(id: unknown): Node {
    const node = this.tree.get(String(id));
    if (!node) throw new Refusal(404);
    return node;
  }

  folder(id: unknown): void {
    if (id !== ROOT && this.get(id).bytes) throw new Refusal(404);
  }

  at(parent: string, name: string, tree = this.tree): Node | undefined {
    return [...tree.values()].find((node) => node.parent === parent && node.name === name);
  }

  place(parent: unknown, name: unknown, id?: string): { parent: string; name: string } {
    if (typeof name !== "string" || typeof parent !== "string") throw new Refusal(400);
    const isWrong = name === "" || name === "." || name === ".." || /[/\0]/.test(name);
    if (isWrong || Buffer.byteLength(name) > 255) throw new Refusal(400, "name");
    if (/^\.git$/i.test(name) || (parent === ROOT && name === ".cloud-unfinished")) {
      throw new Refusal(400, "name");
    }
    this.folder(parent);
    const other = this.at(parent, name);
    if (other && other.id !== id) throw new Refusal(409, "taken");
    return { parent, name };
  }

  isInside(id: string, folder: string): boolean {
    for (let at = this.tree.get(id); at; at = this.tree.get(at.parent)) {
      if (at.id === folder) return true;
    }
    return false;
  }

  /** Refuses if somebody else has changed one of `ids` after `seen`. */
  unchanged(device: string, seen: unknown, ids: Set<string>, folder?: string): void {
    if (typeof seen !== "string") throw new Refusal(422);
    if (!/^\d+$/.test(seen)) throw new Refusal(409, "changed");
    const isSame = this.journal.slice(Number(seen)).every((entry) => {
      const isIn = ids.has(entry.id) || (folder && entry.now?.parent === folder);
      return entry.device === device || !isIn;
    });
    if (!isSame) throw new Refusal(409, "changed");
  }

  /** The names on the way, from the outside in. */
  way(id: string, tree = this.tree): Node[] {
    const way: Node[] = [];
    for (let at = tree.get(id); at; at = tree.get(at.parent)) way.unshift(at);
    return way;
  }

  /** Every version of every file that was ever at `path`, until it left. */
  versions(path: string): (Entry & { now: Node })[] {
    const tree: Tree = new Map();
    const last = new Map<string, number>();
    for (const { id, now, number } of this.journal) {
      if (now) tree.set(id, now);
      else tree.delete(id);
      for (const [id, node] of tree) if (node.bytes && this.path(id, tree) === path) last.set(id, number);
    }
    return this.journal
      .filter((entry): entry is Entry & { now: Node } => entry.isVersion && !!entry.now)
      .filter((entry) => entry.number <= (last.get(entry.id) ?? 0))
      .reverse();
  }

  path(id: string, tree = this.tree): string {
    return this.way(id, tree)
      .map(({ name }) => name)
      .join("/");
  }

  deleted(): { files: object[]; folders: object[] } {
    const tree: Tree = new Map();
    const files = new Map<string, { path: string; bytes: Buffer; version: number } & Record<string, unknown>>();
    let last: Entry | undefined;
    const versions = new Map<string, Entry>();
    for (const entry of this.journal) {
      if (entry.isVersion) versions.set(entry.id, entry);
      last = versions.get(entry.id);
      const old = tree.get(entry.id);
      if (entry.now) {
        tree.set(entry.id, entry.now);
        files.delete(entry.id);
      } else if (old) {
        const path = this.path(entry.id, tree);
        tree.delete(entry.id);
        if (!old.bytes || !last) continue;
        const about = { version: last.number, size: old.bytes.length, changed: entry.time, device: last.device };
        files.set(entry.id, { path, bytes: old.bytes, ...about });
      }
    }
    const all: ({ version: number; folder?: number } & Record<string, unknown>)[] = [];
    const folders: object[] = [];
    // The same again is left out, also if it is there now.
    const known = [...tree.values()].map(({ id, bytes }) => ({ path: this.path(id), bytes }));
    for (const { nodes, own, versions, deletion, path, device, time } of this.deletions.toReversed()) {
      if (this.#back.has(deletion)) continue;
      const inside = nodes.filter(({ bytes }) => bytes);
      const left = inside.flatMap(({ id }) => {
        const file = files.get(id);
        const deletion = own.get(id) ?? "";
        if (!file || this.#back.has(deletion)) return [];
        const { bytes, ...said } = file;
        if (known.some((one) => one.path === file.path && one.bytes?.equals(bytes))) return [];
        known.push({ path: file.path, bytes });
        return [{ ...said, deletion }];
      });
      const isFolder = !nodes[0]?.bytes && (inside.length === 0 || left.length > 0);
      all.push(...left.map((file) => (isFolder ? { ...file, folder: folders.length } : file)));
      if (!isFolder) continue;
      const size = inside.reduce((sum, { bytes }) => sum + (bytes?.length ?? 0), 0);
      folders.push({ deletion, path, files: inside.length, size, changed: time, device });
    }
    return { files: all, folders };
  }

  restore(device: string, path: string, number: number, seen: unknown): string {
    if (typeof seen !== "string") throw new Refusal(422);
    const version = this.versions(path).find((entry) => entry.number === number);
    if (!version?.now.bytes) throw new Refusal(404);
    const { bytes } = version.now;
    const names = path.split("/");
    const name = names.pop() ?? "";
    let parent = ROOT;
    for (const folder of names) {
      const there = this.at(parent, folder);
      if (there?.bytes) throw new Refusal(404);
      const id = there?.id ?? newId();
      if (!there) this.put(null, { id, parent, name: folder, bytes: undefined });
      parent = id;
    }
    const there = this.at(parent, name);
    if (there && !there.bytes) throw new Refusal(409, "taken");
    if (there?.bytes?.equals(bytes)) return there.id;
    if (there) this.unchanged(device, seen, new Set([there.id]));
    const id = there?.id ?? newId();
    this.put(null, { id, parent, name, bytes });
    return id;
  }
}

const MIB = 1024 * 1024;

export function newId(): string {
  return randomBytes(16).toString("hex");
}

const LETTERS = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/** What an app on a phone shows for this key, or what it shows so many steps of 30 seconds `later`. */
export function codeOf(key: string, later = 0): string {
  const bits = [...key].map((letter) => LETTERS.indexOf(letter).toString(2).padStart(5, "0")).join("");
  const step = Buffer.alloc(8);
  step.writeBigInt64BE(BigInt(stepNow() + later));
  const secret = Buffer.from((bits.match(/.{8}/g) ?? []).map((byte) => Number.parseInt(byte, 2)));
  const hash = createHmac("sha1", secret).update(step).digest();
  const number = hash.readUInt32BE((hash.at(-1) ?? 0) & 15) & 0x7fffffff;
  return String(number % 1_000_000).padStart(6, "0");
}

/** Waits until there is time enough to use the code before the one of now too. */
export async function early(): Promise<void> {
  while (Date.now() % 30_000 > 15_000) await new Promise((resolve) => setTimeout(resolve, 200));
}

const stepNow = () => Math.floor(Date.now() / 30_000);

const lettersOf = (length: number) => Array.from(randomBytes(length), (byte) => LETTERS[byte % 32]).join("");

const newCodes = () => Array.from({ length: 10 }, () => (lettersOf(16).match(/.{4}/g) ?? []).join("-"));

interface Account {
  files: Files;
  password: string;
  /** The step of the last code, the codes for an emergency that are left, and how many wrong ones there were. */
  factor?: { key: string; latest: number; codes: string[]; wrong: number } | undefined;
}

interface Session {
  id: string;
  name: string;
  files: Files;
  device: string;
  seen: number;
}

/** To one file or folder, for people without an account. */
interface Link {
  owner: string;
  files: Files;
  item: string;
  token: string;
  /** What the cookie for it has to be. */
  pass: string;
  password: string | undefined;
  ends: number;
}

export interface Server {
  url: string;
  ada: Files;
  bob: Files;
  /** Method, path and status of every answer, also if it was lost. */
  log: string[];
  /** The next changes never arrive, or their answers do not: one letter for each, `b` or `a`. */
  lose: string;
  /** To every change, for example that the disk is full, and what the server says about that. */
  answer: number | undefined;
  why: string | undefined;
  /** Of the demo: the copy of this visitor is gone. */
  isOver: boolean;
  /** How long a visit of the demo is, in seconds. */
  life: number;
  /** Every request is sent on to this page, as something in front of the server may do. */
  elsewhere: string | undefined;
  /** Too many downloads are open. */
  isBusy: boolean;
  /** So many deleted files are missing in the list. */
  leftOut: number;
  devices: { name: string; seen: number | null; current: boolean | null }[];
  /** What the page has in it, so that its first frame needs no request. */
  hasStart: boolean;
  /** Of the page `/bare`. */
  policy: string;
  /** No upload is read to its end before that. */
  hold: Promise<void> | undefined;
  /** No file that came in parts is there before that. The real server reads all of it again. */
  end: Promise<void> | undefined;
  /** Changes are done at once, but nobody hears of it before that. */
  late: Promise<void> | undefined;
  revokeAll(): void;
  close(): void;
}

interface Options {
  /** The app is at `/demo/`, without signing in, and the files are those of `ada`. The website is at `/`. */
  isDemo?: boolean;
  port?: number;
  /** Where the website lies, with a slash at the end. */
  site?: URL;
}

export async function start({ isDemo = false, port = 0, site = new URL("site/", WEB) }: Options = {}): Promise<Server> {
  const accounts = new Map<string, Account>([
    ["ada", { files: new Files(), password: PASSWORD }],
    ["bob", { files: new Files(), password: PASSWORD }],
  ]);
  const sessions = new Map<string, Session>();
  const links = new Map<string, Link>();
  const filesOf = (name: string) => accounts.get(name)?.files ?? new Files();
  const base = isDemo ? "/demo/" : "/";
  let signedIn = 0;

  const upload = (files: Files, device: string, headers: IncomingMessage["headers"], bytes: Buffer) => {
    const { id, parent, name, seen } = json(String(headers["lagune-file"]));
    if (seen !== undefined) {
      const node = files.get(id);
      if (!node.bytes) throw new Refusal(404);
      // The same twice changes nothing.
      if (node.bytes.equals(bytes)) return;
      files.unchanged(device, seen, new Set([node.id]));
      files.put(device, { ...node, bytes });
      return;
    }
    if (typeof id !== "string" || !/^[0-9a-f]{32}$/.test(id)) throw new Refusal(400);
    const old = files.tree.get(id);
    if (old?.parent === parent && old?.name === name && old?.bytes?.equals(bytes)) return;
    const place = files.place(parent, name);
    if (old) throw new Refusal(409, "taken");
    files.put(device, { id, ...place, bytes });
  };

  /** Of files that come in parts, by the cookie and what the browser calls the upload. */
  const partials = new Map<string, { bytes: Buffer; isDone: boolean; end?: Promise<void> | undefined }>();

  const part = async (session: Session, key: string, headers: IncomingMessage["headers"], bytes: Buffer) => {
    const { files, device } = session;
    const { id, parent, name, seen } = json(String(headers["lagune-file"]));
    const { start, size } = json(String(headers["lagune-part"]));
    if (typeof start !== "number" || typeof size !== "number") throw new Refusal(400);
    const partial = partials.get(key) ?? { bytes: Buffer.of(), isDone: false };
    partials.set(key, partial);
    // One after the other, whoever has hung up meanwhile.
    await partial.end;
    if (partial.isDone) return { arrived: size };
    // Before anything of it counts. If it is as large as what is there, it may be the same.
    const there = [...files.tree.values()].find((node) => node.parent === parent && node.name === name);
    if (seen !== undefined) files.get(id);
    else if (there?.bytes?.length !== size) files.place(parent, name);
    if (start === partial.bytes.length) {
      const all = Buffer.concat([partial.bytes, bytes]);
      // The real one keeps whole chunks, wherever they end.
      partial.bytes = all.subarray(0, all.length < size ? all.length - (all.length % MIB) : size);
    }
    if (partial.bytes.length === size) {
      partial.end = server.end;
      await server.end;
      upload(files, device, headers, partial.bytes);
      partial.isDone = true;
    }
    return { arrived: partial.bytes.length };
  };

  const change = (files: Files, device: string, what: string, body: Record<string, unknown>) => {
    if (what === "create") {
      const id = String(body["id"]);
      const old = files.tree.get(id);
      if (old && !old.bytes && old.parent === body["parent"] && old.name === body["name"]) return {};
      const place = files.place(body["parent"], body["name"]);
      if (old) throw new Refusal(409, "taken");
      files.put(device, { id, ...place, bytes: undefined });
    } else if (what === "move") {
      const node = files.get(body["id"]);
      if (node.parent === body["parent"] && node.name === body["name"]) return {};
      files.unchanged(device, body["seen"], new Set([node.id]));
      if (files.isInside(String(body["parent"]), node.id)) throw new Refusal(400, "itself");
      const place = files.place(body["parent"], body["name"], node.id);
      files.put(device, { ...node, ...place }, false);
    } else if (what === "delete") {
      const before = files.deletions.findLast(({ nodes: [first], device: other }) => first?.id === body["id"] && other === device);
      if (before && !files.tree.has(String(body["id"]))) return { deletion: before.deletion };
      const { id } = files.get(body["id"]);
      const inside = [...files.tree.keys()].filter((other) => files.isInside(other, id));
      // Also what was in it at that time and is somewhere else now.
      const then: Tree = new Map();
      for (const entry of files.journal.slice(0, Number(body["seen"]))) {
        if (entry.now) then.set(entry.id, entry.now);
        else then.delete(entry.id);
      }
      const old = [...then.keys()].filter((other) =>
        files.way(other, then).some((above) => above.id === id),
      );
      files.unchanged(device, body["seen"], new Set([...inside, ...old]), id);
      return { deletion: files.delete(device, id) };
    } else if (what === "undelete") {
      const text = (value: unknown) => (value === undefined ? undefined : String(value));
      return files.undelete(String(body["deletion"]), text(body["name"]), text(body["parent"]));
    } else if (what === "restore") {
      return { id: files.restore(device, String(body["path"]), Number(body["version"]), body["seen"]) };
    } else {
      throw new Refusal(404);
    }
    return {};
  };

  const look = (files: Files, what: string, id: string, query: URLSearchParams): object | Buffer => {
    const entry = ({ id, name, bytes, changed }: Node) => {
      const own = { id, name, folder: !bytes, size: bytes?.length ?? null, changed };
      if (bytes) return own;
      const inside = [...files.tree.values()].filter(
        (node) => node.bytes && files.isInside(node.id, id),
      );
      return { ...own, files: inside.length };
    };
    const version = query.get("version");
    const seen = String(files.journal.length);
    const text = query.get("q") ?? "";
    if (what === "folder") {
      files.folder(id);
      const entries = [...files.tree.values()].filter((node) => node.parent === id);
      return { path: files.way(id).map(entry), entries: entries.map(entry), seen };
    }
    if (what === "folders") {
      // Those that are the nearest to the root first, and only so many.
      const ids = [ROOT];
      for (const at of ids) {
        for (const node of files.tree.values()) if (node.parent === at && !node.bytes) ids.push(node.id);
      }
      const folders = ids.slice(1, 1001).map((id) => {
        const { parent, name } = files.get(id);
        return { id, parent, name };
      });
      return { folders, cut: ids.length > 1001 };
    }
    if (what === "deleted") {
      return { ...files.deleted(), seen, ...(server.leftOut > 0 ? { left_out: server.leftOut } : {}) };
    }
    if (what === "file" && server.isBusy) throw new Refusal(503, "busy");
    const found = (node: Node) => ({ ...entry(node), parent: node.parent, path: files.path(node.id) });
    if (what === "recent") {
      const all = [...files.tree.values()].filter(({ bytes }) => bytes);
      return { files: all.toSorted((a, b) => b.changed - a.changed).slice(0, 50).map(found) };
    }
    if (what === "search") {
      const plain = (text: string) => text.normalize().toLowerCase().replaceAll("ß", "ss");
      const all = [...files.tree.values()].filter(({ name }) => plain(name).includes(plain(text)));
      return { found: all.slice(0, 50).map(found) };
    }
    if (what === "devices") return { devices: server.devices.map((device) => ({ id: device.name, ...device })) };
    // The version alone says which file it is, so a deleted one can be looked at too.
    if (what === "file" && version !== null) {
      const old = files.journal.find(({ number }) => number === Number(version));
      if (!old?.isVersion || !old.now?.bytes) throw new Refusal(404);
      return old.now.bytes;
    }
    const node = files.get(id);
    if (!node.bytes) throw new Refusal(404);
    if (what === "file") return node.bytes;
    const path = files.path(id);
    if (what !== "versions") throw new Refusal(404);
    let isNewest = true;
    const versions = files.versions(path).map(({ number, device, id: other, now }) => {
      const current = other === id && isNewest;
      if (current) isNewest = false;
      return { version: number, size: now.bytes?.length, changed: now.changed, device, current };
    });
    return { path, versions, seen };
  };

  const browsersOf = (own: Session) =>
    [...sessions.values()]
      .filter(({ name }) => name === own.name)
      .map(({ id, device, seen }) => ({ id, name: device, seen, current: id === own.id }));

  const mayAsk = (own: Session, { id, others, password }: Record<string, unknown>) => {
    if (typeof password !== "string") throw new Refusal(422);
    if (id === undefined && others !== true) throw new Refusal(400);
    if (password !== accounts.get(own.name)?.password) throw new Refusal(403, "password");
  };

  /** Here the name of a device is its id. Unlike in the real one, they are those of everybody. */
  const signOutDevices = (own: Session, which: Record<string, unknown>) => {
    mayAsk(own, which);
    server.devices = server.devices.filter(({ name }) => which["id"] !== undefined && which["id"] !== name);
  };

  const signOut = (own: Session, { id }: Record<string, unknown>) => {
    for (const [token, session] of sessions) {
      if (session.name !== own.name) continue;
      if (id === undefined ? session.id !== own.id : session.id === id) sessions.delete(token);
    }
  };

  const stepOf = (key: string, code: string, latest = 0): number | undefined =>
    [-1, 0, 1].map((later) => ({ later, step: stepNow() + later }))
      .find(({ later, step }) => code.length > 6
        ? step - 1 > latest && codeOf(key, later - 1) + codeOf(key, later) === code
        : step > latest && codeOf(key, later) === code)?.step;

  /** Whoever comes here knows the password. */
  const checkCode = ({ factor }: Account, typed: unknown) => {
    if (!factor) return;
    const plain = (code: unknown) => String(code ?? "").replace(/[^a-z0-9]/gi, "").toUpperCase();
    if (!plain(typed)) throw new Refusal(422, "code_needed");
    // In the real one, those of the last day.
    const isGuessed = factor.wrong >= 20;
    if (isGuessed && plain(typed).length === 6) throw new Refusal(403, "two_codes");
    const step = stepOf(factor.key, plain(typed), factor.latest);
    const left = factor.codes.filter((code) => plain(code) !== plain(typed));
    if (step === undefined && left.length === factor.codes.length) {
      if (!isGuessed) factor.wrong += 1;
      throw new Refusal(403, "code");
    }
    if (step === undefined) factor.codes = left;
    else factor.latest = step;
  };

  const secondFactor = (own: Session, what: string, { password, key, code }: Record<string, unknown>): object => {
    if (typeof password !== "string") throw new Refusal(422);
    const account = accounts.get(own.name);
    if (!account || password !== account.password) throw new Refusal(403, "password");
    const { factor } = account;
    if (what === "") {
      if (factor) return { codes: factor.codes.length, wrong: factor.wrong };
      // No camera can read it.
      const size = 37;
      const dark = Array.from(randomBytes(size * size), (byte, at) => (byte % 2 ? `M${at % size} ${Math.floor(at / size)}h1v1h-1z` : ""));
      return { key: lettersOf(32), size, path: dark.join("") };
    }
    if (what === "on") {
      if (factor) throw new Refusal(409, "changed");
      if (!/^[A-Z2-7]{32}$/.test(String(key))) throw new Refusal(400);
      const latest = stepOf(String(key), String(code));
      if (latest === undefined) throw new Refusal(403, "code");
      account.factor = { key: String(key), latest, codes: newCodes(), wrong: 0 };
      return { codes: account.factor.codes };
    }
    if (what === "codes" && !factor) throw new Refusal(409, "changed");
    checkCode(account, code);
    if (what === "off") account.factor = undefined;
    else if (factor) return { codes: (factor.codes = newCodes()) };
    return {};
  };

  const changePassword = (own: Session, { old, new: fresh, devices, code }: Record<string, unknown>) => {
    if ([...String(fresh)].length < SHORTEST) throw new Refusal(400, "short");
    const account = accounts.get(own.name);
    if (!account || old !== account.password) throw new Refusal(403, "password");
    checkCode(account, code);
    account.password = String(fresh);
    if (account.factor) account.factor.wrong = 0;
    signOut(own, {});
    if (devices === true) server.devices = [];
  };

  const makeLink = ({ name, files }: Session, { id, days, password }: Record<string, unknown>) => {
    if (typeof days !== "number" || days < 1 || days > 365) throw new Refusal(400);
    if (password !== undefined && [...String(password)].length < SHORTEST) throw new Refusal(400, "short");
    const { id: item } = files.get(id);
    const [link, token, pass] = [8, 32, 32].map((length) => randomBytes(length).toString("hex")) as [string, string, string];
    const secret = password === undefined ? undefined : String(password);
    links.set(link, { owner: name, files, item, token, pass, password: secret, ends: seconds() + days * 86_400 });
    return { id: link, token };
  };

  const linksOf = ({ name: owner, files }: Session) =>
    [...links]
      .filter(([, link]) => link.owner === owner)
      .map(([id, { item, password, ends }]) => ({ id, path: files.tree.has(item) ? files.path(item) : null, password: !!password, ends }))
      .sort((a, b) => a.ends - b.ends);

  /** For whoever has a link, and maybe the cookie for it. */
  const visitLink = (link: string, what: string, id: string, cookies: string, body: Buffer, response: ServerResponse) => {
    const found = links.get(link);
    if (!found || found.ends <= seconds() || !found.files.tree.has(found.item)) throw new Refusal(401);
    const { files, item, token, pass, password } = found;
    const isIn = cookies.split("; ").includes(`lagune-link=${pass}`);
    if (what === "open" || what === "password") {
      const said = json(body.toString());
      if (said["token"] !== token) throw new Refusal(401);
      if (password !== undefined && (what === "open" ? !isIn : said["password"] !== password)) throw new Refusal(403, "password");
      response.setHeader("set-cookie", `lagune-link=${pass}; Path=/share/${link}/; HttpOnly; SameSite=Strict`);
      const { name, bytes, changed } = files.get(item);
      return { id: item, name, folder: !bytes, size: bytes?.length ?? null, changed };
    }
    if (!isIn) throw new Refusal(401);
    if (!files.isInside(id, item)) throw new Refusal(404);
    const answer = look(files, what, id, new URLSearchParams());
    if (Buffer.isBuffer(answer)) return answer;
    const { path, entries } = answer as { path: { id: string }[]; entries: object[] };
    return { path: path.slice(path.findIndex((one) => one.id === item)), entries };
  };

  const handle = async (request: IncomingMessage, response: ServerResponse) => {
    const url = new URL(request.url ?? "/", "http://localhost");
    const headers = {
      "cache-control": "no-store",
      "referrer-policy": "no-referrer",
      "x-content-type-options": "nosniff",
      "cross-origin-opener-policy": "same-origin",
      "cross-origin-resource-policy": "same-origin",
      "content-security-policy": FILE_POLICY,
    };
    if (url.pathname === "/bare") {
      // Nothing of the app, but its rules.
      const own = { "content-type": "text/html", "content-security-policy": server.policy };
      response.writeHead(200, { ...headers, ...own }).end("<!doctype html><title>bare</title>");
      return;
    }
    const policy = isDemo ? DEMO_POLICY : PAGE_POLICY;
    const cookie = /(?:^|; )(?:__Host-|lagune-)token=(\w+)/.exec(request.headers.cookie ?? "")?.[1] ?? "";
    const visitor = { id: "", name: "demo", files: filesOf("ada"), device: "visitor", seen: 0 };
    const session = isDemo ? visitor : sessions.get(cookie);
    if (url.pathname === base) {
      const { files, name = null } = server.hasStart ? (session ?? {}) : {};
      const until = isDemo ? Math.floor(Date.now() / 1000) + server.life : null;
      const root = files ? look(files, "folder", ROOT, new URLSearchParams()) : null;
      const folders = files ? look(files, "folders", "", new URLSearchParams()) : null;
      const start = JSON.stringify({ demo: isDemo, account: name, root, folders, until });
      const page = readFileSync(new URL("index.html", WEB), "utf8").replaceAll("{{name}}", NAME);
      // The website learns what was on the screen in the demo.
      const referrer = isDemo ? { "referrer-policy": "same-origin" } : {};
      const own = { "content-type": "text/html", "content-security-policy": policy, ...referrer };
      response.writeHead(200, { ...headers, ...own });
      response.end(page.replace("{{start}}", () => start.replaceAll("<", "\\u003c")));
      return;
    }
    const isApp = url.pathname.startsWith(`${base}app/`);
    const isIcon = url.pathname === `${base}favicon.ico`;
    const name = isIcon ? "favicon.ico" : url.pathname.slice(base.length + 4);
    const own = isApp || isIcon ? ownFile(name) : isDemo ? siteFile(url.pathname, site) : undefined;
    if (own) {
      const { file, type } = own;
      const rules = { "content-security-policy": isApp || isIcon ? policy : SITE_POLICY, "cache-control": "private, no-cache" };
      response.writeHead(200, { ...headers, "content-type": type, ...rules });
      const bytes = readFileSync(file);
      response.end(type === "text/html" ? bytes.toString().replaceAll("{{name}}", NAME) : bytes);
      return;
    }
    const [isShared, link = "", shared = "", item = ""] =
      (!isDemo && /^\/share\/(\w+)\/(?:(open|password|folder|file)(?:\/(\w+))?)?$/.exec(url.pathname)) || [];
    if (isShared && !shared) {
      const page = readFileSync(new URL("share.html", WEB), "utf8").replaceAll("{{name}}", NAME);
      response.writeHead(200, { ...headers, "content-type": "text/html", "content-security-policy": policy }).end(page);
      return;
    }
    if (!isShared && !url.pathname.startsWith(`${base}web/`)) {
      response.writeHead(404, headers).end();
      return;
    }
    if (server.elsewhere) {
      response.writeHead(303, { location: server.elsewhere }).end();
      return;
    }
    const isChange = request.method === "POST" && !isShared && !/(log(in|out)|password|second-factor|(browsers|devices|part).(out|end))$/.test(url.pathname);
    const lost = isChange ? server.lose[0] : undefined;
    if (isChange) server.lose = server.lose.slice(1);
    let status = 200;
    let answer: object | Buffer = {};
    try {
      const { host, origin, "sec-fetch-site": from } = request.headers;
      // Without TLS, some Safaris say only this.
      const isLink = origin === undefined && request.method === "GET" && url.pathname.includes("/file/");
      const isOurs = from === undefined && (origin === `http://${host}` || "lagune-account" in request.headers || isLink);
      if (from !== "same-origin" && !isOurs) throw new Refusal(403);
      const [what = "", id = ""] = isShared ? [] : url.pathname.slice(`${base}web/`.length).split("/");
      if (isDemo && server.isOver) throw new Refusal(401, "demo_over");
      if (isDemo && ["login", "logout", "devices", "browsers", "password", "second-factor"].includes(what)) throw new Refusal(404);
      if (what !== "login" && !session && !isShared) throw new Refusal(401);
      if (session) session.seen = Math.floor(Date.now() / 1000);
      // A link cannot say for whom it is.
      const sender = request.headers["lagune-account"] ?? (request.method === "GET" ? undefined : "");
      const isOther = session && sender !== undefined && sender !== encodeURIComponent(session.name);
      if (what !== "login" && isOther && !isShared) throw new Refusal(401, "other_account");
      const parts: Buffer[] = [];
      try {
        for await (const part of request) {
          parts.push(part);
          if (what === "upload" || what === "part") await server.hold;
        }
      } catch (error) {
        // What has arrived of a part counts.
        if (what !== "part") throw error;
      }
      const bytes = Buffer.concat(parts);
      if (lost === "b") {
        request.socket.destroy();
        return;
      }
      if (isChange && server.answer) throw new Refusal(server.answer, server.why);
      if (isShared) answer = visitLink(link, shared, item, request.headers.cookie ?? "", bytes, response);
      else if (what === "login") {
        const { name, password, code, device, stays } = json(bytes.toString());
        const account = accounts.get(String(name));
        if (!account || password !== account.password) throw new Refusal(401);
        checkCode(account, code);
        const token = randomBytes(32).toString("hex");
        // Here the name is the device, so two browsers in a test need two names.
        const seen = Math.floor(Date.now() / 1000);
        signedIn += 1;
        const { files } = account;
        sessions.set(token, { id: String(signedIn), name: String(name), files, device: String(device), seen });
        const rules = `Path=/; HttpOnly; SameSite=Strict${stays ? "; Max-Age=15552000" : ""}`;
        // Without TLS it takes no other one. The real server gives this one to all browsers there.
        const isSafari = /AppleWebKit(?!.*Chrome)/.test(request.headers["user-agent"] ?? "");
        const own = isSafari ? `lagune-token=${token}` : `__Host-token=${token}; Secure`;
        response.setHeader("set-cookie", `${own}; ${rules}`);
      } else if (session) {
        const { files, device } = session;
        if (what === "logout") sessions.delete(cookie);
        else if (what === "browsers" && request.method === "GET") answer = { browsers: browsersOf(session) };
        else if (what === "browsers") {
          const which = json(bytes.toString());
          mayAsk(session, which);
          signOut(session, which);
        } else if (what === "devices" && request.method === "POST") signOutDevices(session, json(bytes.toString()));
        else if (what === "password") changePassword(session, json(bytes.toString()));
        else if (what === "shares") answer = { links: linksOf(session) };
        else if (what === "share" && id === "end") {
          const link = String(json(bytes.toString())["id"]);
          if (links.get(link)?.owner === session.name) links.delete(link);
        } else if (what === "share") answer = makeLink(session, json(bytes.toString()));
        else if (what === "second-factor") answer = secondFactor(session, id, json(bytes.toString()));
        else if (what === "upload") upload(files, device, request.headers, bytes);
        else if (what === "part" && id === "end") partials.delete(`${cookie} ${json(bytes.toString())["upload"]}`);
        else if (what === "part") {
          const { upload } = json(String(request.headers["lagune-part"]));
          answer = await part(session, `${cookie} ${upload}`, request.headers, bytes);
        }
        else if (request.method === "POST") answer = change(files, device, what, json(bytes.toString()));
        else answer = look(files, what, id, url.searchParams);
      }
    } catch (error) {
      if (!(error instanceof Refusal)) throw error;
      status = error.status;
      answer = error.error ? { error: error.error, ...error.more } : Buffer.of();
    }
    server.log.push(`${request.method} ${request.url} ${status}`);
    if (isChange) await server.late;
    if (lost === "a") {
      request.socket.destroy();
      return;
    }
    const isBytes = Buffer.isBuffer(answer);
    const type = isBytes ? "application/octet-stream" : "application/json";
    if (isBytes) response.setHeader("content-disposition", "attachment");
    response.writeHead(status, { ...headers, "content-type": type });
    response.end(isBytes ? answer : JSON.stringify(answer));
  };

  const http = createServer((request, response) => {
    // An upload that was stopped breaks off here.
    handle(request, response).catch((error) => {
      if (!request.destroyed) console.error(error);
      response.destroy();
    });
  });
  await new Promise<void>((resolve) => http.listen(port, "localhost", resolve));
  const server: Server = {
    url: `http://localhost:${(http.address() as AddressInfo).port}`,
    ada: filesOf("ada"),
    bob: filesOf("bob"),
    log: [],
    lose: "",
    answer: undefined,
    why: undefined,
    isOver: false,
    life: 3600,
    hasStart: true,
    elsewhere: undefined,
    isBusy: false,
    leftOut: 0,
    devices: [],
    policy: PAGE_POLICY,
    hold: undefined,
    end: undefined,
    late: undefined,
    revokeAll: () => sessions.clear(),
    close: () => {
      http.close();
      http.closeAllConnections();
    },
  };
  return server;
}

function json(text: string): Record<string, unknown> {
  try {
    return Object(JSON.parse(text));
  } catch {
    throw new Refusal(400);
  }
}

/** Some tests put another one in its place. */
const { fetch: realFetch } = globalThis;

/** A browser without a window: it keeps the cookie, and says where its requests come from. */
export async function browse(url: string, name = "ada", device = "Web browser"): Promise<typeof fetch> {
  const headers = { "sec-fetch-site": "same-origin", "lagune-account": encodeURIComponent(name), cookie: "" };
  const ask: typeof fetch = (path, init) =>
    realFetch(new URL(String(path), `${url}/`), { ...init, headers: { ...headers, ...init?.headers } });
  const body = JSON.stringify({ name, password: PASSWORD, device });
  const json = { "content-type": "application/json" };
  const answer = await ask("/web/login", { method: "POST", headers: json, body });
  if (!answer.ok) throw new Error(`no login: ${answer.status}`);
  headers.cookie = answer.headers.get("set-cookie")?.split(";")[0] ?? "";
  return ask;
}
