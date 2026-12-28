// Two windows of one browser share the cookie. If somebody else signs in in one of them, nothing of the
// first account may come to the second one. This is what a window hears, and what comes late. In Chrome.

import assert from "node:assert/strict";
import { test } from "node:test";
import { choose, dialogs, field, file, heading, names, pick, said, signIn, text, undo } from "./chrome.ts";
import { ADA, isOfBob, lost, ONE, openTwo } from "./windows.ts";

test("the other windows follow at once, and everybody finds their own again", async (t) => {
  const { second, server, switchTo } = await openTwo(t);
  const before = server.ada.journal.length;
  await switchTo("bob");
  await said(second, "Jetzt ist bob angemeldet.");
  await isOfBob(second, server, before);
  await second.reload();
  await isOfBob(second, server, before);
  await switchTo("ada");
  const tree = second.locator("#side .tree");
  await tree.getByRole("link", { name: "Studium" }).waitFor();
  assert.equal(await tree.getByRole("link", { name: "Lineare Algebra" }).isVisible(), true, "it is still open");
  assert.doesNotMatch(await second.locator("html").innerHTML(), /Bobs/);
});

test("a window that comes to the front looks who is signed in", async (t) => {
  const { second, server, switchTo } = await openTwo(t, true);
  // Below a question nothing is loaded, so the server is not asked.
  await choose(second, "Noten.csv", "Verschieben");
  await switchTo("bob");
  assert.equal(await dialogs(second).isVisible(), true);
  // Only the event of the browser itself was held back.
  await second.evaluate(() => void dispatchEvent(new Event("focus")));
  await isOfBob(second, server, server.ada.journal.length);
});

test("signing out ends the uploads of every window, and says how many are missing", async (t) => {
  const { second, server, ids, switchTo } = await openTwo(t);
  let release = () => {};
  server.hold = new Promise((resolve) => (release = resolve));
  t.after(() => release());
  await pick(second, ["geheim 1.txt", "1"], ["geheim 2.txt", "2"], ["geheim 3.txt", "3"], ["Noten.csv", "4"]);
  await dialogs(second).getByRole("heading", { name: "Noten.csv" }).waitFor();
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
  const { second, server, switchTo } = await openTwo(t);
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

test("what the last account has changed is not taken back by the next one", async (t) => {
  const { second, server, switchTo } = await openTwo(t, true);
  await choose(second, "Noten.csv", "In den Papierkorb");
  await undo(second).hover();
  const before = server.ada.journal.length;
  await switchTo("bob");
  await undo(second).click();
  await isOfBob(second, server, before);
  assert.equal(await second.locator(".toast").getByText("Noten").count(), 0);
});

test("a change that is answered after the switch says nothing to the next one", async (t) => {
  const { second, server, ids, switchTo } = await openTwo(t);
  let release = () => {};
  server.late = new Promise((resolve) => (release = resolve));
  t.after(() => release());
  await choose(second, "Noten.csv", "Umbenennen");
  await field(second).fill("geheim");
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
  const { second, server } = await openTwo(t);
  server.revokeAll();
  await second.reload();
  await heading(second, "Anmelden").waitFor();
  assert.doesNotMatch(await second.evaluate(() => JSON.stringify(localStorage)), ADA);
  await signIn(second, "bob");
  await isOfBob(second, server, server.ada.journal.length);
});
