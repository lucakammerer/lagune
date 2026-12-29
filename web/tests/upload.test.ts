import assert from "node:assert/strict";
import { test, type TestContext } from "node:test";
import * as api from "../src/api.ts";
import { type Item, Queue } from "../src/upload.ts";
import { browse, newId, ROOT, type Server, start } from "./server.ts";

/** As `api.upload`, which needs a browser. modules.test.ts has the real one. */
const send: typeof api.upload = async (target, body, signal, progress, part) => {
  const headers = { "lagune-file": api.ascii(target), ...(part && { "lagune-part": JSON.stringify(part) }) };
  let answer: Response;
  try {
    progress?.(body.size);
    answer = await fetch(part ? "/web/part" : "/web/upload", { method: "POST", headers, body, signal });
  } catch (error) {
    signal.throwIfAborted();
    throw new api.Failed("offline", error);
  }
  if (!answer.ok) throw refusal(answer.status, await answer.text());
  return part ? api.parseArrived(await answer.json()) : body.size;
};

const refusal = (status: number, body = "") => new api.Failed(api.whyOf(status, body), undefined, { status });

interface Setup {
  server: Server;
  queue: Queue;
  add(...files: File[]): Promise<void>;
  /** Until nothing is sent any more. */
  rest(): Promise<void>;
}

async function setUp(t: TestContext, pauses = [1, 1], own = send, asks = 60_000, look = api.folder): Promise<Setup> {
  const server = await start();
  const real = globalThis.fetch;
  t.after(() => {
    globalThis.fetch = real;
    server.close();
  });
  globalThis.fetch = await browse(server.url);
  const queue = new Queue(() => {}, { send: own, pauses, longer: [], asks, look });
  const rest = async () => {
    const isMoving = ({ state }: Item) => state === "waiting" || state === "sending";
    while (queue.items.some(isMoving)) await new Promise((resolve) => setTimeout(resolve, 2));
  };
  const add = async (...files: File[]) => queue.add(files, ROOT, await api.folder(ROOT));
  return { server, queue, add, rest };
}

/** Lets time pass for whoever asks for the date, but not for timers. */
const passing = (t: TestContext) => {
  let passed = 0;
  t.mock.method(Date, "now", () => performance.timeOrigin + performance.now() + passed);
  return (time: number) => void (passed += time);
};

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

test("two files with the same name in one go are both kept, and only another go asks", async (t) => {
  const { server, queue, add, rest } = await setUp(t);
  await add(file("a", "first"), file("a", "second"), file("a", "third"), file("a (2)", "own"));
  await add(file("a", "later"));
  await rest();
  assert.deepEqual(states(queue), ["a: done", "a (3): done", "a (4): done", "a (2): done", "a: asking"]);
  assert.deepEqual(there(server), ["a (2): own", "a (3): second", "a (4): third", "a: first"]);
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

test("nothing fails for good while nobody sees the app, and all goes on when somebody does", async (t) => {
  let isDown = false;
  let tries = 0;
  const { server, queue, add, rest } = await setUp(t, [1, 1], async (...args) => {
    tries += 1;
    if (isDown) throw new api.Failed("offline");
    const arrived = await send(...args);
    if (tries === 1) {
      queue.see(false);
      isDown = true;
    }
    return arrived;
  });
  const film = large("film", 12);
  await add(film, file("photo"));
  while (tries < 4) await new Promise((resolve) => setTimeout(resolve, 2));
  await new Promise((resolve) => setTimeout(resolve, 50));
  assert.equal(tries, 4, "it goes on trying");
  assert.deepEqual(states(queue), ["film: sending", "photo: waiting"]);
  isDown = false;
  queue.see(true);
  await rest();
  assert.deepEqual(states(queue), ["film: done", "photo: done"]);
  assert.ok(await isWhole(server, "film", film));
  assert.equal(server.log.filter((line) => line === "POST /web/part 200").length, 4, "a part came twice");
});

test("a request that hangs since the app was in the background is sent again", async (t) => {
  let tries = 0;
  const { server, queue, add, rest } = await setUp(t, [1], (...args) => {
    tries += 1;
    if (tries > 1) return send(...args);
    return new Promise((_, reject) => args[2].addEventListener("abort", () => reject(args[2].reason)));
  });
  await add(file("photo"));
  while (tries === 0) await new Promise((resolve) => setTimeout(resolve, 2));
  const pass = passing(t);
  // A proxy may take that long for its answer.
  pass(60_000);
  queue.see(false);
  queue.see(true);
  await new Promise((resolve) => setTimeout(resolve, 20));
  assert.equal(tries, 1, "somebody only had a short look at another tab");
  queue.see(false);
  pass(60_000);
  queue.see(true);
  await rest();
  assert.deepEqual(there(server), ["photo: photo"]);
});

test("a question that hangs since the app was in the background holds nothing up either", async (t) => {
  let tries = 0;
  let looks = 0;
  const own: typeof send = async (...args) => {
    tries += 1;
    if (tries === 1) throw new api.Failed("offline");
    return send(...args);
  };
  const look: typeof api.folder = (parent, signal) => {
    looks += 1;
    if (looks > 1) return api.folder(parent, signal);
    return new Promise((_, reject) => signal?.addEventListener("abort", () => reject(signal.reason)));
  };
  // Whoever comes back does not wait for this pause.
  const { server, queue, add, rest } = await setUp(t, [600_000], own, 60_000, look);
  await add(file("photo"), file("other"));
  while (looks === 0) await new Promise((resolve) => setTimeout(resolve, 2));
  const pass = passing(t);
  queue.see(false);
  pass(60_000);
  queue.see(true);
  await rest();
  assert.deepEqual(there(server), ["other: other", "photo: photo"]);
});

test("whoever comes back again and again hears that the server is gone, unless something arrives in between", async (t) => {
  let isGone = false;
  let tries = 0;
  const { server, queue, add, rest } = await setUp(t, [], async (...args) => {
    tries += 1;
    // Every second part breaks, but not the question after it. The end is only an accident for a test that hangs.
    if (tries > 200) queue.end();
    if (args[1].size === 0 || (!isGone && tries % 3 !== 0)) return send(...args);
    queue.see(false);
    queue.see(true);
    throw new api.Failed("offline");
  });
  const film = large("film", 50);
  await add(film);
  await rest();
  assert.deepEqual(states(queue), ["film: done"]);
  assert.ok(await isWhole(server, "film", film));
  isGone = true;
  await add(file("photo"));
  await rest();
  assert.deepEqual(states(queue), ["film: done", "photo: failed, offline"]);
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

const MIB = 1024 * 1024;

/** With other bytes in each MiB, so that none of them can be in the place of another. */
const large = (name: string, size: number) =>
  new File(Array.from({ length: size }, (_, index) => new Uint8Array(MIB).fill(index + 1)), name);

const isWhole = async (server: Server, name: string, file: File) => {
  const node = [...server.ada.tree.values()].find((node) => node.name === name);
  return node?.bytes?.equals(Buffer.from(await file.arrayBuffer())) === true;
};

const partsOf = (server: Server) => server.log.filter((line) => line === "POST /web/part 200").length;

test("a large file goes on where its connection broke, however often", async (t) => {
  // Without a part that arrives in between, one more would be too many.
  const { server, queue, add, rest } = await setUp(t, [1]);
  const film = large("film", 24);
  server.lose = "-b--b--b--";
  await add(film, file("small"));
  await rest();
  assert.deepEqual(states(queue), ["film: done", "small: done"]);
  assert.ok(await isWhole(server, "film", film));
  // Three times the question where to go on, and 5 MiB four times until the last 4.
  assert.equal(partsOf(server), 8);
  assert.equal(server.log.filter((line) => line === "POST /web/upload 200").length, 1);
});

test("a large file whose last answer was lost is there once", async (t) => {
  const { server, queue, add, rest } = await setUp(t);
  put(server, "film", "old");
  const film = large("film", 6);
  await add(film);
  server.lose = "-a";
  queue.decide(queue.items[0] as Item, "new version");
  await rest();
  assert.deepEqual(states(queue), ["film: done"]);
  assert.ok(await isWhole(server, "film", film));
  assert.equal(server.ada.journal.length, 2);
  assert.equal(partsOf(server), 3);
});

test("under another name, no part has to come again", async (t) => {
  const starts: number[] = [];
  const { server, queue, add, rest } = await setUp(t, [], async (...args) => {
    const arrived = await send(...args);
    if (starts.length === 0) put(server, "film", "theirs");
    starts.push(args[4]?.start ?? -1);
    return arrived;
  });
  const film = large("film", 12);
  await add(film);
  await rest();
  assert.deepEqual(states(queue), ["film: asking"]);
  queue.decide(queue.items[0] as Item, "keep both");
  await rest();
  assert.deepEqual(states(queue), ["film (2): done"]);
  assert.ok(await isWhole(server, "film (2)", film));
  assert.deepEqual(starts, [0, 5 * MIB, 5 * MIB, 10 * MIB]);
});

test("a server that has lost the parts gets them again, and one that was stopped has none", async (t) => {
  let parts = 0;
  const { server, queue, add, rest } = await setUp(t, [1], async (...args) => {
    const arrived = await send(...args);
    parts += 1;
    if (parts === 1) await api.endParts(args[4]?.upload ?? "");
    if (parts === 4) queue.stopAll();
    return arrived;
  });
  const film = large("film", 12);
  await add(film);
  await rest();
  assert.deepEqual(states(queue), ["film: stopped"]);
  const ends = () => server.log.filter((line) => line === "POST /web/part/end 200").length;
  while (ends() < 2) await new Promise((resolve) => setTimeout(resolve, 2));
  const [item] = queue.items as [Item];
  assert.deepEqual([item.arrived, item.upload], [0, undefined]);
  queue.retry(item);
  await rest();
  assert.deepEqual(states(queue), ["film: done"]);
  assert.ok(await isWhole(server, "film", film));
});

test("a file that changes on the way is never there with a half of each", async (t) => {
  const [old, edited] = [large("film", 12), new File([new Uint8Array(12 * MIB)], "film")];
  let now = old;
  const { server, queue, add, rest } = await setUp(t, [1], async (...args) => {
    const arrived = await send(...args);
    now = edited;
    return arrived;
  });
  // Firefox reads whatever is there now, and Safari too if the time of the file is the same.
  const film = large("film", 12);
  film.slice = (...range) => now.slice(...range);
  await add(film);
  await rest();
  assert.deepEqual(states(queue), ["film: failed, edited"]);
  assert.equal(server.ada.tree.size, 0);
  queue.retry(queue.items[0] as Item);
  await rest();
  assert.deepEqual(states(queue), ["film: done"]);
  assert.ok(await isWhole(server, "film", edited));
});

test("a button after a failure begins with the first part, because the file can be another one", async (t) => {
  const starts: number[] = [];
  let isGone = false;
  const { server, queue, add, rest } = await setUp(t, [], async (...args) => {
    starts.push(args[4]?.start ?? -1);
    if (isGone) throw new api.Failed("offline");
    isGone = starts.length === 1;
    return send(...args);
  });
  const film = large("film", 12);
  await add(film);
  await rest();
  assert.deepEqual(states(queue), ["film: failed, offline"]);
  isGone = false;
  queue.retry(queue.items[0] as Item);
  await rest();
  assert.deepEqual(states(queue), ["film: done"]);
  assert.ok(await isWhole(server, "film", film));
  assert.deepEqual(starts.slice(0, 3), [0, 5 * MIB, 0]);
});

test("an error of the server or of somebody in front of it costs no part", async (t) => {
  for (const status of [500, 530]) {
    const starts: number[] = [];
    const { server, queue, add, rest } = await setUp(t, [1], async (...args) => {
      starts.push((args[4]?.start ?? 0) / MIB);
      if (starts.length === 3) throw refusal(status);
      return send(...args);
    });
    const film = large("film", 24);
    await add(film);
    await rest();
    assert.deepEqual(states(queue), ["film: done"], String(status));
    assert.ok(await isWhole(server, "film", film));
    assert.deepEqual(starts, [0, 5, 15, 15, 15, 20]);
  }
});

test("a server that loses the parts again and again does not get them for ever", async (t) => {
  let parts = 0;
  const { queue, add, rest } = await setUp(t, [1, 1], async (...args) => {
    const [, body, , , part] = args;
    if (body.size > 0) parts += 1;
    if (body.size === 0 || parts % 2 === 1) return send(...args);
    await api.endParts(part?.upload ?? "");
    throw refusal(500);
  });
  await add(large("film", 12));
  await rest();
  assert.deepEqual(states(queue), ["film: failed, server"]);
  // Of 12 MiB, 5 were lost three times.
  assert.equal(parts, 6);
});

test("a server that always fails at the end gets a file twice, and then the others", async (t) => {
  let ends = 0;
  const { queue, add, rest } = await setUp(t, [1, 1], async (...args) => {
    const [, body, , , part] = args;
    if (!part || body.size === 0 || part.start + body.size < part.size) return send(...args);
    ends += 1;
    await api.endParts(part.upload);
    throw refusal(500);
  });
  await add(large("film", 12), file("a"));
  await rest();
  assert.deepEqual(states(queue), ["film: failed, server", "a: done"]);
  assert.equal(ends, 2);
});

test("a server that restarts twice still gets everything", async (t) => {
  let parts = 0;
  const { server, queue, add, rest } = await setUp(t, [1, 1], async (...args) => {
    const [, body, , , part] = args;
    if (body.size > 0) parts += 1;
    if (body.size === 0 || (parts !== 3 && parts !== 5)) return send(...args);
    await api.endParts(part?.upload ?? "");
    throw new api.Failed("offline");
  });
  const film = large("film", 40);
  await add(film, file("a"), file("b"));
  await rest();
  assert.deepEqual(states(queue), ["film: done", "a: done", "b: done"]);
  assert.ok(await isWhole(server, "film", film));
});

test("after a button, what arrived before does not pass for the file as it is now", async (t) => {
  let sent = 0;
  const { server, queue, add, rest } = await setUp(t, [1], async (...args) => {
    sent += 1;
    if (sent > 3) return send(...args);
    if (sent === 1) await send(...args);
    if (sent < 3) {
      // Nor can the app look whether it is there.
      const { fetch } = globalThis;
      globalThis.fetch = () => {
        globalThis.fetch = fetch;
        return Promise.reject(new TypeError("offline"));
      };
    }
    throw new api.Failed("offline");
  });
  const note = file("a", "old");
  await add(note);
  await rest();
  assert.deepEqual(states(queue), ["a: failed, offline"]);
  note.arrayBuffer = () => file("a", "new").arrayBuffer();
  const [item] = queue.items as [Item];
  queue.retry(item);
  await rest();
  assert.deepEqual(states(queue), ["a: asking"]);
  queue.decide(item, "new version");
  await rest();
  assert.deepEqual(states(queue), ["a: done"]);
  assert.deepEqual(there(server), ["a: new"]);
});

/** Where the app reads a file as a stream the second time. */
const asFirefox = (t: TestContext) => t.mock.getter(navigator, "userAgent", () => "Firefox/1");

test("while a file is read once more, the app says so, and the server hears that somebody is there", async (t) => {
  asFirefox(t);
  let questions = 0;
  const { server, queue, add, rest } = await setUp(
    t,
    [],
    (...args) => {
      if (args[1].size === 0) questions += 1;
      return send(...args);
    },
    5,
  );
  const film = new File([large("", 12), "!"], "film");
  let release = () => {};
  const isRead = new Promise<void>((resolve) => (release = resolve));
  // Not in the pieces of the first time.
  film.stream = () => {
    const pieces = new TransformStream();
    const writer = pieces.writable.getWriter();
    const write = async () => {
      await isRead;
      for (let start = 0; start < film.size; start += 1_000_003) {
        await writer.write(new Uint8Array(await film.slice(start, start + 1_000_003).arrayBuffer()));
      }
      await writer.close();
    };
    write().catch(() => {});
    return pieces.readable;
  };
  await add(film);
  while (questions < 3) await new Promise((resolve) => setTimeout(resolve, 2));
  assert.equal(queue.items[0]?.isChecking, true);
  assert.equal(server.ada.tree.size, 0);
  release();
  await rest();
  assert.deepEqual(states(queue), ["film: done"]);
  assert.equal(queue.items[0]?.isChecking, undefined);
  assert.ok(await isWhole(server, "film", film));
});

test("the next part is read while the one before is on its way", async (t) => {
  let end = 0;
  const { queue, add, rest } = await setUp(t, [], async (...args) => {
    while (end <= 5 * MIB) await new Promise((resolve) => setTimeout(resolve, 2));
    return send(...args);
  });
  const film = large("film", 12);
  const { slice } = film;
  film.slice = (...range) => {
    end = Math.max(end, range[1] ?? 0);
    return slice.apply(film, range);
  };
  film.stream = () => {
    throw new Error("WebKit would put all of it into memory");
  };
  await add(film);
  await rest();
  assert.deepEqual(states(queue), ["film: done"]);
});

test("a request that does not end because its file has changed keeps no other file waiting", async (t) => {
  let hasChanged = false;
  const { server, queue, add, rest } = await setUp(t, [], (...args) => {
    const [, , signal, , part] = args;
    if (!part?.start) return send(...args);
    // As in WebKit.
    hasChanged = true;
    return new Promise<number>((_, reject) => signal.addEventListener("abort", () => reject(signal.reason)));
  });
  const film = large("film", 12);
  const { slice } = film;
  const refuse = () => Promise.reject(new DOMException("no", "NotFoundError"));
  film.slice = (...range) => {
    const part = slice.apply(film, range);
    return hasChanged ? Object.assign(part, { arrayBuffer: refuse }) : part;
  };
  await add(film, file("a"));
  await rest();
  assert.deepEqual(states(queue), ["film: failed, edited", "a: done"]);
  assert.deepEqual(there(server), ["a: a"]);
});

test("a disk that is slow and fails now and then ends no request", async (t) => {
  let looks = 0;
  let [now, most] = [0, 0];
  let isSending = false;
  const { server, queue, add, rest } = await setUp(t, [], async (...args) => {
    isSending = args[4]?.start === 5 * MIB;
    while (isSending && looks < 5) await new Promise((resolve) => setTimeout(resolve, 2));
    args[2].throwIfAborted();
    isSending = false;
    return send(...args);
  });
  const film = large("film", 12);
  const { slice } = film;
  film.slice = (...range) => {
    const part = slice.apply(film, range);
    if (!isSending || part.size > 1) return part;
    const look = async () => {
      const number = (looks += 1);
      now += 1;
      most = Math.max(most, now);
      // Longer than until the next one if they did not wait for each other.
      if (number === 3) await new Promise((resolve) => setTimeout(resolve, 1200));
      now -= 1;
      if (number !== 3) throw new DOMException("no", "NotReadableError");
      return new ArrayBuffer(1);
    };
    return Object.assign(part, { arrayBuffer: look });
  };
  await add(film);
  await rest();
  assert.deepEqual(states(queue), ["film: done"]);
  assert.ok(await isWhole(server, "film", film));
  assert.equal(most, 1);
});

test("a disk that does not answer keeps nobody from stopping", async (t) => {
  asFirefox(t);
  const { queue, add, rest } = await setUp(t);
  let reads = 0;
  const never = <T>() => {
    reads += 1;
    return new Promise<T>(() => {});
  };
  const [small, first, last] = [file("small"), large("first", 6), large("last", 6)];
  small.arrayBuffer = never;
  first.slice = () => Object.assign(new Blob(), { arrayBuffer: never });
  last.stream = () => new ReadableStream({ pull: () => never<void>() });
  await add(small, first, last, file("a"));
  for (const [index, item] of queue.items.slice(0, 3).entries()) {
    while (reads <= index) await new Promise((resolve) => setTimeout(resolve, 2));
    queue.stop(item);
  }
  await rest();
  assert.deepEqual(states(queue), ["small: stopped", "first: stopped", "last: stopped", "a: done"]);
});

test("a disk that has not answered since before a question keeps nobody from stopping either", async (t) => {
  let isAsked = false;
  const { server, queue, add, rest } = await setUp(t, [], (...args) => {
    if (!isAsked) put(server, "film", "theirs");
    isAsked = true;
    return send(...args);
  });
  const film = large("film", 12);
  const { slice } = film;
  film.slice = (...range) => {
    const part = slice.apply(film, range);
    if ((range[0] ?? 0) < 5 * MIB) return part;
    return Object.assign(part, { arrayBuffer: () => new Promise<ArrayBuffer>(() => {}) });
  };
  await add(film);
  await rest();
  assert.deepEqual(states(queue), ["film: asking"]);
  const [item] = queue.items as [Item];
  queue.decide(item, "keep both");
  // Now it waits for the disk, too.
  await new Promise((resolve) => setTimeout(resolve, 100));
  queue.stop(item);
  await rest();
  assert.deepEqual(states(queue), ["film (2): stopped"]);
});

test("whoever stops a file whose end the server is still checking learns that it may be there", async (t) => {
  const { server, queue, add, rest } = await setUp(t, [200], async (...args) => {
    const [, body, , , part] = args;
    const answer = send(...args);
    if (body.size === 0) setTimeout(() => queue.stopAll());
    else if (part && part.start + body.size === part.size) {
      answer.catch(() => {});
      throw new api.Failed("offline");
    }
    return answer;
  });
  let release = () => {};
  server.end = new Promise((resolve) => (release = resolve));
  t.after(() => release());
  await add(large("film", 6));
  while (!queue.items[0]?.why) await new Promise((resolve) => setTimeout(resolve, 2));
  release();
  assert.deepEqual(states(queue), ["film: stopped, offline"]);
  while (server.ada.tree.size === 0) await new Promise((resolve) => setTimeout(resolve, 2));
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
  folder.arrayBuffer = () => Promise.reject(new DOMException("no", "NotReadableError"));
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
