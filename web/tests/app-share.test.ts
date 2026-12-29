// Links for people without an account, in the browsers that they may have.

import assert from "node:assert/strict";
import { test } from "node:test";
import { chromium, firefox, webkit } from "playwright-core";
import { dialogs, file, heading, openIn, openSettings, PHONE, row, SHOTS, still, visit } from "./chrome.ts";
import { makeLink, useLink } from "./links.ts";
import { start } from "./server.ts";
import { check } from "./visit.ts";

const browsers = {
  Chrome: () => chromium.launch({ channel: "chrome" }),
  Firefox: () => firefox.launch(),
  WebKit: () => webkit.launch(),
};

for (const [name, launch] of Object.entries(browsers)) {
  test(`${name}: a folder with a link and a password, from the first look to the end of the link`, async (t) => {
    const server = await start();
    t.after(() => server.close());
    const browser = await launch();
    t.after(() => browser.close());
    await useLink(t, browser, server.url);
  });
}

for (const [device, options] of [["desk", {}], ["phone", PHONE]] as const) {
  test(`every view of a visitor can be used by everybody: ${device}`, async (t) => {
    const server = await start();
    t.after(() => server.close());
    const browser = await browsers.Chrome();
    t.after(() => browser.close());
    await useLink(t, browser, server.url, options, async (page, what) => {
      await still(page);
      await page.screenshot({ path: `${SHOTS}share-${device}-${what}.png` });
      await check(page, what);
      const wide = await page.evaluate(() => document.documentElement.scrollWidth > innerWidth);
      assert.equal(wide, false, what);
    });
  });
}

test("whoever is in a folder that leaves the link gets back to the rest", async (t) => {
  const { page, server, ids } = await openIn(t);
  const link = await makeLink(page, "Studium");
  const { page: guest } = await visit(t);
  // Something was missing when it was copied.
  await guest.goto(link.slice(0, -1));
  await heading(guest, "Dieser Link gilt nicht").waitFor();
  await guest.goto(link);
  await file(guest, "Lineare Algebra").click();
  await file(guest, "Blatt 1.pdf").waitFor();
  const folder = server.ada.get(ids["Studium/Lineare Algebra"]);
  server.ada.put("MacBook Pro", { ...folder, parent: ids["Fotos"] ?? "" }, false);
  await guest.reload();
  await guest.getByRole("heading", { name: "Das gibt es nicht mehr." }).waitFor();
  await guest.getByRole("button", { name: "Zu den Dateien" }).click();
  await heading(guest, "Studium").waitFor();
  await row(guest, "Rechnerarchitektur").waitFor();
  assert.equal(await row(guest, "Lineare Algebra").count(), 0);
  // The whole folder is deleted, and its owner sees that the link is worth nothing.
  server.ada.delete("MacBook Pro", ids["Studium"] ?? "");
  await file(guest, "Rechnerarchitektur").click();
  await heading(guest, "Dieser Link gilt nicht").waitFor();
  await openSettings(page);
  await dialogs(page).locator(".sr-row").filter({ hasText: "Gelöscht" }).waitFor();
});

test("a link from the English app opens in English", async (t) => {
  const { page } = await openIn(t);
  const link = await makeLink(page, "Studium");
  const { page: guest } = await visit(t);
  await guest.goto(link.replace("#", "?lang=en#"));
  await guest.getByRole("columnheader", { name: "Changed" }).waitFor();
  await page.evaluate(() => localStorage.setItem("language", "en"));
  await page.reload();
  await row(page, "Studium").getByRole("button", { name: /^More about/ }).click();
  await page.getByRole("menuitem", { name: "Create a link" }).click();
  await dialogs(page).getByRole("button", { name: "Create a link" }).click();
  assert.match((await dialogs(page).locator("pre").textContent()) ?? "", /\/\?lang=en#[0-9a-f]{64}$/);
});
