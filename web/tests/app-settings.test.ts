// The settings: how the app looks, the password, and the browsers that are signed in. In Chrome.

import assert from "node:assert/strict";
import { test } from "node:test";
import type { Page } from "playwright-core";
import { dialogs, file, heading, openIn, openSettings, said, signOut } from "./chrome.ts";
import { browse, PASSWORD } from "./server.ts";

const press = (page: Page, name: string) => dialogs(page).last().getByRole("button", { name, exact: true }).click();
const close = async (page: Page) => {
  await page.keyboard.press("Escape");
  await dialogs(page).waitFor({ state: "detached" });
};

test("light, dark or as the system, also in the next window", async (t) => {
  const { page } = await openIn(t, "Studium", { colorScheme: "dark" });
  const isDark = () =>
    page.evaluate(() => {
      const probe = new OffscreenCanvas(1, 1).getContext("2d");
      if (!probe) throw new Error("no canvas");
      probe.fillStyle = getComputedStyle(document.body).backgroundColor;
      probe.fillRect(0, 0, 1, 1);
      return (probe.getImageData(0, 0, 1, 1).data[0] ?? 0) < 100;
    });
  assert.equal(await isDark(), true, "as the system");
  await openSettings(page);
  await press(page, "Hell");
  await page.waitForTimeout(500);
  assert.equal(await isDark(), false);
  assert.equal(await dialogs(page).getByRole("button", { name: "Hell" }).getAttribute("aria-pressed"), "true");
  await page.reload();
  await heading(page, "Studium").waitFor();
  assert.equal(await isDark(), false);
  await openSettings(page);
  await press(page, "System");
  await page.waitForTimeout(500);
  assert.equal(await isDark(), true);
  await page.emulateMedia({ colorScheme: "light" });
  await page.waitForTimeout(500);
  assert.equal(await isDark(), false);
});

test("the other language comes at once, and the folder stays", async (t) => {
  const { page } = await openIn(t, "Studium");
  await openSettings(page);
  await press(page, "English");
  await page.getByRole("button", { name: "New folder" }).waitFor();
  await heading(page, "Studium").waitFor();
  assert.equal(await page.locator("html").getAttribute("lang"), "en");
  assert.doesNotMatch(await page.locator("#app").innerText(), /Dateien|Suchen|Hochladen|Papierkorb|Heute/);
  await page.getByRole("button", { name: "Settings" }).click();
  await press(page, "Deutsch");
  await page.getByRole("button", { name: "Neuer Ordner" }).waitFor();
});

test("another browser is signed out, or all of them", async (t) => {
  const { page, server } = await openIn(t);
  const devices = ["Firefox auf Windows", "Safari auf iPhone", "Edge auf Windows"];
  const others = await Promise.all(devices.map((name) => browse(server.url, "ada", name)));
  const isIn = async (number: number) => (await others[number]?.("/web/folders"))?.status === 200;
  await openSettings(page);
  const line = (name: string) => dialogs(page).locator(".sr-row").filter({ hasText: name });
  await line("dieser Browser").waitFor();
  assert.equal(await line("dieser Browser").getByRole("button").count(), 0, "it has its own button above");
  await dialogs(page).getByRole("button", { name: /^.?Safari auf iPhone.? abmelden$/ }).click();
  await line("Safari auf iPhone").waitFor({ state: "detached" });
  assert.deepEqual([await isIn(0), await isIn(1), await isIn(2)], [true, false, true]);
  await press(page, "Alle anderen abmelden");
  await line("Firefox auf Windows").waitFor({ state: "detached" });
  await line("dieser Browser").waitFor();
  assert.deepEqual([await isIn(0), await isIn(2)], [false, false]);
  await close(page);
  await file(page, "Studium").click();
  await heading(page, "Studium").waitFor();
});

test("a new password needs the old one, and signs all other browsers out", async (t) => {
  const { page, server } = await openIn(t);
  const other = await browse(server.url, "ada", "Firefox auf Windows");
  await openSettings(page);
  await press(page, "Passwort ändern");
  const [old, fresh] = [page.getByLabel("Bisheriges Passwort"), page.getByLabel("Neues Passwort")];
  await dialogs(page).last().getByText("Alle anderen Browser werden abgemeldet.").waitFor();
  await old.fill("falsch, aber lang");
  await fresh.fill("kurz");
  await page.keyboard.press("Enter");
  await page.getByText("Das neue Passwort braucht mindestens 12 Zeichen.").waitFor();
  assert.equal(await fresh.evaluate((input) => input === document.activeElement), true);
  await fresh.fill("lang genug für alle");
  await page.keyboard.press("Enter");
  await page.getByText("Das bisherige Passwort ist falsch.").waitFor();
  assert.equal(await old.evaluate((input) => input === document.activeElement), true);
  assert.equal((await other("/web/folders")).status, 200, "nothing has happened yet");
  await old.fill(PASSWORD);
  await page.keyboard.press("Enter");
  await said(page, "Das Passwort ist geändert. Alle anderen Browser sind abgemeldet.");
  assert.equal((await other("/web/folders")).status, 401);
  await close(page);
  await signOut(page);
  await page.getByLabel("Name").fill("ada");
  await page.getByLabel("Passwort").fill(PASSWORD);
  await page.keyboard.press("Enter");
  await page.getByRole("alert").getByText("Name oder Passwort").waitFor();
  await page.getByLabel("Passwort").fill("lang genug für alle");
  await page.keyboard.press("Enter");
  await heading(page, "Dateien").waitFor();
});
