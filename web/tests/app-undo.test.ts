// Nothing asks before something is deleted, because it can be taken back. So that has to hold.

import assert from "node:assert/strict";
import { test } from "node:test";
import type { Page } from "playwright-core";
import { choose, dialogs, file, heading, names, openIn, pick, row, said, signIn, signOut, text, undo } from "./chrome.ts";
import { newId, ROOT, type Server } from "./server.ts";

const put = (server: Server, parent: string, name: string, body?: string, id = newId()) => {
  server.ada.put("Server", { id, parent, name, bytes: body === undefined ? undefined : text(body) });
  return id;
};
const folders = (page: Page) => page.locator("#side .tree");

test("a deleted folder comes back with its files if the folder above it has another name by now", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  put(server, ROOT, "Studium 2026", undefined, ids["Studium"]);
  await choose(page, "Übungsblätter", "In den Papierkorb");
  await undo(page).waitFor();
  await undo(page).click();
  await page.waitForFunction(() => /Platz|gibt es nicht|schneller/.test(document.getElementById("said")?.textContent ?? ""));
  const says = await page.locator("#said").textContent();
  const back = [...server.ada.tree.values()].find(({ name }) => name === "Übungsblätter");
  assert.equal(names(server, back?.id).length, 3, `the app says: ${says}`);
});

test("a deleted file comes back if the folder above it has another name by now", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  put(server, ROOT, "Studium 2026", undefined, ids["Studium"]);
  await choose(page, "Noten.csv", "In den Papierkorb");
  await said(page, "Noten.csv liegt im Papierkorb.");
  await undo(page).click();
  await page.waitForTimeout(1000);
  assert.ok(names(server, ids["Studium"]).includes("Noten.csv"), (await page.locator("#said").textContent()) ?? "");
});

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
  await choose(page, "Leer", "In den Papierkorb");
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
  const { page } = await openIn(t);
  await choose(page, "Studium", "In den Papierkorb");
  await undo(page).waitFor();
  await page.route("**/web/undelete", async (route) => {
    await new Promise((resolve) => setTimeout(resolve, 1000));
    await route.continue().catch(() => {});
  });
  let isAsked = false;
  page.on("dialog", (dialog) => {
    isAsked = true;
    void dialog.dismiss();
  });
  await undo(page).click();
  await page.locator(".toast").getByText("Wird zurückgenommen").waitFor();
  await page.reload().catch(() => {});
  await page.waitForTimeout(1500);
  assert.ok(isAsked);
  // Whoever stays sees that it has worked.
  await said(page, "Studium liegt wieder am alten Platz.");
  await file(page, "Studium").waitFor();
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

test("a deletion that cannot be taken back now can be tried again, and says that nothing has come back", async (t) => {
  const { page, server } = await openIn(t);
  const before = [...server.ada.tree.values()].map(({ name }) => name).sort();
  await choose(page, "Studium", "In den Papierkorb");
  await undo(page).waitFor();
  server.answer = 507;
  server.why = "full";
  await undo(page).click();
  await said(page, "Nicht zurückgenommen. Der Speicher des Servers ist voll.");
  assert.ok(!names(server).includes("Studium"));
  await page.getByRole("link", { name: "Zuletzt" }).click();
  await heading(page, "Zuletzt").waitFor();
  server.answer = server.why = undefined;
  await page.locator(".toast").getByRole("button", { name: "Nochmal versuchen" }).click();
  await said(page, "Studium liegt wieder am alten Platz.");
  // It is not on the screen, so everybody is told.
  await page.locator(".toast").getByText("liegt wieder am alten Platz.").waitFor();
  assert.deepEqual([...server.ada.tree.values()].map(({ name }) => name).sort(), before);
});

test("an undo whose answer is lost brings it back once", async (t) => {
  const { page, server } = await openIn(t);
  await choose(page, "Studium", "In den Papierkorb");
  await undo(page).waitFor();
  server.lose = "a";
  await undo(page).click();
  await said(page, "Studium liegt wieder am alten Platz.");
  assert.equal(names(server).filter((name) => name.startsWith("Studium")).length, 1);
});

test("what comes back never replaces anything, and says its new name", async (t) => {
  const { page, server } = await openIn(t);
  await choose(page, "Studium", "In den Papierkorb");
  await undo(page).waitFor();
  put(server, ROOT, "Studium");
  put(server, ROOT, "Studium (2)", "theirs");
  await undo(page).click();
  await page.locator(".toast").getByText("ist wieder da, heißt jetzt aber").waitFor();
  await said(page, "Studium ist wieder da, heißt jetzt aber Studium (3), weil der Name vergeben war.");
  await file(page, "Studium (3)").waitFor();
  assert.deepEqual(names(server).filter((name) => name.startsWith("Studium")), ["Studium", "Studium (2)", "Studium (3)"]);
});

test("a file whose folder is gone too comes back in a new one, and that is said", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  await choose(page, "Noten.csv", "In den Papierkorb");
  await undo(page).waitFor();
  server.ada.delete("Server", ids["Studium"] ?? "");
  await undo(page).click();
  await said(page, "Noten.csv liegt wieder in Studium. Was sonst in diesem Ordner war, liegt noch im Papierkorb.");
  const folder = [...server.ada.tree.values()].find(({ name }) => name === "Studium");
  assert.deepEqual(names(server, folder?.id), ["Noten.csv"]);
});

test("a folder whose files are not all there any more stays in the trash, and says how many", async (t) => {
  const { page, server } = await openIn(t);
  await choose(page, "Studium", "In den Papierkorb");
  await undo(page).waitFor();
  await page.route("**/web/undelete", (route) => route.fulfill({ status: 404, json: { error: "gone", missing: 3 } }));
  await undo(page).click();
  await said(page, "Studium kann nicht ganz zurückkommen, weil der Server 3 Dateien darin nicht mehr hat.");
  assert.ok(!names(server).includes("Studium"));
  assert.equal(await page.locator(".toast:not(.gone) button").count(), 0, "trying again does not help");
});

test("an empty folder is in the trash too, and comes back from there", async (t) => {
  const { page, server } = await openIn(t);
  await choose(page, "Leer", "In den Papierkorb");
  await said(page, "Leer liegt im Papierkorb.");
  await page.getByRole("link", { name: "Papierkorb" }).click();
  await row(page, "Leer").getByRole("button", { name: /^.Leer. zurücklegen$/ }).click();
  await said(page, "Leer liegt wieder am alten Platz.");
  await row(page, "Leer").waitFor({ state: "detached" });
  assert.ok(names(server).includes("Leer"));
});

test("whoever signs in next cannot take back what somebody else has done", async (t) => {
  const { page, server } = await openIn(t);
  await choose(page, "Studium", "In den Papierkorb");
  await undo(page).waitFor();
  await signOut(page);
  await signIn(page, "bob");
  assert.equal(await page.locator(".toast").count(), 0);
  await page.keyboard.press("ControlOrMeta+z");
  await page.waitForTimeout(500);
  assert.ok(!names(server).includes("Studium"));
  assert.ok(!server.log.some((line) => line.includes("undelete")));
});

test("in the wrong order too, everybody hears where things are, and nothing is lost", async (t) => {
  const { page, server } = await openIn(t);
  const files = () => [...server.ada.tree.values()].filter(({ bytes }) => bytes).map(({ name }) => name).sort();
  const before = files();
  await choose(page, "Studium", "In den Papierkorb");
  await undo(page).waitFor();
  await page.getByRole("link", { name: "Papierkorb" }).click();
  await page.getByRole("button", { name: /^Dateien in .Studium. zeigen$/ }).click();
  await row(page, "Noten.csv").getByRole("button", { name: /^.Noten\.csv. zurücklegen$/ }).click();
  await said(page, "Noten.csv liegt wieder in Studium. Was sonst in diesem Ordner war, liegt noch im Papierkorb.");
  await row(page, "Noten.csv").waitFor({ state: "detached" });
  // The name of the folder is taken by the one that was made for the file.
  await row(page, "Studium").first().getByRole("button", { name: /^.Studium. zurücklegen$/ }).click();
  await said(page, "Studium ist wieder da, heißt jetzt aber Studium (2), weil der Name vergeben war.");
  assert.deepEqual(files(), [...before, "Noten.csv"].sort(), "the one that came back alone is there twice");
});
