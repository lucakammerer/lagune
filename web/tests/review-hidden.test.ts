// Whatever was deleted can be found again: in the trash, or among the versions of a file. It runs against the server
// of the tests, and with `LAGUNE_SERVER` against a real one, as contract.test.ts does.

import assert from "node:assert/strict";
import { after, before, test } from "node:test";
import { ascii, parseDeleted, parseFolder, parseVersions } from "../src/api.ts";
import { browse, newId, ROOT, start } from "./server.ts";

let url = process.env["LAGUNE_SERVER"] ?? "";
let close = () => {};
let ask: typeof fetch;

before(async () => {
  if (!url) ({ url, close } = await start());
  ask = await browse(url, "ada", "hidden");
});

after(() => close());

async function post(what: string, body: object): Promise<Record<string, string>> {
  const headers = { "content-type": "application/json" };
  const answer = await ask(`/web/${what}`, { method: "POST", headers, body: JSON.stringify(body) });
  assert.equal(answer.status, 200, what);
  return JSON.parse((await answer.text()) || "{}");
}

const seen = async () => parseFolder(await (await ask(`/web/folder/${ROOT}`)).json()).seen;

async function add(parent: string, name: string, body: string): Promise<string> {
  const id = newId();
  const answer = await ask("/web/upload", { method: "POST", headers: { "lagune-file": ascii({ id, parent, name }) }, body });
  assert.equal(answer.status, 200);
  return id;
}

/** Two files, one after the other, with the same name in the same folder. Both are deleted, and the second one comes back. */
async function twice(): Promise<{ folder: string; name: string; second: string }> {
  const [folder, name] = [newId(), newId()];
  await post("create", { id: folder, parent: ROOT, name });
  await post("delete", { id: await add(folder, "Plan.txt", "first"), seen: await seen() });
  const gone = await post("delete", { id: await add(folder, "Plan.txt", "second one"), seen: await seen() });
  const { id = "" } = await post("undelete", gone);
  return { folder, name, second: id };
}

/** By its size, because only one of them has it. */
async function canBeFound(name: string, file: string): Promise<boolean> {
  const { files } = parseDeleted(await (await ask("/web/deleted")).json());
  const { versions } = parseVersions(await (await ask(`/web/versions/${file}`)).json());
  const old = files.filter(({ path }) => path.startsWith(name));
  return [...old, ...versions].some(({ size }) => size === "first".length);
}

test("an older file with the same name can be found after the newer one has come back", async () => {
  const { name, second } = await twice();
  assert.ok(await canBeFound(name, second));
});

test("an older file with the same name can be found after the newer one has come back and got another name", async () => {
  const { folder, name, second } = await twice();
  await post("move", { id: second, parent: folder, name: "Entwurf.txt", seen: await seen() });
  assert.ok(await canBeFound(name, second), "neither in the trash nor among the versions");
});
