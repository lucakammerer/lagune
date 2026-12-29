// A look at every view and window of the app.

import assert from "node:assert/strict";
import axe from "axe-core";
import type { Page } from "playwright-core";
import {
  choose, dialogs, field, file, heading, item, look, menuOf, names, openSettings, pick, row, said, signOut, VIEW,
} from "./chrome.ts";
import { codeOf, PASSWORD } from "./server.ts";

/** Roles, names, contrast and whatever else can be found by looking at the page. */
export async function check(page: Page, what: string): Promise<void> {
  await page.evaluate(axe.source);
  const found = await page.evaluate(async () => {
    const { violations } = await (window as unknown as { axe: typeof axe }).axe.run(document, {
      runOnly: ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa", "best-practice"],
    });
    return violations.map(({ id, nodes }) => `${id}: ${nodes.map(({ html }) => html).join(" ")}`);
  });
  assert.deepEqual(found, [], what);
}

/** From the settings and back there. */
async function visitSecondFactor(page: Page, see: (what: string) => Promise<void>): Promise<void> {
  const inside = (name: string) => page.getByRole("dialog", { name, exact: true });
  const manage = async () => {
    await inside("Einstellungen").getByRole("button", { name: "Zweiten Faktor verwalten" }).click();
    await inside("Zweiter Faktor").getByLabel("Passwort").fill(PASSWORD);
    await page.keyboard.press("Enter");
  };
  await manage();
  const { key } = await turnOnIn(page, async () => {
    await page.keyboard.type("12345");
    await page.keyboard.press("Enter");
    await page.getByText("Der Code ist falsch").waitFor();
    await see("second-factor-new");
  });
  await see("second-factor-codes");
  await inside("Codes für den Notfall").getByRole("button", { name: "Fertig" }).click();
  await manage();
  await inside("Zweiter Faktor").getByText("noch 10 übrig").waitFor();
  await see("second-factor");
  await inside("Zweiter Faktor").getByRole("button", { name: "Ausschalten" }).click();
  const off = inside("Zweiten Faktor ausschalten");
  await off.getByLabel("Code aus der App").fill(codeOf(key, 1));
  await see("second-factor-off");
  await page.keyboard.press("Enter");
  await said(page, "Der zweite Faktor ist ausgeschaltet.");
  await page.waitForFunction(() => document.querySelectorAll("dialog[open]").length === 1);
}

/** Does what somebody with a phone does, in the window with the picture. `before` is what else they do there. */
export async function turnOnIn(page: Page, before = async () => {}): Promise<{ key: string; codes: string[] }> {
  const start = page.getByRole("dialog", { name: /^(Zweiten Faktor einschalten|Turn on the second factor)$/ });
  const key = (await start.locator("pre").innerText()).replaceAll(" ", "");
  await before();
  // Key by key, because Enter twice without one between them is taken for a double one.
  await start.getByLabel(/^Code/).pressSequentially(codeOf(key));
  await page.keyboard.press("Enter");
  const codes = page.getByRole("dialog", { name: /^Codes (für den Notfall|for an emergency)$/ }).locator("pre");
  return { key, codes: (await codes.innerText()).split("\n") };
}

/** All views and windows, one after the other. `see` looks at each of them. */
export async function visitAll(page: Page, see: (what: string) => Promise<void>): Promise<void> {
  const close = async () => {
    await page.keyboard.press("Escape");
    await dialogs(page).waitFor({ state: "detached" });
  };
  await see("folder");
  await page.locator(`${VIEW} .fs`).evaluate((rows) => rows.classList.contains("g")).then((isTiles) => assert.ok(!isTiles));
  await file(page, "Mitschrift Woche 9.md").click();
  await look(page, "Mitschrift Woche 9.md").getByText("Eigenvektor").waitFor();
  await see("file");
  await close();
  await menuOf(page, "Noten.csv").click();
  await see("menu");
  await item(page, "Verschieben").click();
  await dialogs(page).getByText("Hier liegt es schon.").waitFor();
  await see("move");
  await close();
  await choose(page, "Noten.csv", "Umbenennen");
  await field(page).fill("");
  await page.keyboard.press("Enter");
  await page.getByText("Gib einen Namen ein.").waitFor();
  await see("rename");
  await page.keyboard.press("Escape");
  await page.getByRole("button", { name: "Suchen" }).filter({ visible: true }).click();
  await see("search");
  await page.getByRole("combobox").fill("blatt");
  await page.getByRole("option", { name: /Blatt/ }).first().waitFor();
  await see("found");
  await close();
  await openSettings(page);
  await dialogs(page).getByText("dieser Browser").waitFor();
  await see("settings");
  await dialogs(page).getByRole("button", { name: "Passwort ändern" }).click();
  await page.getByLabel("Bisheriges Passwort").fill("x");
  await page.keyboard.press("Enter");
  await page.getByText("Das neue Passwort braucht").waitFor();
  await see("password");
  await page.keyboard.press("Escape");
  await page.waitForFunction(() => document.querySelectorAll("dialog[open]").length === 1);
  await visitSecondFactor(page, see);
  await close();
  await pick(page, ["Noten.csv", "x"], ["Zusammenfassung.pdf", "x"]);
  await dialogs(page).locator("button:enabled", { hasText: "Neue Version" }).waitFor();
  await see("question");
  await page.keyboard.press("Escape");
  await dialogs(page).getByRole("heading", { name: /Zusammenfassung/ }).waitFor();
  await page.keyboard.press("Escape");
  await dialogs(page).waitFor({ state: "detached" });
  await page.locator("#uploads").getByText("Noten.csv").waitFor();
  await see("uploads");
  for (let left = 2; left > 0; left -= 1) {
    await page.locator("#uploads").getByRole("button", { name: "Entscheiden" }).first().click();
    await dialogs(page).locator("button:enabled", { hasText: "Weglassen" }).click();
    // The other one comes to the same place, where a double click must not reach it.
    await page.waitForTimeout(600);
    await dialogs(page).waitFor({ state: "detached" });
  }
  await page.locator("#uploads").waitFor({ state: "hidden" });
  await choose(page, "Tafelbild.png", "In den Papierkorb");
  await said(page, "Tafelbild.png liegt im Papierkorb.");
  await see("undo");
  for (const name of ["Zuletzt", "Papierkorb"]) {
    await page.getByRole("link", { name }).filter({ visible: true }).click();
    await heading(page, name).waitFor();
    await row(page, name === "Zuletzt" ? "Noten.csv" : "Tafelbild.png").waitFor();
    await see(name);
  }
  await signOut(page);
  await see("sign-in");
}
