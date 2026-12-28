// The demo ends after an hour, and it can be full before that. In Chrome.

import assert from "node:assert/strict";
import { test } from "node:test";
import type { Page } from "playwright-core";
import { choose, dialogs, file, gate, heading, openDemo, pick, row, said, still, undo } from "./chrome.ts";

const button = (page: Page, name: string) => dialogs(page).getByRole("button", { name, exact: true });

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
    [507, "demo_full", "Das passt nicht mehr hinein. In der Demo ist Platz für 20 MB."],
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

test("a demo that ended while the computer slept says so as soon as it is awake", async (t) => {
  const { page, server } = await openDemo(t);
  await page.clock.install();
  await page.reload();
  await row(page, "Studium").waitFor();
  await page.clock.runFor(3000);
  server.isOver = true;
  await page.clock.fastForward("02:00:00");
  await dialogs(page).getByRole("heading", { name: "Diese Demo ist abgelaufen" }).waitFor();
});

test("the end of a demo while a file is on its way is said once, and a new one begins", async (t) => {
  const { page, server } = await openDemo(t);
  const { wait, open } = gate();
  server.hold = wait;
  await pick(page, ["neu.txt", "x"], ["neu 2.txt", "y"]);
  await page.waitForTimeout(300);
  server.isOver = true;
  open();
  await dialogs(page).getByRole("heading", { name: "Diese Demo ist abgelaufen" }).waitFor();
  assert.equal(await dialogs(page).count(), 1);
  server.isOver = false;
  let isAsked = false;
  page.on("dialog", (dialog) => {
    isAsked = true;
    void dialog.accept();
  });
  await dialogs(page).getByRole("button", { name: "Neu beginnen" }).click();
  await row(page, "Studium").waitFor();
  await page.waitForTimeout(500);
  assert.equal(await dialogs(page).count(), 0);
  assert.ok(!isAsked);
});

test("a clock that is wrong still says in time that a demo ends", async (t) => {
  for (const hours of [-3, 3]) {
    const { page, server } = await openDemo(t);
    server.life = 4 * 60;
    await page.addInitScript((hours) => {
      const { now } = Date;
      Date.now = () => now() + hours * 60 * 60 * 1000;
    }, hours);
    await page.reload();
    await page.locator(".toast").getByText("Diese Demo endet in 4 Minuten.").waitFor();
  }
});

test("an undo in a full demo says why, and can be tried again", async (t) => {
  const { page, server } = await openDemo(t);
  for (const [status, why, says] of [[507, "demo_full", "Das passt nicht mehr hinein."], [503, "demo_busy", "Gerade nutzen zu viele"]] as const) {
    await still(page);
    await choose(page, "Studium", "In den Papierkorb");
    await undo(page).waitFor();
    server.answer = status;
    server.why = why;
    await undo(page).click();
    await said(page, `Nicht zurückgenommen. ${says}`);
    server.answer = server.why = undefined;
    await page.waitForTimeout(600);
    await page.locator(".toast").getByRole("button", { name: "Nochmal versuchen" }).click();
    await row(page, "Studium").waitFor();
    await page.waitForTimeout(600);
  }
});

test("a file that is too large for the demo says so, and is not offered again", async (t) => {
  const { page, server } = await openDemo(t);
  server.answer = 507;
  server.why = "demo_full";
  await pick(page, ["film.mov", "x"]);
  const uploads = page.locator("#uploads");
  await uploads.getByText("Das passt nicht mehr hinein. In der Demo ist Platz für 20 MB.").waitFor();
  assert.equal(await uploads.getByRole("button", { name: /Nochmal/ }).count(), 0);
});

test("when a demo is over, nothing says any more that it will end", async (t) => {
  const { page, server } = await openDemo(t);
  server.life = 5 * 60;
  await page.reload();
  await page.locator(".toast").getByText("Diese Demo endet in").waitFor();
  server.isOver = true;
  await file(page, "Studium").click();
  await dialogs(page).getByRole("heading", { name: "Diese Demo ist abgelaufen" }).waitFor();
  assert.equal(await page.locator(".toast:not(.gone)").count(), 0);
});
