// Where the files go that somebody uploads: into the folder whose name is on the screen.

import assert from "node:assert/strict";
import { test } from "node:test";
import type { Page } from "playwright-core";
import { choose, dialogs, heading, names, openIn, pick, said, text } from "./chrome.ts";

const folders = (page: Page) => page.locator("#side .tree");

/** Every answer for this folder comes only after so many milliseconds. */
const slow = (page: Page, id: string, time: number) =>
  page.route(`**/web/folder/${id}`, async (route) => {
    await new Promise((resolve) => setTimeout(resolve, time));
    await route.continue().catch(() => {});
  });

test("an upload goes into the folder whose name is on the screen, also while that still loads", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  await slow(page, ids["Leer"] ?? "", 3000);
  await folders(page).getByRole("link", { name: "Leer" }).click();
  await page.getByText("Wird geladen").waitFor();
  assert.equal(await page.locator("#bar [aria-current]").textContent(), "Leer");
  await pick(page, ["Vertrag.txt", "x"]);
  await page.waitForTimeout(4000);
  assert.ok(!names(server, ids["Studium"]).includes("Vertrag.txt"), "it is in the folder from before");
});

test("an upload does not go into the folder from before if this one could not be loaded", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  await page.route(`**/web/folder/${ids["Leer"]}`, (route) => route.abort());
  await folders(page).getByRole("link", { name: "Leer" }).click();
  await heading(page, "Leer").waitFor();
  await page.getByText("Keine Verbindung zum Server.").waitFor();
  await pick(page, ["Vertrag.txt", "x"]).catch(() => {});
  await page.waitForTimeout(1000);
  assert.ok(!names(server, ids["Studium"]).includes("Vertrag.txt"), "it is in the folder from before");
});

test("an upload from the search window goes into the files that are shown then", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  // After a change, the app forgets what it knows of the other folders.
  await choose(page, "Noten.csv", "In den Papierkorb");
  await said(page, "Noten.csv liegt im Papierkorb.");
  await page.getByRole("link", { name: "Zuletzt" }).click();
  await heading(page, "Zuletzt").waitFor();
  await page.keyboard.press("ControlOrMeta+k");
  const [chooser] = await Promise.all([
    page.waitForEvent("filechooser"),
    dialogs(page).getByRole("option", { name: "Hochladen" }).click(),
  ]);
  await heading(page, "Dateien").waitFor();
  await chooser.setFiles([{ name: "Vertrag.txt", mimeType: "text/plain", buffer: text("x") }]);
  await page.waitForTimeout(1000);
  assert.ok(!names(server, ids["Studium"]).includes("Vertrag.txt"), "it is in the folder from before");
  assert.ok(names(server).includes("Vertrag.txt"));
});

test("files that are dropped while another folder still loads go nowhere, and nobody is offered that", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  const before = server.ada.tree.size;
  await slow(page, ids["Leer"] ?? "", 2000);
  await folders(page).getByRole("link", { name: "Leer" }).click();
  await page.getByText("Wird geladen").waitFor();
  const data = await page.evaluateHandle(() => {
    const data = new DataTransfer();
    data.items.add(new File(["x"], "Vertrag.txt"));
    return data;
  });
  for (const type of ["dragenter", "dragover"]) await page.dispatchEvent("#stage", type, { dataTransfer: data });
  assert.equal(await page.getByText("Hier ablegen").count(), 0);
  await page.dispatchEvent("#stage", "drop", { dataTransfer: data });
  await page.getByText("Noch keine Dateien").waitFor();
  await page.waitForTimeout(300);
  assert.equal(server.ada.tree.size, before);
  // Afterwards it can be used.
  await page.dispatchEvent("#stage", "drop", { dataTransfer: data });
  await said(page, "1 Datei hochgeladen.");
  assert.deepEqual(names(server, ids["Leer"]), ["Vertrag.txt"]);
});
