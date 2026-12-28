// The folder that is on the screen: its address, the way to it, and what its user changes in it.

import * as api from "./api.ts";
import { key } from "./names.ts";

/** What the address says, so that going back, reloading and bookmarks work. */
export type Address =
  | { view: "deleted" }
  /** `file` is the one that is open beside the list. */
  | { view: "recent"; file?: string }
  | { view: "folder"; id: string; file?: string };

/** `#deleted`, `#recent` or `#<folder>`, the last two also with `/<file>`. Anything else is the root. */
export function parseAddress(hash: string): Address {
  if (hash === "#deleted") return { view: "deleted" };
  const [, place = api.ROOT, file] =
    /^#(recent|[0-9a-f]{32})(?:\/([0-9a-f]{32}))?$/.exec(hash) ?? [];
  const address: Address =
    place === "recent" ? { view: "recent" } : { view: "folder", id: place };
  return file ? { ...address, file } : address;
}

export function writeAddress(address: Address): string {
  if (address.view === "deleted") return "#deleted";
  const place = address.view === "recent" ? "recent" : address.id;
  return `#${place}${address.file ? `/${address.file}` : ""}`;
}

/** The way to a folder. If it is too long, what is left out of the middle has to be reached too. */
export function crumbs(
  path: readonly api.Entry[],
  most: number,
): { hidden: api.Entry[]; shown: api.Entry[] } {
  const start = Math.max(0, path.length - Math.max(1, most));
  return { hidden: path.slice(0, start), shown: path.slice(start) };
}

/** Why something cannot go into the folder `into`, where a user looks for a place for it. */
export function whyNotInto(
  entry: api.Entry,
  from: string,
  into: { id: string; folder: api.Folder },
): "inside itself" | "here already" | "taken" | undefined {
  if (into.folder.path.some(({ id }) => id === entry.id)) return "inside itself";
  if (into.id === from) return "here already";
  const isTaken = into.folder.entries.some(({ name }) => key(name) === key(entry.name));
  return isTaken ? "taken" : undefined;
}

/**
 * What somebody has in front of them when they ask for a change. The folder may be another one or have
 * something new in it before they say yes. After `signal`, they do not wait for it any more.
 */
export interface Asked {
  id: string;
  seen: string;
  signal?: AbortSignal;
}

/** Until a broken connection may be back. */
const PAUSE = 1000;

export class Current {
  id = api.ROOT;
  /** Nothing before the first answer, and after `close`. */
  folder: api.Folder | undefined;
  /** Where its user wants to be. Until the answer comes, that is not `id`. */
  #wanted = api.ROOT;
  #loading = new AbortController();
  #session = new AbortController();

  /** False if its user has gone elsewhere before the answer came. Then nothing has changed. */
  async open(id: string): Promise<boolean> {
    this.#loading.abort();
    this.#loading = new AbortController();
    const { signal } = this.#loading;
    this.#wanted = id;
    try {
      const folder = await api.folder(id, signal);
      if (signal.aborted) return false;
      this.id = id;
      this.folder = folder;
      return true;
    } catch (error) {
      if (signal.aborted) return false;
      this.#wanted = this.id;
      throw error;
    }
  }

  /** For signing out: nothing stays, and nothing is sent or comes later. */
  close(): void {
    this.#loading.abort();
    this.#session.abort();
    this.#session = new AbortController();
    this.id = api.ROOT;
    this.folder = undefined;
  }

  /** As it is on the screen now. */
  get asked(): Asked {
    return { id: this.id, seen: this.folder?.seen ?? "" };
  }

  /** Whether its user is on their way to another one. */
  get isLeaving(): boolean {
    return this.#wanted !== this.id;
  }

  createFolder(name: string, asked = this.asked): Promise<api.Why | undefined> {
    const place = { id: api.newId(), parent: asked.id, name };
    return this.#change(() => api.createFolder(place), asked);
  }

  /** Renames, moves, or both. */
  move(entry: api.Entry, parent: string, name: string, asked = this.asked): Promise<api.Why | undefined> {
    return this.#change(() => api.move({ id: entry.id, parent, name }, asked.seen), asked);
  }

  async remove(entry: api.Entry, asked = this.asked): Promise<api.Why | undefined> {
    let isRepeated = false;
    return this.#change(async () => {
      try {
        await api.remove(entry.id, asked.seen);
      } catch (error) {
        // Then the first try has arrived, and only its answer was lost.
        if (isRepeated && error instanceof api.Failed && error.why === "gone") return;
        isRepeated = true;
        throw error;
      }
    }, asked);
  }

  /** `seen` is that of the list it was chosen from. */
  restore(path: string, version: number, seen: string): Promise<api.Why | undefined> {
    return this.#change(() => api.restore(path, version, seen), this.asked);
  }

  /**
   * Why it was not done, or nothing if it was. Afterwards the folder is loaded anew: after a success
   * for the new list, and if another device was faster, so that its user sees what there is now
   * before they decide again. If the folder itself is gone, this is the next one above, so `id` can
   * be another one afterwards.
   */
  async #change(act: () => Promise<void>, asked: Asked): Promise<api.Why | undefined> {
    const { id, folder } = this;
    const { signal } = this.#session;
    if (!folder) throw new Error("no folder is shown");
    let why = await failure(act);
    if (why === "offline") {
      // Nobody knows whether it was done. The same request twice does no harm.
      await new Promise((resolve) => setTimeout(resolve, PAUSE));
      // The next one to sign in here may be somebody else.
      if (signal.aborted) return "signed out";
      if (!asked.signal?.aborted) why = await failure(act);
    }
    // Whoever has gone elsewhere meanwhile stays there.
    if (!signal.aborted && why !== "signed out" && this.#wanted === id) await this.#reload();
    return why;
  }

  /** What is on the screen stays if there is no answer. */
  async #reload(): Promise<void> {
    const above = this.folder?.path.map(({ id }) => id) ?? [];
    for (const id of [...above.reverse(), api.ROOT]) {
      if ((await failure(() => this.open(id))) !== "gone") return;
    }
  }
}

/** Why it did not work, or nothing if it did. */
export async function failure(act: () => Promise<unknown>): Promise<api.Why | undefined> {
  try {
    await act();
    return undefined;
  } catch (error) {
    if (error instanceof api.Failed) return error.why;
    throw error;
  }
}
