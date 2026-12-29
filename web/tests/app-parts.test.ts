// A large file on the way that most servers at home have: through somebody who breaks off what is large or
// takes long.

import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { appendFileSync, statSync, utimesSync, writeFileSync } from "node:fs";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test, type TestContext } from "node:test";
import { chromium, firefox, type Page, webkit } from "playwright-core";
import { file, said, signIn, visit } from "./chrome.ts";
import { startProxy } from "./proxy.ts";
import { start } from "./server.ts";

async function newFolder(t: TestContext): Promise<string> {
  const folder = await mkdtemp(join(tmpdir(), "lagune-"));
  t.after(() => rm(folder, { recursive: true }));
  return folder;
}

async function send(page: Page, ...paths: string[]): Promise<void> {
  const [chooser] = await Promise.all([
    page.waitForEvent("filechooser"),
    page.getByRole("button", { name: "Hochladen", exact: true }).click(),
  ]);
  await chooser.setFiles(paths);
}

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
  const folder = await newFolder(t);
  const large = randomBytes(40_000_000);
  await writeFile(join(folder, "groß.bin"), large);
  await writeFile(join(folder, "klein.txt"), "klein");
  await send(page, ...["groß.bin", "klein.txt"].map((name) => join(folder, name)));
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

test("a file is there once, and said to be, if its end takes longer than a proxy waits", async (t) => {
  const server = await start();
  t.after(() => server.close());
  const proxy = await startProxy(server.url, { time: 1000 });
  t.after(() => proxy.close());
  let release = () => {};
  server.end = new Promise((resolve) => (release = resolve));
  t.after(() => release());
  const { page } = await visit(t);
  await page.goto(`${proxy.url}/`);
  await signIn(page);
  const path = join(await newFolder(t), "film.bin");
  const film = randomBytes(12_000_000);
  await writeFile(path, film);
  await send(page, path);
  // The end itself, and then the question whether it is there.
  while (proxy.broken < 2) await page.waitForTimeout(20);
  assert.equal(server.ada.tree.size, 0);
  release();
  await said(page, "1 Datei hochgeladen.", 20_000);
  const there = [...server.ada.tree.values()];
  assert.equal(there.length, 1);
  assert.ok(there[0]?.bytes?.equals(film));
  assert.equal(server.ada.journal.length, 1);
});

const browsers = {
  Chrome: () => chromium.launch({ channel: "chrome" }),
  Firefox: () => firefox.launch(),
  WebKit: () => webkit.launch(),
};

for (const [name, launch] of Object.entries(browsers)) {
  test(`${name} never sends a half of each if the file changes on the way`, async (t) => {
    const server = await start();
    t.after(() => server.close());
    const proxy = await startProxy(server.url, { speed: 8000 });
    t.after(() => proxy.close());
    const browser = await launch();
    t.after(() => browser.close());
    const page = await browser.newPage();
    await page.goto(`${proxy.url}/`);
    await signIn(page);
    const path = join(await newFolder(t), "film.bin");
    const [film, edited] = [randomBytes(30_000_000), randomBytes(30_000_000)];
    await writeFile(path, film);
    const { atime, mtime } = statSync(path);
    await send(page, path);
    while (!server.log.includes("POST /web/part 200")) await page.waitForTimeout(20);
    proxy.cuts = 1;
    while (proxy.broken === 0) await page.waitForTimeout(20);
    // Of the same length, at once and with the same time, as a database or a disk image may do it.
    writeFileSync(path, edited, { flag: "r+" });
    utimesSync(path, atime, mtime);
    await page.getByText("Die Datei hat sich beim Hochladen geändert oder ist nicht mehr da.").waitFor();
    assert.equal(server.ada.tree.size, 0);
    // Chrome does not read such a file any more, until its user chooses it again.
    if (name === "Chrome") return;
    await page.getByRole("button", { name: /^Nochmal versuchen/ }).click();
    await said(page, "1 Datei hochgeladen.", 20_000);
    const [there] = [...server.ada.tree.values()];
    assert.ok(there?.bytes?.equals(edited));
  });

  test(`${name} never cuts a file that grows while it waits or is sent`, async (t) => {
    const server = await start();
    t.after(() => server.close());
    const proxy = await startProxy(server.url, { speed: 8000 });
    t.after(() => proxy.close());
    const browser = await launch();
    t.after(() => browser.close());
    const page = await browser.newPage();
    await page.goto(`${proxy.url}/`);
    await signIn(page);
    const folder = await newFolder(t);
    const grown = { "film.bin": 20_000_000, "log.txt": 400, "mail.bin": 8_000_000 };
    const paths = Object.keys(grown).map((file) => join(folder, file));
    for (const [file, size] of Object.entries(grown)) await writeFile(join(folder, file), randomBytes(size));
    const same = randomBytes(5000);
    await writeFile(join(folder, "same.txt"), same);
    await send(page, ...paths, join(folder, "same.txt"));
    while (!server.log.includes("POST /web/part 200")) await page.waitForTimeout(20);
    // The film last: as soon as the app notices that, it sends the next one, which has to be longer by then.
    for (const path of paths.toReversed()) {
      appendFileSync(path, randomBytes(3_000_000));
      // Safari only looks at the time.
      utimesSync(path, new Date(), new Date(Date.now() + 10_000));
    }
    await page.getByText("3 Dateien wurden nicht hochgeladen.").waitFor();
    const there = [...server.ada.tree.values()];
    assert.deepEqual(there.map((node) => node.name), ["same.txt"]);
    assert.ok(there[0]?.bytes?.equals(same));
  });
}
