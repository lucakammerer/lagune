// A name that is just being typed, while something else happens to the list or its user goes on.

import assert from "node:assert/strict";
import { test } from "node:test";
import type { Page } from "playwright-core";
import { choose, field, file, heading, names, openIn, row } from "./chrome.ts";
import { newId, type Server } from "./server.ts";

const put = (server: Server, parent: string, name: string, body?: string, id = newId()) => {
  server.ada.put("Server", { id, parent, name, bytes: body === undefined ? undefined : Buffer.from(body) });
  return id;
};
const folders = (page: Page) => page.locator("#side .tree");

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
