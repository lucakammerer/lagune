// Who can use it: with a screen reader, with little contrast. In Chrome.

import assert from "node:assert/strict";
import { test } from "node:test";
import type { Page } from "playwright-core";
import { dialogs, file, heading, openDemo, openIn, openSettings, pick, row, said, still, text } from "./chrome.ts";
import { newId, PASSWORD } from "./server.ts";
import { check, visitAll } from "./visit.ts";

for (const colorScheme of ["light", "dark"] as const) {
  test(`everything has a role, a name and contrast: desk, ${colorScheme}`, async (t) => {
    const { page } = await openIn(t, "Studium", { colorScheme });
    await visitAll(page, async (what) => {
      // What fades in has less contrast for a moment.
      await still(page);
      await check(page, `${what}, ${colorScheme}`);
    });
  });
}

test("tiles, an empty folder, failures and the demo have roles, names and contrast", async (t) => {
  const { page, server } = await openIn(t, "Studium");
  for (const colorScheme of ["light", "dark"] as const) {
    await page.emulateMedia({ colorScheme });
    const see = async (what: string) => {
      await still(page);
      await check(page, `${what}, ${colorScheme}`);
    };
    await page.getByRole("button", { name: "Kacheln" }).click();
    await see("tiles");
    await page.getByRole("button", { name: "Liste" }).click();
    server.answer = 507;
    await pick(page, ["voll.txt", "x"]);
    await page.getByText("Der Speicher des Servers ist voll.").first().waitFor();
    await see("full");
    await page.locator("#uploads").getByRole("button", { name: "Schließen" }).click();
    server.answer = undefined;
    await page.getByRole("link", { name: "Leer" }).click();
    await page.getByText("Noch keine Dateien").waitFor();
    await see("empty");
    await page.goto(`${server.url}/#${newId()}`);
    await page.getByRole("heading", { name: "Das gibt es nicht mehr." }).waitFor();
    await see("gone");
    await page.getByRole("button", { name: "Zu den Dateien" }).click();
    await file(page, "Studium").click();
    await heading(page, "Studium").waitFor();
  }
  const demo = await openDemo(t);
  await check(demo.page, "demo");
  demo.server.isOver = true;
  await file(demo.page, "Studium").click();
  await demo.page.getByText("Diese Demo ist abgelaufen").waitFor();
  await still(demo.page);
  await check(demo.page, "demo is over");
});

const isRead = async (page: Page, id: string): Promise<boolean> => {
  const session = await page.context().newCDPSession(page);
  const { result } = await session.send("Runtime.evaluate", { expression: `document.getElementById("${id}")` });
  const { nodes } = await session.send("Accessibility.getPartialAXTree", { objectId: result.objectId ?? "", fetchRelatives: false });
  return nodes[0]?.ignored === false;
};

test("a screen reader hears what was done in the settings", async (t) => {
  const { page } = await openIn(t);
  assert.ok(await isRead(page, "said"), "without a window it is read");
  await openSettings(page);
  await dialogs(page).getByRole("button", { name: "Passwort ändern" }).click();
  await page.getByLabel("Bisheriges Passwort").fill(PASSWORD);
  await page.getByLabel("Neues Passwort").fill("a new long password");
  await page.keyboard.press("Enter");
  await said(page, "Das Passwort ist geändert.");
  await page.waitForTimeout(500);
  assert.ok(await isRead(page, "said"), "the text is behind the open window, where nobody reads it");
});

test("a table with more rows than are made says how many there are", async (t) => {
  const { page, server, ids } = await openIn(t);
  for (let index = 0; index < 400; index += 1) {
    server.ada.put("Server", { id: newId(), parent: ids["Leer"] ?? "", name: `${index}.txt`, bytes: text("x") });
  }
  await file(page, "Leer").click();
  await row(page, "0.txt").first().waitFor();
  const count = await page.getByRole("table", { name: "Leer" }).getAttribute("aria-rowcount");
  // The head is one of them.
  assert.equal(count, "401");
  assert.equal(await row(page, "0.txt").first().getAttribute("aria-rowindex"), "2");
});
