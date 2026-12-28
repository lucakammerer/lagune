// A name that is just being typed, while something else happens to the list or its user goes on.

import assert from "node:assert/strict";
import { test } from "node:test";
import type { Page } from "playwright-core";
import { choose, field, file, gate, heading, names, openIn, pick, row, spoken } from "./chrome.ts";
import { newId, type Server } from "./server.ts";

const put = (server: Server, parent: string, name: string, body?: string, id = newId()) => {
  server.ada.put("Server", { id, parent, name, bytes: body === undefined ? undefined : Buffer.from(body) });
  return id;
};
const folders = (page: Page) => page.locator("#side .tree");
const goTo = async (page: Page, name: string) => {
  await folders(page).getByRole("link", { name }).click();
  await heading(page, name === "Alle Dateien" ? "Dateien" : name).waitFor();
};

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

test("a name that the app itself refuses while its user goes to another folder is said", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  await choose(page, "Noten.csv", "Umbenennen");
  await field(page).fill("Noten 1/2.csv");
  await page.waitForTimeout(700);
  await goTo(page, "Fotos");
  await page.waitForTimeout(400);
  assert.ok(names(server, ids["Studium"]).includes("Noten.csv"));
  assert.match(await spoken(page), /Noten/, "nobody hears that nothing was renamed");
});

test("a name that was typed is not lost by going back in the browser", async (t) => {
  const { page, server, ids } = await openIn(t);
  await file(page, "Studium").click();
  await heading(page, "Studium").waitFor();
  await page.waitForTimeout(700);
  await choose(page, "Noten.csv", "Umbenennen");
  await field(page).fill("Zeugnis.csv");
  await page.goBack();
  await heading(page, "Dateien").waitFor();
  await page.waitForTimeout(700);
  const isDone = names(server, ids["Studium"]).includes("Zeugnis.csv");
  assert.ok(isDone || /Noten/.test(await spoken(page)), "neither renamed nor said");
});

test("what is typed for a new folder is not lost when its list goes", async (t) => {
  const { page, server } = await openIn(t);
  await file(page, "Studium").click();
  await heading(page, "Studium").waitFor();
  await page.waitForTimeout(700);
  await page.getByRole("button", { name: "Neuer Ordner" }).click();
  await field(page).fill("Klausuren");
  await page.waitForTimeout(600);
  await page.goBack();
  await heading(page, "Dateien").waitFor();
  await page.waitForTimeout(700);
  const isThere = [...server.ada.tree.values()].some(({ name }) => name === "Klausuren");
  assert.ok(isThere || /Klausuren|Neuer Ordner/.test(await spoken(page)), "neither made nor said");
});

test("a row that another device takes away while its name is typed says so", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  const { wait, open } = gate();
  server.hold = wait;
  await pick(page, ["Vertrag.txt", "x"]);
  await choose(page, "Noten.csv", "Umbenennen");
  await field(page).fill("Zeugnis.csv");
  server.ada.delete("Server", ids["Studium/Noten.csv"] ?? "");
  // The list is loaded anew when the upload has arrived.
  open();
  await row(page, "Noten.csv").waitFor({ state: "detached" });
  await field(page).waitFor({ state: "detached" });
  await page.waitForTimeout(400);
  assert.match(await spoken(page), /Noten/);
});
