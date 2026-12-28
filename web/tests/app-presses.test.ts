// One press does one thing, to what was on the screen when it began. And whoever closes a question is
// not told less than whoever waits. In Chrome.

import assert from "node:assert/strict";
import { test } from "node:test";
import type { Locator, Page } from "playwright-core";
import { choose, file, focused, heading, names, open, openIn, pick, row, said, SHOTS, text } from "./chrome.ts";
import { newId, ROOT, type Server } from "./server.ts";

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

const again = (page: Page, name: string) => row(page, name).getByRole("button", { name: /wiederherstellen$/ });

test("a double click in the trash restores one file, and the next click the next one", async (t) => {
  const { page, server } = await openIn(t);
  const back = await openTrash(page, server);
  await twice(page, again(page, "d.txt"));
  assert.deepEqual(back(), ["d.txt"]);
  // A slow answer: the list changes just before the second click.
  await page.route("**/web/restore", async (route) => {
    await new Promise((resolve) => setTimeout(resolve, 700));
    await route.continue();
  });
  await twice(page, again(page, "c.txt"), 900);
  assert.deepEqual(back(), ["c.txt", "d.txt"]);
  await page.unroute("**/web/restore");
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
  const button = page.getByRole("dialog").locator("button:enabled", { hasText: "Neue Version" });
  const asks = (name: string) => page.getByRole("dialog").getByRole("heading", { name }).waitFor();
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
  await page.getByRole("dialog").getByRole("button", { name: "Weglassen" }).click({ force: true });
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
  await twice(page, page.locator(".tile").first());
  await heading(page, "Außen").waitFor();

  await page.goBack();
  await heading(page, "Leer").waitFor();
  await page.getByRole("link", { name: "Dateien", exact: true }).first().click();
  await choose(page, "Fotos", "Verschieben");
  const dialog = page.getByRole("dialog");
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
  assert.equal(await head.getAttribute("aria-sort"), "ascending");
});

test("two presses of Enter in a question are one request", async (t) => {
  const { page, server } = await openIn(t, "Leer");
  await page.route("**/web/create", async (route) => {
    await new Promise((resolve) => setTimeout(resolve, 300));
    await route.continue();
  });
  await page.getByRole("button", { name: "Neuer Ordner" }).click();
  await page.getByLabel("Name", { exact: true }).fill("neu");
  await page.keyboard.press("Enter");
  await page.waitForTimeout(50);
  await page.keyboard.press("Enter");
  await row(page, "neu").waitFor();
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
  await said(page, "c.txt wiederhergestellt.");
  assert.deepEqual(back(), ["c.txt", "d.txt"]);
});

test("what is on its way cannot be cancelled, and nothing is sent after that", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  const dialog = page.getByRole("dialog");
  let release = () => {};
  let until = new Promise<void>((resolve) => (release = resolve));
  let requests = 0;
  let isLost = false;
  await page.route("**/web/delete", async (route) => {
    requests += 1;
    await until;
    await (isLost ? route.abort() : route.continue());
  });
  await choose(page, "Noten.csv", "Löschen");
  await dialog.getByRole("button", { name: "Löschen" }).click();
  await dialog.getByRole("button", { name: "Abbrechen" }).waitFor({ state: "detached" });
  await page.screenshot({ path: `${SHOTS}running.png` });
  await dialog.getByRole("button", { name: "Schließen" }).click();
  await said(page, "Wird noch ausgeführt.");
  release();
  await said(page, "Noten.csv ist im Papierkorb.");

  isLost = true;
  requests = 0;
  until = new Promise<void>((resolve) => (release = resolve));
  await choose(page, "Tafelbild.png", "Löschen");
  await dialog.getByRole("button", { name: "Löschen" }).click();
  await dialog.getByRole("button", { name: "Schließen" }).waitFor();
  release();
  await page.waitForTimeout(200);
  await page.keyboard.press("Escape");
  await said(page, "Keine Verbindung zum Server. Vielleicht wurde es trotzdem ausgeführt.");
  await page.waitForTimeout(1200);
  assert.equal(requests, 1);
  assert.ok(server.ada.tree.has(ids["Studium/Tafelbild.png"] ?? ""));
});

test("a refusal is said, also if the question was closed meanwhile", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  await page.route("**/web/move", async (route) => {
    await new Promise((resolve) => setTimeout(resolve, 500));
    await route.continue();
  });
  await choose(page, "Noten.csv", "Umbenennen");
  await page.getByLabel("Neuer Name").fill("Tafelbild.png");
  await page.keyboard.press("Enter");
  await page.keyboard.press("Escape");
  await said(page, "Das hat nicht geklappt. Hier gibt es schon etwas mit diesem Namen.");
  assert.ok(names(server, ids["Studium"]).includes("Noten.csv"));
  // Whoever looks away for a moment can still read it.
  await page.waitForTimeout(5500);
  assert.equal(await page.locator("#toast").isVisible(), true);
  await page.keyboard.press("Tab");
  assert.equal(await page.locator("#toast").isVisible(), false);
});

test("an open question counts for what its user has seen", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  const dialog = page.getByRole("dialog");
  let release = () => {};
  const upload = async (name: string) => {
    server.hold = new Promise((resolve) => (release = resolve));
    await pick(page, [name, "x"]);
  };
  const folder = ids["Studium/Lineare Algebra"] ?? "";
  await upload("neu.txt");
  await choose(page, "Lineare Algebra", "Löschen");
  const id = newId();
  server.ada.put("Server", { id, parent: folder, name: "wichtig.txt", bytes: text("x") });
  release();
  // The list below the question is the new one now.
  await row(page, "neu.txt").waitFor();
  await dialog.getByRole("button", { name: "Löschen" }).click();
  await said(page, "Ein anderes Gerät war schneller.");
  assert.ok(server.ada.tree.has(id));
  // Asked again, it does what its user wants.
  await choose(page, "Lineare Algebra", "Löschen");
  await dialog.getByRole("button", { name: "Löschen" }).click();
  await said(page, "Lineare Algebra gelöscht.");
  assert.ok(!server.ada.tree.has(id));

  const noten = ids["Studium/Noten.csv"] ?? "";
  await upload("neu 2.txt");
  await choose(page, "Noten.csv", "Umbenennen");
  server.ada.put("Server", { id: noten, parent: ids["Studium"] ?? "", name: "Andere.csv", bytes: text("theirs") });
  release();
  await row(page, "neu 2.txt").waitFor();
  await page.getByLabel("Neuer Name").fill("Meine.csv");
  await page.keyboard.press("Enter");
  await page.getByRole("alert").getByText("Ein anderes Gerät war schneller.").waitFor();
  assert.equal(server.ada.tree.get(noten)?.name, "Andere.csv");
  await page.keyboard.press("Enter");
  await file(page, "Meine.csv").waitFor();
});

test("a deleted folder is not said to be in the trash", async (t) => {
  const { page } = await openIn(t);
  const dialog = page.getByRole("dialog");
  await choose(page, "Leer", "Löschen");
  await dialog.getByText("In diesem Ordner sind keine Dateien. Er lässt sich nicht wiederherstellen.").waitFor();
  await dialog.getByRole("button", { name: "Löschen" }).click();
  await said(page, "Leer gelöscht.");
  await choose(page, "Studium", "Löschen");
  await dialog.getByText("Die Dateien kannst du im Papierkorb wiederherstellen.").waitFor();
});

test("the address belongs to the list, also if somebody is on their way elsewhere", async (t) => {
  const { page, server, ids } = await openIn(t);
  await row(page, "Studium").getByRole("link").click();
  await heading(page, "Studium").waitFor();
  let release = () => {};
  const until = new Promise<void>((resolve) => (release = resolve));
  // The way back takes longer than the new folder.
  await page.route(`**/web/folder/${ROOT}`, (route) => until.then(() => route.continue()));
  await page.route("**/web/create", async (route) => {
    await new Promise((resolve) => setTimeout(resolve, 200));
    await route.continue();
  });
  await page.getByRole("button", { name: "Neuer Ordner" }).click();
  await page.getByLabel("Name", { exact: true }).fill("neu");
  await page.keyboard.press("Enter");
  await page.goBack();
  await said(page, "neu erstellt.");
  release();
  await heading(page, "Dateien").waitFor();
  assert.equal(new URL(page.url()).hash, `#${ROOT}`);
  assert.equal(await page.locator(".tab.on").textContent(), "Dateien");
  assert.ok(names(server, ids["Studium"]).includes("neu"));
});

test("going back closes a question, and coming back to the window leaves it alone", async (t) => {
  const { page, server, ids } = await openIn(t);
  await row(page, "Studium").getByRole("link").click();
  await heading(page, "Studium").waitFor();
  const dialog = page.getByRole("dialog");
  await choose(page, "Noten.csv", "Umbenennen");
  await page.goBack();
  await heading(page, "Dateien").waitFor();
  assert.equal(await dialog.count(), 0);

  await choose(page, "Studium", "Umbenennen");
  server.ada.put("Server", { id: newId(), parent: ROOT, name: "neu.txt", bytes: text("x") });
  const asked = server.log.length;
  const front = () => page.evaluate(() => void dispatchEvent(new Event("focus")));
  await front();
  await page.waitForTimeout(300);
  assert.equal(server.log.length, asked, "nothing is loaded below it");
  await page.keyboard.press("Escape");
  await dialog.waitFor({ state: "detached" });
  await front();
  await file(page, "neu.txt").waitFor();
  assert.ok(ids["Studium"]);
});

test("who could not be signed out is told so, and is still there", async (t) => {
  const { page } = await openIn(t, "Studium");
  for (const refuse of ["error", "lost"]) {
    await page.route("**/web/logout", (route) => (refuse === "lost" ? route.abort() : route.fulfill({ status: 500 })));
    await page.getByRole("button", { name: "Einstellungen" }).click();
    await page.getByRole("button", { name: "Abmelden" }).click();
    await said(page, "Du bist noch angemeldet.");
    await heading(page, "Studium").waitFor();
    await page.unroute("**/web/logout");
  }
  await page.reload();
  await heading(page, "Studium").waitFor();
});

test("pressing Enter for longer signs in once and opens nothing", async (t) => {
  const { page, server } = await open(t);
  await page.getByLabel("Name").fill("ada");
  await page.getByLabel("Passwort").fill("Ä password");
  await hold(page, "Enter");
  await heading(page, "Dateien").waitFor();
  assert.equal(server.log.filter((line) => line.startsWith("POST /web/login")).length, 1);
  assert.equal(new URL(page.url()).hash, `#${ROOT}`);
});
