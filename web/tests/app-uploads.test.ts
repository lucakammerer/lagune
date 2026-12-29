// Where the files go that somebody uploads: into the folder whose name is on the screen.

import assert from "node:assert/strict";
import { test } from "node:test";
import type { Page } from "playwright-core";
import {
  choose, dialogs, gate, heading, names, openIn, openSettings, pick, row, said, signIn, spoken, text,
} from "./chrome.ts";
import { PNG } from "./samples.ts";
import { type Server } from "./server.ts";

const put = (server: Server, parent: string, name: string, id: string) =>
  server.ada.put("Server", { id, parent, name, bytes: undefined });
const folders = (page: Page) => page.locator("#side .tree");
const goTo = async (page: Page, name: string) => {
  await folders(page).getByRole("link", { name }).click();
  await heading(page, name === "Alle Dateien" ? "Dateien" : name).waitFor();
};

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

test("an image that arrives at a full minute gets its small picture too", async (t) => {
  const { page, server } = await openIn(t, "Leer");
  // Until the server has said when that was, its row has the minute.
  const { put, tree } = server.ada;
  server.ada.put = (...all) => {
    put.apply(server.ada, all);
    const node = tree.get(all[1].id);
    if (node) node.changed -= node.changed % 60;
  };
  await pick(page, ["Bild.png", PNG]);
  await said(page, "1 Datei hochgeladen.");
  await row(page, "Bild.png").locator(".th canvas").waitFor();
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

test("files that were chosen before their folder was there are counted, also after signing in anew", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  const { wait, open } = gate();
  await page.route(`**/web/folder/${ids["Leer"]}`, async (route) => {
    await wait;
    await route.continue().catch(() => {});
  });
  await folders(page).getByRole("link", { name: "Leer" }).click();
  await page.getByText("Wird geladen").waitFor();
  await pick(page, ["1.txt", "x"], ["2.txt", "x"]);
  await openSettings(page);
  await dialogs(page).getByRole("button", { name: "Abmelden", exact: true }).click();
  await dialogs(page).getByRole("button", { name: /Abmelden/ }).last().click();
  await page.getByRole("heading", { name: "Anmelden" }).waitFor();
  assert.match(await page.locator("#uploads").innerText(), /2 Dateien/);
  await signIn(page);
  open();
  await page.waitForTimeout(700);
  // One is on its way now.
  server.hold = gate().wait;
  await goTo(page, "Fotos");
  await pick(page, ["3.txt", "x"]);
  await page.waitForTimeout(300);
  let isAsked = false;
  page.on("dialog", (dialog) => {
    isAsked = true;
    void dialog.dismiss();
  });
  await page.reload().catch(() => {});
  await page.waitForTimeout(500);
  assert.ok(isAsked, "the page is closed while a file is on its way");
});

test("closing the page is asked about while the folder of an upload still loads", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  const { wait, open } = gate();
  await page.route(`**/web/folder/${ids["Leer"]}`, async (route) => {
    await wait;
    await route.continue().catch(() => {});
  });
  await folders(page).getByRole("link", { name: "Leer" }).click();
  await page.getByText("Wird geladen").waitFor();
  await pick(page, ["1.txt", "x"]);
  // Another device gives it another name and place meanwhile, and its user goes on.
  put(server, ids["Fotos"] ?? "", "Voll", ids["Leer"] ?? "");
  let isAsked = false;
  page.on("dialog", (dialog) => {
    isAsked = true;
    void dialog.dismiss();
  });
  await page.reload().catch(() => {});
  assert.ok(isAsked);
  await goTo(page, "Studium");
  open();
  await said(page, "1 Datei hochgeladen.");
  assert.deepEqual(names(server, ids["Leer"]), ["1.txt"]);
});

test("a folder that is gone before its files are chosen is said, and they go nowhere else", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  const { wait, open } = gate();
  await page.route(`**/web/folder/${ids["Leer"]}`, async (route) => {
    await wait;
    await route.continue().catch(() => {});
  });
  const before = server.ada.tree.size;
  await folders(page).getByRole("link", { name: "Leer" }).click();
  await page.getByText("Wird geladen").waitFor();
  await pick(page, ["1.txt", "x"]);
  server.ada.delete("Server", ids["Leer"] ?? "");
  open();
  await page.waitForTimeout(800);
  assert.equal(server.ada.tree.size, before - 1);
  assert.match(await spoken(page), /gibt es nicht mehr/);
});
