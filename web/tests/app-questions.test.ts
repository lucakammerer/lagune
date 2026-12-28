// What is asked and what is refused: whoever closes a question is not told less than whoever waits, and
// what somebody has not seen yet is not changed. In Chrome.

import assert from "node:assert/strict";
import { test } from "node:test";
import {
  choose, dialogs, field, file, heading, item, menuOf, names, openIn, openSettings, pick, row, said, SHOTS, still,
  text, undo, VIEW,
} from "./chrome.ts";
import { newId, ROOT } from "./server.ts";

test("what is on its way cannot be cancelled, and nothing is sent after that", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  const dialog = dialogs(page);
  let release = () => {};
  let until = new Promise<void>((resolve) => (release = resolve));
  let requests = 0;
  let isLost = false;
  await page.route("**/web/move", async (route) => {
    requests += 1;
    await until;
    await (isLost ? route.abort() : route.continue());
  });
  const move = async (name: string) => {
    await choose(page, name, "Verschieben");
    await dialog.getByRole("button", { name: "Übungsblätter" }).click();
    await dialog.getByRole("button", { name: "Hierher verschieben" }).click();
  };
  await move("Noten.csv");
  await dialog.getByRole("button", { name: "Abbrechen" }).waitFor({ state: "detached" });
  await page.screenshot({ path: `${SHOTS}running.png` });
  await dialog.getByRole("button", { name: "Schließen" }).click();
  await said(page, "Wird noch ausgeführt.");
  release();
  await said(page, "Noten.csv liegt jetzt in Übungsblätter.");

  isLost = true;
  requests = 0;
  until = new Promise<void>((resolve) => (release = resolve));
  await move("Tafelbild.png");
  await dialog.getByRole("button", { name: "Schließen" }).waitFor();
  release();
  await page.waitForTimeout(200);
  await page.keyboard.press("Escape");
  await said(page, "Keine Verbindung zum Server. Vielleicht wurde es trotzdem ausgeführt.");
  await page.waitForTimeout(1200);
  assert.equal(requests, 1);
  assert.ok(names(server, ids["Studium"]).includes("Tafelbild.png"));
});

test("a refusal is said, also if the question was closed meanwhile", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  server.ada.put("Server", { id: newId(), parent: ids["Fotos"] ?? "", name: "Noten.csv", bytes: text("x") });
  await page.route("**/web/move", async (route) => {
    // Just before it arrives, somebody else has made the folder that it goes to full.
    await new Promise((resolve) => setTimeout(resolve, 500));
    await route.continue();
  });
  await choose(page, "Tafelbild.png", "Verschieben");
  await dialogs(page).getByRole("button", { name: "Dateien" }).click();
  await dialogs(page).getByRole("button", { name: "Fotos" }).click();
  await dialogs(page).getByText("Hier sind keine weiteren Ordner.").waitFor();
  server.ada.put("Server", { id: newId(), parent: ids["Fotos"] ?? "", name: "Tafelbild.png", bytes: text("x") });
  await dialogs(page).getByRole("button", { name: "Hierher verschieben" }).click();
  await page.keyboard.press("Escape");
  await said(page, "Das hat nicht geklappt. Hier gibt es schon etwas mit diesem Namen.");
  assert.ok(names(server, ids["Studium"]).includes("Tafelbild.png"));
  // Whoever looks away for a moment can still read it.
  await page.waitForTimeout(5500);
  assert.equal(await page.locator(".toast").isVisible(), true);
  await page.keyboard.press("Tab");
  await page.waitForFunction(() => !document.querySelector(".toast"));
});

test("a name that is refused stays in its field, however often it is sent", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  await page.route("**/web/move", async (route) => {
    await new Promise((resolve) => setTimeout(resolve, 300));
    await route.continue();
  });
  await choose(page, "Noten.csv", "Umbenennen");
  await field(page).fill("Tafelbild.png");
  await page.keyboard.press("Enter");
  // Nothing takes back what is on its way.
  await page.keyboard.press("Escape");
  await page.keyboard.press("Enter");
  await page.locator(`${VIEW} [role=alert]`).getByText("Hier gibt es schon etwas mit diesem Namen.").waitFor();
  assert.equal(await field(page).inputValue(), "Tafelbild.png");
  assert.equal(server.log.filter((line) => line.startsWith("POST /web/move")).length, 1);
  assert.ok(names(server, ids["Studium"]).includes("Noten.csv"));
  await page.keyboard.press("Escape");
  await file(page, "Noten.csv").waitFor();
});

test("an open menu counts for what its user has seen", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  let release = () => {};
  const upload = async (name: string) => {
    server.hold = new Promise((resolve) => (release = resolve));
    await pick(page, [name, "x"]);
  };
  const folder = ids["Studium/Lineare Algebra"] ?? "";
  await upload("neu.txt");
  await menuOf(page, "Lineare Algebra").click();
  const id = newId();
  server.ada.put("Server", { id, parent: folder, name: "wichtig.txt", bytes: text("x") });
  release();
  // The list below the menu is the new one now.
  await said(page, "1 Datei hochgeladen.");
  await row(page, "Lineare Algebra").getByText("4 Dateien").waitFor();
  await item(page, "In den Papierkorb").click();
  await said(page, "Ein anderes Gerät war schneller.");
  assert.ok(server.ada.tree.has(id));
  // Asked again, it does what its user wants.
  await choose(page, "Lineare Algebra", "In den Papierkorb");
  await said(page, "Lineare Algebra liegt im Papierkorb.");
  assert.ok(!server.ada.tree.has(id));

  const noten = ids["Studium/Noten.csv"] ?? "";
  await upload("neu 2.txt");
  await choose(page, "Noten.csv", "Umbenennen");
  server.ada.put("Server", { id: noten, parent: ids["Studium"] ?? "", name: "Andere.csv", bytes: text("theirs") });
  release();
  await said(page, "1 Datei hochgeladen.");
  await field(page).fill("Meine.csv");
  await page.keyboard.press("Enter");
  await page.locator(`${VIEW} [role=alert]`).getByText("Ein anderes Gerät war schneller.").waitFor();
  assert.equal(server.ada.tree.get(noten)?.name, "Andere.csv");
  await page.keyboard.press("Enter");
  await file(page, "Meine.csv").waitFor();
});

test("two presses on what takes a change back are one", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  await choose(page, "Noten.csv", "In den Papierkorb");
  await undo(page).waitFor();
  await still(page);
  await undo(page).dblclick();
  await said(page, "Noten.csv liegt wieder am alten Platz.");
  assert.equal(server.log.filter((line) => line.startsWith("POST /web/restore")).length, 1);
  assert.equal(names(server, ids["Studium"]).filter((name) => name.startsWith("Noten")).length, 1);
});

test("an empty folder is not said to be in the trash, where nothing of it is", async (t) => {
  const { page } = await openIn(t);
  await menuOf(page, "Leer").click();
  assert.equal(await item(page, "In den Papierkorb").count(), 0);
  await item(page, "Löschen").click();
  await said(page, "Leer ist gelöscht.");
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
  await field(page).fill("neu");
  await page.keyboard.press("Enter");
  await page.goBack();
  await said(page, "neu ist angelegt.");
  release();
  await heading(page, "Dateien").waitFor();
  assert.equal(new URL(page.url()).hash, `#${ROOT}`);
  assert.equal(await page.locator("#side [aria-current=page]").textContent(), "Alle Dateien");
  assert.ok(names(server, ids["Studium"]).includes("neu"));
});

test("going back closes a question, and coming back to the window leaves it alone", async (t) => {
  const { page, server } = await openIn(t);
  await row(page, "Studium").getByRole("link").click();
  await heading(page, "Studium").waitFor();
  await choose(page, "Noten.csv", "Verschieben");
  await page.goBack();
  await heading(page, "Dateien").waitFor();
  assert.equal(await dialogs(page).count(), 0);

  const front = () => page.evaluate(() => void dispatchEvent(new Event("focus")));
  for (const what of ["Verschieben", "Umbenennen"]) {
    await choose(page, "Studium", what);
    await page.waitForTimeout(300);
    const added = `${what}.txt`;
    server.ada.put("Server", { id: newId(), parent: ROOT, name: added, bytes: text("x") });
    const asked = server.log.length;
    await front();
    await page.waitForTimeout(300);
    assert.equal(server.log.length, asked, "nothing is loaded below it");
    await page.keyboard.press("Escape");
    await dialogs(page).waitFor({ state: "detached" });
    await field(page).waitFor({ state: "detached" });
    await front();
    await file(page, added).waitFor();
  }
});

test("who could not be signed out is told so, and is still there", async (t) => {
  const { page } = await openIn(t, "Studium");
  for (const refuse of ["error", "lost"]) {
    await page.route("**/web/logout", (route) => (refuse === "lost" ? route.abort() : route.fulfill({ status: 500 })));
    await openSettings(page);
    await dialogs(page).getByRole("button", { name: "Abmelden", exact: true }).click();
    await said(page, "Du bist noch angemeldet.");
    await heading(page, "Studium").waitFor();
    await page.unroute("**/web/logout");
  }
  await page.reload();
  await heading(page, "Studium").waitFor();
});
