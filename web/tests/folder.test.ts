import assert from "node:assert/strict";
import { test, type TestContext } from "node:test";
import { type Entry, restore } from "../src/api.ts";
import { crumbs, Current, parseAddress, whyNotInto, writeAddress } from "../src/folder.ts";
import { browse, newId, ROOT, type Server, start } from "./server.ts";

const id = "1".repeat(32);
const file = "2".repeat(32);

test("every address leads back to the same place, and a wrong one to the root", () => {
  for (const [hash, address] of [
    ["#deleted", { view: "deleted" }],
    ["#recent", { view: "recent" }],
    [`#recent/${file}`, { view: "recent", file }],
    ["#deleted/12", { view: "deleted", file: "12" }],
    [`#${id}`, { view: "folder", id }],
    [`#${id}/${file}`, { view: "folder", id, file }],
  ] as const) {
    assert.deepEqual(parseAddress(hash), address);
    assert.equal(writeAddress(address), hash);
  }
  for (const hash of ["", "#", "#x", `#${id}0`, `#${id}/2`, `#${id}/`, "#Deleted", `#deleted/${id}`, "#deleted/0"]) {
    assert.deepEqual(parseAddress(hash), { view: "folder", id: ROOT }, hash);
  }
});

const entry = (name: string, folder = true): Entry => {
  return { id: name.padEnd(32, "0"), name, folder, size: null, changed: null };
};

test("a long way keeps its end, and the rest can be reached", () => {
  const path = ["a", "b", "c", "d"].map((name) => entry(name));
  const names = (most: number) => {
    const { hidden, shown } = crumbs(path, most);
    return [hidden, shown].map((part) => part.map(({ name }) => name).join(""));
  };
  assert.deepEqual(names(4), ["", "abcd"]);
  assert.deepEqual(names(2), ["ab", "cd"]);
  assert.deepEqual(names(0), ["abc", "d"]);
});

test("the dialog for moving says where something cannot go", () => {
  const moved = entry("a");
  const into = (path: Entry[], entries: Entry[] = []) => {
    return { id: path.at(-1)?.id ?? ROOT, folder: { path, entries, seen: "1" } };
  };
  assert.equal(whyNotInto(moved, ROOT, into([moved])), "inside itself");
  assert.equal(whyNotInto(moved, ROOT, into([moved, entry("b")])), "inside itself");
  assert.equal(whyNotInto(moved, ROOT, into([], [moved])), "here already");
  assert.equal(whyNotInto(moved, ROOT, into([entry("b")], [entry("a", false)])), "taken");
  assert.equal(whyNotInto(moved, ROOT, into([entry("b")], [entry("c")])), undefined);
});

/** The folder on the screen, in front of a server that has `Documents` with `a.txt` in it. */
async function open(t: TestContext): Promise<{ server: Server; current: Current }> {
  const server = await start();
  const real = globalThis.fetch;
  t.after(() => {
    globalThis.fetch = real;
    server.close();
  });
  const ask = await browse(server.url);
  globalThis.fetch = ask;
  server.ada.put("laptop", { id, parent: ROOT, name: "Documents", bytes: undefined });
  server.ada.put("laptop", { id: file, parent: id, name: "a.txt", bytes: Buffer.from("one") });
  server.log.length = 0;
  const current = new Current();
  await current.open(id);
  return { server, current };
}

const names = ({ folder }: Current) => folder?.entries.map(({ name }) => name).sort();

function only({ folder }: Current): Entry {
  assert.equal(folder?.entries.length, 1);
  return folder.entries[0] as Entry;
}

test("after a change, the folder shows it", async (t) => {
  const { current } = await open(t);
  assert.equal(await current.createFolder("new"), undefined);
  assert.deepEqual(names(current), ["a.txt", "new"]);
  const [folder] = current.folder?.entries.filter(({ folder }) => folder) ?? [];
  const old = current.folder?.entries.find(({ id }) => id === file);
  assert.ok(folder && old);
  assert.equal(await current.move(old, id, "b.txt"), undefined);
  assert.deepEqual(names(current), ["b.txt", "new"]);
  assert.equal(await current.move(old, folder.id, "b.txt"), undefined);
  assert.deepEqual(names(current), ["new"]);
  assert.equal(await current.remove(folder), undefined);
  assert.deepEqual(names(current), []);
  const { seen } = current.asked;
  assert.equal(await current.all(() => restore("Documents/new/b.txt", 2, seen)), undefined);
  assert.deepEqual(names(current), ["new"]);
});

test("if another device was faster, nothing is done before its user has seen that", async (t) => {
  const { server, current } = await open(t);
  const old = only(current);
  server.ada.put("laptop", { id: file, parent: id, name: "a.txt", bytes: Buffer.from("second") });
  assert.equal(await current.remove(old), "changed");
  assert.equal(only(current).size, 6);
  assert.equal(await current.remove(only(current)), undefined);
  assert.deepEqual(names(current), []);
});

test("a question counts for what was there when it was opened", async (t) => {
  const { server, current } = await open(t);
  const old = only(current);
  const { asked } = current;
  server.ada.put("laptop", { id: file, parent: id, name: "a.txt", bytes: Buffer.from("second") });
  // The list below the question is loaded anew, for example because an upload has arrived.
  await current.open(id);
  assert.equal(await current.remove(old, asked), "changed");
  assert.equal(await current.move(old, id, "b.txt", asked), "changed");
  assert.deepEqual(names(current), ["a.txt"]);
});

test("nothing is sent again if nobody waits for it any more", async (t) => {
  const { server, current } = await open(t);
  for (const act of [
    (signal: AbortSignal) => current.remove(only(current), { ...current.asked, signal }),
    (signal: AbortSignal) => current.move(only(current), id, "b.txt", { ...current.asked, signal }),
    (signal: AbortSignal) => current.createFolder("new", { ...current.asked, signal }),
  ]) {
    server.lose = "b";
    const closing = new AbortController();
    const change = act(closing.signal);
    while (server.lose) await new Promise((resolve) => setTimeout(resolve, 5));
    closing.abort();
    assert.equal(await change, "offline");
    assert.deepEqual(names(current), ["a.txt"]);
  }
});

test("what is gone before the first try was deleted by somebody else", async (t) => {
  const { server, current } = await open(t);
  const old = only(current);
  server.ada.delete("laptop", file);
  assert.equal(await current.remove(old), "gone");
});

test("a folder that was open before is there at once, but not after a change", async (t) => {
  const { server, current } = await open(t);
  assert.equal(current.recall(ROOT), false, "it has never been open");
  await current.open(ROOT);
  const asked = server.log.length;
  assert.equal(current.recall(id), true);
  assert.deepEqual([current.id, names(current)], [id, ["a.txt"]]);
  assert.equal(server.log.length, asked, "without a request");
  // Its answer is late, and must not take the place of the one that was recalled meanwhile.
  await current.open(ROOT);
  const late = current.open(ROOT);
  current.recall(id);
  assert.deepEqual([await late, current.id], [false, id]);
  await current.open(id);
  assert.equal(await current.move(only(current), id, "b.txt"), undefined);
  assert.equal(current.recall(ROOT), false, "the size of a folder above may have changed");
  await current.open(ROOT);
  current.close();
  assert.equal(current.recall(ROOT), false, "the next one to sign in may be somebody else");
});

test("a name that is taken shows what has it", async (t) => {
  const { server, current } = await open(t);
  server.ada.put("laptop", { id: newId(), parent: id, name: "b.txt", bytes: Buffer.from("new") });
  assert.equal(await current.move(only(current), id, "b.txt"), "taken");
  assert.deepEqual(names(current), ["a.txt", "b.txt"]);
});

test("a folder that is gone leads to the next one above", async (t) => {
  const { server, current } = await open(t);
  const deep = newId();
  server.ada.put("laptop", { id: deep, parent: id, name: "deep", bytes: undefined });
  await current.open(deep);
  server.ada.delete("laptop", deep);
  assert.equal(await current.createFolder("new"), "gone");
  assert.equal(current.id, id);
  assert.deepEqual(names(current), ["a.txt"]);
  server.ada.delete("laptop", id);
  assert.equal(await current.createFolder("new"), "gone");
  assert.equal(current.id, ROOT);
  await assert.rejects(current.open(id), { why: "gone" });
  assert.equal(current.id, ROOT);
});

test("a lost answer is no failure, and nothing is done twice", async (t) => {
  for (const lose of ["b", "a"]) {
    await t.test(lose === "b" ? "the request is lost" : "the answer is lost", async (t) => {
      const { server, current } = await open(t);
      server.lose = lose;
      assert.equal(await current.createFolder("new"), undefined);
      server.lose = lose;
      const old = current.folder?.entries.find(({ id }) => id === file);
      assert.ok(old);
      assert.equal(await current.move(old, id, "b.txt"), undefined);
      server.lose = lose;
      assert.equal(await current.remove(old), undefined);
      assert.deepEqual(names(current), ["new"]);
    });
  }
  await t.test("without a connection", async (t) => {
    const { server, current } = await open(t);
    server.lose = "bb";
    assert.equal(await current.createFolder("new"), "offline");
    assert.deepEqual(names(current), ["a.txt"], "what was there can still be seen");
  });
});

test("who has gone elsewhere or signed out is not brought back", async (t) => {
  const { server, current } = await open(t);
  const late = current.open(id);
  const root = current.open(ROOT);
  assert.deepEqual([await late, await root], [false, true]);
  assert.deepEqual(names(current), ["Documents"]);

  await current.open(id);
  const change = current.createFolder("new");
  const elsewhere = current.open(ROOT);
  assert.deepEqual([await change, await elsewhere], [undefined, true]);
  assert.equal(current.id, ROOT);

  // The next one to sign in must not send what the last one wanted.
  server.lose = "b";
  const again = current.createFolder("secret");
  while (server.lose) await new Promise((resolve) => setTimeout(resolve, 5));
  current.close();
  await current.open(ROOT);
  const asked = server.log.length;
  assert.equal(await again, "signed out");
  assert.equal(server.log.length, asked);
  assert.deepEqual(names(current), ["Documents"]);
});

test("every other refusal says why", async (t) => {
  const { server, current } = await open(t);
  assert.equal(await current.createFolder(".git"), "name");
  server.answer = 507;
  assert.equal(await current.createFolder("new"), "full");
  server.answer = 500;
  assert.equal(await current.createFolder("new"), "server");
  server.revokeAll();
  assert.equal(await current.createFolder("new"), "signed out");
});
