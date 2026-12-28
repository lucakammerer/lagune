// What is newer stays, whoever made it: nothing that is taken back or brought back replaces it.

import assert from "node:assert/strict";
import { test } from "node:test";
import { dialogs, file, names, openIn, pick, row, said, spoken, text, undo } from "./chrome.ts";
import { newId, type Server } from "./server.ts";

const put = (server: Server, parent: string, name: string, body?: string, id = newId()) => {
  server.ada.put("Server", { id, parent, name, bytes: body === undefined ? undefined : text(body) });
  return id;
};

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

test("taking back an older version does not replace what its user has uploaded since", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  const id = ids["Studium/Mitschrift Woche 9.md"] ?? "";
  await file(page, "Mitschrift Woche 9.md").click();
  const window = dialogs(page);
  await window.locator(".vs button").nth(1).click();
  await window.getByRole("button", { name: "Diese Version zurückholen" }).click();
  await undo(page).waitFor();
  await page.waitForTimeout(600);
  await page.keyboard.press("Escape");
  await window.waitFor({ state: "detached" });
  await pick(page, ["Mitschrift Woche 9.md", "new"]);
  await dialogs(page).getByRole("button", { name: "Neue Version" }).click();
  await said(page, "1 Datei hochgeladen.");
  assert.equal(String(server.ada.tree.get(id)?.bytes), "new");
  await page.waitForTimeout(600);
  await page.keyboard.press("ControlOrMeta+z");
  await page.waitForTimeout(1000);
  assert.equal(String(server.ada.tree.get(id)?.bytes), "new", await spoken(page));
});

test("an undo of a move finds that it is somewhere else by now, and says so", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  await row(page, "Noten.csv").dragTo(row(page, "Übungsblätter"));
  await undo(page).waitFor();
  put(server, ids["Fotos"] ?? "", "Endgültig.csv", "theirs", ids["Studium/Noten.csv"]);
  await undo(page).click();
  await said(page, "Noten.csv liegt nicht mehr in Übungsblätter.");
});

test("the server decides whether a move or an older version can be taken back, and that is said", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  const [noten, woche] = [ids["Studium/Noten.csv"] ?? "", ids["Studium/Mitschrift Woche 9.md"] ?? ""];
  await row(page, "Noten.csv").dragTo(row(page, "Übungsblätter"));
  await undo(page).waitFor();
  // Still in its place, but somebody else has written in it.
  put(server, ids["Studium/Übungsblätter"] ?? "", "Noten.csv", "theirs", noten);
  await undo(page).click();
  await said(page, "Nicht zurückgenommen. Ein anderes Gerät war schneller.");
  assert.equal(server.ada.tree.get(noten)?.parent, ids["Studium/Übungsblätter"]);

  await file(page, "Mitschrift Woche 9.md").click();
  const window = dialogs(page);
  await window.locator(".vs button").nth(1).click();
  await window.getByRole("button", { name: "Diese Version zurückholen" }).click();
  await undo(page).waitFor();
  await page.waitForTimeout(600);
  // Between the look of the app and what it does.
  await page.route("**/web/restore", async (route) => {
    put(server, ids["Studium"] ?? "", "Mitschrift Woche 9.md", "theirs", woche);
    await route.continue();
  });
  await undo(page).click();
  await said(page, "Nicht zurückgenommen. Ein anderes Gerät war schneller.");
  assert.equal(String(server.ada.tree.get(woche)?.bytes), "theirs");
});

test("an older version is not brought back over a newer one from another window", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  const id = ids["Studium/Mitschrift Woche 9.md"] ?? "";
  await file(page, "Mitschrift Woche 9.md").click();
  const window = dialogs(page);
  await window.locator(".vs button").nth(1).click();
  const { device } = server.ada.journal.at(-1) ?? {};
  server.ada.put(device ?? null, { id, parent: ids["Studium"] ?? "", name: "Mitschrift Woche 9.md", bytes: text("mine") });
  await window.getByRole("button", { name: "Diese Version zurückholen" }).click();
  await said(page, "Von Mitschrift Woche 9.md gibt es inzwischen eine neuere Version. Die bleibt.");
  assert.equal(String(server.ada.tree.get(id)?.bytes), "mine");
});
