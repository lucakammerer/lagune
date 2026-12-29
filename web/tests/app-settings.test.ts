// The settings: how the app looks, the password, and the browsers that are signed in. In Chrome.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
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

/** A wrong one first, which must not do anything. */
async function typePassword(page: Page): Promise<void> {
  const field = dialogs(page).last().getByLabel("Passwort", { exact: true });
  await field.fill("falsch, aber lang");
  await page.keyboard.press("Enter");
  await page.getByText("Das Passwort ist falsch.").waitFor();
  assert.equal(await field.evaluate((input) => input === document.activeElement), true);
  await field.fill(PASSWORD);
  await page.keyboard.press("Enter");
}

test("a computer that syncs is signed out, or all of them", async (t) => {
  const { page, server } = await openIn(t);
  const seen = Math.floor(Date.now() / 1000);
  const devices = ["MacBook Pro", "ThinkPad", "Standrechner"].map((name) => ({ name, seen, current: true }));
  server.devices = devices.slice(0, 1);
  const answer = page.waitForResponse("**/web/devices");
  await page.reload();
  await answer;
  await page.waitForTimeout(100);
  // They have signed in since then.
  server.devices = devices;
  await openSettings(page);
  await dialogs(page).getByRole("button", { name: /^.?ThinkPad.? abmelden$/ }).click();
  await typePassword(page);
  await said(page, "ThinkPad ist abgemeldet.");
  await dialogs(page).locator(".sr-row").filter({ hasText: "ThinkPad" }).waitFor({ state: "detached" });
  assert.deepEqual(server.devices.map(({ name }) => name), ["MacBook Pro", "Standrechner"]);
  await press(page, "Alle Geräte abmelden");
  await typePassword(page);
  await dialogs(page).getByText("Noch kein Gerät ist verbunden.").waitFor();
  assert.deepEqual(server.devices, []);
  await dialogs(page).getByText("dieser Browser").waitFor();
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
  await typePassword(page);
  await line("Safari auf iPhone").waitFor({ state: "detached" });
  assert.deepEqual([await isIn(0), await isIn(1), await isIn(2)], [true, false, true]);
  await press(page, "Alle anderen abmelden");
  await typePassword(page);
  await line("Firefox auf Windows").waitFor({ state: "detached" });
  await line("dieser Browser").waitFor();
  assert.deepEqual([await isIn(0), await isIn(2)], [false, false]);
  await close(page);
  await file(page, "Studium").click();
  await heading(page, "Studium").waitFor();
});

test("a new password needs the old one, and signs out all others, computers only if nobody minds", async (t) => {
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
  assert.equal(await page.getByText("Mindestens 12 Zeichen.", { exact: true }).isVisible(), false, "it is said once");
  await page.getByLabel("Passwörter anzeigen").check();
  assert.equal(await fresh.getAttribute("type"), "text");
  await page.getByLabel("Passwörter anzeigen").uncheck();
  assert.equal(await fresh.getAttribute("type"), "password");
  await fresh.fill("lang genug für alle");
  await page.keyboard.press("Enter");
  await page.getByText("Das bisherige Passwort ist falsch.").waitFor();
  assert.equal(await old.evaluate((input) => input === document.activeElement), true);
  assert.equal((await other("/web/folders")).status, 200, "nothing has happened yet");
  await old.fill(PASSWORD);
  await page.keyboard.press("Enter");
  await said(page, "Das Passwort ist geändert. Alle anderen Browser und alle Geräte sind abgemeldet.");
  assert.deepEqual(server.devices, []);
  // Above the settings, which are still open.
  const isOnTop = () => {
    const toast = document.querySelector(".toast:not(.gone)");
    const box = toast?.getBoundingClientRect();
    return !!box && !!toast?.contains(document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2));
  };
  await page.waitForFunction(isOnTop);
  assert.equal((await other("/web/folders")).status, 401);
  server.devices = [{ name: "MacBook Pro", seen: null, current: null }];
  await page.locator(".leaving").waitFor({ state: "detached" });
  await press(page, "Passwort ändern");
  await old.fill("lang genug für alle");
  await fresh.fill("lang genug für alle");
  await page.getByLabel("Auch alle Geräte abmelden").uncheck();
  await page.keyboard.press("Enter");
  await said(page, "Das Passwort ist geändert. Alle anderen Browser sind abgemeldet.");
  assert.equal(server.devices.length, 1);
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

test("without a device the settings say how a computer gets the folder, with this server in the commands", async (t) => {
  const { page, server } = await openIn(t);
  server.devices = [];
  await page.reload();
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
  const readme = readFileSync(new URL("../../README.md", import.meta.url), "utf8");
  await page.locator("#sync").click();
  await page.getByRole("dialog", { name: "Geräte" }).getByRole("button", { name: "Rechner verbinden" }).click();
  const window = page.getByRole("dialog", { name: "Rechner verbinden" });
  await window.getByText("Das Programm dafür gibt es für Linux.").waitFor();
  const commands = await window.locator("pre").allTextContents();
  assert.equal(commands.length, 3);
  assert.equal(commands[1], `lagune login ${server.url} ada laptop`);
  for (const line of commands.join("\n").replace(`${server.url} ada`, "http://localhost:8000 you").split("\n")) {
    assert.ok(readme.includes(`\n${line}\n`), `not in the README: ${line}`);
  }
  await window.getByRole("button", { name: "Den Rechner anmelden: Befehl kopieren" }).click();
  await said(page, "Kopiert.");
  assert.equal(await page.evaluate(() => navigator.clipboard.readText()), commands[1]);
  await close(page);
  await openSettings(page);
  assert.deepEqual(await dialogs(page).locator("pre").allTextContents(), commands);
});
