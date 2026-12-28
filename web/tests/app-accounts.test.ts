// Two windows of one browser share the cookie. If somebody else signs in in one of them, nothing of the
// first account may come to the second one. This is the window that has not heard of it. In Chrome.

import assert from "node:assert/strict";
import { test } from "node:test";
import type { Page } from "playwright-core";
import {
  choose, dialogs, field, file, heading, item, menuOf, open, openSettings, pick, row, SHOTS, still,
} from "./chrome.ts";
import { PASSWORD } from "./server.ts";
import { drop, isOfBob, lost, ONE, openTwo, TWO } from "./windows.ts";

/** What is open already when somebody else signs in, because opening it asks the server. */
const BEFORE: Record<string, (page: Page) => Promise<void>> = {
  "a deleted folder": (page) => menuOf(page, "Lineare Algebra").click(),
  "another password": async (page) => {
    await openSettings(page);
    await dialogs(page).getByRole("button", { name: "Passwort ändern" }).click();
    await page.getByLabel("Bisheriges Passwort").fill(PASSWORD);
    await page.getByLabel("Neues Passwort").fill("geheim und lang");
  },
  "signing out": openSettings,
};

/** What a window does that has not heard of it. Each one is the first request after the other sign-in. */
const ACTIONS: Record<string, (page: Page) => Promise<void>> = {
  "an upload": async (page) => {
    await drop(page, "geheim.txt");
    await lost(page, ONE);
  },
  "several uploads": async (page) => {
    await drop(page, "geheim 1.txt", "geheim 2.txt");
    await lost(page, TWO);
    await page.screenshot({ path: `${SHOTS}other-account.png` });
  },
  "a new version": async (page) => {
    await drop(page, "Noten.csv");
    await dialogs(page).getByRole("button", { name: "Neue Version" }).click();
    await lost(page, ONE);
  },
  "a new folder": async (page) => {
    await page.getByRole("button", { name: "Neuer Ordner" }).click();
    await field(page).fill("geheim");
    await page.keyboard.press("Enter");
  },
  "a rename": async (page) => {
    await choose(page, "Noten.csv", "Umbenennen");
    await field(page).fill("geheim");
    await page.keyboard.press("Enter");
  },
  "a move": (page) => file(page, "Noten.csv").dragTo(row(page, "Lineare Algebra")),
  "a delete": (page) => choose(page, "Noten.csv", "In den Papierkorb"),
  "a deleted folder": (page) => item(page, "In den Papierkorb").click(),
  "another list": (page) => page.getByRole("link", { name: "Zuletzt" }).click(),
  "another folder": (page) => file(page, "Lineare Algebra").click(),
  "another password": (page) => page.keyboard.press("Enter"),
  settings: openSettings,
  "a preview": async (page) => {
    await choose(page, "Noten.csv", "Öffnen");
  },
  "a search": async (page) => {
    await page.getByRole("button", { name: "Suchen" }).click();
    await page.getByRole("combobox").fill("Noten");
  },
  "signing out": (page) => dialogs(page).getByRole("button", { name: "Abmelden", exact: true }).click(),
};

for (const [what, act] of Object.entries(ACTIONS)) {
  test(`${what} in a window of the last account does nothing to the next one`, async (t) => {
    const { first, second, server, switchTo } = await openTwo(t, true);
    await BEFORE[what]?.(second);
    await still(second);
    await switchTo("bob");
    await heading(second, "Studium").waitFor();
    const before = server.ada.journal.length;
    await act(second);
    await isOfBob(second, server, before);
    assert.equal(await file(first, "Bobs Datei.txt").isVisible(), true, "bob is still signed in there");
    // It can work for bob now.
    await pick(second, ["neu.txt", "x"]);
    await file(second, "neu.txt").waitFor();
    assert.equal(server.ada.journal.length, before);
  });
}
