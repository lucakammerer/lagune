// The format, against bytes from the real server.

import assert from "node:assert/strict";
import { test } from "node:test";
import { parseFolder, place, ROOT } from "../src/api.ts";
import { bodyOf, find } from "./stand-in.ts";

const id = (number: number) => number.toString(16).padStart(32, "0");

const folder = (id: string, number = 0) =>
  // The first answers are for somebody who is not logged in.
  parseFolder(JSON.parse(bodyOf(find(`GET /web/folder/${id}`, number)).toString()));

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
    path: [{ id: id(1), name: "Documents", folder: true }],
    entries: [{ id: id(3), name: "hello.txt", folder: false }],
  });
});

test("writes the place of an upload as the server reads it", () => {
  const name = `neu "ä" 😀.txt`;
  const sent = place("01".repeat(16), id(1), name);
  assert.equal(sent, find("POST /web/upload").headers["cloud-file"]);
  assert.match(sent, /^[\x20-\x7e]*$/);
  const after = folder(id(1), 1).entries;
  assert.ok(after.some((entry) => entry.id === "01".repeat(16) && entry.name === name));
});

test("refuses what is not a folder", () => {
  const entry = { id: id(1), name: "a", folder: true };
  assert.deepEqual(parseFolder({ path: [], entries: [entry] }).entries, [entry]);
  for (const wrong of [
    null,
    "<html></html>",
    {},
    { path: [] },
    { path: [], entries: [null] },
    { path: [], entries: [{ ...entry, id: 1 }] },
    { path: [], entries: [{ ...entry, id: "javascript:alert(1)" }] },
    { path: [], entries: [{ ...entry, name: undefined }] },
    { path: [], entries: [{ ...entry, folder: "yes" }] },
  ]) {
    assert.throws(() => parseFolder(wrong));
  }
});
