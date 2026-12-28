// Two windows of one browser share the cookie. If somebody else signs in in one of them, nothing of the
// first account may come to the second one. In Chrome.

import assert from "node:assert/strict";
import { test, type TestContext } from "node:test";
import type { Page } from "playwright-core";
import { choose, file, heading, names, openIn, pick, row, said, SHOTS, signIn, signOut, text } from "./chrome.ts";
import { newId, ROOT, type Server } from "./server.ts";

/** What stands in the files of ada. */
const ADA = /Studium|Noten|Algebra|Tafelbild|Mitschrift|geheim/;

interface Windows {
  /** The one in which somebody else signs in. */
  first: Page;
  /** Of ada, with a pinned folder and a second tab, in `Studium`. */
  second: Page;
  server: Server;
  ids: Record<string, string>;
  /** In the first window. */
  switchTo(name: string): Promise<void>;
}

/** The second window learns nothing from the browser if it `isDeaf`, only from the server. */
async function open(t: TestContext, isDeaf = false): Promise<Windows> {
  const { page: first, server, ids } = await openIn(t);
  server.bob.put("Bobs PC", { id: newId(), parent: ROOT, name: "Bobs Datei.txt", bytes: text("bob") });
  const second = await first.context().newPage();
  second.setDefaultTimeout(5000);
  second.on("filechooser", () => {});
  const errors: string[] = [];
  second.on("pageerror", (error) => errors.push(String(error)));
  t.after(() => assert.deepEqual(errors, []));
  if (isDeaf) {
    await second.addInitScript(() => {
      for (const type of ["storage", "focus", "visibilitychange"]) {
        addEventListener(type, (event) => event.isTrusted && event.stopImmediatePropagation(), { capture: true });
      }
    });
  }
  await second.goto(`${server.url}/app`);
  await choose(second, "Studium", "Anheften");
  await choose(second, "Studium", "In neuem Tab öffnen");
  await heading(second, "Studium").waitFor();
  const switchTo = async (name: string) => {
    await signOut(first);
    await signIn(first, name);
  };
  return { first, second, server, ids, switchTo };
}

/** `second` shows what bob has and nothing of ada, and nobody's files have changed. */
async function isOfBob(second: Page, server: Server, before: number): Promise<void> {
  await file(second, "Bobs Datei.txt").waitFor();
  await second.waitForTimeout(200);
  assert.equal(server.bob.journal.length, 1, "nothing came to bob");
  assert.equal(server.ada.journal.length, before, "nothing happened to ada");
  assert.doesNotMatch(await second.locator("html").innerHTML(), ADA);
  assert.doesNotMatch(await second.title(), ADA);
  assert.equal(await second.locator(".tab").count(), 1);
  assert.equal(new URL(second.url()).hash, `#${ROOT}`);
  const kept = await second.evaluate(() => JSON.stringify(localStorage));
  assert.doesNotMatch(kept, ADA);
  assert.equal(await second.evaluate(() => localStorage.getItem("account")), "bob");
}

const drop = async (page: Page, ...files: string[]) => {
  const data = await page.evaluateHandle((files) => {
    const data = new DataTransfer();
    for (const name of files) data.items.add(new File(["geheim"], name));
    return data;
  }, files);
  await page.dispatchEvent("#view", "drop", { dataTransfer: data });
};

const lost = (page: Page, text: string) => page.locator("#uploads").getByText(text).waitFor();
const ONE = "1 Datei wurde nicht hochgeladen, weil ihr Konto hier abgemeldet wurde.";
const TWO = "2 Dateien wurden nicht hochgeladen, weil ihr Konto hier abgemeldet wurde.";

/** What a window does that has not heard of it. Each one is the first request after the other sign-in. */
const ACTIONS: Record<string, (page: Page) => Promise<void>> = {
  "an upload": async (page) => {
    await drop(page, "geheim.txt");
    await lost(page, ONE);
  },
  "several uploads": async (page) => {
    await drop(page, "geheim 1.txt", "geheim 2.txt");
    await lost(page, TWO);
    await page.screenshot({ path: `${SHOTS}other-account.png` });
  },
  "a new version": async (page) => {
    await drop(page, "Noten.csv");
    await page.getByRole("dialog").getByRole("button", { name: "Neue Version" }).click();
    await lost(page, ONE);
  },
  "a new folder": async (page) => {
    await page.getByRole("button", { name: "Neuer Ordner" }).click();
    await page.getByRole("dialog").getByLabel("Name").fill("geheim");
    await page.keyboard.press("Enter");
  },
  "a rename": async (page) => {
    await choose(page, "Noten.csv", "Umbenennen");
    await page.getByLabel("Neuer Name").fill("geheim");
    await page.keyboard.press("Enter");
  },
  "a move": (page) => file(page, "Noten.csv").dragTo(row(page, "Lineare Algebra")),
  "a delete": async (page) => {
    await choose(page, "Noten.csv", "Löschen");
    await page.getByRole("dialog").getByRole("button", { name: "Löschen" }).click();
  },
  "a pinned folder": async (page) => {
    // Needs no request, so the next one is the first.
    await choose(page, "Lineare Algebra", "Anheften");
    assert.doesNotMatch(await page.evaluate(() => JSON.stringify(localStorage)), ADA);
    await page.getByRole("link", { name: "Zuletzt" }).click();
  },
  "a tab": async (page) => {
    await choose(page, "Lineare Algebra", "In neuem Tab öffnen");
  },
  "a preview": async (page) => {
    await choose(page, "Noten.csv", "Öffnen");
  },
  "a search": async (page) => {
    await page.getByRole("button", { name: "Suchen" }).click();
    await page.getByRole("combobox").fill("Noten");
  },
  "signing out": async (page) => {
    await page.getByRole("button", { name: "Einstellungen" }).click();
    await page.getByRole("button", { name: "Abmelden" }).click();
  },
};

for (const [what, act] of Object.entries(ACTIONS)) {
  test(`${what} in a window of the last account does nothing to the next one`, async (t) => {
    const { first, second, server, switchTo } = await open(t, true);
    await switchTo("bob");
    await heading(second, "Studium").waitFor();
    const before = server.ada.journal.length;
    await act(second);
    await isOfBob(second, server, before);
    assert.equal(await file(first, "Bobs Datei.txt").isVisible(), true, "bob is still signed in there");
    // It can work for bob now.
    await pick(second, ["neu.txt", "x"]);
    await file(second, "neu.txt").waitFor();
    assert.equal(server.ada.journal.length, before);
  });
}

test("the other windows follow at once, and everybody finds their own again", async (t) => {
  const { second, server, switchTo } = await open(t);
  const before = server.ada.journal.length;
  await switchTo("bob");
  await said(second, "Jetzt ist bob angemeldet.");
  await isOfBob(second, server, before);
  await second.reload();
  await isOfBob(second, server, before);
  assert.equal(await second.locator("#side").getByText("Angeheftet").count(), 0);
  await switchTo("ada");
  await second.locator("#side").getByRole("link", { name: "Studium" }).waitFor();
  assert.doesNotMatch(await second.locator("html").innerHTML(), /Bobs/);
});

test("a window that comes to the front looks who is signed in", async (t) => {
  const { second, server, switchTo } = await open(t, true);
  // Below a question nothing is loaded, so the server is not asked.
  await choose(second, "Noten.csv", "Umbenennen");
  await switchTo("bob");
  assert.equal(await second.getByLabel("Neuer Name").isVisible(), true);
  // Only the event of the browser itself was held back.
  await second.evaluate(() => void dispatchEvent(new Event("focus")));
  await isOfBob(second, server, server.ada.journal.length);
});

test("signing out ends the uploads of every window, and says how many are missing", async (t) => {
  const { second, server, ids, switchTo } = await open(t);
  let release = () => {};
  server.hold = new Promise((resolve) => (release = resolve));
  t.after(() => release());
  await pick(second, ["geheim 1.txt", "1"], ["geheim 2.txt", "2"], ["geheim 3.txt", "3"], ["Noten.csv", "4"]);
  await second.getByRole("dialog").getByRole("heading", { name: "Noten.csv" }).waitFor();
  const before = server.ada.journal.length;
  await switchTo("bob");
  // All bytes of the first one were gone already.
  const text = "3 Dateien wurden nicht hochgeladen, weil ihr Konto hier abgemeldet wurde. Bei 1 Datei ist nicht sicher, ob sie noch angekommen ist.";
  await lost(second, text);
  server.hold = undefined;
  release();
  await isOfBob(second, server, server.ada.journal.length);
  assert.ok(server.ada.journal.length <= before + 1);
  assert.ok(!names(server, ids["Studium"]).some((name) => /geheim [23]/.test(name)));
  await second.locator("#uploads").getByRole("button", { name: "Schließen" }).click();
  await second.locator("#uploads").waitFor({ state: "hidden" });
});

test("files that were chosen for the last account are not sent to the next one", async (t) => {
  const { second, server, switchTo } = await open(t);
  const [chooser] = await Promise.all([
    second.waitForEvent("filechooser"),
    second.getByRole("button", { name: "Hochladen", exact: true }).click(),
  ]);
  await switchTo("bob");
  await file(second, "Bobs Datei.txt").waitFor();
  await chooser.setFiles([{ name: "geheim.txt", mimeType: "text/plain", buffer: text("x") }]);
  await lost(second, ONE);
  await isOfBob(second, server, server.ada.journal.length);
});

test("a change that is answered after the switch says nothing to the next one", async (t) => {
  const { second, server, ids, switchTo } = await open(t);
  let release = () => {};
  server.late = new Promise((resolve) => (release = resolve));
  t.after(() => release());
  await choose(second, "Noten.csv", "Umbenennen");
  await second.getByLabel("Neuer Name").fill("geheim");
  await second.keyboard.press("Enter");
  while (!server.log.includes("POST /web/move 200")) await second.waitForTimeout(10);
  assert.equal(server.ada.tree.get(ids["Studium/Noten.csv"] ?? "")?.name, "geheim", "that was for ada");
  await switchTo("bob");
  await file(second, "Bobs Datei.txt").waitFor();
  const answer = second.waitForResponse("**/web/move");
  release();
  await answer;
  await isOfBob(second, server, server.ada.journal.length);
});

test("who signs in after a session has ended finds nothing of the last one", async (t) => {
  const { second, server } = await open(t);
  server.revokeAll();
  await second.reload();
  await second.getByRole("heading", { name: "Anmelden" }).waitFor();
  assert.doesNotMatch(await second.evaluate(() => JSON.stringify(localStorage)), ADA);
  await signIn(second, "bob");
  await isOfBob(second, server, server.ada.journal.length);
});
