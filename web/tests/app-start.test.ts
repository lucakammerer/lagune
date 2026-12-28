// The first frame is the app with its files: nothing is asked for before it, and nothing moves in it. In
// Chrome.

import assert from "node:assert/strict";
import { test } from "node:test";
import type { Page } from "playwright-core";
import { file, heading, look, openIn, PHONE, row } from "./chrome.ts";
import { newId } from "./server.ts";

interface Seen {
  /** How much the page has moved below its user. */
  shifts: number[];
  /** What the first frames show, each with how many parts of it move. */
  frames: { heading: string | undefined; rows: number; moving: number }[];
}

/** Has to be asked for before the page is loaded. */
const watch = (page: Page) =>
  page.addInitScript(() => {
    const seen: Seen = { shifts: [], frames: [] };
    Object.assign(window, { seen });
    new PerformanceObserver((list) => {
      for (const entry of list.getEntries()) seen.shifts.push((entry as unknown as { value: number }).value);
    }).observe({ type: "layout-shift", buffered: true });
    const look = () => {
      const heading = document.querySelector("h1")?.textContent ?? undefined;
      const rows = document.querySelectorAll("#stage .f").length;
      seen.frames.push({ heading, rows, moving: document.getAnimations().length });
      if (seen.frames.length < 20) requestAnimationFrame(look);
    };
    requestAnimationFrame(look);
  });
const seenIn = (page: Page) => page.evaluate(() => (window as unknown as { seen: Seen }).seen);

for (const [device, options] of [["desk", {}], ["phone", PHONE]] as const) {
  test(`the first frame has the files in it, without a request: ${device}`, async (t) => {
    const { page } = await openIn(t, "", options);
    await watch(page);
    // Nothing that is asked for ever gets an answer.
    const asked: string[] = [];
    await page.route(/\/web\/(?!site)/, (route) => void asked.push(new URL(route.request().url()).pathname));
    for (const theme of ["light", "dark"] as const) {
      await page.emulateMedia({ colorScheme: theme });
      await page.reload();
      await row(page, "Studium").waitFor();
      const byThen = [...asked];
      await page.waitForTimeout(700);
      const { shifts, frames } = await seenIn(page);
      const painted = frames.filter(({ heading }) => heading !== undefined);
      assert.deepEqual(painted[0], { heading: "Dateien", rows: 3, moving: 0 });
      assert.ok(painted.every(({ rows, moving }) => rows === 3 && moving === 0), JSON.stringify(painted));
      assert.deepEqual(shifts, []);
      assert.equal(byThen.some((path) => /folder/.test(path)), false, "the files are in the page");
      assert.equal(await page.getByText("Wird geladen").count(), 0);
    }
  });
}

test("a folder that is known is there at once, and what is new in it comes quietly", async (t) => {
  const { page, server, ids } = await openIn(t);
  await file(page, "Studium").click();
  await file(page, "Noten.csv").waitFor();
  await page.goBack();
  await heading(page, "Dateien").waitFor();
  let release = () => {};
  const until = new Promise<void>((resolve) => (release = resolve));
  await page.route(`**/web/folder/${ids["Studium"]}`, (route) => until.then(() => route.continue()));
  const bytes = Buffer.from("x");
  server.ada.put("Server", { id: newId(), parent: ids["Studium"] ?? "", name: "neu.txt", bytes });
  await file(page, "Studium").click();
  await file(page, "Noten.csv").waitFor();
  assert.equal(await file(page, "neu.txt").count(), 0, "the server has not said anything yet");
  await file(page, "Noten.csv").evaluate((link) => (link.id = "mark"));
  release();
  await file(page, "neu.txt").waitFor();
  assert.equal(await page.locator("#mark").count(), 1, "the others stay as they are");
});

test("whoever comes by a link on another site is still signed in", async (t) => {
  const { page, server } = await openIn(t, "Studium");
  // The browser keeps the cookie of the sign-in back then, so the page has no files in it.
  server.hasStart = false;
  await page.reload();
  await heading(page, "Studium").waitFor();
  await file(page, "Noten.csv").waitFor();
  assert.equal(await page.getByLabel("Passwort").count(), 0);
  server.revokeAll();
  await page.reload();
  await heading(page, "Anmelden").waitFor();
});
