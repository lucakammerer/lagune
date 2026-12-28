// The demo: the same app with a copy of its files for each visitor, that is gone after an hour. In Chrome.

import assert from "node:assert/strict";
import { test } from "node:test";
import type { Page } from "playwright-core";
import { choose, dialogs, file, heading, openDemo, openSettings, PHONE, pick, row, text, undo } from "./chrome.ts";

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
  // Its place is free, so that nothing moves when the window becomes the whole page.
  assert.equal(await frame.locator("#side .unseen").evaluate((it) => it.getBoundingClientRect().height > 20), true);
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

test("a demo says some minutes before that it ends, and then that it has", async (t) => {
  const { page, server } = await openDemo(t);
  await page.waitForTimeout(2500);
  assert.equal(await page.locator(".toast").count(), 0, "there is still most of an hour");
  server.life = 5 * 60 + 3;
  await page.reload();
  await page.locator(".toast").getByText("Diese Demo endet in 5 Minuten. Dann wird alles darin gelöscht.").waitFor();
  // Nobody has to press anything to hear that it is over. Only the server knows that.
  server.life = 8;
  await page.reload();
  await page.locator(".toast").getByText("Diese Demo endet in einer Minute.").waitFor();
  assert.equal(await dialogs(page).count(), 0);
  server.isOver = true;
  await dialogs(page).getByRole("heading", { name: "Diese Demo ist abgelaufen" }).waitFor({ timeout: 12_000 });
});

test("a clock that is wrong does not end a demo", async (t) => {
  const { page } = await openDemo(t);
  await page.addInitScript(() => {
    const { now } = Date;
    Date.now = () => now() + 2 * 60 * 60 * 1000;
  });
  await page.reload();
  await row(page, "Studium").waitFor();
  await page.waitForTimeout(4000);
  assert.equal(await page.locator(".toast, dialog").count(), 0);
});

test("a demo with no room or no place says which of them, and what is on the screen stays", async (t) => {
  const { page, server } = await openDemo(t);
  await file(page, "Studium").click();
  await file(page, "Noten.csv").waitFor();
  for (const [status, why, text] of [
    [507, "demo_full", "In der Demo ist Platz für 20 MB. Der ist aufgebraucht."],
    [507, "full", "Der Speicher des Servers ist voll."],
    [503, "demo_busy", "Gerade nutzen zu viele Leute die Demo."],
    [429, undefined, "Von deinem Anschluss aus wird die Demo gerade zu viel genutzt."],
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

test("in the window of the website the keys are for the website, until somebody presses something in it", async (t) => {
  const { page, server } = await openDemo(t);
  await page.goto(`${server.url}/`);
  const frame = page.frameLocator("iframe");
  await frame.getByRole("heading", { level: 1, name: "Dateien" }).waitFor();
  await page.waitForTimeout(500);
  assert.equal(await page.evaluate(() => document.activeElement?.localName), "body");
  await page.keyboard.press("Tab");
  assert.equal(await page.evaluate(() => document.activeElement?.className), "skip");
  const top = () => page.evaluate(() => scrollY);
  for (const key of ["Space", "PageDown"]) {
    const before = await top();
    // On the link that skips to the content, a space does nothing but scroll.
    await page.keyboard.press(key);
    await page.waitForFunction((before) => scrollY > before + 100, before);
    await page.waitForTimeout(300);
  }
  await page.evaluate(() => scrollTo(0, 0));
  await frame.locator("#stage").getByRole("link", { name: "Studium", exact: true }).click();
  await frame.getByRole("heading", { level: 1, name: "Studium" }).and(frame.locator(":focus")).waitFor();
});

test("on a phone the settings lead out of the demo, and an empty folder says what can be pressed there", async (t) => {
  const { page, server } = await openDemo(t, PHONE);
  await file(page, "Leer").click();
  await page.getByText("Tipp oben auf den Pfeil, um Dateien hochzuladen.").waitFor();
  await openSettings(page);
  await dialogs(page).getByRole("link", { name: "Demo beenden" }).click();
  await page.waitForURL(`${server.url}/`);
});

test("the demo is in the language of the website, and the way back leads to the same one", async (t) => {
  const { page, server } = await openDemo(t);
  await page.goto(`${server.url}/en`);
  await page.frameLocator("iframe").getByRole("heading", { level: 1, name: "Files" }).waitFor();
  await page.getByRole("link", { name: "Open the demo" }).click();
  await heading(page, "Files").waitFor();
  await file(page, "Studium").click();
  await heading(page, "Studium").waitFor();
  await page.reload();
  await page.getByRole("link", { name: "Leave the demo" }).click();
  await page.waitForURL(`${server.url}/en`);
  assert.equal(await page.evaluate(() => localStorage.getItem("language")), null, "nobody has chosen anything");
  // What somebody has chosen counts more, and takes the website with it.
  await page.goto(`${server.url}/demo/?lang=en`);
  await page.getByRole("button", { name: "Settings" }).click();
  await dialogs(page).getByRole("button", { name: "Deutsch" }).click();
  await page.getByRole("link", { name: "Demo beenden" }).click();
  await page.waitForURL(`${server.url}/`);
  await page.getByRole("link", { name: "English" }).click();
  await page.waitForURL(`${server.url}/en`);
  await page.frameLocator("iframe").getByRole("heading", { level: 1, name: "Files" }).waitFor();
});

test("the language that is chosen in the window is that of the whole website, which stays where it was", async (t) => {
  const { page, server } = await openDemo(t);
  await page.goto(`${server.url}/`);
  const frame = page.frameLocator("iframe");
  await frame.locator("#stage").getByRole("link", { name: "Studium", exact: true }).click();
  await frame.getByRole("heading", { level: 1, name: "Studium" }).waitFor();
  await page.evaluate(() => scrollTo(0, 300));
  await frame.getByRole("button", { name: "Einstellungen" }).click();
  await frame.getByRole("button", { name: "English" }).click();
  await page.waitForURL(`${server.url}/en`);
  await frame.getByRole("button", { name: "Settings" }).waitFor();
  await frame.getByRole("heading", { level: 1, name: "Studium" }).waitFor();
  assert.equal(await page.evaluate(() => scrollY), 300);
});

test("whoever leaves the demo is where they were on the website", async (t) => {
  for (const options of [{}, PHONE]) {
    const { page, server } = await openDemo(t, options);
    await page.goto(`${server.url}/`);
    await page.evaluate(() => {
      scrollTo(0, 420);
      // With other fonts the link can be out of sight, and then the page is scrolled before the click.
      addEventListener("click", () => sessionStorage.setItem("clicked at", String(scrollY)), { capture: true });
    });
    await page.locator("[data-open]").filter({ hasText: "Im Vollbild" }).click();
    await heading(page, "Dateien").waitFor();
    if (options === PHONE) await openSettings(page);
    await page.getByRole("link", { name: "Demo beenden" }).click();
    await page.waitForURL(`${server.url}/`);
    const [before, now] = await page.evaluate(() => [Number(sessionStorage.getItem("clicked at")), scrollY]);
    assert.ok(before && now && before > 100 && Math.abs(now - before) < 2, `${before} became ${now}`);
    // Only once: another visit begins at the top.
    await page.goto(`${server.url}/datenschutz`);
    await page.goto(`${server.url}/`);
    assert.equal(await page.evaluate(() => scrollY), 0);
  }
});
