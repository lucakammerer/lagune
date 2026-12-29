// Finding the way: the sidebar, the search, the history, long lists, broken connections. In Chrome.

import assert from "node:assert/strict";
import { test, type TestContext } from "node:test";
import type { Page } from "playwright-core";
import {
  choose, dialogs, file, focused, heading, look, names, open, openIn, openSettings, pick, row, said, signIn, still,
  text, VIEW,
} from "./chrome.ts";
import { NAME, newId, PASSWORD, ROOT } from "./server.ts";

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
  await row(page, "Studium").getByText("13 Dateien").waitFor();
  await file(page, "Studium").click();
  await heading(page, "Studium").waitFor();
  assert.equal(await page.title(), `Studium · ${NAME}`);
  await file(page, "Übungsblätter").click();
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

  await openSettings(page);
  await dialogs(page).getByRole("button", { name: "Abmelden", exact: true }).click();
  await heading(page, "Anmelden").waitFor();
  assert.ok(server.log.includes("POST /web/logout 200"));
  assert.doesNotMatch(await page.locator("body").innerHTML(), /Studium|MacBook/);
  const kept = await page.evaluate(() => JSON.stringify(localStorage));
  assert.doesNotMatch(kept, /Studium|token/);
  await page.goBack();
  assert.doesNotMatch(await page.locator("body").innerHTML(), /Studium|MacBook/);
});

test("the tree shows where its user is, and what is open in it stays open", async (t) => {
  const { page, ids } = await openIn(t);
  const tree = page.locator("#side .tree");
  const link = (name: string) => tree.getByRole("link", { name, exact: true });
  const fold = page.getByRole("button", { name: /^Ordner in .Studium. zeigen$/ });
  /** The highlight is exactly behind the row. */
  const isMarked = async (name: string) => {
    await still(page);
    const [mark, row] = [await tree.locator(".thumb").boundingBox(), await link(name).boundingBox()];
    assert.ok(mark && row && Math.abs(mark.y - row.y) < 1 && mark.height === row.height, JSON.stringify({ name, mark, row }));
    assert.deepEqual(await tree.locator("[aria-current=page]").allTextContents(), [name]);
  };
  await isMarked("Alle Dateien");
  assert.equal(await link("Lineare Algebra").count(), 0);
  await fold.click();
  assert.equal(await fold.getAttribute("aria-expanded"), "true");
  await link("Lineare Algebra").click();
  await heading(page, "Lineare Algebra").waitFor();
  await isMarked("Lineare Algebra");
  await page.reload();
  await heading(page, "Lineare Algebra").waitFor();
  await isMarked("Lineare Algebra");
  // Hidden in a folder that is closed, it is in that one.
  await fold.click();
  await page.waitForTimeout(600);
  const [mark, above] = [await tree.locator(".thumb").boundingBox(), await link("Studium").boundingBox()];
  assert.ok(mark && above && Math.abs(mark.y - above.y) < 1);
  assert.equal(await link("Lineare Algebra").isVisible(), false);
  await page.keyboard.press("Tab");
  assert.notEqual(await focused(page), "Lineare Algebra", "what is hidden does not get the focus");
  // Whoever goes there in another way can see it again.
  await link("Papierkorb").click();
  await heading(page, "Papierkorb").waitFor();
  await isMarked("Papierkorb");
  await page.goBack();
  await heading(page, "Lineare Algebra").waitFor();
  await isMarked("Lineare Algebra");
  const kept = await page.evaluate(() => JSON.stringify(localStorage));
  assert.match(kept, new RegExp(String(ids["Studium"])));
  assert.doesNotMatch(kept, /Studium|Algebra/, "only its number is kept");

  // Without the sidebar there is more room, also after a reload.
  const toggle = page.getByRole("button", { name: "Seitenleiste ein- oder ausblenden" });
  const width = async () => (await page.locator("#stage").boundingBox())?.width ?? 0;
  const before = await width();
  await page.keyboard.press("ControlOrMeta+.");
  await still(page);
  assert.ok((await width()) > before + 200);
  assert.equal(await toggle.getAttribute("aria-expanded"), "false");
  assert.equal(await link("Papierkorb").isVisible(), false);
  await page.reload();
  await heading(page, "Lineare Algebra").waitFor();
  assert.ok((await width()) > before + 200);
  await toggle.click();
  await still(page);
  assert.equal(await width(), before);
});

test("the way above the list leads to every folder in it", async (t) => {
  const { page, server, ids } = await openIn(t);
  let parent = ids["Leer"] ?? "";
  for (const name of ["Eins", "Zwei", "Drei", "Vier", "Fünf"]) {
    const id = newId();
    server.ada.put("Server", { id, parent, name, bytes: undefined });
    parent = id;
  }
  await page.goto(`${server.url}/#${parent}`);
  await heading(page, "Fünf").waitFor();
  const way = page.getByRole("navigation", { name: "Pfad" });
  assert.deepEqual(await way.getByRole("link").allTextContents(), ["Zwei", "Drei", "Vier"]);
  await way.getByRole("button", { name: "Dateien / Leer / Eins" }).click();
  await dialogs(page).getByRole("menuitem", { name: "Eins" }).click();
  await heading(page, "Eins").waitFor();
  const back = page.getByRole("button", { name: "Zurück" });
  await back.click();
  await heading(page, "Fünf").waitFor();
  await page.getByRole("button", { name: "Vor", exact: true }).click();
  await heading(page, "Eins").waitFor();
  assert.equal(await page.getByRole("button", { name: "Vor", exact: true }).isDisabled(), true);
});

test("a link can still have a tab of the browser", async (t) => {
  const { page, server, ids } = await openIn(t);
  const [other] = await Promise.all([
    page.context().waitForEvent("page"),
    file(page, "Studium").click({ modifiers: ["ControlOrMeta"] }),
  ]);
  await heading(other, "Studium").waitFor();
  assert.equal(other.url(), `${server.url}/#${ids["Studium"]}`);
  await heading(page, "Dateien").waitFor();
});

test("the last changes and the search", async (t) => {
  const { page, ids } = await openIn(t);
  await page.getByRole("link", { name: "Zuletzt" }).click();
  await heading(page, "Zuletzt").waitFor();
  await choose(page, "Noten.csv", "Ordner öffnen");
  await heading(page, "Studium").waitFor();

  await page.keyboard.press("ControlOrMeta+k");
  const find = dialogs(page).getByRole("combobox");
  const hits = dialogs(page).getByRole("option");
  await find.fill("blatt");
  // Until then the last changes are there.
  await dialogs(page).getByText("Zuletzt", { exact: true }).waitFor({ state: "detached" });
  await hits.filter({ hasText: "Blatt 3.pdf" }).first().waitFor();
  const names = (await hits.locator(".cut").allTextContents()).filter((name) => name.startsWith("Blatt"));
  assert.deepEqual(names.slice(0, 6), ["Blatt 1", "Blatt 1", "Blatt 1", "Blatt 2", "Blatt 2", "Blatt 2"].map((name) => `${name}.pdf`));
  await find.fill("ubung");
  await page.getByRole("option", { name: "Nichts gefunden" }).waitFor();
  await find.fill("ÜBUNG");
  await hits.filter({ hasText: "Übungsblätter" }).first().waitFor();
  await page.keyboard.press("Enter");
  await heading(page, "Übungsblätter").waitFor();
  assert.match(page.url(), new RegExp(`${ids["Studium/Übungsblätter"]}$`));
  // A file opens above the folder it is in.
  await page.keyboard.press("ControlOrMeta+k");
  await find.fill("noten");
  await hits.filter({ hasText: "Noten.csv" }).first().click();
  await look(page, "Noten.csv").getByText("Analysis").waitFor();
  await page.goBack();
  await look(page, "Noten.csv").waitFor({ state: "detached" });
  await heading(page, "Studium").waitFor();
  // It can do what the buttons do too.
  await page.keyboard.press("ControlOrMeta+k");
  await hits.filter({ hasText: "Neuer Ordner" }).click();
  await page.locator(`${VIEW} .edit input`).waitFor();
});

test("with a slow server the folder says its name at once, and the search marks nothing that is no hit", async (t) => {
  const { page } = await openIn(t);
  let release = () => {};
  const until = new Promise<void>((resolve) => (release = resolve));
  await page.route(/web\/(folder|search)/, (route) => until.then(() => route.continue()));
  await page.locator("#side").getByRole("link", { name: "Fotos", exact: true }).click();
  await page.getByText("Wird geladen").waitFor();
  await heading(page, "Fotos").waitFor();
  await page.getByRole("button", { name: "Suchen" }).click();
  await page.keyboard.type("b");
  assert.equal(await dialogs(page).locator("[aria-selected=true]").count(), 0);
  await dialogs(page).getByRole("option", { name: "Wird geladen" }).waitFor();
  assert.equal(await dialogs(page).getByRole("option", { name: "Hochladen" }).count(), 0);
  release();
  await dialogs(page).locator("[aria-selected=true]").filter({ hasText: /blatt/i }).waitFor();
});

test("the line about the devices says only what the server knows", async (t) => {
  const { page, server } = await openIn(t);
  const now = Math.floor(Date.now() / 1000);
  const line = page.locator("#sync");
  await line.getByText("Geräte", { exact: true }).waitFor();
  const old = { name: "MacBook Pro", seen: now - 3 * 86_400 - 60, current: false };
  for (const [devices, text, state] of [
    [[old], "MacBook Pro zuletzt vor 3 Tagen", "zuletzt vor 3 Tagen"],
    [[{ ...old, current: null }], "Geräte", "zuletzt vor 3 Tagen"],
    [[{ ...old, seen: now }], "Geräte", "nicht auf dem neuesten Stand"],
    [[{ ...old, seen: now, current: null }], "Geräte", "gerade verbunden"],
    [[{ ...old, seen: null, current: null }], "Geräte", "noch nie verbunden"],
    [[{ ...old, seen: now, current: true }], "Geräte", "aktuell"],
    [[], "Geräte", undefined],
  ] as const) {
    server.devices = [...devices];
    const answer = page.waitForResponse("**/web/devices");
    await page.reload();
    await answer;
    await page.waitForTimeout(100);
    assert.equal((await line.textContent())?.replace(/[\u2068\u2069]/g, ""), text);
    await line.click();
    const list = page.getByRole("dialog", { name: "Geräte" });
    if (state) await list.getByRole("listitem").filter({ hasText: "MacBook Pro" }).getByText(state).waitFor();
    else await list.getByText("Noch kein Gerät ist verbunden.").waitFor();
    assert.doesNotMatch(await page.locator("body").innerText(), /synchronisiert/);
    await page.keyboard.press("Escape");
  }
});

test("going back closes what is open, one thing at a time", async (t) => {
  const { page, ids } = await openIn(t);
  await file(page, "Studium").click();
  await file(page, "Noten.csv").click();
  const window = look(page, "Noten.csv");
  const gone = () => dialogs(page).waitFor({ state: "detached" });
  await window.getByText("Analysis").waitFor();
  await page.goBack();
  await gone();
  assert.equal(await focused(page), "Noten.csv", "back in its row");
  await page.goForward();
  await window.getByText("Analysis").waitFor();
  // Several files, one after the other, are one step.
  await page.keyboard.press("ArrowRight");
  await look(page, "Tafelbild.png").waitFor();
  await page.keyboard.press("ArrowRight");
  await look(page, "Zusammenfassung.pdf").waitFor();
  assert.equal(await dialogs(page).getByRole("button", { name: "Nächste Datei" }).isDisabled(), true);
  await page.keyboard.press("ArrowLeft");
  await look(page, "Tafelbild.png").waitFor();
  await page.goBack();
  await gone();
  await heading(page, "Studium").waitFor();
  assert.equal(await focused(page), "Tafelbild.png", "in the row of the last one");

  // The button does the same, also if it is pressed twice.
  await file(page, "Noten.csv").click();
  await still(page);
  await window.getByRole("button", { name: "Schließen" }).dblclick();
  await gone();
  await page.waitForFunction((id) => location.hash === `#${id}`, ids["Studium"]);
  await page.goBack();
  await heading(page, "Dateien").waitFor();

  // Whoever is faster than the browser gets where they want all the same.
  await file(page, "Studium").click();
  await file(page, "Noten.csv").click();
  await window.waitFor();
  await page.evaluate(() => {
    document.querySelector<HTMLElement>("dialog[open] header button")?.click();
    const links = [...document.querySelectorAll<HTMLElement>("#stage .go")];
    links.find(({ textContent }) => textContent === "Tafelbild.png")?.click();
  });
  await look(page, "Tafelbild.png").waitFor();
  await page.waitForTimeout(400);
  assert.equal(await dialogs(page).count(), 1);
  await page.goBack();
  await gone();
  await page.goBack();
  await heading(page, "Dateien").waitFor();

  // The first thing in the history, for example from a bookmark, is closed too and not left.
  await page.goto(`${page.url().split("#")[0]}#${ids["Studium"]}/${ids["Studium/Noten.csv"]}`);
  await window.getByRole("button", { name: "Schließen" }).click();
  await gone();
  await heading(page, "Studium").waitFor();
  // One that does not exist any more leaves its folder there.
  await page.goto(`${page.url().split("#")[0]}#${ids["Studium"]}/${newId()}`);
  await said(page, "Das gibt es nicht mehr.");
  await heading(page, "Studium").waitFor();
  await page.waitForFunction((id) => location.hash === `#${id}`, ids["Studium"]);
});

test("a file far down in the list opens from its row, and leads back to it", async (t) => {
  const { page, server, ids } = await openIn(t);
  const parent = ids["Leer"] ?? "";
  for (let index = 1; index <= 200; index += 1) {
    server.ada.put("Server", { id: newId(), parent, name: `file ${index}.txt`, bytes: text("x") });
  }
  await page.reload();
  await file(page, "Leer").click();
  await heading(page, "Leer").waitFor();
  const isSeen = (one: Element) => {
    const { top, bottom } = one.getBoundingClientRect();
    return top >= 0 && bottom <= innerHeight;
  };
  await page.locator(VIEW).evaluate(async (view) => {
    for (let steps = 0; steps < 5; steps += 1) {
      view.scrollTop = view.scrollHeight;
      await new Promise((resolve) => setTimeout(resolve, 50));
    }
  });
  await file(page, "file 180.txt").click();
  await look(page, "file 180.txt").waitFor();
  await page.keyboard.press("Escape");
  await dialogs(page).waitFor({ state: "detached" });
  assert.equal(await focused(page), "file 180.txt");
  assert.ok(await file(page, "file 180.txt").evaluate(isSeen));
  // Also from the address alone, and from the folder above.
  const top = () => page.locator(VIEW).evaluate((view) => view.scrollTop);
  const before = await top();
  await page.goBack();
  await heading(page, "Dateien").waitFor();
  await page.goForward();
  await heading(page, "Leer").waitFor();
  assert.ok(Math.abs((await top()) - before) < 200, "it is where its user was");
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

test("a folder that is opened shows its folders in the side bar, until somebody closes it there", async (t) => {
  const { page } = await openIn(t);
  const inside = page.locator("#side .kids").getByRole("link", { name: "Lineare Algebra", exact: true });
  assert.equal(await inside.count(), 0);
  await file(page, "Studium").click();
  await inside.waitFor();
  await page.getByRole("button", { name: /^Ordner in .Studium. zeigen$/ }).click();
  await inside.waitFor({ state: "hidden" });
  await page.reload();
  await file(page, "Noten.csv").waitFor();
  assert.equal(await inside.isVisible(), false);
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
  await file(page, "Leer").click();
  await heading(page, "Leer").waitFor();
  const longest: Record<string, number> = {};
  const measure = async (what: string) => (longest[what] = await page.evaluate(() => {
    const { tasks } = window as unknown as { tasks: number[] };
    return Math.max(0, ...tasks.splice(0));
  }));
  await measure("open");
  assert.equal(await page.locator(`${VIEW} .fs .go`).first().textContent(), "file 1.txt");
  const toTheEnd = async () => {
    await page.locator(VIEW).evaluate(async (view) => {
      for (let steps = 0; steps < 20; steps += 1) {
        view.scrollTop = view.scrollHeight;
        await new Promise((resolve) => setTimeout(resolve, 50));
      }
    });
    const rows = await page.locator(`${VIEW} .fs .f`).count();
    assert.ok(rows > 1000, `${rows} rows`);
  };
  await toTheEnd();
  await measure("scroll");
  await page.getByRole("button", { name: "Geändert" }).click();
  await file(page, "file 10000.txt").waitFor();
  await measure("sort");
  await toTheEnd();
  await measure("scroll again");
  await page.getByRole("button", { name: "Kacheln" }).click();
  await still(page);
  await measure("tiles");
  const all = JSON.stringify(longest);
  t.diagnostic(`longest tasks in ms: ${all}`);
  assert.ok(Math.max(...Object.values(longest)) < 1000, all);
});

/** A folder with 1,500 files, every third one with a name for two lines, and all of its rows are there. */
async function openLong(t: TestContext): Promise<Page> {
  const { page, server, ids } = await openIn(t);
  const parent = ids["Leer"] ?? "";
  for (let index = 1; index <= 1500; index += 1) {
    const id = index.toString(16).padStart(32, "0");
    const name = `file ${index}${index % 3 ? "" : " with a long name".repeat(3)}.txt`;
    server.ada.tree.set(id, { id, parent, name, bytes: text("x"), changed: index });
  }
  await file(page, "Leer").click();
  await heading(page, "Leer").waitFor();
  await page.locator(VIEW).evaluate(async (view) => {
    while (view.querySelectorAll(".fs .f").length < 1500) {
      view.scrollTop = view.scrollHeight;
      await new Promise((resolve) => setTimeout(resolve, 20));
    }
  });
  return page;
}

test("in the other view, far rows come later, and what is seen stays where it is, also back and forth", async (t) => {
  const page = await openLong(t);
  const { later, tops, first } = await page.locator(VIEW).evaluate(async (view) => {
    const rows = [...view.querySelectorAll(".fs .f")];
    const top = (row?: Element) => (row?.getBoundingClientRect().top ?? 0) - view.getBoundingClientRect().top;
    view.scrollBy(0, top(rows[599]) - 20);
    const isLater = (row: Element) => !row.querySelector(".cut")?.checkVisibility();
    const [later, tops, first]: [number[], number[], number[]] = [[], [], []];
    for (const mode of Array.from({ length: 5 }, () => ["Kacheln", "Liste"]).flat()) {
      document.querySelector<HTMLElement>(`button[aria-label=${mode}]`)?.click();
      later.push(rows.filter(isLater).length);
      do {
        tops.push(top(rows[599]));
        await new Promise((resolve) => setTimeout(resolve, 20));
      } while (rows.some(isLater));
      tops.push(top(rows[599]));
      if (mode === "Liste") first.push(rows.findIndex((row) => top(row) >= 0) + 1);
    }
    return { later, tops, first };
  });
  assert.ok(Math.min(...later) > 750, `${later} rows`);
  assert.deepEqual(first, [600, 600, 600, 600, 600]);
  assert.ok(Math.max(...tops.map((top) => Math.abs(top - 20))) < 2, JSON.stringify(tops));
});

test("whoever scrolls up a little in the tiles still sees the first of them in the list", async (t) => {
  const page = await openLong(t);
  const { tile, before, after } = await page.locator(VIEW).evaluate(async (view) => {
    const rows = [...view.querySelectorAll(".fs .f")];
    const top = (row?: Element) => (row?.getBoundingClientRect().top ?? 0) - view.getBoundingClientRect().top;
    const go = async (mode: string) => {
      document.querySelector<HTMLElement>(`button[aria-label=${mode}]`)?.click();
      do await new Promise((resolve) => setTimeout(resolve, 20));
      while (rows.some((row) => !row.querySelector(".cut")?.checkVisibility()));
    };
    view.scrollBy(0, top(rows[599]) - 20);
    await go("Kacheln");
    view.scrollBy(0, -300);
    const tile = rows.findIndex((row) => top(row) >= -1);
    const before = top(rows[tile]);
    await go("Liste");
    return { tile, before, after: top(rows[tile]) };
  });
  assert.ok(tile < 595, `row ${tile}`);
  assert.ok(Math.abs(after - before) < 2, `row ${tile} from ${before} to ${after}`);
});

test("another order arranges the list only a few times", async (t) => {
  const page = await openLong(t);
  const cdp = await page.context().newCDPSession(page);
  await cdp.send("Performance.enable");
  const count = async () => {
    const { metrics } = await cdp.send("Performance.getMetrics");
    return metrics.find(({ name }) => name === "LayoutCount")?.value ?? 0;
  };
  await page.locator(VIEW).evaluate((view) => { view.scrollTop = 0; });
  await still(page);
  const before = await count();
  await page.getByRole("button", { name: "Geändert" }).evaluate((button: HTMLElement) => button.click());
  const layouts = (await count()) - before;
  t.diagnostic(`layouts: ${layouts}`);
  assert.equal(await page.locator(`${VIEW} .fs .go .cut`).first().textContent(), "file 1500 with a long name with a long name with a long name.txt");
  assert.ok(layouts < 15, `${layouts} layouts`);
});

test("the keyboard goes to the next row, also while that one is still empty", async (t) => {
  const page = await openLong(t);
  const at = () =>
    page.evaluate((view) => {
      const row = document.activeElement?.closest(".f");
      return row ? [...document.querySelectorAll(`${view} .fs .f`)].indexOf(row) : -1;
    }, VIEW);
  const [first, last] = await page.locator(VIEW).evaluate((view) => {
    view.scrollTop = view.scrollHeight / 2;
    // As on a slow computer, nothing else gets its turn.
    Object.assign(window, { setTimeout: () => 0 });
    document.querySelector<HTMLElement>("button[aria-label=Kacheln]")?.click();
    const rows = [...view.querySelectorAll(".fs .f")];
    const seen = rows.flatMap((row, index) => (index > 0 && index < 1499 && row.querySelector(".cut")?.checkVisibility() ? [index] : []));
    return [seen[0] ?? 0, seen.at(-1) ?? 0];
  });
  const go = async (from: number, ...keys: string[]) => {
    await page.locator(`${VIEW} .fs .go`).nth(from).evaluate((link: HTMLElement) => link.focus());
    for (const key of keys) await page.keyboard.press(key);
    return at();
  };
  assert.ok(first > 100 && last < 1400, `${first} to ${last}`);
  assert.equal(await go(last, "Tab", "Tab", "Tab", "Tab"), last + 2);
  assert.equal(await go(last + 2, "ArrowDown", "ArrowDown"), last + 4);
  assert.equal(await go(first, "Shift+Tab", "Shift+Tab", "Shift+Tab"), first - 2);
  assert.equal(await go(first - 2, "ArrowUp", "ArrowUp"), first - 4);
  await page.getByRole("button", { name: "Hochladen", exact: true }).focus();
  for (let presses = 0; presses < 5 && (await at()) < 0; presses += 1) await page.keyboard.press("Tab");
  assert.equal(await at(), 0, "from the bar");
});

test("an answer that comes late changes nothing", async (t) => {
  const { page, server, ids } = await openIn(t);
  let release = () => {};
  const until = new Promise<void>((resolve) => (release = resolve));
  await page.route(`**/web/folder/${ids["Studium"]}`, async (route) => {
    await until;
    await route.continue().catch(() => {});
  });
  await row(page, "Studium").getByRole("link").click();
  await pick(page, ["dort.txt", "x"]);
  await page.getByRole("link", { name: "Zuletzt" }).click();
  await heading(page, "Zuletzt").waitFor();
  release();
  await said(page, "1 Datei hochgeladen.");
  assert.ok(names(server, ids["Studium"]).includes("dort.txt"), "where its user was going then");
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
  assert.equal(new URL(page.url()).hash.length, ROOT.length + 1);
  await page.goto(`${page.url().split("#")[0]}#${newId()}`);
  await page.getByRole("heading", { name: "Das gibt es nicht mehr." }).waitFor();
  // It is where the last button was, and a press there right after a change is taken for a double one.
  await page.waitForTimeout(600);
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
