import assert from "node:assert/strict";
import { test, type TestContext } from "node:test";
import * as api from "../src/api.ts";
import { type Item, Queue } from "../src/upload.ts";
import { browse, newId, ROOT, type Server, start } from "./server.ts";

/** As `api.upload`, which needs a browser. modules.test.ts has the real one. */
const send: typeof api.upload = async (target, file, signal, progress) => {
  const headers = { "lagune-file": api.ascii(target) };
  let answer: Response;
  try {
    progress?.(file.size);
    answer = await fetch("/web/upload", { method: "POST", headers, body: file, signal });
  } catch (error) {
    signal.throwIfAborted();
    throw new api.Failed("offline", error);
  }
  if (!answer.ok) throw new api.Failed(api.whyOf(answer.status, await answer.text()));
};

interface Setup {
  server: Server;
  queue: Queue;
  add(...files: File[]): Promise<void>;
  /** Until nothing is sent any more. */
  rest(): Promise<void>;
}

async function setUp(t: TestContext, pauses = [1, 1]): Promise<Setup> {
  const server = await start();
  const real = globalThis.fetch;
  t.after(() => {
    globalThis.fetch = real;
    server.close();
  });
  globalThis.fetch = await browse(server.url);
  const queue = new Queue(() => {}, { send, pauses });
  const rest = async () => {
    const isMoving = ({ state }: Item) => state === "waiting" || state === "sending";
    while (queue.items.some(isMoving)) await new Promise((resolve) => setTimeout(resolve, 2));
  };
  const add = async (...files: File[]) => queue.add(files, ROOT, await api.folder(ROOT));
  return { server, queue, add, rest };
}

const file = (name: string, text = name) => new File([text], name);

const states = (queue: Queue) =>
  queue.items.map(({ name, state, why }) => `${name}: ${state}${why ? `, ${why}` : ""}`);

const there = (server: Server) =>
  [...server.ada.tree.values()].map(({ name, bytes }) => `${name}: ${bytes}`).sort();

const put = (server: Server, name: string, text: string, id = newId()) => {
  server.ada.put("laptop", { id, parent: ROOT, name, bytes: Buffer.from(text) });
  return id;
};

test("several files arrive one after the other", async (t) => {
  const { server, queue, add, rest } = await setUp(t);
  await add(file("a", "1"), file("b", "22"), file(".git"));
  assert.equal(queue.isBusy, true);
  assert.deepEqual(queue.progress, { sent: 0, all: 3 });
  await rest();
  assert.deepEqual(states(queue), ["a: done", "b: done", ".git: failed, name"]);
  assert.deepEqual(there(server), ["a: 1", "b: 22"]);
  assert.deepEqual(queue.progress, { sent: 3, all: 3 });
  assert.equal(queue.isBusy, false);
  queue.clear();
  assert.deepEqual(queue.items, []);
});

test("for a name that is taken, its user decides, and the others go on", async (t) => {
  const { server, queue, add, rest } = await setUp(t);
  for (const name of ["a.txt", "b.txt", "c.txt"]) put(server, name, "old");
  put(server, "a (2).txt", "old");
  await add(file("a.txt", "new"), file("b.txt", "new"), file("c.txt", "new"), file("d.txt", "new"));
  await rest();
  assert.deepEqual(states(queue), ["a.txt: asking", "b.txt: asking", "c.txt: asking", "d.txt: done"]);
  assert.equal(queue.items[0]?.there?.size, 3);
  // Nothing was sent only to be refused.
  assert.equal(server.log.filter((line) => line.includes("upload")).length, 1);
  assert.equal(queue.isBusy, true);

  const [first, second, third] = queue.items as [Item, Item, Item];
  queue.decide(first, "keep both");
  queue.decide(second, "new version");
  queue.decide(third, "leave out");
  await rest();
  assert.deepEqual(states(queue), ["a (3).txt: done", "b.txt: done", "c.txt: left out", "d.txt: done"]);
  assert.deepEqual(there(server), [
    "a (2).txt: old",
    "a (3).txt: new",
    "a.txt: old",
    "b.txt: new",
    "c.txt: old",
    "d.txt: new",
  ]);
});

test("two files with the same name in one go do not replace each other", async (t) => {
  const { server, queue, add, rest } = await setUp(t);
  await add(file("a", "first"), file("a", "second"));
  await rest();
  assert.deepEqual(states(queue), ["a: done", "a: asking"]);
  assert.equal(queue.items[1]?.there?.size, 5);
  queue.decide(queue.items[1] as Item, "keep both");
  await rest();
  assert.deepEqual(there(server), ["a (2): second", "a: first"]);
});

test("a folder gets no version, and a name that only looks the same asks too", async (t) => {
  const { server, queue, add, rest } = await setUp(t);
  server.ada.put("laptop", { id: newId(), parent: ROOT, name: "ä", bytes: undefined });
  await add(file("a\u0308"));
  const [item] = queue.items as [Item];
  assert.equal(item.state, "asking");
  assert.throws(() => queue.decide(item, "new version"));
  assert.equal(item.state, "asking");
  queue.decide(item, "keep both");
  await rest();
  assert.equal(item.name, "a\u0308 (2)");
});

test("what came to the server meanwhile is not overwritten", async (t) => {
  const { server, queue, rest } = await setUp(t);
  const id = put(server, "a", "old");
  const old = await api.folder(ROOT);
  put(server, "a", "changed by the laptop", id);
  put(server, "b", "also new");
  queue.add([file("a", "mine"), file("b", "mine")], ROOT, old);
  const [first, second] = queue.items as [Item, Item];
  queue.decide(first, "new version");
  await rest();
  // Asks again, with what is there now.
  assert.deepEqual(states(queue), ["a: asking, changed", "b: asking"]);
  assert.equal(first.there?.size, 21);
  assert.equal(second.there?.size, 8);
  queue.decide(first, "new version");
  await rest();
  assert.deepEqual(there(server), ["a: mine", "b: also new"]);
});

test("a file that should get a version but was deleted meanwhile comes as a new one", async (t) => {
  const { server, queue, add, rest } = await setUp(t);
  const id = put(server, "a", "old");
  await add(file("a", "mine"));
  server.ada.delete("laptop", id);
  queue.decide(queue.items[0] as Item, "new version");
  await rest();
  assert.deepEqual(states(queue), ["a: done"]);
  assert.deepEqual(there(server), ["a: mine"]);
});

test("after a lost answer the file is there once", async (t) => {
  for (const lose of ["b", "a", "bbb", "aa", "bab"]) {
    await t.test(lose, async (t) => {
      const { server, queue, add, rest } = await setUp(t);
      put(server, "old", "old");
      server.lose = lose;
      await add(file("a"), file("old", "new"));
      queue.decide(queue.items[1] as Item, "new version");
      await rest();
      if (lose === "bbb") {
        // The next one does not have to try as often.
        assert.deepEqual(states(queue), ["a: failed, offline", "old: failed, offline"]);
        for (const item of queue.items) queue.retry(item);
        await rest();
      }
      assert.deepEqual(states(queue), ["a: done", "old: done"]);
      assert.deepEqual(there(server), ["a: a", "old: new"]);
      const versions = server.ada.journal.filter(({ isVersion }) => isVersion);
      assert.equal(versions.length, 3, "one for each file and one for the new version");
    });
  }
});

test("trying again sends the same file, also if it has arrived long ago", async (t) => {
  const { server, queue, add, rest } = await setUp(t, []);
  put(server, "old", "old");
  await add(file("old", "new"));
  // Nobody can see whether a version has arrived, because its id was there before.
  server.lose = "a";
  queue.decide(queue.items[0] as Item, "new version");
  await rest();
  assert.deepEqual(states(queue), ["old: failed, offline"]);
  queue.retry(queue.items[0] as Item);
  await rest();
  assert.deepEqual(states(queue), ["old: done"]);
  assert.equal(server.ada.journal.length, 2);
});

test("stopping ends one file or all, and says if one may have arrived", async (t) => {
  const { server, queue, add, rest } = await setUp(t);
  let release = () => {};
  server.hold = new Promise((resolve) => (release = resolve));
  t.after(() => release());
  await add(file("a"), file("b"), file("c"));
  const [a, b, c] = queue.items as [Item, Item, Item];
  while (a.sent === 0) await new Promise((resolve) => setTimeout(resolve, 2));
  queue.stop(b);
  queue.stop(a);
  while (c.state !== "sending") await new Promise((resolve) => setTimeout(resolve, 2));
  assert.deepEqual(states(queue), ["a: stopped, offline", "b: stopped", "c: sending"]);
  queue.stopAll();
  await rest();
  release();
  await new Promise((resolve) => setTimeout(resolve, 50));
  assert.deepEqual(there(server), []);
  server.hold = undefined;
  queue.retry(a);
  await rest();
  assert.deepEqual(there(server), ["a: a"]);
});

test("nothing is sent after signing out, not even by the next one to sign in", async (t) => {
  const { server, queue, add, rest } = await setUp(t, [30]);
  server.lose = "b";
  await add(file("secret"), file("secret 2"));
  while (server.lose) await new Promise((resolve) => setTimeout(resolve, 1));
  queue.end();
  await add(file("other"));
  await rest();
  await new Promise((resolve) => setTimeout(resolve, 60));
  assert.deepEqual(states(queue), ["other: done"]);
  assert.deepEqual(there(server), ["other: other"]);
});

test("who was signed out by somebody else learns which files are missing", async (t) => {
  const { server, queue, add, rest } = await setUp(t);
  put(server, "b", "old");
  await add(file("a"), file("b"), file("c"));
  server.revokeAll();
  await rest();
  const lost = ["a: failed, signed out", "b: failed, signed out", "c: failed, signed out"];
  assert.deepEqual(states(queue), lost);
  for (const item of queue.items) queue.retry(item);
  assert.deepEqual(states(queue), lost);
});

test("a full disk and a folder that is gone end the rest too", async (t) => {
  const { server, queue, add, rest } = await setUp(t);
  server.answer = 507;
  await add(file("a"), file("b"));
  await rest();
  assert.deepEqual(states(queue), ["a: failed, full", "b: failed, full"]);
  assert.equal(server.log.filter((line) => line.includes("upload")).length, 1);
  server.answer = undefined;
  queue.clear();

  const gone = newId();
  server.ada.put("laptop", { id: gone, parent: ROOT, name: "gone", bytes: undefined });
  const folder = await api.folder(gone);
  server.ada.delete("laptop", gone);
  queue.add([file("a"), file("b")], gone, folder);
  await add(file("c"));
  await rest();
  assert.deepEqual(states(queue), ["a: failed, gone", "b: failed, gone", "c: done"]);
});

test("a folder that was dropped here is no file, and the others still go", async (t) => {
  const { queue, add, rest } = await setUp(t);
  const folder = file("folder");
  // What browsers do with the bytes of a folder, or of a file that has changed since.
  folder.slice = () => {
    throw new DOMException("no", "NotReadableError");
  };
  await add(folder, file("a"));
  await rest();
  assert.deepEqual(states(queue), ["folder: failed, unreadable", "a: done"]);
});

test("10,000 files do not freeze the page", async (t) => {
  const { queue } = await setUp(t);
  const files = Array.from({ length: 10_000 }, (_, index) => file(`file ${index}`));
  const folder: api.Folder = { path: [], entries: [], seen: "0" };
  const start = performance.now();
  queue.add(files, ROOT, folder);
  const time = performance.now() - start;
  assert.ok(time < 500, `${time} ms`);
  queue.end();
});
