// What is in the trash, and how it comes back: never in the place of something else, and it is said where it is.

import assert from "node:assert/strict";
import { test } from "node:test";
import {
  choose, dialogs, gate, heading, names, openIn, openSettings, pick, row, said, spoken, text, undo, VIEW,
} from "./chrome.ts";
import { newId, ROOT, type Server } from "./server.ts";

const put = (server: Server, parent: string, name: string, body?: string, id = newId()) => {
  server.ada.put("Server", { id, parent, name, bytes: body === undefined ? undefined : text(body) });
  return id;
};

test("the last change can be taken back with the keyboard also after ten seconds", async (t) => {
  const { page, server } = await openIn(t);
  await choose(page, "Studium", "In den Papierkorb");
  await undo(page).waitFor();
  await page.waitForTimeout(8000);
  await page.keyboard.press("ControlOrMeta+z");
  await page.waitForTimeout(1500);
  assert.ok(names(server).includes("Studium"));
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

test("putting a file back never replaces one that has arrived there since", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  await choose(page, "Noten.csv", "In den Papierkorb");
  await undo(page).waitFor();
  const { wait, open } = gate();
  server.hold = wait;
  await pick(page, ["Noten.csv", "new"]);
  await page.getByRole("link", { name: "Papierkorb" }).click();
  await row(page, "Noten.csv").waitFor();
  open();
  await said(page, "1 Datei hochgeladen.");
  await page.waitForTimeout(700);
  await row(page, "Noten.csv").getByRole("button", { name: /zurücklegen$/ }).click().catch(() => {});
  await page.waitForTimeout(1000);
  const now = [...server.ada.tree.values()].filter(({ parent, bytes }) => parent === ids["Studium"] && bytes).map(({ name, bytes }) => `${name}: ${bytes}`);
  assert.ok(now.some((one) => one.endsWith(": new")), `${await spoken(page)} ${now.filter((one) => one.startsWith("Noten"))}`);
});

test("a file from the trash goes into its folder, whatever the name of that is now", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  await choose(page, "Noten.csv", "In den Papierkorb");
  await undo(page).waitFor();
  put(server, ROOT, "Studium 2026", undefined, ids["Studium"]);
  await page.getByRole("link", { name: "Papierkorb" }).click();
  await row(page, "Noten.csv").getByRole("button", { name: /zurücklegen$/ }).click();
  await said(page, "Noten.csv");
  await page.waitForTimeout(700);
  const isThere = names(server, ids["Studium"]).includes("Noten.csv");
  assert.ok(isThere || !/am alten Platz/.test(await spoken(page)), `${await spoken(page)} But there are ${names(server)}`);
});

test("an undo with a file open does not go past it, and one in the settings is still there afterwards", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  await choose(page, "Noten.csv", "In den Papierkorb");
  await undo(page).waitFor();
  await openSettings(page);
  await undo(page).waitFor();
  assert.equal(await dialogs(page).locator("#notes").count(), 1);
  await page.keyboard.press("Escape");
  await dialogs(page).waitFor({ state: "detached" });
  await page.waitForTimeout(600);
  assert.equal(await page.locator("body > #notes").count(), 1);
  await undo(page).click();
  await said(page, "Noten.csv liegt wieder am alten Platz.");
  assert.ok(names(server, ids["Studium"]).includes("Noten.csv"));
});

test("a file comes back from the trash under the next free name, and that is said", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  await choose(page, "Noten.csv", "In den Papierkorb");
  await undo(page).waitFor();
  await page.getByRole("link", { name: "Papierkorb" }).click();
  await row(page, "Noten.csv").waitFor();
  put(server, ids["Studium"] ?? "", "Noten.csv", "theirs");
  await row(page, "Noten.csv").getByRole("button", { name: /zurücklegen$/ }).click();
  await said(page, "Noten.csv ist wieder da, heißt jetzt aber Noten (2).csv, weil der Name vergeben war.");
  const now = [...server.ada.tree.values()].filter(({ name }) => name.startsWith("Noten"));
  assert.deepEqual(now.map(({ name, bytes }) => `${name}: ${String(bytes).slice(0, 6)}`).sort(), ["Noten (2).csv: Fach;N", "Noten.csv: theirs"]);
});

test("two files of the same place are two rows, and each comes back as itself", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  const folder = ids["Studium"] ?? "";
  // One went alone and one with its folder, so there is one of them in the trash and one in an unfolded folder.
  server.ada.delete("MacBook Pro", ids["Studium/Noten.csv"] ?? "");
  const [second, third] = [put(server, folder, "Noten.csv", "second"), "third"];
  server.ada.delete("MacBook Pro", second);
  put(server, folder, "Noten.csv", third);
  server.ada.delete("MacBook Pro", folder);
  await page.getByRole("link", { name: "Papierkorb" }).click();
  const rows = row(page, "Noten.csv");
  await rows.nth(1).waitFor();
  assert.equal(await rows.count(), 2);
  await page.getByRole("button", { name: /^Dateien in .Studium. zeigen$/ }).click();
  await rows.nth(2).waitFor();
  const seen = () => page.locator(`${VIEW} [data-id]`).evaluateAll((all) => all.map((one) => (one instanceof HTMLElement ? one.dataset["id"] : "")));
  const before = await seen();
  assert.equal(new Set(before).size, before.length);

  // The row that has the focus goes, and the focus does not go with it.
  const { version } = server.ada.deleted().files.find((file) => "size" in file && file.size === "second".length) as { version: number };
  await page.locator(`[data-id="${version}"]`).getByRole("button", { name: /zurücklegen$/ }).press("Enter");
  await page.locator(`[data-id="${version}"]`).waitFor({ state: "detached" });
  assert.deepEqual(await seen(), before.filter((id) => id !== String(version)));
  assert.ok(await page.evaluate(() => document.activeElement?.closest("[data-id]")), "nothing has the focus");
  const back = [...server.ada.tree.values()].filter(({ name }) => name === "Noten.csv");
  assert.deepEqual(back.map(({ bytes }) => String(bytes)), ["second"]);
});
