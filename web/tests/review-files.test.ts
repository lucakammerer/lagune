// What goes wrong with files in the app. Each of these is red until it is repaired.

import assert from "node:assert/strict";
import { test } from "node:test";
import type { Page } from "playwright-core";
import {
  choose, dialogs, field, file, heading, menuOf, names, openIn, pick, row, said, text, undo,
} from "./chrome.ts";
import { newId, ROOT, type Server } from "./server.ts";

const put = (server: Server, parent: string, name: string, body?: string, id = newId()) => {
  server.ada.put("Server", { id, parent, name, bytes: body === undefined ? undefined : text(body) });
  return id;
};
const folders = (page: Page) => page.locator("#side .tree");
/** Every answer for this folder comes only after so many milliseconds. */
const slow = (page: Page, id: string, time: number) =>
  page.route(`**/web/folder/${id}`, async (route) => {
    await new Promise((resolve) => setTimeout(resolve, time));
    await route.continue().catch(() => {});
  });

/** Whatever the menu calls it. */
async function removeFolder(page: Page, name: string): Promise<void> {
  await menuOf(page, name).click();
  await dialogs(page).getByRole("menuitem", { name: /^(Löschen|In den Papierkorb)$/ }).click();
}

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

test("a deleted folder comes back with its files if the folder above it has another name by now", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  put(server, ROOT, "Studium 2026", undefined, ids["Studium"]);
  await removeFolder(page, "Übungsblätter");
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
  await removeFolder(page, "Studium");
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
  await removeFolder(page, "Leer");
  await undo(page).waitFor();
  go();
  await said(page, "1 Datei hochgeladen.");
  assert.equal(await undo(page).count(), 1, "the message about the upload has taken its place");
});

test("a folder that comes back only in part says so, and what is missing can be tried again", async (t) => {
  const { page, server, ids } = await openIn(t);
  await removeFolder(page, "Studium");
  await undo(page).waitFor();
  let restored = 0;
  await page.route("**/web/restore", async (route) => {
    restored += 1;
    if (restored === 4) return route.fulfill({ status: 409, json: { error: "changed" } });
    return route.continue();
  });
  await undo(page).click();
  await page.waitForFunction(() => /Platz|gibt es nicht|schneller/.test(document.getElementById("said")?.textContent ?? ""));
  await page.waitForTimeout(500);
  const says = (await page.locator("#said").textContent()) ?? "";
  assert.ok(names(server).includes("Studium"));
  assert.doesNotMatch(says, /Es wurde nichts verändert/, `${restored} files were asked for`);
});

test("closing the page while a folder comes back is asked about", async (t) => {
  const { page, server, ids } = await openIn(t);
  for (let index = 0; index < 60; index += 1) put(server, ids["Studium"] ?? "", `Datei ${index}.txt`, `${index}`);
  await page.reload();
  await removeFolder(page, "Studium");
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

test("putting back works after the trash was loaded anew", async (t) => {
  const { page, server, errors } = await openIn(t);
  await page.goto(`${server.url}/#deleted`);
  await page.reload();
  await row(page, "Alt.txt").waitFor();
  await page.getByRole("button", { name: /Alt\.txt.? zurücklegen/ }).click();
  await page.waitForTimeout(1000);
  assert.ok(names(server).includes("Alt.txt"), String(errors));
});

test("deleting works after the last changes were loaded anew", async (t) => {
  const { page, server, ids } = await openIn(t);
  await page.goto(`${server.url}/#recent`);
  await page.reload();
  await choose(page, "Noten.csv", "In den Papierkorb");
  await page.waitForTimeout(1000);
  assert.ok(!names(server, ids["Studium"]).includes("Noten.csv"));
});

test("a new folder right after another name", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  // As far away as a server at home.
  await page.route("**/web/move", async (route) => {
    await new Promise((resolve) => setTimeout(resolve, 150));
    await route.continue();
  });
  await choose(page, "Noten.csv", "Umbenennen");
  await field(page).fill("Zeugnis.csv");
  await page.getByRole("button", { name: "Neuer Ordner" }).click();
  await page.waitForTimeout(1500);
  assert.ok(names(server, ids["Studium"]).includes("Zeugnis.csv"));
  const isGhost = (await row(page, "Neuer Ordner").count()) === 1 && (await field(page).count()) === 0;
  assert.equal(isGhost, false, "a folder is in the list that is not on the server, and it cannot be named");
});

test("another name for what is gone meanwhile", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  await choose(page, "Noten.csv", "Umbenennen");
  await field(page).fill("Zeugnis.csv");
  server.ada.delete("Server", ids["Studium/Noten.csv"] ?? "");
  await page.keyboard.press("Enter");
  await row(page, "Noten.csv").waitFor({ state: "detached" });
  await page.waitForTimeout(500);
  await choose(page, "Tafelbild.png", "Umbenennen");
  await page.waitForTimeout(300);
  assert.equal(await field(page).count(), 1, "nothing in this list can get another name any more");
});

test("a name that is refused after its user has gone to another folder is said", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  await choose(page, "Noten.csv", "Umbenennen");
  await field(page).fill("Tafelbild.png");
  await folders(page).getByRole("link", { name: "Fotos" }).click();
  await heading(page, "Fotos").waitFor();
  await page.waitForTimeout(1000);
  assert.ok(names(server, ids["Studium"]).includes("Noten.csv"));
  const says = (await page.locator("#said, #notes").allTextContents()).join(" ");
  assert.match(says, /diesem Namen/, "nobody hears that nothing was renamed");
});

test("Escape after another device was faster shows the name of now", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  await choose(page, "Noten.csv", "Umbenennen");
  await field(page).fill("Zeugnis.csv");
  put(server, ids["Studium"] ?? "", "Von anderen.csv", "theirs", ids["Studium/Noten.csv"]);
  await page.keyboard.press("Enter");
  await page.locator("#stage [role=alert]").getByText("Ein anderes Gerät war schneller.").waitFor();
  await page.keyboard.press("Escape");
  await page.waitForTimeout(500);
  assert.equal(await file(page, "Von anderen.csv").count(), 1, "the list has the name from before");
});

test("a folder that is dropped into one of its own", async (t) => {
  const { page, server, ids } = await openIn(t);
  await folders(page).getByRole("button", { name: /^Ordner in .Studium. zeigen$/ }).click();
  await row(page, "Studium").dragTo(folders(page).getByRole("link", { name: "Lineare Algebra" }));
  await page.waitForFunction(() => document.getElementById("said")?.textContent !== "");
  assert.equal(server.ada.tree.get(ids["Studium"] ?? "")?.parent, ROOT);
  assert.doesNotMatch((await page.locator("#said").textContent()) ?? "", /anderes Gerät/);
});
