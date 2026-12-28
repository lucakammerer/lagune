// The demo: the same app with a copy of its files for each visitor, that is gone after an hour. In Chrome.

import assert from "node:assert/strict";
import { test } from "node:test";
import type { Page } from "playwright-core";
import { choose, dialogs, file, heading, openDemo, pick, row, text, undo } from "./chrome.ts";

const button = (page: Page, name: string) => dialogs(page).getByRole("button", { name, exact: true });

test("the demo has nothing of an account, and leads back to the website", async (t) => {
  const { page, server } = await openDemo(t);
  await page.getByRole("button", { name: "Einstellungen" }).click();
  await dialogs(page).getByText("Sprache").waitFor();
  assert.doesNotMatch(await dialogs(page).innerText(), /Passwort|Abmelden|Geräte|Browser/);
  await page.keyboard.press("Escape");
  await dialogs(page).waitFor({ state: "detached" });
  await page.waitForTimeout(500);
  assert.ok(!server.log.some((line) => /devices|browsers|password|log(in|out)/.test(line)), "the demo has none of these");
  assert.equal(await page.locator("#sync").isVisible(), false);
  assert.equal(await page.evaluate(() => localStorage.getItem("account")), null);
  await page.getByRole("link", { name: "Demo beenden" }).click();
  await page.waitForURL(`${server.url}/`);
});

test("the first visit of the demo shows what is in the folders, and what is closed stays closed", async (t) => {
  const { page } = await openDemo(t);
  const inside = page.locator("#side .kids").getByRole("link", { name: "Lineare Algebra", exact: true });
  await inside.waitFor();
  await page.getByRole("button", { name: /^Ordner in .Studium. zeigen$/ }).click();
  await inside.waitFor({ state: "hidden" });
  await page.reload();
  await heading(page, "Dateien").waitFor();
  assert.equal(await inside.isVisible(), false);
});

test("in the window of the website it has no way out, and grows with what is on the screen", async (t) => {
  const { page, server } = await openDemo(t);
  await page.goto(`${server.url}/`);
  const frame = page.frameLocator("iframe");
  await frame.getByRole("heading", { level: 1, name: "Dateien" }).waitFor();
  assert.equal(await frame.getByRole("link", { name: "Demo beenden" }).count(), 0);
  await frame.locator("#stage").getByRole("link", { name: "Studium", exact: true }).click();
  await frame.getByRole("heading", { level: 1, name: "Studium" }).waitFor();
  await frame.locator("#stage").getByRole("link", { name: "Noten.csv", exact: true }).waitFor();
  await page.waitForTimeout(500);
  // The folder is not in the page, so it can only be there at once if the window has left it.
  let release = () => {};
  const until = new Promise<void>((resolve) => (release = resolve));
  await page.route("**/demo/web/folder/*", (route) => until.then(() => route.continue()));
  await page.getByRole("link", { name: "Demo öffnen" }).click();
  await page.waitForURL(/\/demo\/#[0-9a-f]{32}$/);
  await heading(page, "Studium").waitFor();
  await file(page, "Noten.csv").waitFor();
  release();
  await page.getByRole("link", { name: "Demo beenden" }).click();
  await page.waitForURL(`${server.url}/`);
  await page.frameLocator("iframe").getByRole("heading", { level: 1, name: "Studium" }).waitFor();
});

test("a demo that is over says so, and begins anew", async (t) => {
  const { page, server } = await openDemo(t);
  await file(page, "Studium").click();
  await file(page, "Noten.csv").waitFor();
  await page.waitForTimeout(400);
  server.isOver = true;
  await choose(page, "Noten.csv", "In den Papierkorb");
  await dialogs(page).getByRole("heading", { name: "Diese Demo ist abgelaufen" }).waitFor();
  await dialogs(page).getByText("Eine Demo bleibt höchstens eine Stunde.").waitFor();
  assert.equal(await dialogs(page).count(), 1);
  // There is nothing to go on with below.
  await page.keyboard.press("Escape");
  await page.waitForTimeout(300);
  assert.equal(await dialogs(page).count(), 1);
  assert.equal(await dialogs(page).getByRole("button").count(), 1);
  server.isOver = false;
  await button(page, "Neu beginnen").click();
  await heading(page, "Dateien").waitFor();
  assert.equal(await dialogs(page).count(), 0);
  assert.equal(new URL(page.url()).pathname, "/demo/");
  await row(page, "Studium").waitFor();
});

test("a demo with no room or no place says which of them, and what is on the screen stays", async (t) => {
  const { page, server } = await openDemo(t);
  await file(page, "Studium").click();
  await file(page, "Noten.csv").waitFor();
  for (const [status, why, text] of [
    [507, "demo_full", "In der Demo ist Platz für 20 MB. Der ist aufgebraucht."],
    [507, "full", "Der Speicher des Servers ist voll."],
    [503, "demo_busy", "Gerade nutzen zu viele Leute die Demo."],
    [429, undefined, "Das waren zu viele Versuche."],
  ] as const) {
    server.answer = status;
    server.why = why;
    await pick(page, ["neu.txt", "x"]);
    await page.locator("#uploads").getByText(text).waitFor();
    await page.locator("#uploads").getByRole("button", { name: "Schließen" }).click();
    await choose(page, "Noten.csv", "In den Papierkorb");
    await page.locator(".toast").getByText(text).waitFor();
    await file(page, "Noten.csv").waitFor();
    // Nobody has to guess whether it has worked: afterwards it does.
    server.answer = server.why = undefined;
  }
  await choose(page, "Noten.csv", "In den Papierkorb");
  await undo(page).click();
  await file(page, "Noten.csv").waitFor();
});
