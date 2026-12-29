// Files on their way to the server, one after the other. Nothing is replaced before its user has said
// so, and a file whose answer was lost is sent again as the same one, so it is never there twice.

import * as api from "./api.ts";
import { freeName, key, problem } from "./names.ts";

export interface Item {
  readonly file: File;
  /** The folder that was shown when its user chose the file. */
  readonly parent: string;
  /** Another one than that of the file if both are kept. */
  name: string;
  state: "waiting" | "sending" | "asking" | "done" | "left out" | "stopped" | "failed";
  /** In bytes. */
  sent: number;
  /** So many of them the server has for sure, if it gets the file in parts. */
  arrived: number;
  /** What the server calls the parts of this file, as long as it may have some. */
  upload?: string;
  /** Of the file as far as it was sent in these parts. */
  sum?: Sum;
  /** All but its end is on the server. The end follows only if the file is still the same. */
  isChecking?: boolean;
  /** The last byte was sent once, so the file may be there although no answer came. */
  mayBeThere?: boolean;
  /**
   * Why it failed. With `changed`, its user is asked again, because another device has changed what
   * they wanted to replace. With `offline`, a stopped one may have arrived all the same. With `edited`,
   * the file on this computer is not the one any more of which the server has the first parts.
   */
  why?: api.Why | "unreadable" | "edited";
  /** What has the name already. Only a file can get a new version. */
  there?: api.Entry;
  /** Stays the same for every try. */
  target?: api.Target;
  /** That of the tries before its user began another one. What is there with it can be an older file. */
  old?: api.Target;
  seen?: string;
  keepsBoth?: boolean;
}

export type Choice = "new version" | "keep both" | "leave out";

/** By name. Nothing for what was just sent from here, because its entry is not known. */
interface Known {
  seen: string;
  entries: Map<string, api.Entry | undefined>;
}

class Unreadable extends Error {}
class Edited extends Unreadable {}

/** In bytes, at a time. */
const STEP = 1024 * 1024;

/** Of a file from its beginning. Only against accidents: whoever wants two files with the same one can make them. */
class Sum {
  /** So many bytes are in it. */
  length = 0;
  #a = 0;
  #b = 0;
  /** The last ones, if they are less than a word. */
  #rest = new Uint8Array();
  #reading = Promise.resolve();

  /** Reads the file until `end`, or a little further, unless it has done that already. One after the other. */
  read(file: File, end: number, signal: AbortSignal): Promise<void> {
    const work = async () => {
      while (this.length < end) this.add(await read(file, signal, this.length, this.length + STEP));
    };
    this.#reading = this.#reading.then(work, work);
    // The one before may still wait for the disk, and does not hear of this signal.
    const done = unlessStopped(signal, this.#reading);
    // Whoever does not wait for it hears of it the next time.
    done.catch(() => {});
    return done;
  }

  /** The result does not depend on where the pieces end. */
  add(bytes: Uint8Array): void {
    const all = new Uint8Array(this.#rest.length + bytes.length);
    all.set(this.#rest);
    all.set(bytes, this.#rest.length);
    const words = Math.floor(all.length / 4);
    for (const word of new Uint32Array(all.buffer, 0, words)) {
      this.#a = Math.imul(this.#a ^ word, 0x9e3779b1);
      this.#a ^= this.#a >>> 15;
      this.#b = Math.imul(this.#b + word, 0x85ebca77);
      this.#b ^= this.#b >>> 13;
    }
    this.#rest = all.slice(4 * words);
    this.length += bytes.length;
  }

  equals(other: Sum): boolean {
    const values = (sum: Sum) => [sum.length, sum.#a, sum.#b, ...sum.#rest].join();
    return values(this) === values(other);
  }
}

/**
 * Fails for a folder that was dropped here, and in some browsers for a file that has changed since. In Firefox,
 * a `slice` ends where the file did when it was chosen, also if it is longer by now. Only without one, its
 * real end is there.
 */
async function read(file: File, signal: AbortSignal, start = 0, end?: number): Promise<Uint8Array<ArrayBuffer>> {
  const part = end === undefined ? file : file.slice(start, end);
  const bytes = await unlessStopped(signal, part.arrayBuffer());
  if (bytes.byteLength !== Math.min(end ?? file.size, file.size) - start) throw new Edited();
  return new Uint8Array(bytes);
}

/** Of all that is in the file now, or of a little more than it should have. */
async function sumOf(file: File, signal: AbortSignal): Promise<Sum> {
  const sum = new Sum();
  // Only there a `slice` can be too short, see `read`. WebKit would put all of a stream into memory.
  if (!navigator.userAgent.includes("Firefox/")) {
    await sum.read(file, file.size, signal);
    return sum;
  }
  const reader = file.stream().getReader();
  try {
    while (sum.length <= file.size) {
      const { value } = await unlessStopped(signal, reader.read());
      if (!value) break;
      sum.add(value);
    }
  } finally {
    reader.cancel().catch(() => {});
  }
  return sum;
}

/**
 * WebKit says nothing at all if a file has changed just before it reads it for a request, and the request does
 * not end. Reading it from here fails every time, so then this ends it. A disk that fails only once does not.
 */
async function whileReadable<T>(
  file: File,
  start: number,
  signal: AbortSignal,
  work: (signal: AbortSignal) => Promise<T>,
): Promise<T> {
  const changed = new AbortController();
  const over = new AbortController();
  const look = async () => {
    let failures = 0;
    while (failures < 3) {
      await wait(1000, over.signal);
      await read(file, over.signal, start, start + 1).then(
        () => (failures = 0),
        () => (failures += 1),
      );
      over.signal.throwIfAborted();
    }
    changed.abort(new Unreadable());
  };
  look().catch(() => {});
  try {
    return await work(AbortSignal.any([signal, changed.signal]));
  } finally {
    over.abort();
  }
}

/** A disk that does not answer keeps nobody from stopping. */
function unlessStopped<T>(signal: AbortSignal, work: Promise<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    const stop = () => reject(signal.reason);
    work.then(resolve, () => reject(new Unreadable())).finally(() => signal.removeEventListener("abort", stop));
    if (signal.aborted) stop();
    else signal.addEventListener("abort", stop);
  });
}

/**
 * In bytes. A larger file goes in parts, the first of which is so long. A proxy may give each of them only a
 * minute, and the server keeps something of every part that is longer than 4 MiB.
 */
const SMALL = 5 * 1024 * 1024;
/** Cloudflare lets no request through that has more than 100 MB. */
const LARGE = 64 * 1024 * 1024;

const DEFAULTS = {
  send: api.upload,
  end: api.endParts,
  look: api.folder,
  /** In milliseconds, before a file whose connection broke is sent again. */
  pauses: [1000, 3000, 10_000],
  /** After these, if the server has some of it already. It would have to come again. */
  longer: [30_000, 60_000],
  /** While a file is read that is almost there. After 15 minutes, the server may give its space to others. */
  asks: 5 * 60_000,
  /** So long in the background without a byte, and a request from before that is not worth waiting for. */
  still: 30_000,
};

export class Queue {
  readonly items: Item[] = [];
  readonly #changed: () => void;
  readonly #server: typeof DEFAULTS;
  readonly #folders = new Map<string, Known>();
  #isRunning = false;
  #session = new AbortController();
  #sending = new AbortController();
  #isSeen = true;
  /** How often its user came back to the app. */
  #returns = 0;
  #return = Promise.withResolvers<void>();
  /** When its user left it for the last time. */
  #left = 0;
  /** Ends the requests that are on their way, and nothing else. */
  #requests = new AbortController();
  /** When the last of them began, or its last bytes went. */
  #moved = 0;

  /** `changed` is called after every change of an item, so also many times in a second. */
  constructor(changed: () => void, server: Partial<typeof DEFAULTS> = {}) {
    this.#changed = changed;
    this.#server = { ...DEFAULTS, ...server };
  }

  /** `folder` is what its user sees of `parent`. */
  add(files: Iterable<File>, parent: string, folder: api.Folder): void {
    const known = this.#remember(parent, folder);
    const names = new Set<string>();
    for (const file of files) {
      const item: Item = { file, parent, name: file.name, state: "waiting", sent: 0, arrived: 0 };
      const there = known.entries.get(key(file.name));
      if (problem(file.name, parent)) {
        item.state = "failed";
        item.why = "name";
      } else if (names.has(key(file.name))) {
        // An iPhone calls many photos `image.jpg`. Whoever chooses them together wants all of them.
        item.keepsBoth = true;
      } else if (there) {
        ask(item, there, known.seen);
      }
      names.add(key(file.name));
      this.items.push(item);
    }
    this.#changed();
    void this.#run();
  }

  /** The answer to `asking`. The others go on until then. */
  decide(item: Item, choice: Choice): void {
    const { there, seen } = item;
    if (item.state !== "asking" || !there || seen === undefined) return;
    if (choice === "new version" && there.folder) throw new Error("a folder has no versions");
    item.keepsBoth = choice === "keep both";
    if (choice === "new version") item.target = { id: there.id, seen };
    this.#wait(item, choice === "leave out" ? "left out" : "waiting");
  }

  stop(item: Item): void {
    if (item.state === "sending") this.#sending.abort();
    else if (item.state === "waiting" || item.state === "asking") this.#wait(item, "stopped");
  }

  stopAll(): void {
    for (const item of this.items) this.stop(item);
  }

  /** After a failure or a stop. What has arrived without an answer is not there twice. */
  retry(item: Item): void {
    // Whoever signs in next may be somebody else.
    if (api.isOut(item.why as api.Why) || (item.state !== "failed" && item.state !== "stopped")) return;
    if (item.why === "name") return;
    if (item.target) item.old = item.target;
    this.#wait(item, "waiting");
  }

  /** Forgets what is over. */
  clear(): void {
    for (const item of this.items) if (!isOpen(item)) this.#drop(item);
    const open = this.items.filter((item) => isOpen(item));
    this.items.splice(0, Infinity, ...open);
    this.#changed();
  }

  /**
   * For signing out: nothing more is sent, and nothing stays. Says how many files are not on the server,
   * and of how many nobody knows that.
   */
  end(): { missing: number; unsure: number } {
    const lost = this.items.filter(({ state }) => state !== "done" && state !== "left out");
    const unsure = lost.filter(
      (item) => item.target && (item.why === "offline" || (item.state === "sending" && mayBeThere(item))),
    ).length;
    this.#session.abort();
    this.#session = new AbortController();
    this.#folders.clear();
    this.items.length = 0;
    this.#changed();
    return { missing: lost.length - unsure, unsure };
  }

  /** For closing the page. Nobody can go on with the parts after that. */
  leave(): void {
    for (const item of this.items) this.#drop(item);
  }

  /**
   * For going to the background and coming back. A phone stops an app that nobody sees and lets go of its
   * connections, so nothing fails for good meanwhile, and all goes on when somebody sees it again.
   */
  see(isSeen: boolean): void {
    this.#isSeen = isSeen;
    if (!isSeen) {
      this.#left = Date.now();
      return;
    }
    this.#returns += 1;
    this.#return.resolve();
    this.#return = Promise.withResolvers();
    if (Date.now() - Math.max(this.#left, this.#moved) <= this.#server.still) return;
    this.#requests.abort(new api.Failed("offline"));
    this.#requests = new AbortController();
  }

  /** Whether closing the page would lose something. */
  get isBusy(): boolean {
    return this.items.some(isOpen);
  }

  /** In bytes, without what will not be sent. */
  get progress(): { sent: number; all: number } {
    const counted = this.items.filter((item) => isOpen(item) || item.state === "done");
    const sum = (of: (item: Item) => number) => counted.reduce((all, item) => all + of(item), 0);
    return { sent: sum((item) => item.sent), all: sum((item) => item.file.size) };
  }

  /** Whatever the server has of it goes. If it does not hear that, it waits for a day. */
  #drop(item: Item): void {
    if (item.upload !== undefined) this.#server.end(item.upload).catch(() => {});
    delete item.upload;
    delete item.sum;
    delete item.mayBeThere;
    item.arrived = 0;
  }

  #wait(item: Item, state: Item["state"]): void {
    if (state !== "waiting") this.#drop(item);
    item.state = state;
    item.sent = item.arrived;
    delete item.why;
    delete item.there;
    this.#changed();
    void this.#run();
  }

  #remember(parent: string, folder: api.Folder): Known {
    const entries = new Map(folder.entries.map((entry) => [key(entry.name), entry]));
    const known = { seen: folder.seen, entries };
    this.#folders.set(parent, known);
    return known;
  }

  async #look(parent: string, signal: AbortSignal): Promise<Known> {
    this.#moved = Date.now();
    const either = AbortSignal.any([signal, this.#requests.signal]);
    return this.#remember(parent, await this.#server.look(parent, either));
  }

  async #run(): Promise<void> {
    if (this.#isRunning) return;
    this.#isRunning = true;
    let next: Item | undefined;
    while ((next = this.items.find((item) => item.state === "waiting"))) await this.#handle(next);
    this.#isRunning = false;
  }

  async #handle(item: Item): Promise<void> {
    const session = this.#session.signal;
    this.#sending = new AbortController();
    const signal = AbortSignal.any([session, this.#sending.signal]);
    item.state = "sending";
    this.#changed();
    try {
      if (await this.#deliverSeen(item, signal)) this.#finish(item);
    } catch (error) {
      if (session.aborted) return;
      if (signal.aborted) await this.#stopped(item, session);
      else this.#fail(item, error);
    }
    this.#changed();
  }

  #finish(item: Item): void {
    item.state = "done";
    item.sent = item.file.size;
    delete item.upload;
    delete item.sum;
    this.#folders.get(item.parent)?.entries.set(key(item.name), undefined);
  }

  /** As `#deliver`, but begins again if the app was in the background meanwhile, unless that never helps. */
  async #deliverSeen(item: Item, signal: AbortSignal): Promise<boolean> {
    let failures = 0;
    let { arrived } = item;
    while (true) {
      const returns = this.#returns;
      try {
        return await this.#deliver(item, signal);
      } catch (error) {
        if (!(error instanceof api.Failed) || !mayPass(error)) throw error;
        failures = item.arrived > arrived ? 1 : failures + 1;
        arrived = item.arrived;
        if (this.#isSeen && (returns === this.#returns || failures >= 5)) throw error;
        if (!this.#isSeen) await wait(undefined, signal, this.#return.promise);
      }
    }
  }

  /** False if its user has to decide first. */
  async #deliver(item: Item, signal: AbortSignal): Promise<boolean> {
    // Somebody else would have to take a name again and again just before it is used.
    for (let rounds = 0; rounds < 5; rounds += 1) {
      item.target ??= await this.#place(item, signal);
      if (!item.target) return false;
      try {
        await this.#send(item, item.target, signal);
        return true;
      } catch (error) {
        if (!(error instanceof api.Failed)) throw error;
        const { target } = item;
        const isNew = "parent" in target;
        // A new file has no place any more if its folder is gone. But if the file that should get a
        // version is gone, it goes there as a new one, unless the folder is gone too.
        if (!["taken", "changed"].includes(error.why) && (error.why !== "gone" || isNew)) throw error;
        const known = await this.#look(item.parent, signal);
        delete item.target;
        if (!isNew) {
          const there = [...known.entries.values()].find((entry) => entry?.id === target.id);
          if (there) {
            ask(item, there, known.seen);
            item.why = "changed";
            return false;
          }
        }
      }
    }
    throw new api.Failed("taken");
  }

  /** Nothing if its user has to decide first. */
  async #place(item: Item, signal: AbortSignal): Promise<api.Target | undefined> {
    const { file, parent } = item;
    let known = this.#folders.get(parent) ?? (await this.#look(parent, signal));
    if (item.keepsBoth) {
      const { entries } = known;
      const others = this.items.filter((other) => other !== item && other.parent === parent && isOpen(other));
      const coming = new Set(others.map(({ name }) => key(name)));
      const isTaken = (name: string) => entries.has(key(name)) || coming.has(key(name));
      item.name = isTaken(file.name) ? freeName(file.name, isTaken) : file.name;
    } else if (known.entries.has(key(item.name))) {
      if (!known.entries.get(key(item.name))) known = await this.#look(parent, signal);
      const there = known.entries.get(key(item.name));
      if (there) {
        ask(item, there, known.seen);
        return undefined;
      }
    }
    return { id: api.newId(), parent, name: item.name };
  }

  async #send(item: Item, target: api.Target, signal: AbortSignal): Promise<void> {
    const { send, pauses, longer } = this.#server;
    const { file } = item;
    let length = SMALL;
    /** Since the last part that arrived. */
    let tries = 0;
    /** How many bytes the server had and then not any more. */
    let lost = 0;
    // Then the server says first where to go on, and sees whether it needs anything more at all.
    let isUnsure = item.upload !== undefined;
    /** Read only once, so whatever is sent again is the same. */
    let end: { start: number; bytes: Blob } | undefined;
    while (true) {
      const start = item.arrived;
      let bytes = new Blob();
      let isInMemory = true;
      let part: api.Part | undefined;
      if (file.size > SMALL) {
        item.upload ??= api.newId();
        part = { upload: item.upload, start, size: file.size };
      }
      if (!isUnsure && file.size - start > SMALL) {
        // Never all of it, because the end is checked first.
        const stop = Math.min(start + length, file.size - 1);
        item.sum ??= new Sum();
        await item.sum.read(file, stop, signal);
        // Where a changed file cannot be read any more, the request would look as if the connection broke.
        await read(file, signal, start, start + 1);
        bytes = file.slice(start, stop);
        isInMemory = false;
        // Already for the next part while this one is on its way.
        void item.sum.read(file, Math.min(stop + 2 * length, file.size), signal);
        // It is to be checked with this part too, also if the server had more of the file before.
        end = undefined;
      } else if (!isUnsure) {
        // Without bytes it is only a question, and shows the server that somebody goes on with the file.
        const ask = () => send(target, new Blob(), signal, undefined, part);
        if (!end || start < end.start) end = { start, bytes: await this.#readEnd(item, signal, ask) };
        bytes = end.bytes.slice(start - end.start);
      }
      signal.throwIfAborted();
      const begin = performance.now();
      // Whoever comes back from now on does not wait for the pause after it.
      const back = this.#return.promise;
      this.#moved = Date.now();
      try {
        const progress = (sent: number) => {
          this.#moved = Date.now();
          // The bytes of the way around the file count too. And the next part may begin before the end of the
          // last one, but nobody wants to see that.
          item.sent = sent === 0 ? start : Math.max(item.sent, start + Math.min(sent, bytes.size));
          this.#changed();
        };
        const sendWith = (signal: AbortSignal) =>
          send(target, bytes, AbortSignal.any([signal, this.#requests.signal]), progress, part);
        const arrived = await (isInMemory ? sendWith(signal) : whileReadable(file, start, signal, sendWith));
        if (arrived >= file.size) return;
        item.arrived = arrived;
        if (isUnsure) {
          item.sent = arrived;
          delete item.mayBeThere;
        }
        lost += Math.max(0, start - arrived);
        // It can restart now and then, but one that fails at the end would get all of it for ever.
        if (lost > file.size) throw new api.Failed("server");
        if (arrived > start) tries = 0;
        else if (!isUnsure) throw new api.Failed("offline");
        isUnsure = false;
        // A line that gets slower must not need a minute for the next one.
        const time = performance.now() - begin;
        if (time > 30_000) length = SMALL;
        else if (time < 10_000 && bytes.size === length) length = Math.min(2 * length, LARGE);
      } catch (error) {
        if (!(error instanceof api.Failed) || !mayPass(error)) throw error;
        if (item.sent >= file.size) item.mayBeThere = true;
        if (await this.#hasArrived(item, signal)) return;
        const pause = (item.arrived > 0 ? [...pauses, ...longer] : pauses)[tries];
        if (pause === undefined) throw error;
        await wait(pause, signal, back);
        tries += 1;
        length = SMALL;
        isUnsure = part !== undefined;
        item.sent = item.arrived;
      }
    }
  }

  /**
   * What is still missing. In parts, the server never gets it if the file has changed since the first one:
   * all of it is read once before it is sent and once after that. If both are the same, so is what was sent
   * in between.
   */
  async #readEnd(item: Item, signal: AbortSignal, ask: () => Promise<unknown>): Promise<Blob> {
    const { file, arrived } = item;
    if (file.size <= SMALL) return new Blob([await read(file, signal)]);
    const asking = setInterval(() => ask().catch(() => {}), this.#server.asks);
    item.isChecking = true;
    this.#changed();
    try {
      item.sum ??= new Sum();
      await item.sum.read(file, file.size, signal);
      const bytes = await read(file, signal, arrived, file.size);
      const now = await sumOf(file, signal);
      if (!now.equals(item.sum)) throw new Edited();
      return new Blob([bytes]);
    } finally {
      clearInterval(asking);
      delete item.isChecking;
      this.#changed();
    }
  }

  /** A new file has a new id, so if that is there, it is this one. Otherwise only sending it again shows that. */
  async #hasArrived({ target, old, parent }: Item, signal: AbortSignal): Promise<boolean> {
    if (!target || !("parent" in target) || target === old) return false;
    try {
      const { entries } = await this.#look(parent, signal);
      return [...entries.values()].some((entry) => entry?.id === target.id);
    } catch {
      signal.throwIfAborted();
      return false;
    }
  }

  /** The last byte may have been on its way already. */
  async #stopped(item: Item, session: AbortSignal): Promise<void> {
    const isUnsure = item.target !== undefined && mayBeThere(item);
    item.state = "stopped";
    this.#drop(item);
    this.#changed();
    const hasArrived = await this.#hasArrived(item, session).catch(() => false);
    // Its user may have started it again meanwhile.
    if (session.aborted || item.state !== "stopped") return;
    if (hasArrived) this.#finish(item);
    else if (isUnsure) item.why = "offline";
  }

  /** What would happen to the others too does not have to be tried with each of them. */
  #fail(item: Item, error: unknown): void {
    item.state = "failed";
    if (error instanceof Unreadable) item.why = item.sum || error instanceof Edited ? "edited" : "unreadable";
    else item.why = error instanceof api.Failed ? error.why : "server";
    const { why, parent, file } = item;
    // Until its user tries it again, the file can be another one with the same name.
    if (!api.isOut(why as api.Why)) this.#drop(item);
    for (const other of this.items) {
      const isSame =
        api.isOut(why as api.Why) ||
        (other.state === "waiting" &&
          (why === "offline" || why === "full" ||
            // A smaller one may still fit.
            (why === "demo full" && other.file.size >= file.size) || (why === "gone" && other.parent === parent)));
      if (!isSame || !isOpen(other)) continue;
      other.state = "failed";
      other.why = why;
    }
  }
}

function isOpen({ state }: Item): boolean {
  return state === "waiting" || state === "sending" || state === "asking";
}

/** Without an answer, as far as anybody here knows. */
function mayBeThere({ mayBeThere, sent, file }: Item): boolean {
  return mayBeThere === true || sent >= file.size;
}

/** Whether it may work a moment later. The server or somebody in front of it has a problem, not the file. */
function mayPass({ why, status }: api.Failed): boolean {
  return why === "offline" || why === "busy" || (why === "server" && status !== undefined && status >= 500);
}

function ask(item: Item, there: api.Entry, seen: string): void {
  item.state = "asking";
  item.sent = item.arrived;
  item.there = there;
  item.seen = seen;
}

/** So long, or only until `end`. Without a number, there is only that. */
function wait(milliseconds: number | undefined, signal: AbortSignal, end?: Promise<void>): Promise<void> {
  return new Promise((resolve, reject) => {
    signal.throwIfAborted();
    const timer = milliseconds === undefined ? undefined : setTimeout(resolve, milliseconds);
    void end?.then(() => {
      clearTimeout(timer);
      resolve();
    });
    signal.addEventListener("abort", () => {
      clearTimeout(timer);
      reject(signal.reason);
    });
  });
}
