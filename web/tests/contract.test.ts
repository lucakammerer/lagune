// What the app expects of the server. It runs against the server of the tests, and with `LAGUNE_SERVER` against a real
// one with an empty account `ada`, whose password is the one in server.ts:
// LAGUNE_SERVER=http://localhost:4848 node --test tests/contract.test.ts

import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { after, before, test } from "node:test";
import { ascii, type Folder, type Part, type Place, parseArrived, parseBranches, parseDeleted, parseFolder, parseStart, parseVersions } from "../src/api.ts";
import { browse, codeOf, early, newId, PASSWORD, ROOT, start } from "./server.ts";

let url = process.env["LAGUNE_SERVER"] ?? "";
let close = () => {};
let here: typeof fetch;
let elsewhere: typeof fetch;

before(async () => {
  if (!url) ({ url, close } = await start());
  here = await browse(url, "ada", "here");
  elsewhere = await browse(url, "ada", "elsewhere");
});

after(() => close());

async function post(ask: typeof fetch, what: string, body: object): Promise<string> {
  const headers = { "content-type": "application/json" };
  return said(await ask(`/web/${what}`, { method: "POST", headers, body: JSON.stringify(body) }));
}

async function upload(ask: typeof fetch, target: object, body: string): Promise<string> {
  const headers = { "lagune-file": ascii(target as { id: string; seen: string }) };
  return said(await ask("/web/upload", { method: "POST", headers, body }));
}

/** Where the next part begins, or as `said`. */
async function part(ask: typeof fetch, target: Place, part: Part, body: Uint8Array<ArrayBuffer>) {
  const headers = { "lagune-file": ascii(target), "lagune-part": JSON.stringify(part) };
  const answer = await ask("/web/part", { method: "POST", headers, body });
  return answer.ok ? parseArrived(await answer.json()) : said(answer);
}

/** The status, and which of the two conflicts it is. */
async function said(answer: Response): Promise<string> {
  const { error = "" } = Object(await answer.json().catch(() => ({})));
  return `${answer.status} ${error}`.trim();
}

async function look(id: string): Promise<Folder> {
  return parseFolder(await (await here(`/web/folder/${id}`)).json());
}

async function newFolder(parent = ROOT, name = newId()): Promise<string> {
  const id = newId();
  assert.equal(await post(here, "create", { id, parent, name }), "200");
  return id;
}

async function newFile(parent: string, name: string, body: string): Promise<string> {
  const id = newId();
  assert.equal(await upload(here, { id, parent, name }, body), "200");
  return id;
}

test("a folder says what is in it, how large it is and since when", async () => {
  const folder = await newFolder();
  const inside = await newFolder(folder, "inside");
  const file = await newFile(folder, `neu "ä" 😀.txt`, "wörld");
  const { path, entries, seen } = await look(folder);
  assert.deepEqual(path.map(({ id }) => id), [folder]);
  assert.notEqual(seen, "");
  assert.equal((await look(folder)).seen, seen, "the same as long as nothing changes");
  const [first, second] = entries.toSorted((a, b) => Number(b.folder) - Number(a.folder));
  assert.partialDeepStrictEqual(first, { id: inside, name: "inside", folder: true, size: null });
  assert.partialDeepStrictEqual(second, { id: file, name: `neu "ä" 😀.txt`, folder: false, size: 6 });
  assert.ok(Math.abs(Date.now() / 1000 - (second?.changed ?? 0)) < 60, String(second?.changed));
});

test("a file in parts is there when all of them are", async () => {
  const parent = await newFolder();
  const bytes = new Uint8Array(randomBytes(12 * 1024 * 1024));
  const size = bytes.length;
  const upload = newId();
  const place = { id: newId(), parent, name: "film" };
  const first = bytes.subarray(0, 5 * 1024 * 1024);
  const arrived = Number(await part(here, place, { upload, start: 0, size }, first));
  assert.ok(arrived > 0 && arrived <= first.length, String(arrived));
  // One that comes twice or too early, and only the question.
  for (const [start, body] of [[0, first], [arrived + 1, first], [arrived, bytes.subarray(0, 0)]] as const) {
    assert.equal(await part(here, place, { upload, start, size }, body), arrived);
  }
  assert.equal(await part(elsewhere, place, { upload, start: arrived, size }, first), 0);
  assert.deepEqual((await look(parent)).entries, []);
  // The answer can be lost.
  for (let tries = 0; tries < 2; tries += 1) {
    assert.equal(await part(here, place, { upload, start: arrived, size }, bytes.subarray(arrived)), size);
  }
  assert.partialDeepStrictEqual((await look(parent)).entries, [{ id: place.id, size }]);
  const file = await here(`/web/file/${place.id}`);
  assert.ok(Buffer.from(await file.arrayBuffer()).equals(bytes));

  const taken = { id: newId(), parent, name: "film" };
  assert.equal(await part(here, taken, { upload: newId(), start: 0, size: size + 1 }, first), "409 taken");
  const other = { id: newId(), parent, name: "other" };
  const stopped = { upload: newId(), start: 0, size };
  assert.equal(await part(here, other, stopped, first), arrived);
  assert.equal(await post(here, "part/end", { upload: stopped.upload }), "200");
  assert.equal(await part(here, other, { ...stopped, start: arrived }, first), 0);
});

test("the same request twice is done once", async () => {
  const folder = await newFolder();
  const place = { id: newId(), parent: folder, name: "a" };
  for (let tries = 0; tries < 2; tries += 1) {
    assert.equal(await upload(here, place, "one"), "200");
  }
  const { seen } = await look(folder);
  const moved = { ...place, name: "b", seen };
  for (let tries = 0; tries < 2; tries += 1) {
    assert.equal(await upload(here, { id: place.id, seen }, "two"), "200");
  }
  for (let tries = 0; tries < 2; tries += 1) assert.equal(await post(here, "move", moved), "200");
  const { entries } = await look(folder);
  assert.deepEqual(entries.map(({ name }) => name), ["b"]);
  const versions = await (await here(`/web/versions/${place.id}`)).json();
  assert.equal(parseVersions(versions).versions.length, 2);
  assert.equal(await post(here, "delete", { id: place.id, seen }), "200");
  assert.equal(await post(here, "delete", { id: place.id, seen }), "200");
});

test("nothing is replaced that has this name already", async () => {
  const folder = await newFolder();
  await newFile(folder, "a", "one");
  const other = await newFile(folder, "b", "two");
  const { seen } = await look(folder);
  assert.equal(await upload(here, { id: newId(), parent: folder, name: "a" }, "x"), "409 taken");
  assert.equal(await post(here, "create", { id: newId(), parent: folder, name: "a" }), "409 taken");
  const move = { id: other, parent: folder, name: "a", seen };
  assert.equal(await post(here, "move", move), "409 taken");
  assert.deepEqual((await look(folder)).entries.map(({ size }) => size), [3, 3]);
});

test("what another device has changed is not touched before somebody has seen it", async () => {
  const folder = await newFolder();
  const file = await newFile(folder, "a", "one");
  const inside = await newFolder(folder, "inside");
  const { seen } = await look(folder);
  assert.equal(await upload(elsewhere, { id: file, seen }, "theirs"), "200");
  const place = { id: file, parent: folder, name: "b" };
  assert.equal(await upload(here, { id: file, seen }, "mine"), "409 changed");
  assert.equal(await post(here, "move", { ...place, seen }), "409 changed");
  assert.equal(await post(here, "delete", { id: file, seen }), "409 changed");
  assert.equal(await (await here(`/web/file/${file}`)).text(), "theirs");
  // Something else has not changed.
  assert.equal(await post(here, "delete", { id: inside, seen }), "200");
  const now = await look(folder);
  assert.equal(await post(here, "move", { ...place, seen: now.seen }), "200");
  // What was done from here since then was no other device.
  assert.equal(await upload(here, { id: file, seen: now.seen }, "mine"), "200");
});

test("a folder is not deleted if something came into it", async () => {
  const above = await newFolder();
  const folder = await newFolder(above, "folder");
  const deep = await newFolder(folder, "deep");
  const before = await look(above);
  const late = { id: newId(), parent: deep, name: "late" };
  assert.equal(await upload(elsewhere, late, "late"), "200");
  assert.equal(await post(here, "delete", { id: folder, seen: before.seen }), "409 changed");
  assert.equal(await (await here(`/web/file/${late.id}`)).text(), "late");
  const { seen } = await look(above);
  assert.equal(await post(here, "delete", { id: folder, seen }), "200");
  assert.equal((await here(`/web/file/${late.id}`)).status, 404);
  assert.deepEqual((await look(above)).entries, []);
});

test("names that no device can have, and places that do not exist, are refused", async () => {
  const folder = await newFolder();
  const inside = await newFolder(folder, "inside");
  const { seen } = await look(ROOT);
  for (const name of ["", ".", "..", "a/b", "ä".repeat(128), ".git", ".GIT"]) {
    const place = { id: newId(), parent: folder, name };
    assert.equal(await post(here, "create", place), "400 name", name);
    assert.equal(await upload(here, place, "x"), "400 name", name);
    assert.equal(await post(here, "move", { ...place, id: inside, seen }), "400 name", name);
  }
  const reserved = { id: newId(), parent: ROOT, name: ".cloud-unfinished" };
  assert.equal(await post(here, "create", reserved), "400 name");
  assert.equal(await post(here, "move", { id: folder, parent: inside, name: "a", seen }), "400 itself");
  const nowhere = { id: newId(), parent: newId(), name: "a" };
  assert.equal(await post(here, "create", nowhere), "404");
  assert.equal(await upload(here, nowhere, "x"), "404");
  assert.equal(await post(here, "move", { ...nowhere, id: inside, seen }), "404");
  assert.equal(await upload(here, { id: newId(), seen }, "x"), "404");
  assert.equal((await here(`/web/folder/${newId()}`)).status, 404);
  assert.equal((await here(`/web/versions/${folder}`)).status, 404);
});

test("older versions and deleted files come back", async () => {
  const name = newId();
  const folder = await newFolder(ROOT, name);
  const file = await newFile(folder, "a", "one");
  const { seen } = await look(folder);
  assert.equal(await upload(elsewhere, { id: file, seen }, "second"), "200");
  const versions = async (id: string) =>
    parseVersions(await (await here(`/web/versions/${id}`)).json());
  const { path, versions: both, seen: before } = await versions(file);
  assert.equal(path, `${name}/a`);
  assert.deepEqual(
    both.map(({ size, device, current }) => ({ size, device, current })),
    [
      { size: 6, device: "elsewhere", current: true },
      { size: 3, device: "here", current: false },
    ],
  );
  const [second, first] = both.map(({ version }) => version);
  assert.equal(await (await here(`/web/file/${file}?version=${first}`)).text(), "one");
  const third = { id: file, seen: before };
  assert.equal(await upload(elsewhere, third, "a third"), "200");
  assert.equal(await post(here, "restore", { path, version: first, seen: before }), "409 changed");
  assert.equal(await (await here(`/web/file/${file}`)).text(), "a third");
  const now = (await versions(file)).seen;
  assert.equal(await post(here, "restore", { path, version: first, seen: now }), "200");
  // The same once more, because the answer was lost.
  assert.equal(await post(here, "restore", { path, version: first, seen: now }), "200");
  assert.equal(await (await here(`/web/file/${file}`)).text(), "one");
  assert.equal((await versions(file)).versions.length, 4);

  assert.equal(await post(here, "delete", { id: folder, seen: (await look(ROOT)).seen }), "200");
  const deleted = async () => parseDeleted(await (await here("/web/deleted")).json());
  const { files: [last], seen: then } = await deleted();
  assert.partialDeepStrictEqual(last, { path, size: 3 });
  assert.equal(await post(here, "restore", { path, version: last?.version }), "422");
  assert.equal(await post(here, "restore", { path, version: last?.version, seen: then }), "200");
  assert.ok(!(await deleted()).files.some((file) => file.path === path));
  const again = (await look(ROOT)).entries.find((entry) => entry.name === name);
  const back = (await look(again?.id ?? "")).entries[0];
  assert.equal(await (await here(`/web/file/${back?.id}`)).text(), "one");
  const { seen: latest } = await versions(back?.id ?? "");
  assert.equal(await post(here, "restore", { path, version: second, seen: latest }), "200");
  assert.equal(await post(here, "restore", { path: `${name}/never`, version: first, seen: latest }), "404");

  // A deleted one, where somebody else has put something new meanwhile.
  assert.equal(await post(here, "delete", { id: back?.id, seen: (await look(ROOT)).seen }), "200");
  const { files: gone, seen: old } = await deleted();
  const version = gone.find((file) => file.path === path)?.version;
  const fresh = { id: newId(), parent: again?.id ?? "", name: "a" };
  assert.equal(await upload(elsewhere, fresh, "new"), "200");
  assert.equal(await post(here, "restore", { path, version, seen: old }), "409 changed");
  assert.equal(await (await here(`/web/file/${fresh.id}`)).text(), "new");
});

test("a whole deletion comes back at once, where it was", async () => {
  const above = await newFolder();
  const folder = await newFolder(above, "folder");
  await newFolder(folder, "empty");
  await newFile(folder, "a", "one");
  await newFile(folder, "b", "second");
  const ask = async (what: string, body: object) => {
    const headers = { "content-type": "application/json" };
    const answer = await here(`/web/${what}`, { method: "POST", headers, body: JSON.stringify(body) });
    return [answer.status, JSON.parse((await answer.text()) || "{}")];
  };
  const trash = async () => parseDeleted(await (await here("/web/deleted")).json());
  const gone = { id: folder, seen: (await look(above)).seen };
  const [, { deletion }] = await ask("delete", gone);
  assert.equal(typeof deletion, "string");
  assert.deepEqual(await ask("delete", gone), [200, { deletion }], "the answer was lost");
  const { files, folders } = await trash();
  const index = folders.findIndex((one) => one.deletion === deletion);
  assert.partialDeepStrictEqual(folders[index], { files: 2, device: "here" });
  assert.match(folders[index]?.path ?? "", /\/folder$/);
  assert.equal(files.filter((file) => file.folder === index).length, 2);

  // Another name of the folder above makes no difference, and nothing is replaced.
  const place = { id: above, parent: ROOT, name: newId() };
  assert.equal(await post(elsewhere, "move", { ...place, seen: (await look(ROOT)).seen }), "200");
  const other = await newFolder(above, "folder");
  const inTheWay = `${place.name}/folder`;
  assert.deepEqual(await ask("undelete", { deletion }), [409, { error: "taken", path: inTheWay }]);
  const [status, back] = await ask("undelete", { deletion, name: "folder (2)" });
  assert.equal(status, 200);
  assert.partialDeepStrictEqual(back, { parent: above, name: "folder (2)", path: `${inTheWay} (2)`, files: 2, made: 0 });
  assert.partialDeepStrictEqual(await ask("undelete", { deletion }), [200, { id: back.id }], "twice is once");
  assert.deepEqual((await look(back.id)).entries.map(({ name }) => name).sort(), ["a", "b", "empty"]);
  assert.deepEqual((await look(above)).entries.map(({ id }) => id).sort(), [other, back.id].sort());
  assert.ok(!(await trash()).folders.some((one) => one.deletion === deletion));
  assert.equal(await post(here, "undelete", { deletion: "0-0" }), "409 changed");
});

test("a single file comes back into its folder, and never in the place of another one", async () => {
  const above = await newFolder();
  const folder = await newFolder(above, "folder");
  const ids = [await newFile(folder, "a", "one"), await newFile(folder, "b", "second")];
  const ask = async (what: string, body: object) => {
    const headers = { "content-type": "application/json" };
    const answer = await here(`/web/${what}`, { method: "POST", headers, body: JSON.stringify(body) });
    return [answer.status, JSON.parse((await answer.text()) || "{}")];
  };
  const trash = async () => {
    const { files } = parseDeleted(await (await here("/web/deleted")).json());
    return new Map(files.map(({ path, deletion }) => [path, deletion]));
  };
  const name = (await look(ROOT)).entries.find(({ id }) => id === above)?.name ?? "";

  const changed = (await look(folder)).entries.find(({ name }) => name === "a")?.changed;
  assert.ok(changed);
  await new Promise((resolve) => setTimeout(resolve, 1100));

  // Its folder is there, under another name.
  const [, { deletion }] = await ask("delete", { id: ids[0], seen: (await look(folder)).seen });
  assert.equal((await trash()).get(`${name}/folder/a`), deletion);
  assert.equal(await post(here, "move", { id: folder, parent: above, name: "now", seen: (await look(above)).seen }), "200");
  const other = await newFile(folder, "a", "new");
  assert.deepEqual(await ask("undelete", { deletion }), [409, { error: "taken", path: `${name}/now/a` }]);
  assert.partialDeepStrictEqual(await ask("undelete", { deletion, name: "a (2)" }),
    [200, { parent: folder, name: "a (2)", path: `${name}/now/a (2)`, files: 1, made: 0 }]);
  assert.equal(await (await here(`/web/file/${other}`)).text(), "new");
  assert.equal((await look(folder)).entries.find(({ name }) => name === "a (2)")?.changed, changed, "it has not changed");

  // Its folder is gone. The first file makes it anew, and the next one finds it.
  await ask("delete", { id: folder, seen: (await look(above)).seen });
  const gone = await trash();
  const [status, first] = await ask("undelete", { deletion: gone.get(`${name}/now/a`) });
  assert.equal(status, 200);
  assert.partialDeepStrictEqual(first, { path: `${name}/now/a`, files: 1, made: 1 });
  assert.equal(await post(here, "move", { id: first.parent, parent: above, name: "later", seen: (await look(above)).seen }), "200");
  const second = [200, { parent: first.parent, path: `${name}/later/b`, files: 1, made: 0 }];
  assert.partialDeepStrictEqual(await ask("undelete", { deletion: gone.get(`${name}/now/b`) }), second);
  assert.partialDeepStrictEqual(await ask("undelete", { deletion: gone.get(`${name}/now/b`) }), second, "twice is once");
  assert.deepEqual([...(await trash()).keys()].filter((path) => path.startsWith(name)), [`${name}/now/a (2)`]);
});

test("all folders come at once, without files", async () => {
  const folder = await newFolder();
  const inside = await newFolder(folder, "inside \u202e 😀");
  await newFile(inside, "file", "x");
  const { folders, cut } = parseBranches(await (await here("/web/folders")).json());
  assert.equal(cut, false);
  const ours = folders.filter(({ id }) => id === folder || id === inside);
  assert.deepEqual(ours.toSorted((a, b) => Number(a.id === inside) - Number(b.id === inside)), [
    { id: folder, parent: ROOT, name: ours.find(({ id }) => id === folder)?.name },
    { id: inside, parent: folder, name: "inside \u202e 😀" },
  ]);
  assert.ok(!folders.some(({ name }) => name === "file"));
});

test("the page has in it what the first frame needs, and nothing can break out of it", async () => {
  const name = `</script><script>alert(1)</script><!-- ${newId()}`.replaceAll("/", "∕");
  await newFolder(ROOT, name);
  const read = (html: string) => {
    const [, json = ""] = /<script type="application\/json" id="start">([^<]*)<\/script>/.exec(html) ?? [];
    return parseStart(json);
  };
  const page = await here("/");
  assert.match(String(page.headers.get("content-security-policy")), /trusted-types 'none'/);
  const start = read(await page.text());
  assert.partialDeepStrictEqual(start, { isDemo: false, account: "ada", until: null });
  assert.ok(start.root?.entries.some((entry) => entry.name === name));
  assert.equal(start.root?.seen, (await look(ROOT)).seen);
  assert.ok(start.branches?.folders.some((folder) => folder.name === name));
  const nobody = read(await (await fetch(url)).text());
  assert.deepEqual(nobody, { isDemo: false, account: undefined, root: undefined, branches: undefined, until: null });
});

interface Signed {
  id: string;
  name: string;
  current: boolean;
}

const browsers = async (ask: typeof fetch): Promise<Signed[]> =>
  Object(await (await ask("/web/browsers")).json()).browsers;

test("a browser that is signed out gets nothing more", async () => {
  const other = await browse(url, "ada", "other");
  const third = await browse(url, "ada", "third");
  const all = await browsers(here);
  assert.deepEqual(all.filter(({ current }) => current).map(({ name }) => name), ["here"]);
  for (const name of ["elsewhere", "other", "third"]) assert.ok(all.some((one) => one.name === name), name);
  const id = all.find(({ name }) => name === "other")?.id;
  assert.equal(await post(here, "browsers/out", { id }), "422");
  assert.equal(await post(here, "browsers/out", { id, password: "wrong" }), "403 password");
  assert.equal(await post(here, "browsers/out", { others: true, password: "wrong" }), "403 password");
  assert.equal((await other("/web/browsers")).status, 200, "nothing has happened yet");
  assert.equal(await post(here, "browsers/out", { id, password: PASSWORD }), "200");
  assert.equal((await other("/web/browsers")).status, 401);
  assert.equal((await third("/web/browsers")).status, 200);
  assert.ok(!(await browsers(here)).some(({ name }) => name === "other"));
  assert.equal(await post(here, "browsers/out", { others: true, password: PASSWORD }), "200");
  assert.equal((await third("/web/browsers")).status, 401);
  assert.deepEqual((await browsers(here)).map(({ name }) => name), ["here"]);
  elsewhere = await browse(url, "ada", "elsewhere");
});

test("devices are signed out only with the password, and no browser with them", async () => {
  assert.equal(await post(here, "devices/out", { others: true }), "422");
  assert.equal(await post(here, "devices/out", { others: true, password: "wrong" }), "403 password");
  assert.equal(await post(here, "devices/out", { password: PASSWORD }), "400");
  assert.equal(await post(here, "devices/out", { id: "nobody", password: PASSWORD }), "200");
  assert.equal(await post(here, "devices/out", { others: true, password: PASSWORD }), "200");
  assert.equal((await elsewhere("/web/recent")).status, 200);
});

test("another password signs out all other browsers, and needs the old one", async () => {
  const fresh = `another ${PASSWORD}`;
  assert.equal(await post(here, "password", { old: "wrong", new: fresh }), "403 password");
  assert.equal(await post(here, "password", { old: PASSWORD, new: "eleven byte" }), "400 short");
  assert.equal((await elsewhere("/web/recent")).status, 200, "nothing has happened yet");
  assert.equal(await post(here, "password", { old: PASSWORD, new: fresh, devices: true }), "200");
  assert.equal((await elsewhere("/web/recent")).status, 401);
  assert.equal((await here("/web/recent")).status, 200);
  await assert.rejects(browse(url, "ada", "elsewhere"), /401/);
  // For the tests after this one, and for the next run.
  assert.equal(await post(here, "password", { old: fresh, new: PASSWORD }), "200");
  elsewhere = await browse(url, "ada", "elsewhere");
});

/** A browser in which nobody is signed in, with the cookie of a link as soon as it has one. */
function visitor(link: string): (what: string, body?: object) => Promise<Response> {
  let cookie = "";
  return async (what, body) => {
    const headers = { "sec-fetch-site": "same-origin", "content-type": "application/json", cookie };
    const init = body ? { method: "POST", body: JSON.stringify(body) } : {};
    const answer = await fetch(`${url}/share/${link}/${what}`, { ...init, headers });
    cookie = answer.headers.get("set-cookie")?.split(";")[0] ?? cookie;
    return answer;
  };
}

async function newLink(body: object): Promise<{ id: string; token: string }> {
  const headers = { "content-type": "application/json" };
  const answer = await here("/web/share", { method: "POST", headers, body: JSON.stringify(body) });
  assert.equal(answer.status, 200);
  return (await answer.json()) as { id: string; token: string };
}

const linked = async () => Object(await (await here("/web/shares")).json()).links as { id: string }[];

test("a link shows its folder and what is in it, and nothing else", async () => {
  const above = await newFolder();
  const secret = await newFile(above, "secret", "secret");
  const shared = await newFolder(above, "shared");
  const file = await newFile(shared, "ä.txt", "wörld");
  const { id, token } = await newLink({ id: shared, days: 30 });
  assert.match(`${id} ${token}`, /^[0-9a-f]{16} [0-9a-f]{64}$/);
  const [mine] = (await linked()).filter((one) => one.id === id);
  const { ends = 0 } = Object(mine);
  assert.partialDeepStrictEqual(mine, { password: false });
  assert.match(String(Object(mine).path), /^[^/]+\/shared$/);
  assert.ok(Math.abs(Date.now() / 1000 + 30 * 86_400 - ends) < 60, String(ends));

  const visit = visitor(id);
  assert.equal(await said(await visit(`folder/${shared}`)), "401");
  assert.equal(await said(await visit("open", { token: "0".repeat(64) })), "401");
  assert.equal(await said(await visitor("0123456789abcdef")("open", { token })), "401");
  const item = await visit("open", { token });
  assert.equal(item.status, 200);
  assert.match(item.headers.get("set-cookie") ?? "", new RegExp(`; Path=/share/${id}/; .*HttpOnly; SameSite=Strict`));
  assert.partialDeepStrictEqual(await item.json(), { id: shared, name: "shared", folder: true });
  const { path, entries } = parseFolder(await (await visit(`folder/${shared}`)).json());
  assert.deepEqual([path.map(({ id }) => id), entries.map(({ name }) => name)], [[shared], ["ä.txt"]]);
  assert.equal(await (await visit(`file/${file}`)).text(), "wörld");
  for (const what of [`folder/${above}`, `folder/${ROOT}`, `file/${secret}`, `file/${shared}`, `folder/${file}`]) {
    assert.equal(await said(await visit(what)), "404", what);
  }

  assert.equal(await post(here, "share/end", { id }), "200");
  assert.equal(await said(await visit(`file/${file}`)), "401");
  assert.equal(await said(await visit("open", { token })), "401");
  assert.ok((await linked()).every((one) => one.id !== id));
});

test("a link can have a password and has an end", async () => {
  const file = await newFile(await newFolder(), "a", "a");
  assert.equal(await post(here, "share", { id: file, days: 0 }), "400");
  assert.equal(await post(here, "share", { id: file, days: 366 }), "400");
  assert.equal(await post(here, "share", { id: file, days: 1, password: "eleven byte" }), "400 short");
  assert.equal(await post(here, "share", { id: ROOT, days: 1 }), "404");
  const { id, token } = await newLink({ id: file, days: 1, password: PASSWORD });
  const visit = visitor(id);
  assert.equal(await said(await visit("open", { token })), "403 password");
  assert.equal(await said(await visit("password", { token, password: "wrong" })), "403 password");
  assert.equal(await said(await visit(`file/${file}`)), "401");
  assert.equal(await said(await visit("password", { token, password: PASSWORD })), "200");
  // The cookie is enough from then on.
  assert.equal(await said(await visit("open", { token })), "200");
  assert.equal(await (await visit(`file/${file}`)).text(), "a");
});

const send = (what: string, body: object, password = PASSWORD) => post(here, `second-factor${what}`, { password, ...body });

const ask = async (what: string, body: object) => {
  const headers = { "content-type": "application/json" };
  const sent = JSON.stringify({ password: PASSWORD, ...body });
  return Object(await (await here(`/web/second-factor${what}`, { method: "POST", headers, body: sent })).json());
};

const signIn = (code?: string, password = PASSWORD) => post(here, "login", { name: "ada", password, code, device: "phone" });

test("with a second factor nobody signs in without a code, and none of them counts twice", async () => {
  const { key, size, path } = await ask("", {});
  assert.match(key, /^[A-Z2-7]{32}$/);
  assert.ok(size > 20 && /^(M\d+ \d+h1v1h-1z)+$/.test(path), path);
  assert.equal(await send("", {}, "wrong"), "403 password");
  assert.equal(await send("/on", { key, code: codeOf(key) }, "wrong"), "403 password");
  assert.equal(await send("/on", { key, code: codeOf(key, 5) }), "403 code");
  assert.equal(await send("/on", { key: "A", code: codeOf(key) }), "400");
  assert.equal(await send("/codes", {}), "409 changed");
  assert.equal(await signIn(), "200", "nothing has happened yet");

  const used = codeOf(key);
  const { codes } = await ask("/on", { key, code: used });
  assert.equal(new Set(codes).size, 10);
  for (const code of codes) assert.match(code, /^[A-Z2-7]{4}(-[A-Z2-7]{4}){3}$/);
  assert.equal(await send("/on", { key, code: codeOf(key, 1) }), "409 changed");
  assert.deepEqual(await ask("", {}), { codes: 10, wrong: 0 });
  assert.equal(await signIn(), "422 code_needed");
  assert.equal(await signIn(used), "403 code");
  for (const code of [undefined, codes[0]]) assert.equal(await signIn(code, "wrong"), "401", "a stranger learns nothing");
  const next = codeOf(key, 1);
  assert.equal(await signIn(next), "200");
  assert.equal(await signIn(next), "403 code");
  assert.equal(await signIn(codes[0].toLowerCase().replaceAll("-", " ")), "200");
  assert.equal(await signIn(codes[0]), "403 code");
  assert.deepEqual(await ask("", {}), { codes: 9, wrong: 3 });

  const passwords = { old: PASSWORD, new: `another ${PASSWORD}` };
  assert.equal(await post(here, "password", passwords), "422 code_needed");
  assert.equal(await post(here, "password", { ...passwords, code: used }), "403 code");
  for (const what of ["/codes", "/off"]) {
    assert.equal(await send(what, {}), "422 code_needed", what);
    assert.equal(await send(what, { code: used }), "403 code", what);
    assert.equal(await send(what, { code: codes[1] }, "wrong"), "403 password", what);
  }
  const { codes: fresh } = await ask("/codes", { code: codes[1] });
  assert.equal(fresh.length, 10);
  assert.equal(await signIn(codes[2]), "403 code");
  // For the next run.
  assert.equal(await send("/off", { code: fresh[0] }), "200");
  assert.equal(await signIn(), "200");
});

test("after many wrong codes only two in a row count, or one for an emergency", async () => {
  const { key } = await ask("", {});
  await early();
  const { codes } = await ask("/on", { key, code: codeOf(key, -1) });
  for (let tries = 0; tries < 20; tries += 1) assert.equal(await signIn(codeOf(key, 9)), "403 code");
  for (const code of [codeOf(key), codeOf(key, 9)]) {
    const passwords = { old: PASSWORD, new: `another ${PASSWORD}`, code };
    assert.equal(await signIn(code), "403 two_codes", "nobody hears which one would be right");
    assert.equal(await post(here, "password", passwords), "403 two_codes");
    for (const what of ["/codes", "/off"]) assert.equal(await send(what, { code }), "403 two_codes", what);
  }
  assert.deepEqual(await ask("", {}), { codes: 10, wrong: 20 });
  const pair = `${codeOf(key)} ${codeOf(key, 1)}`;
  assert.equal(await signIn(pair), "200");
  assert.equal(await signIn(pair), "403 code");
  assert.equal(await signIn(codes[0]), "200");
  assert.equal(await send("/off", { code: codes[1] }), "200");
  assert.equal(await signIn(), "200");
});

test("nothing happens to an account that is not the one of the cookie", async () => {
  const folder = await newFolder();
  const { seen, path } = await look(folder);
  const name = String(path[0]?.name);
  const as = (account: string): typeof fetch => (url, init) =>
    here(url, { ...init, headers: { ...(init?.headers as Record<string, string>), "lagune-account": account } });
  for (const account of ["bob", "", "Ada", "%"]) {
    const refused = "401 other_account";
    const id = newId();
    assert.equal(await upload(as(account), { id, parent: folder, name: "a" }, "a"), refused, account);
    assert.equal(await post(as(account), "create", { id, parent: folder, name: "b" }), refused);
    assert.equal(await post(as(account), "move", { id: folder, parent: ROOT, name: "c", seen }), refused);
    assert.equal(await post(as(account), "delete", { id: folder, seen }), refused);
    assert.equal(await post(as(account), "browsers/out", { others: true, password: PASSWORD }), refused);
    assert.equal(await post(as(account), "devices/out", { others: true, password: PASSWORD }), refused);
    assert.equal(await post(as(account), "password", { old: PASSWORD, new: `x${PASSWORD}` }), refused);
    for (const what of ["", "/on", "/codes", "/off"]) {
      assert.equal(await post(as(account), `second-factor${what}`, { password: PASSWORD, key: "", code: "" }), refused);
    }
    assert.equal(await post(as(account), "logout", {}), refused);
    assert.equal(await post(as(account), "share", { id: folder, days: 1 }), refused);
    assert.equal(await post(as(account), "share/end", { id: "0" }), refused);
    for (const what of [`folder/${folder}`, "folders", "recent", "deleted", "devices", "browsers", "shares", "search?q=a"]) {
      assert.equal(await said(await as(account)(`/web/${what}`)), refused, what);
    }
  }
  const { path: after, entries } = await look(folder);
  assert.deepEqual([after.map(({ name }) => name), entries], [[name], []]);
  assert.equal(await post(as("ada"), "delete", { id: folder, seen }), "200");
});

test("nobody gets an answer without a login, or from another page", async () => {
  const headers = { "sec-fetch-site": "same-origin" };
  const cross = { "sec-fetch-site": "cross-site" };
  for (const what of [`folder/${ROOT}`, `file/${ROOT}`, `versions/${ROOT}`, "deleted", "folders", "browsers", "shares"]) {
    assert.equal((await fetch(`${url}/web/${what}`, { headers })).status, 401, what);
    assert.equal((await here(`/web/${what}`, { headers: cross })).status, 403, what);
  }
  const changes = ["upload", "part", "part/end", "create", "move", "delete", "undelete", "restore"];
  const factor = ["", "/on", "/codes", "/off"].map((what) => `second-factor${what}`);
  for (const what of [...changes, ...factor, "share", "share/end", "logout", "browsers/out", "devices/out", "password"]) {
    const answer = await fetch(`${url}/web/${what}`, { method: "POST", headers, body: "{}" });
    assert.equal(answer.status, 401, what);
    const from = await here(`/web/${what}`, { method: "POST", headers: cross, body: "{}" });
    assert.equal(from.status, 403, what);
  }
});
