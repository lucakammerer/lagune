// The format, against bytes from the real server.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { ascii, browserName, parseBranches, parseDeleted, parseFolder, parseStart, parseVersions, ROOT, whyOf } from "../src/api.ts";

interface Exchange {
  /** For example `GET /web/folder/…`. */
  ask: string;
  headers: Record<string, string>;
  answer: { text?: string };
}

/** crates/server/tests/web.rs checks that the server still gives these answers. */
const recorded: Exchange[] = JSON.parse(
  readFileSync(new URL("recorded.json", import.meta.url), "utf8"),
);

function find(ask: string, number = 0): Exchange {
  const found = recorded.filter((exchange) => exchange.ask === ask)[number];
  if (!found) throw new Error(`not recorded: ${ask}`);
  return found;
}

const id = (number: number) => number.toString(16).padStart(32, "0");

const folder = (id: string, number = 0) =>
  // The first answers are for somebody who is not logged in.
  parseFolder(JSON.parse(find(`GET /web/folder/${id}`, number).answer.text ?? ""));

test("reads folders as the server writes them", () => {
  const root = folder(ROOT, 2);
  assert.deepEqual(root.path, []);
  assert.deepEqual(
    new Map(root.entries.map((entry) => [entry.id, entry.name])),
    new Map([
      [id(1), "Documents"],
      [id(2), `"><img src=x onerror="document.title='attacked'">`],
      [id(4), "blue.png"],
      [id(5), `<img src=x onerror="document.title='attacked'">.txt`],
      [id(6), "page.html"],
      [id(7), "drawing.svg"],
      [id(8), "fake.png"],
      [id(9), "invoice\u202egnp.exe"],
      [id(10), "Names"],
    ]),
  );
  const folders = root.entries.filter((entry) => entry.folder);
  assert.deepEqual(folders.map((entry) => entry.id).sort(), [id(1), id(2), id(10)]);
  assert.deepEqual(folder(id(1)), {
    path: [{ id: id(1), name: "Documents", folder: true, size: null, changed: 1_766_880_000 }],
    entries: [{ id: id(3), name: "hello.txt", folder: false, size: 15, changed: 1_766_880_000 }],
    seen: `0-${"7".repeat(64)}`,
  });
});

test("reads the tree of the folders as the server writes it", () => {
  const { folders, cut } = parseBranches(JSON.parse(find("GET /web/folders").answer.text ?? ""));
  assert.equal(cut, false);
  assert.deepEqual(folders.map(({ id }) => id).sort(), [id(1), id(2), id(10)]);
  assert.ok(folders.every(({ parent }) => parent === ROOT));
  assert.ok(folders.some(({ name }) => name === `"><img src=x onerror="document.title='attacked'">`));
});

test("writes the place of an upload as the server reads it", () => {
  const name = `neu "ä" 😀.txt`;
  const sent = ascii({ id: "01".repeat(16), parent: id(1), name });
  assert.equal(sent, find("POST /web/upload").headers["lagune-file"]);
  assert.match(sent, /^[\x20-\x7e]*$/);
  const after = folder(id(1), 1).entries;
  assert.ok(after.some((entry) => entry.id === "01".repeat(16) && entry.name === name));
});

test("refuses what is not a folder", () => {
  const entry = { id: id(1), name: "a", folder: false, size: 5, changed: 1_766_000_000 };
  const folder = { path: [], entries: [entry], seen: "7" };
  assert.deepEqual(parseFolder(folder), folder);
  for (const wrong of [
    null,
    "<html></html>",
    {},
    { ...folder, path: undefined },
    { ...folder, seen: 7 },
    { ...folder, entries: [null] },
    { ...folder, entries: [{ ...entry, id: 1 }] },
    { ...folder, entries: [{ ...entry, id: "javascript:alert(1)" }] },
    { ...folder, entries: [{ ...entry, name: undefined }] },
    { ...folder, entries: [{ ...entry, folder: "yes" }] },
    { ...folder, entries: [{ ...entry, size: -1 }] },
    { ...folder, entries: [{ ...entry, changed: "today" }] },
  ]) {
    assert.throws(() => parseFolder(wrong), { why: "server" });
  }
});

test("refuses what is not a list of versions", () => {
  const version = { version: 3, size: 5, changed: 1_766_000_000, device: "laptop" };
  const versions = { path: "a/b", versions: [{ ...version, current: true }], seen: "7" };
  assert.deepEqual(parseVersions(versions), versions);
  const files = [{ ...version, path: "a/b", deletion: "4-9f" }, { path: "c", version: 1, deletion: "3-9f" }];
  const nobody = { size: null, changed: null, device: null };
  const all = { files: [files[0], { ...files[1], ...nobody }], folders: [], leftOut: 0, seen: "7" };
  assert.deepEqual(parseDeleted({ files, folders: [], seen: "7" }), all);
  assert.equal(parseDeleted({ files, folders: [], left_out: 3 }).leftOut, 3);
  const gone = { deletion: "5-9f", path: "d", files: 2, changed: 1_766_000_000, device: "laptop" };
  const inside = { ...files[0], folder: 0 };
  assert.deepEqual(parseDeleted({ files: [inside], folders: [{ ...gone, size: 7 }], seen: "7" }),
    { ...all, files: [inside], folders: [gone] });
  for (const wrong of [
    { files },
    { files: [{ ...files[0], deletion: undefined }], folders: [] },
    { files: [{ ...inside, folder: 1 }], folders: [gone] },
    { files: [{ ...inside, folder: "map" }], folders: [gone] },
    { files, folders: [{ ...gone, deletion: 5 }] },
    { files, folders: [{ ...gone, path: undefined }] },
  ]) {
    assert.throws(() => parseDeleted(wrong), { why: "server" });
  }
  for (const wrong of [{}, null, { path: "a" }, { path: 1, versions: [] }, { path: "a", versions: [], files: [], seen: 7 }]) {
    assert.throws(() => parseVersions(wrong), { why: "server" });
    assert.throws(() => parseDeleted(wrong), { why: "server" });
  }
  for (const wrong of [{ version: "3" }, { version: 1.5 }, { device: 4 }, { current: 1 }]) {
    const one = { ...version, current: true, path: "a", ...wrong };
    assert.throws(() => parseVersions({ path: "a", versions: [one] }), { why: "server" });
    if (!("current" in wrong)) assert.throws(() => parseDeleted({ files: [one], folders: [] }), { why: "server" });
  }
});

test("whatever is strange in the start of the page is asked for later", () => {
  const root = { path: [], entries: [], seen: "7" };
  const folders = { folders: [{ id: id(1), parent: ROOT, name: "a" }], cut: true };
  const start = { demo: true, account: null, root, folders, until: 1_766_000_000 };
  const read = (value: unknown) => parseStart(JSON.stringify(value));
  assert.deepEqual(read(start), { isDemo: true, account: "demo", root, branches: folders, until: 1_766_000_000 });
  assert.deepEqual(read({ ...start, demo: false, account: "ada", until: null }),
    { isDemo: false, account: "ada", root, branches: folders, until: null });
  const nothing = { isDemo: false, account: undefined, root: undefined, branches: undefined, until: null };
  assert.deepEqual(read({ demo: false, account: null, root: null, folders: null, until: null }), nothing);
  for (const wrong of ["", "{{start}}", "null", "7", '{"demo":"yes","account":7,"root":{},"folders":[],"until":"soon"}']) {
    assert.deepEqual(parseStart(wrong), nothing, wrong);
  }
});

test("refuses what is not a list of folders", () => {
  const one = { id: id(1), parent: ROOT, name: "a" };
  assert.deepEqual(parseBranches({ folders: [one] }), { folders: [one], cut: false });
  for (const wrong of [null, {}, { folders: {} }, { folders: [{ ...one, id: "x" }] }, { folders: [{ ...one, parent: null }] }, { folders: [{ ...one, name: 7 }] }]) {
    assert.throws(() => parseBranches(wrong), { why: "server" });
  }
});

test("a browser has a name that its user knows again", () => {
  const mac = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko)";
  assert.equal(browserName(`${mac} Chrome/143.0.0.0 Safari/537.36`), "Chrome, macOS");
  assert.equal(browserName(`${mac} Chrome/143.0.0.0 Safari/537.36 Edg/143.0.0.0`), "Edge, macOS");
  assert.equal(browserName(`${mac} Version/19.0 Safari/605.1.15`), "Safari, macOS");
  assert.equal(browserName("Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0"), "Firefox, Linux");
  assert.equal(browserName("Mozilla/5.0 (iPhone; CPU iPhone OS 19_0 like Mac OS X) CriOS/143.0 Mobile Safari/604.1"), "Chrome, iPhone");
  assert.equal(browserName("Mozilla/5.0 (Linux; Android 16) Chrome/143.0 Mobile Safari/537.36"), "Chrome, Android");
  assert.equal(browserName("curl/8"), "");
});

test("every refusal has a word", () => {
  for (const [status, body, why] of [
    [400, "", "name"],
    [400, '{"error": "itself"}', "inside itself"],
    [401, "", "signed out"],
    [404, "", "gone"],
    [409, `{"error":"taken"}`, "taken"],
    [409, `{"error":"changed"}`, "changed"],
    // As the server answers today.
    [409, "", "taken"],
    [422, "", "outdated"],
    [429, "", "too often"],
    [502, "<html>", "offline"],
    [408, "", "offline"],
    [524, "<html>", "offline"],
    [530, "<html>", "offline"],
    [507, "", "full"],
    [403, "", "server"],
    [400, '{"error": "short"}', "short"],
    [401, '{"error": "demo_over"}', "over"],
    [401, '{"error": "other_account"}', "signed out"],
    [403, '{"error": "password"}', "password"],
    [503, '{"error": "demo_busy"}', "crowded"],
    [503, '{"error": "busy"}', "busy"],
    [503, "", "offline"],
    [507, '{"error": "full"}', "full"],
    [507, '{"error": "demo_full"}', "demo full"],
    [500, "", "server"],
  ] as const) {
    assert.equal(whyOf(status, body), why);
  }
});
