// One press does one thing, to what was on the screen when it began. In Chrome.

import assert from "node:assert/strict";
import { test } from "node:test";
import type { Locator, Page } from "playwright-core";
import {
  choose, dialogs, field, file, focused, heading, names, open, openIn, pick, row, said, text, VIEW,
} from "./chrome.ts";
import { newId, PASSWORD, ROOT, type Server } from "./server.ts";

/** As a hand does it, at the same place, whatever is there by then. */
async function twice(page: Page, target: Locator, pause = 150): Promise<void> {
  const box = await target.boundingBox();
  assert.ok(box);
  const [x, y] = [box.x + box.width / 2, box.y + box.height / 2];
  await page.mouse.click(x, y);
  await page.waitForTimeout(pause);
  await page.mouse.click(x, y);
  await page.waitForTimeout(600);
}

/** As a key that stays down for a second. */
async function hold(page: Page, key: string): Promise<void> {
  for (let presses = 0; presses < 20; presses += 1) {
    await page.keyboard.down(key);
    await page.waitForTimeout(50);
  }
  await page.keyboard.up(key);
  await page.waitForTimeout(300);
}

const FILES = ["a.txt", "b.txt", "c.txt", "d.txt"];

async function openTrash(page: Page, server: Server): Promise<() => string[]> {
  for (const name of FILES) {
    const id = newId();
    server.ada.put("Server", { id, parent: ROOT, name, bytes: text(name) });
    server.ada.delete("Server", id);
  }
  await page.getByRole("link", { name: "Papierkorb" }).click();
  await row(page, "d.txt").waitFor();
  return () => names(server).filter((name) => FILES.includes(name));
}

const again = (page: Page, name: string) => row(page, name).getByRole("button", { name: /zurücklegen$/ });

test("a double click in the trash restores one file, and the next click the next one", async (t) => {
  const { page, server } = await openIn(t);
  const back = await openTrash(page, server);
  await twice(page, again(page, "d.txt"));
  assert.deepEqual(back(), ["d.txt"]);
  // A slow answer: the list changes just before the second click.
  await page.route("**/web/undelete", async (route) => {
    await new Promise((resolve) => setTimeout(resolve, 700));
    await route.continue();
  });
  await twice(page, again(page, "c.txt"), 900);
  assert.deepEqual(back(), ["c.txt", "d.txt"]);
  await page.unroute("**/web/undelete");
  // Who has seen the new list gets the next one at the same place.
  await twice(page, again(page, "b.txt"), 1200);
  assert.deepEqual(back(), ["a.txt", "b.txt", "c.txt", "d.txt"]);
});

test("Enter that is held, or pressed twice, restores one file", async (t) => {
  const { page, server } = await openIn(t);
  const back = await openTrash(page, server);
  await again(page, "d.txt").focus();
  await hold(page, "Enter");
  assert.deepEqual(back(), ["d.txt"]);
  await again(page, "c.txt").focus();
  for (const pause of [150, 600]) {
    await page.keyboard.press("Enter");
    await page.waitForTimeout(pause);
  }
  assert.deepEqual(back(), ["c.txt", "d.txt"]);
  await page.keyboard.press("Enter");
  await page.waitForTimeout(600);
  assert.deepEqual(back(), ["b.txt", "c.txt", "d.txt"], "it goes on with the next one");
});

test("one press answers one question about an upload", async (t) => {
  const { page, server, ids } = await openIn(t, "Leer");
  const parent = ids["Leer"] ?? "";
  const files = ["1.txt", "2.txt", "3.txt", "4.txt", "5.txt"];
  for (const name of files) server.ada.put("Server", { id: newId(), parent, name, bytes: text("old") });
  await page.reload();
  await row(page, "5.txt").waitFor();
  const now = () => files.map((name) => String(server.ada.at(parent, name)?.bytes));
  await pick(page, ...files.map((name): [string, string] => [name, "new"]));
  const button = dialogs(page).locator("button:enabled", { hasText: "Neue Version" });
  const asks = (name: string) => dialogs(page).getByRole("heading", { name }).waitFor();
  await button.waitFor();
  await twice(page, button);
  assert.deepEqual(now(), ["new", "old", "old", "old", "old"]);
  await asks("2.txt");
  assert.match((await focused(page)) ?? "", /2\.txt/, "no answer has the focus");
  await page.keyboard.press("Enter");
  await page.waitForTimeout(100);
  await asks("2.txt");
  await button.focus();
  await page.keyboard.press("Enter");
  await page.waitForTimeout(150);
  await page.keyboard.press("Enter");
  await page.waitForTimeout(600);
  assert.deepEqual(now(), ["new", "new", "old", "old", "old"]);
  await asks("3.txt");
  await button.focus();
  await hold(page, "Enter");
  assert.deepEqual(now(), ["new", "new", "new", "old", "old"]);
  await asks("4.txt");
  // It comes just when somebody presses something at another place.
  await button.waitFor();
  await button.click();
  await asks("5.txt");
  await dialogs(page).getByRole("button", { name: "Weglassen" }).click({ force: true });
  await page.waitForTimeout(100);
  await asks("5.txt");
  assert.deepEqual(now(), ["new", "new", "new", "new", "old"]);
});

test("a double click on a folder opens one folder", async (t) => {
  const { page, server, ids } = await openIn(t);
  // Exactly below the first one.
  const [outer, inner, deep] = [newId(), newId(), newId()];
  server.ada.put("Server", { id: outer, parent: ids["Leer"] ?? "", name: "Außen", bytes: undefined });
  server.ada.put("Server", { id: inner, parent: outer, name: "Innen", bytes: undefined });
  server.ada.put("Server", { id: deep, parent: inner, name: "Tief", bytes: undefined });
  await row(page, "Leer").getByRole("link").click();
  await heading(page, "Leer").waitFor();
  await page.waitForTimeout(600);
  await twice(page, page.locator(`${VIEW} .f`).first());
  await heading(page, "Außen").waitFor();

  await page.goBack();
  await heading(page, "Leer").waitFor();
  await page.getByRole("link", { name: "Alle Dateien" }).click();
  await heading(page, "Dateien").waitFor();
  await choose(page, "Fotos", "Verschieben");
  const dialog = dialogs(page);
  await dialog.getByRole("button", { name: "Leer" }).click();
  await dialog.getByRole("button", { name: "Außen" }).waitFor();
  await page.waitForTimeout(600);
  await twice(page, dialog.getByRole("button", { name: "Außen" }));
  await dialog.locator('[aria-current="location"]').getByText("Außen").waitFor();
});

test("two quick presses on the same button are two presses", async (t) => {
  const { page } = await openIn(t, "Studium");
  const head = page.getByRole("columnheader", { name: "Größe" });
  await twice(page, head.getByRole("button"), 100);
  assert.equal(await head.getAttribute("aria-sort"), "ascending", "first the largest, then the smallest");
});

test("two presses of Enter in a question are one request", async (t) => {
  const { page, server } = await openIn(t, "Leer");
  await page.route("**/web/create", async (route) => {
    await new Promise((resolve) => setTimeout(resolve, 300));
    await route.continue();
  });
  await page.getByRole("button", { name: "Neuer Ordner" }).click();
  await field(page).fill("neu");
  await page.keyboard.press("Enter");
  await page.waitForTimeout(50);
  await page.keyboard.press("Enter");
  await file(page, "neu").waitFor();
  await page.waitForTimeout(500);
  assert.equal(server.log.filter((line) => line.startsWith("POST /web/create")).length, 1);
});

test("a click without a press before it always counts, as from a screen reader", async (t) => {
  const { page, server } = await openIn(t);
  // Before the app hears of it.
  await page.addInitScript(() => {
    const hide = (event: Event) => {
      if (document.documentElement.dataset["quiet"]) event.stopImmediatePropagation();
    };
    addEventListener("pointerdown", hide, { capture: true });
  });
  await page.reload();
  const back = await openTrash(page, server);
  await twice(page, again(page, "d.txt"));
  assert.deepEqual(back(), ["d.txt"], "the second one was ignored");
  await page.evaluate(() => (document.documentElement.dataset["quiet"] = "yes"));
  await again(page, "c.txt").click();
  await said(page, "c.txt liegt wieder am alten Platz.");
  assert.deepEqual(back(), ["c.txt", "d.txt"]);
});

test("pressing Enter for longer signs in once and opens nothing", async (t) => {
  const { page, server } = await open(t);
  await page.getByLabel("Name").fill("ada");
  await page.getByLabel("Passwort").fill(PASSWORD);
  await hold(page, "Enter");
  await heading(page, "Dateien").waitFor();
  assert.equal(server.log.filter((line) => line.startsWith("POST /web/login")).length, 1);
  assert.equal(new URL(page.url()).hash, `#${ROOT}`);
});
