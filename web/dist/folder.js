// The folder that is on the screen: its address, the way to it, and what its user changes in it.
import * as api from "./api.js";
import { key } from "./names.js";
/** `#deleted`, `#recent` or `#<folder>`, each also with `/<file>`. Anything else is the root. */
export function parseAddress(hash) {
    const [, isDeleted, version] = /^#(deleted)(?:\/([1-9]\d{0,15}))?$/.exec(hash) ?? [];
    if (isDeleted)
        return version ? { view: "deleted", file: version } : { view: "deleted" };
    const [, place = api.ROOT, file] = /^#(recent|[0-9a-f]{32})(?:\/([0-9a-f]{32}))?$/.exec(hash) ?? [];
    const address = place === "recent" ? { view: "recent" } : { view: "folder", id: place };
    return file ? { ...address, file } : address;
}
export function writeAddress(address) {
    const place = placeOf(address);
    return `#${place}${address.file ? `/${address.file}` : ""}`;
}
/** The list behind the open file: a folder by its id, or the name of the view. */
export const placeOf = (address) => (address.view === "folder" ? address.id : address.view);
/** The way to a folder. If it is too long, what is left out of the middle has to be reached too. */
export function crumbs(path, most) {
    const start = Math.max(0, path.length - Math.max(1, most));
    return { hidden: path.slice(0, start), shown: path.slice(start) };
}
/** Why something cannot go into the folder `into`, where a user looks for a place for it. */
export function whyNotInto(entry, from, into) {
    if (into.folder.path.some(({ id }) => id === entry.id))
        return "inside itself";
    if (into.id === from)
        return "here already";
    const isTaken = into.folder.entries.some(({ name }) => key(name) === key(entry.name));
    return isTaken ? "taken" : undefined;
}
/** So many folders stay in the memory. */
const KNOWN = 60;
/** Until a broken connection may be back. */
const PAUSE = 1000;
export class Current {
    id = api.ROOT;
    /** Nothing before the first answer, and after `close`. */
    folder;
    /** Where its user wants to be. Until the answer comes, that is not `id`. */
    #wanted = api.ROOT;
    /** Those that were there before, the last one at the end. */
    #known = new Map();
    #loading = new AbortController();
    #session = new AbortController();
    /** Shows at once what was in it the last time, or does nothing. `open` says what is in it now. */
    recall(id) {
        const folder = this.#known.get(id);
        if (!folder)
            return false;
        this.#loading.abort();
        this.#wanted = id;
        this.id = id;
        this.folder = folder;
        return true;
    }
    learn(id, folder) {
        this.#known.delete(id);
        this.#known.set(id, folder);
        const [oldest] = this.#known.keys();
        if (this.#known.size > KNOWN && oldest !== undefined)
            this.#known.delete(oldest);
    }
    /** Something has changed, and nobody knows in which of them. */
    forget() {
        this.#known.clear();
    }
    get known() {
        return this.#known;
    }
    /** False if its user has gone elsewhere before the answer came. Then nothing has changed. */
    async open(id) {
        this.#loading.abort();
        this.#loading = new AbortController();
        const { signal } = this.#loading;
        this.#wanted = id;
        try {
            const folder = await api.folder(id, signal);
            if (signal.aborted)
                return false;
            this.id = id;
            this.folder = folder;
            this.learn(id, folder);
            return true;
        }
        catch (error) {
            if (signal.aborted)
                return false;
            this.#wanted = this.id;
            if (error instanceof api.Failed && error.why === "gone")
                this.#known.delete(id);
            throw error;
        }
    }
    /** For signing out: nothing stays, and nothing is sent or comes later. */
    close() {
        this.#loading.abort();
        this.#session.abort();
        this.#session = new AbortController();
        this.#known.clear();
        this.id = api.ROOT;
        this.folder = undefined;
    }
    /** As it is on the screen now. */
    get asked() {
        return { id: this.id, seen: this.folder?.seen ?? "" };
    }
    /** Whether its user is on their way to another one. */
    get isLeaving() {
        return this.#wanted !== this.id;
    }
    /** With the same `id`, it can be sent again, also if the first try has arrived. */
    createFolder(name, asked = this.asked, id = api.newId()) {
        const place = { id, parent: asked.id, name };
        return this.#change(() => api.createFolder(place), asked);
    }
    /** Renames, moves, or both. */
    move(entry, parent, name, asked = this.asked) {
        return this.#change(() => api.move({ id: entry.id, parent, name }, asked.seen), asked);
    }
    async remove(entry, asked = this.asked) {
        let isRepeated = false;
        return this.#change(async () => {
            try {
                await api.remove(entry.id, asked.seen);
            }
            catch (error) {
                // Then the first try has arrived, and only its answer was lost.
                if (isRepeated && error instanceof api.Failed && error.why === "gone")
                    return;
                isRepeated = true;
                throw error;
            }
        }, asked);
    }
    /** Several changes that belong together, for example everything that brings a folder back. */
    all(act) {
        return this.#change(act, this.asked, false);
    }
    /** `seen` is that of the list it was chosen from. */
    restore(path, version, seen) {
        return this.#change(() => api.restore(path, version, seen), this.asked);
    }
    /**
     * Why it was not done, or nothing if it was. Afterwards the folder is loaded anew: after a success
     * for the new list, and if another device was faster, so that its user sees what there is now
     * before they decide again. If the folder itself is gone, this is the next one above, so `id` can
     * be another one afterwards.
     */
    async #change(act, asked, isRepeated = true) {
        const { id, folder } = this;
        const { signal } = this.#session;
        if (!folder)
            throw new Error("no folder is shown");
        let why = await failure(act);
        if (why === "offline" && isRepeated) {
            // Nobody knows whether it was done. The same request twice does no harm.
            await new Promise((resolve) => setTimeout(resolve, PAUSE));
            // The next one to sign in here may be somebody else.
            if (signal.aborted)
                return "signed out";
            if (!asked.signal?.aborted)
                why = await failure(act);
        }
        if (signal.aborted || api.isOut(why))
            return why;
        // Other folders may be wrong now too.
        this.#known.clear();
        // Whoever has gone elsewhere meanwhile stays there.
        if (this.#wanted === id)
            await this.#reload();
        return why;
    }
    /** What is on the screen stays if there is no answer. */
    async #reload() {
        const above = this.folder?.path.map(({ id }) => id) ?? [];
        for (const id of [...above.reverse(), api.ROOT]) {
            if ((await failure(() => this.open(id))) !== "gone")
                return;
        }
    }
}
/** Why it did not work, or nothing if it did. */
export async function failure(act) {
    try {
        await act();
        return undefined;
    }
    catch (error) {
        if (error instanceof api.Failed)
            return error.why;
        throw error;
    }
}
