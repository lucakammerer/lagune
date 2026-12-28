// Nothing asks before something is deleted, because it can be taken back. So that has to hold.

import assert from "node:assert/strict";
import { test } from "node:test";
import type { Page } from "playwright-core";
import { choose, dialogs, file, heading, names, openIn, pick, row, said, text, undo } from "./chrome.ts";
import { newId, ROOT, type Server } from "./server.ts";

const put = (server: Server, parent: string, name: string, body?: string, id = newId()) => {
  server.ada.put("Server", { id, parent, name, bytes: body === undefined ? undefined : text(body) });
  return id;
};
const folders = (page: Page) => page.locator("#side .tree");

test("a deletion can still be taken back after going to another folder", async (t) => {
  const { page, server, ids } = await openIn(t);
  await choose(page, "Studium", "In den Papierkorb");
  await undo(page).waitFor();
  await file(page, "Fotos").click();
  await heading(page, "Fotos").waitFor();
  await page.keyboard.press("ControlOrMeta+z");
  await page.waitForTimeout(1500);
  assert.ok(names(server).includes("Studium"), "only file by file, in the trash");
});

test("a deletion can still be taken back when an upload has just arrived", async (t) => {
  const { page, server } = await openIn(t, "Studium");
  let go = () => {};
  server.hold = new Promise((resolve) => (go = resolve));
  await pick(page, ["Vertrag.txt", "x"]);
  await folders(page).getByRole("link", { name: "Alle Dateien" }).click();
  await heading(page, "Dateien").waitFor();
  await choose(page, "Leer", "Löschen");
  await undo(page).waitFor();
  go();
  await said(page, "1 Datei hochgeladen.");
  assert.equal(await undo(page).count(), 1, "the message about the upload has taken its place");
});

test("the last change can be taken back with the keyboard also after ten seconds", async (t) => {
  const { page, server } = await openIn(t);
  await choose(page, "Studium", "In den Papierkorb");
  await undo(page).waitFor();
  await page.waitForTimeout(8000);
  await page.keyboard.press("ControlOrMeta+z");
  await page.waitForTimeout(1500);
  assert.ok(names(server).includes("Studium"));
});

test("closing the page while a folder comes back is asked about", async (t) => {
  const { page, server, ids } = await openIn(t);
  for (let index = 0; index < 60; index += 1) put(server, ids["Studium"] ?? "", `Datei ${index}.txt`, `${index}`);
  await page.reload();
  await choose(page, "Studium", "In den Papierkorb");
  await undo(page).waitFor();
  await page.route("**/web/restore", async (route) => {
    await new Promise((resolve) => setTimeout(resolve, 100));
    await route.continue().catch(() => {});
  });
  let isAsked = false;
  page.on("dialog", (dialog) => {
    isAsked = true;
    void dialog.dismiss();
  });
  await undo(page).click();
  await page.waitForTimeout(400);
  await page.reload().catch(() => {});
  await page.waitForTimeout(1500);
  const back = [...server.ada.tree.values()].find(({ name }) => name === "Studium");
  assert.ok(isAsked, `nobody is asked, and only ${names(server, back?.id).length} of 67 are there`);
});

test("taking a move back does not undo what another device has done since", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  await row(page, "Noten.csv").dragTo(row(page, "Übungsblätter"));
  await said(page, "Noten.csv liegt jetzt in Übungsblätter.");
  put(server, ids["Fotos"] ?? "", "Endgültig.csv", "theirs", ids["Studium/Noten.csv"]);
  await undo(page).click();
  await page.waitForTimeout(1000);
  assert.deepEqual(names(server, ids["Fotos"]), ["Endgültig.csv"]);
});

test("taking back an older version does not replace what another device has saved since", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  const id = ids["Studium/Mitschrift Woche 9.md"] ?? "";
  await file(page, "Mitschrift Woche 9.md").click();
  const window = dialogs(page);
  await window.locator(".vs button").nth(1).click();
  await window.getByRole("button", { name: "Diese Version zurückholen" }).click();
  await undo(page).waitFor();
  put(server, ids["Studium"] ?? "", "Mitschrift Woche 9.md", "theirs", id);
  await undo(page).click();
  await page.waitForTimeout(1000);
  assert.equal(String(server.ada.tree.get(id)?.bytes), "theirs");
});
