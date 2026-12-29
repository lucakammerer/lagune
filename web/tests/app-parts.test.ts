// A large file on the way that most servers at home have: through somebody who breaks off what is large or
// takes long.

import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { file, said, signIn, visit } from "./chrome.ts";
import { startProxy } from "./proxy.ts";
import { start } from "./server.ts";

test("a large file arrives over a slow line that breaks off again and again", async (t) => {
  const server = await start();
  t.after(() => server.close());
  // No more than 12 MB of a request come through before its time is over.
  const proxy = await startProxy(server.url, { time: 1500, speed: 8000 });
  t.after(() => proxy.close());
  const { page } = await visit(t);
  await page.goto(`${proxy.url}/`);
  await signIn(page);
  proxy.cuts = 1;
  const folder = await mkdtemp(join(tmpdir(), "lagune-"));
  t.after(() => rm(folder, { recursive: true }));
  const large = randomBytes(40_000_000);
  await writeFile(join(folder, "groß.bin"), large);
  await writeFile(join(folder, "klein.txt"), "klein");
  const [chooser] = await Promise.all([
    page.waitForEvent("filechooser"),
    page.getByRole("button", { name: "Hochladen", exact: true }).click(),
  ]);
  await chooser.setFiles(["groß.bin", "klein.txt"].map((name) => join(folder, name)));
  // The row is there at once, the file only when all of it is.
  await file(page, "groß.bin").waitFor();
  assert.equal(server.ada.tree.size, 0);
  await said(page, "2 Dateien hochgeladen.", 40_000);
  const [first, second] = [...server.ada.tree.values()];
  assert.ok(first?.bytes?.equals(large));
  assert.equal(second?.bytes?.toString(), "klein");
  assert.ok(proxy.broken > 1, `only ${proxy.broken} broke off`);
  assert.equal(server.log.filter((line) => line === "POST /web/upload 200").length, 1);
});
