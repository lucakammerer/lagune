// The app in front of the real server, which has other rules for its pages than ours could have. Only
// with `LAGUNE_SERVER`, as contract.test.ts, and after it.

import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { chromium, firefox, webkit } from "playwright-core";
import { ascii, parseFolder } from "../src/api.ts";
import { startProxy } from "./proxy.ts";
import { PDF, PNG } from "./samples.ts";
import {
  dialogs, field, file, heading, look, openSettings, PHONE, row, said, SHOTS, signIn, signOut, still, visit,
} from "./chrome.ts";
import { browse, codeOf, newId, PASSWORD, ROOT } from "./server.ts";
import { useLink } from "./links.ts";
import { doAll, keyboard, mouse } from "./tasks.ts";
import { turnOnIn } from "./visit.ts";

const url = process.env["LAGUNE_SERVER"];

test("the app works with the real server", { skip: !url }, async (t) => {
  const { page, errors } = await visit(t);
  await page.goto(`${url}/`);
  await signIn(page);
  await page.getByRole("button", { name: "Neuer Ordner" }).click();
  await field(page).fill("Übung");
  await page.keyboard.press("Enter");
  await said(page, "Übung ist angelegt.");
  await file(page, "Übung").click();
  await heading(page, "Übung").waitFor();

  const send = async (...files: { name: string; mimeType: string; buffer: Buffer }[]) => {
    const [chooser] = await Promise.all([
      page.waitForEvent("filechooser"),
      page.getByRole("button", { name: "Hochladen", exact: true }).click(),
    ]);
    await chooser.setFiles(files);
  };
  await send(
    { name: "ä.txt", mimeType: "text/plain", buffer: Buffer.from("eins") },
    { name: "Bild.png", mimeType: "image/png", buffer: Buffer.from(PNG) },
    { name: "Blatt.pdf", mimeType: "application/pdf", buffer: Buffer.from(PDF) },
    { name: "groß.bin", mimeType: "application/octet-stream", buffer: Buffer.alloc(20_000_000, 7) },
  );
  // Without optimizations, the server takes seconds for the large one.
  await file(page, "groß.bin").waitFor({ timeout: 40_000 });
  await said(page, "4 Dateien hochgeladen.");
  await row(page, "groß.bin").getByText("20 MB").waitFor();

  // Each kind of preview needs a word in the policy, and so do the small pictures in the list.
  await row(page, "Bild.png").locator(".th img, .th canvas").waitFor();
  await file(page, "Bild.png").click();
  await look(page, "Bild.png").getByRole("img", { name: "Bild.png" }).waitFor();
  await page.keyboard.press("ArrowRight");
  await look(page, "Blatt.pdf").waitFor();
  await page.waitForTimeout(1500);
  assert.ok(page.frames().some((frame) => frame.url().startsWith("chrome-extension://")), "no PDF viewer");
  await page.screenshot({ path: `${SHOTS}real-pdf.png` });
  await page.keyboard.press("Escape");
  await dialogs(page).waitFor({ state: "detached" });

  // The server refuses it before it has all of it, and the app has to hear why.
  const ask = await browse(url ?? "", "ada", "MacBook Pro");
  const [, parent = ""] = /#([0-9a-f]{32})/.exec(page.url()) ?? [];
  const late = { id: newId(), parent, name: "spät.bin" };
  const answer = await ask("web/upload", { method: "POST", headers: { "lagune-file": ascii(late) }, body: "late" });
  assert.equal(answer.status, 200);
  await send({ name: "spät.bin", mimeType: "application/octet-stream", buffer: Buffer.alloc(20_000_000, 8) });
  await dialogs(page).getByRole("heading", { name: /spät\.bin/ }).waitFor({ timeout: 20_000 });
  await dialogs(page).getByRole("button", { name: "Weglassen" }).click();
  await dialogs(page).waitFor({ state: "detached" });

  // Whoever signs in here is known by their browser, and not to be mistaken for a device.
  await openSettings(page);
  await dialogs(page).getByText("dieser Browser").waitFor();
  await still(page);
  await page.screenshot({ path: `${SHOTS}real-settings.png` });

  // The policy and the key of the real one, and its picture for a camera.
  const manage = async () => {
    await dialogs(page).getByRole("button", { name: "Zweiten Faktor verwalten" }).click();
    await dialogs(page).last().getByLabel("Passwort").fill(PASSWORD);
    await page.keyboard.press("Enter");
  };
  await manage();
  const { key } = await turnOnIn(page, async () => {
    await still(page);
    await page.screenshot({ path: `${SHOTS}real-second-factor.png` });
  });
  await dialogs(page).last().getByRole("button", { name: "Fertig" }).click();
  await manage();
  await dialogs(page).last().getByRole("button", { name: "Ausschalten" }).click();
  await dialogs(page).last().getByLabel("Code aus der App").fill(codeOf(key, 1));
  await page.keyboard.press("Enter");
  await said(page, "Der zweite Faktor ist ausgeschaltet.");
  await page.waitForFunction(() => document.querySelectorAll("dialog[open]").length === 1);
  await page.keyboard.press("Escape");
  await dialogs(page).waitFor({ state: "detached" });
  await signOut(page);
  assert.deepEqual(errors, []);
});

test("a file that no proxy lets through at once arrives in parts", { skip: !url }, async (t) => {
  const folder = await mkdtemp(join(tmpdir(), "lagune-"));
  t.after(() => rm(folder, { recursive: true }));
  const film = randomBytes(150_000_000);
  await writeFile(join(folder, "film.bin"), film);
  // The window comes only after a second, and without a slow line there may be nothing left to say by then.
  const proxy = await startProxy(url ?? "", { largest: 100_000_000, speed: 20_000 });
  t.after(() => proxy.close());
  const { page } = await visit(t);
  await page.goto(`${proxy.url}/`);
  await signIn(page);
  // The first one, and the question where to go on is too small to count.
  proxy.cuts = 1;
  const [chooser] = await Promise.all([
    page.waitForEvent("filechooser"),
    page.getByRole("button", { name: "Hochladen", exact: true }).click(),
  ]);
  await chooser.setFiles(join(folder, "film.bin"));
  await page.getByText("0 von 1 hochgeladen").waitFor();
  while (proxy.broken === 0) await page.waitForTimeout(20);
  // Much of it is there by the second time, when it is a larger part.
  const isFar = () => (document.querySelector<HTMLProgressElement>("#uploads progress")?.value ?? 0) > 30_000_000;
  await page.waitForFunction(isFar, undefined, { timeout: 40_000 });
  proxy.cuts = 1;
  await said(page, "1 Datei hochgeladen.", 60_000);
  assert.deepEqual([proxy.broken, proxy.refused], [2, 0]);

  const ask = await browse(url ?? "", "ada", "MacBook Pro");
  const { entries } = parseFolder(await (await ask(`web/folder/${ROOT}`)).json());
  const id = entries.find(({ name }) => name === "film.bin")?.id;
  const there = await ask(`web/file/${id}`);
  assert.ok(Buffer.from(await there.arrayBuffer()).equals(film));
});

const browsers = {
  Chrome: () => chromium.launch({ channel: "chrome" }),
  Firefox: () => firefox.launch(),
  WebKit: () => webkit.launch(),
};

for (const [name, launch] of Object.entries(browsers)) {
  test(`${name}: a link of the real server, from the first look to its end`, { skip: !url }, async (t) => {
    const browser = await launch();
    t.after(() => browser.close());
    await useLink(t, browser, url ?? "");
  });
}

for (const [device, options] of [["desk", {}], ["phone", PHONE]] as const) {
  for (const [way, hand] of [["mouse", mouse], ["keyboard", keyboard]] as const) {
    test(`every main task works with the real server: ${device}, ${way}`, { skip: !url }, async (t) => {
      const { page } = await visit(t, options);
      await page.goto(`${url}/`);
      await signIn(page);
      // Each time in a folder of its own, because the files stay on the server.
      const studium = await studiumOn(url ?? "", `${device} ${way}`);
      await page.goto(`${url}/#${studium}`);
      await heading(page, `${device} ${way}`).waitFor();
      await doAll(page, hand(page), undefined, `Probe ${device} ${way}`);
    });
  }
}

/** `Studium` in a folder with this name. */
async function studiumOn(url: string, name: string): Promise<string> {
  const ask = await browse(url, "ada", "MacBook Pro");
  const add = async (parent: string, name: string) => {
    const target = { id: newId(), parent, name };
    const headers = { "content-type": "application/json" };
    const answer = await ask("web/create", { method: "POST", headers, body: JSON.stringify(target) });
    assert.equal(answer.status, 200);
    return target.id;
  };
  const parent = await add(ROOT, name);
  await add(parent, "Studium");
  return parent;
}
