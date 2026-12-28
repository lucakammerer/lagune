// Finding the way: tabs, sidebar, search, keyboard, long lists, broken connections. In Chrome.

import assert from "node:assert/strict";
import { test } from "node:test";
import type { Page } from "playwright-core";
import { choose, file, focused, heading, names, open, openIn, pick, row, said, SHOTS, signIn, tabTo, text } from "./chrome.ts";
import { NAME, newId, PASSWORD } from "./server.ts";

test("signing in, looking, going back and signing out", async (t) => {
  const { page, server } = await open(t);
  await page.getByLabel("Name").fill("ada");
  await page.getByLabel("Passwort").fill("wrong");
  await page.keyboard.press("Enter");
  await page.getByRole("alert").getByText("Name oder Passwort ist falsch.").waitFor();
  assert.equal(await page.getByLabel("Name").inputValue(), "ada", "what was typed stays");
  await page.waitForFunction(() => document.activeElement?.getAttribute("type") === "password");
  await signIn(page);
  await heading(page, "Dateien").waitFor();
  await page.getByText("Alles synchronisiert").waitFor();
  await file(page, "Studium 13 Dateien").click();
  await heading(page, "Studium").waitFor();
  assert.equal(await page.title(), `Studium · ${NAME}`);
  await file(page, "Übungsblätter 3 Dateien").click();
  await heading(page, "Übungsblätter").waitFor();
  await page.getByRole("navigation", { name: "Pfad" }).getByRole("link", { name: "Studium" }).click();
  await heading(page, "Studium").waitFor();
  await page.goBack();
  await heading(page, "Übungsblätter").waitFor();
  await page.goBack();
  await page.goBack();
  await heading(page, "Dateien").waitFor();
  await page.goForward();
  await heading(page, "Studium").waitFor();
  await page.reload();
  await heading(page, "Studium").waitFor();

  await page.getByRole("button", { name: "Einstellungen" }).click();
  await page.getByRole("button", { name: "Abmelden" }).click();
  await page.getByRole("heading", { name: "Anmelden" }).waitFor();
  assert.ok(server.log.includes("POST /web/logout 200"));
  assert.doesNotMatch(await page.locator("body").innerHTML(), /Studium|MacBook/);
  const kept = await page.evaluate(() => JSON.stringify(localStorage));
  assert.doesNotMatch(kept, /Studium|token/);
  await page.goBack();
  assert.doesNotMatch(await page.locator("body").innerHTML(), /Studium|MacBook/);
});

const tabNames = (page: Page) => page.getByRole("tab").allTextContents();
const tab = (page: Page, name: string) => page.getByRole("tab", { name, exact: true });
/** The one that is shown, which is also the only one that Tab reaches. */
async function shownTab(page: Page): Promise<string | null> {
  const on = page.locator("[role=tab][aria-selected=true]");
  assert.equal(await page.locator("[role=tab][tabindex='0']").textContent(), await on.textContent());
  return on.textContent();
}

test("tabs open, close, move and stay after a reload", async (t) => {
  const { page } = await openIn(t, "Studium");
  const all = () => tabNames(page);
  await page.getByRole("button", { name: "Neuer Tab" }).click();
  await heading(page, "Dateien").waitFor();
  await file(page, "Fotos 0 Dateien").click();
  await heading(page, "Fotos").waitFor();
  assert.deepEqual(await all(), ["Studium", "Fotos"]);
  await page.reload();
  await heading(page, "Fotos").waitFor();
  assert.deepEqual(await all(), ["Studium", "Fotos"]);

  await tab(page, "Studium").click({ button: "right" });
  await page.getByRole("menuitem", { name: "Nach rechts" }).click();
  assert.deepEqual(await all(), ["Fotos", "Studium"]);

  await tab(page, "Studium").click();
  await heading(page, "Studium").waitFor();
  await page.waitForFunction(() => document.activeElement?.id === "heading");
  // Back is the tab from before, as it was.
  await page.goBack();
  await heading(page, "Fotos").waitFor();
  await page.locator(".tab.on .shut").click();
  await heading(page, "Studium").waitFor();
  assert.deepEqual(await all(), ["Studium"]);
  // The last one can only go back to the start, and there is nothing to close there.
  const shut = page.locator(".tab .shut");
  await shut.click();
  await heading(page, "Dateien").waitFor();
  assert.equal(await shut.count(), 0);
});

test("the keys of the tabs work while the focus is in their row, and it stays there", async (t) => {
  const { page } = await openIn(t);
  for (const name of ["Studium", "Fotos", "Leer"]) await file(page, new RegExp(`^${name}`)).click({ modifiers: ["ControlOrMeta"] });
  const all = ["Dateien", "Studium", "Fotos", "Leer"];
  assert.deepEqual(await tabNames(page), all);
  const press = async (key: string, shows: string, order: string[], focus = shows) => {
    await page.keyboard.press(key);
    await heading(page, shows).waitFor();
    assert.deepEqual(await tabNames(page), order, key);
    assert.equal(await shownTab(page), shows, key);
    // Also when all of it is loaded.
    await page.waitForTimeout(100);
    assert.equal(await page.locator("[role=tab]:focus").textContent(), focus, key);
  };
  await tab(page, "Dateien").focus();
  await press("ArrowRight", "Studium", all);
  await press("ArrowLeft", "Dateien", all);
  await press("ArrowLeft", "Leer", all);
  await press("ArrowRight", "Dateien", all);
  // The second one does not wait until the first one is loaded.
  await page.keyboard.press("ArrowRight");
  await press("ArrowRight", "Fotos", all);
  await press("Shift+ArrowLeft", "Fotos", ["Dateien", "Fotos", "Studium", "Leer"]);
  await press("Alt+ArrowRight", "Fotos", all);
  await press("Shift+ArrowRight", "Fotos", ["Dateien", "Studium", "Leer", "Fotos"]);
  await press("Shift+ArrowRight", "Fotos", ["Dateien", "Studium", "Leer", "Fotos"]);
  // Not the one that is shown.
  await tab(page, "Studium").focus();
  await press("Shift+ArrowLeft", "Fotos", ["Studium", "Dateien", "Leer", "Fotos"], "Studium");
  await press("Enter", "Studium", ["Studium", "Dateien", "Leer", "Fotos"]);
  await tab(page, "Leer").focus();
  await press("Space", "Leer", ["Studium", "Dateien", "Leer", "Fotos"]);
  await press("Delete", "Fotos", ["Studium", "Dateien", "Fotos"]);
  await press("Backspace", "Dateien", ["Studium", "Dateien"]);
  await page.keyboard.down("Delete");
  await page.keyboard.down("Delete");
  await heading(page, "Studium").waitFor();
  assert.deepEqual(await tabNames(page), ["Studium"], "one press closes one of them");
  await page.keyboard.up("Delete");

  // Elsewhere they do nothing to the tabs.
  await file(page, "Noten.csv").focus();
  for (const key of ["Backspace", "Delete", "ArrowLeft"]) await page.keyboard.press(key);
  assert.deepEqual(await tabNames(page), ["Studium"]);
  await heading(page, "Studium").waitFor();
});

test("the menu of the shown tab opens without a mouse, whatever has pressed it", async (t) => {
  const { page } = await openIn(t, "Studium");
  const menu = page.getByRole("menuitem", { name: "Schließen" });
  await tab(page, "Studium").click();
  assert.equal(await menu.count(), 0, "a mouse has its right button");
  // Without any kind of pointer, as a screen reader may do it.
  await tab(page, "Studium").evaluate((element) => (element as HTMLElement).click());
  await menu.click();
  await heading(page, "Dateien").waitFor();
  assert.deepEqual(await tabNames(page), ["Dateien"]);
});

test("closing a tab with the mouse leaves the focus where it was", async (t) => {
  const { page } = await openIn(t, "Studium");
  const side = page.getByRole("complementary", { name: "Menü" });
  for (const name of ["Zuletzt", "Papierkorb"]) {
    await side.getByRole("link", { name }).click({ modifiers: ["ControlOrMeta"] });
  }
  const isThere = () => file(page, "Noten.csv").evaluate((element) => element === document.activeElement);
  await file(page, "Noten.csv").focus();
  await tab(page, "Zuletzt").hover();
  await page.locator(".tab", { hasText: "Zuletzt" }).locator(".shut").click();
  assert.deepEqual(await tabNames(page), ["Studium", "Papierkorb"]);
  assert.ok(await isThere(), "after the cross");
  await tab(page, "Papierkorb").click({ button: "middle" });
  assert.deepEqual(await tabNames(page), ["Studium"]);
  assert.ok(await isThere(), "after the middle button");
  await page.keyboard.press("Backspace");
  await page.waitForTimeout(200);
  assert.deepEqual(await tabNames(page), ["Studium"]);
  await heading(page, "Studium").waitFor();
});

test("a link gets a tab behind this one with Cmd, Ctrl or the middle button", async (t) => {
  const { page } = await openIn(t, "Studium/Lineare Algebra");
  await choose(page, "Blatt 1.pdf", "Ältere Versionen");
  const { length } = page.context().pages();
  const side = page.getByRole("complementary", { name: "Menü" });
  await page.getByRole("navigation", { name: "Pfad" }).getByRole("link", { name: "Studium" }).click({ button: "middle" });
  await side.getByRole("link", { name: "Papierkorb" }).click({ modifiers: ["ControlOrMeta"] });
  await file(page, "Blatt 2.pdf").click({ modifiers: ["ControlOrMeta"] });
  assert.deepEqual(await tabNames(page), ["Lineare Algebra", "Studium", "Papierkorb", "Lineare Algebra"]);
  assert.equal(await shownTab(page), "Lineare Algebra");
  await page.getByRole("complementary", { name: "Blatt 1.pdf" }).waitFor();
  assert.equal(page.context().pages().length, length, "the browser opens nothing of its own");
  await page.reload();
  await page.getByRole("complementary", { name: "Blatt 1.pdf" }).waitFor();
  await page.getByRole("tab").nth(3).click();
  await page.getByRole("complementary", { name: "Blatt 2.pdf" }).waitFor();
  await tab(page, "Studium").click();
  await heading(page, "Studium").waitFor();
  await file(page, "Übungsblätter 3 Dateien").click({ button: "middle" });
  assert.deepEqual((await tabNames(page)).at(-1), "Übungsblätter");
  await tab(page, "Papierkorb").click({ button: "middle" });
  assert.deepEqual(await tabNames(page), ["Lineare Algebra", "Studium", "Lineare Algebra", "Übungsblätter"]);

  await tab(page, "Übungsblätter").click({ button: "right" });
  const menu = page.getByRole("menuitem");
  assert.deepEqual(await menu.allTextContents(), ["Schließen", "Andere schließen", "Nach links"]);
  await menu.filter({ hasText: "Andere" }).click();
  await heading(page, "Übungsblätter").waitFor();
  assert.deepEqual(await tabNames(page), ["Übungsblätter"]);

  await page.keyboard.press("ControlOrMeta+k");
  await page.getByRole("combobox").fill("fotos");
  await page.getByRole("option", { name: "Fotos" }).waitFor();
  await page.keyboard.press("ControlOrMeta+Enter");
  await heading(page, "Fotos").waitFor();
  assert.deepEqual(await tabNames(page), ["Übungsblätter", "Fotos"]);
  await page.keyboard.press("ControlOrMeta+k");
  await page.getByRole("combobox").fill("leer");
  await page.getByRole("option", { name: "Leer" }).waitFor();
  await page.keyboard.press("Enter");
  await heading(page, "Leer").waitFor();
  assert.deepEqual(await tabNames(page), ["Übungsblätter", "Leer"]);
});

test("a tab is dropped on the side of another one that has the line", async (t) => {
  const { page } = await openIn(t);
  for (const name of ["Studium", "Fotos", "Leer"]) await file(page, new RegExp(`^${name}`)).click({ modifiers: ["ControlOrMeta"] });
  const drag = async (name: string, to: string, side: "before" | "after") => {
    const [from, target] = [await tab(page, name).boundingBox(), await tab(page, to).boundingBox()];
    assert.ok(from && target);
    await page.mouse.move(from.x + 20, from.y + 10);
    await page.mouse.down();
    const sides = [target.x + 4, target.x + target.width - 4];
    if (side === "before") sides.reverse();
    // Over the whole tab. A real mouse says all the time where it is, this one only when it moves.
    for (const x of sides) {
      for (const y of [10, 11]) await page.mouse.move(x, target.y + y, { steps: 5 });
    }
    await page.locator(`.tab.${side}`).filter({ hasText: to }).waitFor();
    assert.equal(await page.locator(".tab.before, .tab.after").count(), 1);
    if (name === "Studium") await page.locator(".tabs").screenshot({ path: `${SHOTS}tab-line.png` });
    await page.mouse.up();
    await page.waitForFunction(() => !document.querySelector(".tab.before, .tab.after"));
    return tabNames(page);
  };
  assert.deepEqual(await drag("Studium", "Leer", "before"), ["Dateien", "Fotos", "Studium", "Leer"]);
  assert.deepEqual(await drag("Dateien", "Leer", "after"), ["Fotos", "Studium", "Leer", "Dateien"]);
  assert.deepEqual(await drag("Leer", "Fotos", "before"), ["Leer", "Fotos", "Studium", "Dateien"]);
  assert.deepEqual(await drag("Dateien", "Leer", "after"), ["Leer", "Dateien", "Fotos", "Studium"]);
  assert.deepEqual(await drag("Fotos", "Fotos", "after"), ["Leer", "Dateien", "Fotos", "Studium"]);
  await page.reload();
  await heading(page, "Dateien").waitFor();
  assert.deepEqual(await tabNames(page), ["Leer", "Dateien", "Fotos", "Studium"]);
});

test("recent, pinned, search and settings", async (t) => {
  const { page, ids } = await openIn(t);
  await choose(page, "Studium", "Anheften");
  const side = page.getByRole("complementary", { name: "Menü" });
  await side.getByRole("link", { name: "Studium" }).click();
  await heading(page, "Studium").waitFor();
  await side.getByRole("link", { name: "Zuletzt" }).click();
  await heading(page, "Zuletzt").waitFor();
  await page.screenshot({ path: `${SHOTS}recent.png` });
  await choose(page, "Noten.csv", "Ordner öffnen");
  await page.getByRole("complementary", { name: "Noten.csv" }).waitFor();
  await heading(page, "Studium").waitFor();

  await page.keyboard.press("ControlOrMeta+k");
  const find = page.getByRole("dialog", { name: "Suchen" });
  await find.getByRole("combobox").fill("blatt");
  await find.getByRole("option").first().waitFor();
  await page.screenshot({ path: `${SHOTS}search.png` });
  const hits = await find.getByRole("option").locator("span").allTextContents();
  assert.deepEqual(hits.slice(0, 6), ["Blatt 1", "Blatt 1", "Blatt 1", "Blatt 2", "Blatt 2", "Blatt 2"].map((name) => `${name}.pdf`));
  await find.getByRole("combobox").fill("ubung");
  await find.getByRole("option", { name: "Nichts gefunden" }).waitFor();
  await find.getByRole("combobox").fill("ÜBUNG");
  await find.getByRole("option", { name: /Übungsblätter/ }).waitFor();
  await page.keyboard.press("Enter");
  await heading(page, "Übungsblätter").waitFor();
  assert.match(page.url(), new RegExp(`${ids["Studium/Übungsblätter"]}$`));

  await page.getByRole("button", { name: "Einstellungen" }).click();
  await page.getByRole("button", { name: "Dunkel" }).click();
  assert.equal(await page.evaluate(() => document.documentElement.dataset["theme"]), "dark");
  await page.screenshot({ path: `${SHOTS}settings.png` });
  await page.getByRole("button", { name: "English" }).click();
  await page.getByRole("link", { name: "Recent" }).waitFor();
  assert.equal(await page.evaluate(() => document.documentElement.lang), "en");
  assert.equal(await page.evaluate(() => document.documentElement.dataset["theme"]), "dark");
});

test("the line about the devices says only what the server knows", async (t) => {
  const { page, server } = await openIn(t);
  const now = Math.floor(Date.now() / 1000);
  const line = page.locator("#sync");
  await line.getByText("Alles synchronisiert").waitFor();
  const device = page.locator(".still");
  await device.getByText("aktuell").waitFor();
  assert.equal(await device.evaluate((row) => getComputedStyle(row).cursor), "default", "it is no link");
  const old = { name: "MacBook Pro", seen: now - 3 * 86_400 - 60, current: false };
  for (const [devices, text, beside] of [
    [[old], "MacBook Pro zuletzt vor 3 Tagen", "zuletzt vor 3 Tagen"],
    [[{ ...old, current: null }], "", "zuletzt vor 3 Tagen"],
    [[{ ...old, seen: now }], "", "gerade verbunden"],
    [[{ ...old, seen: null, current: null }], "", undefined],
    [[], "", undefined],
  ] as const) {
    server.devices = [...devices];
    await page.reload();
    await heading(page, "Dateien").waitFor();
    await page.waitForTimeout(200);
    assert.equal((await line.textContent())?.replace(/[\u2068\u2069]/g, ""), text);
    assert.deepEqual(await device.locator("small").allTextContents(), beside ? [beside] : []);
  }
});

test("going back closes what is open, one thing at a time", async (t) => {
  const { page, ids } = await openIn(t);
  await file(page, "Studium 13 Dateien").click();
  await file(page, "Noten.csv").click();
  const column = page.getByRole("complementary", { name: "Noten.csv" });
  const dialog = page.getByRole("dialog");
  await page.getByRole("button", { name: "Ansehen" }).click();
  await dialog.getByText("Analysis").waitFor();
  await page.goBack();
  await dialog.waitFor({ state: "detached" });
  assert.equal(await column.count(), 1);
  assert.equal(await focused(page), "Ansehen");
  // Closed in another way, it leaves nothing behind in the history.
  await page.getByRole("button", { name: "Ansehen" }).click();
  await dialog.getByText("Analysis").waitFor();
  await page.keyboard.press("Escape");
  await dialog.waitFor({ state: "detached" });
  await page.waitForFunction(() => !history.state.passing);
  assert.equal(await column.count(), 1);
  // Several files, one after the other, are one step.
  await file(page, "Tafelbild.png").click();
  await page.getByRole("complementary", { name: "Tafelbild.png" }).waitFor();
  await page.goBack();
  await page.locator(".insp").waitFor({ state: "detached" });
  await heading(page, "Studium").waitFor();
  assert.equal(await focused(page), "Tafelbild.png", "back in its row");

  // The button does the same, also if it is pressed twice.
  await file(page, "Noten.csv").click();
  await column.getByRole("button", { name: "Schließen", exact: true }).dblclick();
  await column.waitFor({ state: "detached" });
  await page.waitForFunction((id) => location.hash === `#${id}`, ids["Studium"]);
  await page.goBack();
  await heading(page, "Dateien").waitFor();

  // Whoever is faster than the browser gets where they want all the same.
  await file(page, "Studium 13 Dateien").click();
  await file(page, "Noten.csv").click();
  await column.waitFor();
  await page.evaluate(() => {
    const links = [...document.querySelectorAll<HTMLElement>("tr a")];
    document.querySelector<HTMLElement>(".shut-file")?.click();
    links.find(({ textContent }) => textContent === "Tafelbild.png")?.click();
  });
  await page.getByRole("complementary", { name: "Tafelbild.png" }).waitFor();
  await page.waitForTimeout(300);
  assert.equal(await page.getByRole("complementary", { name: "Tafelbild.png" }).count(), 1);
  await page.goBack();
  await page.locator(".insp").waitFor({ state: "detached" });
  await page.goBack();
  await heading(page, "Dateien").waitFor();

  // The first thing in the history, for example from a bookmark, is closed too and not left.
  await page.goto(`${page.url().split("#")[0]}#${ids["Studium"]}/${ids["Studium/Noten.csv"]}`);
  await column.getByRole("button", { name: "Schließen", exact: true }).click();
  await column.waitFor({ state: "detached" });
  await heading(page, "Studium").waitFor();
});

test("the name of an open file has a frame only for the keyboard", async (t) => {
  const { page } = await openIn(t, "Studium");
  const name = page.getByRole("complementary").getByRole("heading", { name: "Noten.csv" });
  const check = async (outline: string, what: string) => {
    await name.waitFor();
    await page.waitForFunction(() => document.activeElement?.matches(".insp h3"));
    assert.equal(await name.evaluate((name) => getComputedStyle(name).outlineStyle), outline, what);
  };
  await file(page, "Noten.csv").click();
  await check("none", "mouse");
  await page.reload();
  await check("none", "reload");
  await page.keyboard.press("Escape");
  await name.waitFor({ state: "detached" });
  await page.waitForFunction(() => document.activeElement?.matches("tr a"));
  assert.equal(await file(page, "Noten.csv").evaluate((link) => getComputedStyle(link).outlineStyle), "solid");
  await page.keyboard.press("Enter");
  await check("solid", "keyboard");
});

test("a file far down in the list opens beside its row", async (t) => {
  const { page, server, ids } = await openIn(t);
  const parent = ids["Leer"] ?? "";
  for (let index = 1; index <= 200; index += 1) {
    server.ada.put("Server", { id: newId(), parent, name: `file ${index}.txt`, bytes: text("x") });
  }
  await page.reload();
  await row(page, "Leer").getByRole("link").click();
  await heading(page, "Leer").waitFor();
  await page.locator("#view").evaluate((view) => (view.scrollTop = view.scrollHeight));
  await file(page, "file 180.txt").click();
  const name = page.getByRole("complementary").getByRole("heading", { name: "file 180.txt" });
  await name.waitFor();
  const isSeen = (one: Element) => {
    const { top, bottom } = one.getBoundingClientRect();
    return top >= 0 && bottom <= innerHeight;
  };
  assert.ok(await name.evaluate(isSeen));
  assert.ok(await file(page, "file 180.txt").evaluate(isSeen));
  await page.keyboard.press("Escape");
  await name.waitFor({ state: "detached" });
  assert.equal(await focused(page), "file 180.txt");
  assert.ok(await file(page, "file 180.txt").evaluate(isSeen));
});

test("what has changed elsewhere is there when the window comes to the front", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  const front = () => page.evaluate(() => void dispatchEvent(new Event("focus")));
  server.ada.put("Server", { id: newId(), parent: ids["Studium"] ?? "", name: "neu.txt", bytes: text("x") });
  await file(page, "Noten.csv").focus();
  await front();
  await file(page, "neu.txt").waitFor();
  assert.equal(await focused(page), "Noten.csv", "the focus stays");
  // Nothing new, so nothing is made anew.
  await file(page, "neu.txt").evaluate((link) => (link.id = "mark"));
  const answer = page.waitForResponse("**/web/devices");
  await front();
  await answer;
  await page.waitForTimeout(100);
  assert.equal(await page.locator("#mark").count(), 1);
  await page.getByRole("link", { name: "Papierkorb" }).click();
  await heading(page, "Papierkorb").waitFor();
  server.ada.delete("Server", ids["Studium/Noten.csv"] ?? "");
  await front();
  await row(page, "Noten.csv").waitFor();
});

test("every task works with the keyboard alone", async (t) => {
  const { page, server, ids } = await open(t, {}, "Studium");
  const { keyboard } = page;
  await tabTo(page, "textbox", "Name");
  await keyboard.type("ada");
  await tabTo(page, "textbox", "Passwort");
  await keyboard.type(PASSWORD);
  await keyboard.press("Enter");
  await heading(page, "Studium").waitFor();
  assert.equal(await focused(page), "Studium");

  await tabTo(page, "link", "Noten.csv");
  await keyboard.press("Enter");
  const column = page.getByRole("complementary", { name: "Noten.csv" });
  await column.getByText("Analysis").waitFor();
  assert.equal(await focused(page), "Noten.csv");
  assert.ok(await column.evaluate((column) => column.contains(document.activeElement)), "it is in the file");
  // Its menu, the button that closes it, and then this one.
  for (let presses = 0; presses < 3; presses += 1) await keyboard.press("Tab");
  assert.equal(await focused(page), "Ansehen");
  await keyboard.press("Enter");
  await page.getByRole("dialog").getByText("Analysis").waitFor();
  await keyboard.press("Escape");
  assert.equal(await focused(page), "Ansehen");
  await keyboard.press("Escape");
  await column.waitFor({ state: "detached" });
  await page.waitForFunction(() => document.activeElement?.matches("tr a"));
  assert.equal(await focused(page), "Noten.csv", "back in its row");

  await page.locator("#heading").focus();
  await tabTo(page, "button", /^Aktionen für .Noten\.csv/);
  await keyboard.press("Enter");
  await page.getByRole("menu").waitFor();
  await page.screenshot({ path: `${SHOTS}menu.png` });
  await keyboard.press("End");
  assert.equal(await focused(page), "Löschen");
  await keyboard.press("Enter");
  const dialog = page.getByRole("dialog");
  await dialog.waitFor();
  // Nothing outside of a dialog gets the focus.
  for (let presses = 0; presses < 4; presses += 1) {
    await keyboard.press("Tab");
    const isInside = await page.evaluate(
      () => document.activeElement === document.body || !!document.activeElement?.closest("dialog"),
    );
    assert.ok(isInside);
  }
  await keyboard.press("Escape");
  assert.match((await focused(page)) ?? "", /^Aktionen für .Noten\.csv/);

  await page.locator("#heading").focus();
  await tabTo(page, "button", "Hochladen");
  const [chooser] = await Promise.all([page.waitForEvent("filechooser"), keyboard.press("Enter")]);
  await chooser.setFiles({ name: "neu.txt", mimeType: "text/plain", buffer: text("neu") });
  await file(page, "neu.txt").waitFor();
  assert.equal(await focused(page), "Hochladen", "the focus stays although the list is new");
  assert.ok(names(server, ids["Studium"]).includes("neu.txt"));
});

test("10,000 files in a folder do not freeze the app", async (t) => {
  const { page, server, ids } = await openIn(t);
  const parent = ids["Leer"] ?? "";
  for (let index = 1; index <= 10_000; index += 1) {
    const id = index.toString(16).padStart(32, "0");
    const node = { id, parent, name: `file ${index}.txt`, bytes: text("x"), changed: index };
    server.ada.tree.set(id, node);
  }
  await page.evaluate(() => {
    const tasks: number[] = [];
    Object.assign(window, { tasks });
    new PerformanceObserver((list) => {
      for (const { duration } of list.getEntries()) tasks.push(duration);
    }).observe({ type: "longtask" });
  });
  await file(page, "Leer 10.000 Dateien").or(row(page, "Leer").getByRole("link")).first().click();
  await heading(page, "Leer").waitFor();
  const longest: Record<string, number> = {};
  const measure = async (what: string) => (longest[what] = await page.evaluate(() => {
    const { tasks } = window as unknown as { tasks: number[] };
    return Math.max(0, ...tasks.splice(0));
  }));
  await measure("open");
  assert.equal(await page.locator("tbody tr").first().locator(".name").textContent(), "file 1.txt");
  await page.locator("#view").evaluate(async (view) => {
    for (let steps = 0; steps < 20; steps += 1) {
      view.scrollTop = view.scrollHeight;
      await new Promise((resolve) => setTimeout(resolve, 50));
    }
  });
  const rows = await page.locator("tbody tr").count();
  assert.ok(rows > 1000, `${rows} rows`);
  await measure("scroll");
  await page.getByRole("button", { name: "Geändert" }).click();
  await file(page, "file 10000.txt").waitFor();
  await measure("sort");
  const all = JSON.stringify(longest);
  t.diagnostic(`longest tasks in ms: ${all}`);
  assert.ok(Math.max(...Object.values(longest)) < 1000, all);
});

test("an answer that comes late changes nothing", async (t) => {
  const { page, ids } = await openIn(t);
  let release = () => {};
  const until = new Promise<void>((resolve) => (release = resolve));
  await page.route(`**/web/folder/${ids["Studium"]}`, async (route) => {
    const answer = await route.fetch();
    await until;
    await route.fulfill({ response: answer }).catch(() => {});
  });
  await row(page, "Studium").getByRole("link").click();
  await pick(page, ["hier.txt", "x"]);
  await said(page, "1 Datei hochgeladen.");
  await page.getByRole("link", { name: "Zuletzt" }).click();
  await heading(page, "Zuletzt").waitFor();
  release();
  await page.waitForTimeout(300);
  await heading(page, "Zuletzt").waitFor();
});

test("without a connection the app says so, and works again later", async (t) => {
  const { page } = await openIn(t);
  await page.context().setOffline(true);
  await row(page, "Studium").getByRole("link").click();
  await page.getByRole("heading", { name: "Keine Verbindung zum Server." }).waitFor();
  await page.context().setOffline(false);
  await page.getByRole("button", { name: "Nochmal versuchen" }).click();
  await heading(page, "Studium").waitFor();
  await page.goto(`${page.url().split("#")[0]}#${newId()}`);
  await page.getByRole("heading", { name: "Das gibt es nicht mehr." }).waitFor();
  await page.getByRole("button", { name: "Zu den Dateien" }).click();
  await heading(page, "Dateien").waitFor();
});

/** Every login adds a device. */
test("pressing Enter twice is one login", async (t) => {
  const { page, server } = await open(t);
  await page.getByLabel("Name").fill("ada");
  await page.getByLabel("Passwort").fill(PASSWORD);
  await page.evaluate(() => {
    const form = document.querySelector("form");
    form?.requestSubmit();
    form?.requestSubmit();
  });
  await heading(page, "Dateien").waitFor();
  assert.equal(server.log.filter((line) => line.startsWith("POST /web/login")).length, 1);
});
