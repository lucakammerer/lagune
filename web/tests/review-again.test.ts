// Variations of what was repaired, and what the new parts do when something comes in between.

import assert from "node:assert/strict";
import { test } from "node:test";
import type { Page } from "playwright-core";
import {
  choose, dialogs, field, file, heading, menuOf, names, openDemo, openIn, openSettings, pick, row, said, signIn, still, text, undo,
} from "./chrome.ts";
import { newId, ROOT, type Server } from "./server.ts";

const put = (server: Server, parent: string, name: string, body?: string, id = newId()) => {
  server.ada.put("Server", { id, parent, name, bytes: body === undefined ? undefined : text(body) });
  return id;
};
const folders = (page: Page) => page.locator("#side .tree");
const goTo = async (page: Page, name: string) => {
  await folders(page).getByRole("link", { name }).click();
  await heading(page, name === "Alle Dateien" ? "Dateien" : name).waitFor();
};
const spoken = async (page: Page) =>
  (await page.locator("#said, .toast:not(.gone)").allTextContents()).join(" | ").replace(/[\u2068\u2069]/g, "");
const isRead = async (page: Page, id: string): Promise<boolean> => {
  const session = await page.context().newCDPSession(page);
  const { result } = await session.send("Runtime.evaluate", { expression: `document.getElementById("${id}")` });
  const { nodes } = await session.send("Accessibility.getPartialAXTree", { objectId: result.objectId ?? "", fetchRelatives: false });
  return nodes[0]?.ignored === false;
};
function gate(): { wait: Promise<void>; open: () => void } {
  let open = () => {};
  const wait = new Promise<void>((resolve) => (open = resolve));
  return { wait, open };
}

test("a name that the app itself refuses while its user goes to another folder is said", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  await choose(page, "Noten.csv", "Umbenennen");
  await field(page).fill("Noten 1/2.csv");
  await page.waitForTimeout(700);
  await goTo(page, "Fotos");
  await page.waitForTimeout(400);
  assert.ok(names(server, ids["Studium"]).includes("Noten.csv"));
  assert.match(await spoken(page), /Noten/, "nobody hears that nothing was renamed");
});

test("a name that was typed is not lost by going back in the browser", async (t) => {
  const { page, server, ids } = await openIn(t);
  await file(page, "Studium").click();
  await heading(page, "Studium").waitFor();
  await page.waitForTimeout(700);
  await choose(page, "Noten.csv", "Umbenennen");
  await field(page).fill("Zeugnis.csv");
  await page.goBack();
  await heading(page, "Dateien").waitFor();
  await page.waitForTimeout(700);
  const isDone = names(server, ids["Studium"]).includes("Zeugnis.csv");
  assert.ok(isDone || /Noten/.test(await spoken(page)), "neither renamed nor said");
});

test("putting a file back never replaces one that has arrived there since", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  await choose(page, "Noten.csv", "In den Papierkorb");
  await undo(page).waitFor();
  const { wait, open } = gate();
  server.hold = wait;
  await pick(page, ["Noten.csv", "new"]);
  await page.getByRole("link", { name: "Papierkorb" }).click();
  await row(page, "Noten.csv").waitFor();
  open();
  await said(page, "1 Datei hochgeladen.");
  await page.waitForTimeout(700);
  await row(page, "Noten.csv").getByRole("button", { name: /zurücklegen$/ }).click().catch(() => {});
  await page.waitForTimeout(1000);
  const now = [...server.ada.tree.values()].filter(({ parent, bytes }) => parent === ids["Studium"] && bytes).map(({ name, bytes }) => `${name}: ${bytes}`);
  assert.ok(now.some((one) => one.endsWith(": new")), `${await spoken(page)} ${now.filter((one) => one.startsWith("Noten"))}`);
});

test("a file from the trash goes into its folder, whatever the name of that is now", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  await choose(page, "Noten.csv", "In den Papierkorb");
  await undo(page).waitFor();
  put(server, ROOT, "Studium 2026", undefined, ids["Studium"]);
  await page.getByRole("link", { name: "Papierkorb" }).click();
  await row(page, "Noten.csv").getByRole("button", { name: /zurücklegen$/ }).click();
  await said(page, "Noten.csv");
  await page.waitForTimeout(700);
  const isThere = names(server, ids["Studium"]).includes("Noten.csv");
  assert.ok(isThere || !/am alten Platz/.test(await spoken(page)), `${await spoken(page)} But there are ${names(server)}`);
});

test("a change can be taken back while the one before is still on its way back", async (t) => {
  const { page, server } = await openIn(t);
  const { wait, open } = gate();
  await page.route("**/web/undelete", async (route) => {
    await wait;
    await route.continue().catch(() => {});
  }, { times: 1 });
  await choose(page, "Studium", "In den Papierkorb");
  await undo(page).click();
  await page.locator(".toast").getByText("Wird zurückgenommen").waitFor();
  await choose(page, "Fotos", "In den Papierkorb");
  await undo(page).click();
  await page.waitForTimeout(300);
  open();
  await page.waitForTimeout(1500);
  assert.ok(names(server).includes("Studium"));
  assert.ok(names(server).includes("Fotos"), `it was pressed, and nothing came of it: ${await spoken(page)}`);
});

test("a screen reader hears what has happened while a menu is open", async (t) => {
  const { page, server } = await openIn(t, "Studium");
  const { wait, open } = gate();
  server.hold = wait;
  await pick(page, ["Vertrag.txt", "x"]);
  await menuOf(page, "Noten.csv").click();
  await dialogs(page).waitFor();
  await page.waitForTimeout(300);
  open();
  await said(page, "1 Datei hochgeladen.");
  assert.ok(await isRead(page, "said"), "the text is behind the open menu");
});

test("files that were chosen before their folder was there are counted, also after signing in anew", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  const { wait, open } = gate();
  await page.route(`**/web/folder/${ids["Leer"]}`, async (route) => {
    await wait;
    await route.continue().catch(() => {});
  });
  await folders(page).getByRole("link", { name: "Leer" }).click();
  await page.getByText("Wird geladen").waitFor();
  await pick(page, ["1.txt", "x"], ["2.txt", "x"]);
  await openSettings(page);
  await dialogs(page).getByRole("button", { name: "Abmelden", exact: true }).click();
  await dialogs(page).getByRole("button", { name: /Abmelden/ }).last().click();
  await page.getByRole("heading", { name: "Anmelden" }).waitFor();
  assert.match(await page.locator("#uploads").innerText(), /2 Dateien/);
  await signIn(page);
  open();
  await page.waitForTimeout(700);
  // One is on its way now.
  server.hold = gate().wait;
  await goTo(page, "Fotos");
  await pick(page, ["3.txt", "x"]);
  await page.waitForTimeout(300);
  let isAsked = false;
  page.on("dialog", (dialog) => {
    isAsked = true;
    void dialog.dismiss();
  });
  await page.reload().catch(() => {});
  await page.waitForTimeout(500);
  assert.ok(isAsked, "the page is closed while a file is on its way");
});

test("closing the page is asked about while the folder of an upload still loads", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  const { wait, open } = gate();
  await page.route(`**/web/folder/${ids["Leer"]}`, async (route) => {
    await wait;
    await route.continue().catch(() => {});
  });
  await folders(page).getByRole("link", { name: "Leer" }).click();
  await page.getByText("Wird geladen").waitFor();
  await pick(page, ["1.txt", "x"]);
  // Another device gives it another name and place meanwhile, and its user goes on.
  put(server, ids["Fotos"] ?? "", "Voll", undefined, ids["Leer"]);
  let isAsked = false;
  page.on("dialog", (dialog) => {
    isAsked = true;
    void dialog.dismiss();
  });
  await page.reload().catch(() => {});
  assert.ok(isAsked);
  await goTo(page, "Studium");
  open();
  await said(page, "1 Datei hochgeladen.");
  assert.deepEqual(names(server, ids["Leer"]), ["1.txt"]);
});

test("a folder that is gone before its files are chosen is said, and they go nowhere else", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  const { wait, open } = gate();
  await page.route(`**/web/folder/${ids["Leer"]}`, async (route) => {
    await wait;
    await route.continue().catch(() => {});
  });
  const before = server.ada.tree.size;
  await folders(page).getByRole("link", { name: "Leer" }).click();
  await page.getByText("Wird geladen").waitFor();
  await pick(page, ["1.txt", "x"]);
  server.ada.delete("Server", ids["Leer"] ?? "");
  open();
  await page.waitForTimeout(800);
  assert.equal(server.ada.tree.size, before - 1);
  assert.match(await spoken(page), /gibt es nicht mehr/);
});

test("an undo whose answer is lost under another name brings it back once", async (t) => {
  const { page, server } = await openIn(t);
  await choose(page, "Studium", "In den Papierkorb");
  await undo(page).waitFor();
  put(server, ROOT, "Studium");
  let tries = 0;
  await page.route("**/web/undelete", async (route) => {
    tries += 1;
    if (tries === 2) server.lose = "a";
    await route.continue();
  });
  await undo(page).click();
  await said(page, "heißt jetzt aber Studium (2)");
  assert.deepEqual(names(server).filter((name) => name.startsWith("Studium")), ["Studium", "Studium (2)"]);
});

test("taking back an older version does not replace what its user has uploaded since", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  const id = ids["Studium/Mitschrift Woche 9.md"] ?? "";
  await file(page, "Mitschrift Woche 9.md").click();
  const window = dialogs(page);
  await window.locator(".vs button").nth(1).click();
  await window.getByRole("button", { name: "Diese Version zurückholen" }).click();
  await undo(page).waitFor();
  await page.waitForTimeout(600);
  await page.keyboard.press("Escape");
  await window.waitFor({ state: "detached" });
  await pick(page, ["Mitschrift Woche 9.md", "new"]);
  await dialogs(page).getByRole("button", { name: "Neue Version" }).click();
  await said(page, "1 Datei hochgeladen.");
  assert.equal(String(server.ada.tree.get(id)?.bytes), "new");
  await page.waitForTimeout(600);
  await page.keyboard.press("ControlOrMeta+z");
  await page.waitForTimeout(1000);
  assert.equal(String(server.ada.tree.get(id)?.bytes), "new", await spoken(page));
});

test("an undo of a move that is refused says so", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  await row(page, "Noten.csv").dragTo(row(page, "Übungsblätter"));
  await undo(page).waitFor();
  put(server, ids["Fotos"] ?? "", "Endgültig.csv", "theirs", ids["Studium/Noten.csv"]);
  await undo(page).click();
  await said(page, "Ein anderes Gerät war schneller.");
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
  for (const [status, why, says] of [[507, "demo_full", "In der Demo ist Platz"], [503, "demo_busy", "Gerade nutzen zu viele"]] as const) {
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

test("the trash can be used with the keyboard, and unfolds and folds where its user is", async (t) => {
  const { page, server } = await openIn(t);
  await choose(page, "Studium", "In den Papierkorb");
  await undo(page).waitFor();
  await page.getByRole("link", { name: "Papierkorb" }).click();
  const folder = page.getByRole("button", { name: /^Dateien in .Studium. zeigen$/ });
  await folder.focus();
  await page.keyboard.press("Enter");
  await row(page, "Noten.csv").waitFor();
  assert.ok(await folder.evaluate((element) => element === document.activeElement && element.ariaExpanded === "true"));
  const table = page.getByRole("table", { name: "Papierkorb" });
  const [count, last] = await table.evaluate((element) => [element.getAttribute("aria-rowcount"), [...element.querySelectorAll("[role=row]")].at(-1)?.ariaRowIndex]);
  assert.equal(count, last);
  // The file of a folder in its window, and then the folder comes back in another window of the browser.
  await file(page, "Noten.csv").click();
  await dialogs(page).waitFor();
  const [gone] = server.ada.deletions.slice(-1);
  server.ada.undelete(gone?.deletion ?? "");
  await page.waitForTimeout(600);
  await dialogs(page).getByRole("button", { name: /zurücklegen|Zurücklegen/ }).click();
  await page.waitForTimeout(1000);
  assert.equal([...server.ada.tree.values()].filter(({ name }) => name === "Noten.csv").length, 1, await spoken(page));
});

test("an undo with a file open does not go past it, and one in the settings is still there afterwards", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  await choose(page, "Noten.csv", "In den Papierkorb");
  await undo(page).waitFor();
  await openSettings(page);
  await undo(page).waitFor();
  assert.equal(await dialogs(page).locator("#notes").count(), 1);
  await page.keyboard.press("Escape");
  await dialogs(page).waitFor({ state: "detached" });
  await page.waitForTimeout(600);
  assert.equal(await page.locator("body > #notes").count(), 1);
  await undo(page).click();
  await said(page, "Noten.csv liegt wieder am alten Platz.");
  assert.ok(names(server, ids["Studium"]).includes("Noten.csv"));
});

test("what is typed for a new folder is not lost when its list goes", async (t) => {
  const { page, server } = await openIn(t);
  await file(page, "Studium").click();
  await heading(page, "Studium").waitFor();
  await page.waitForTimeout(700);
  await page.getByRole("button", { name: "Neuer Ordner" }).click();
  await field(page).fill("Klausuren");
  await page.waitForTimeout(600);
  await page.goBack();
  await heading(page, "Dateien").waitFor();
  await page.waitForTimeout(700);
  const isThere = [...server.ada.tree.values()].some(({ name }) => name === "Klausuren");
  assert.ok(isThere || /Klausuren|Neuer Ordner/.test(await spoken(page)), "neither made nor said");
});

test("a row that another device takes away while its name is typed says so", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  const { wait, open } = gate();
  server.hold = wait;
  await pick(page, ["Vertrag.txt", "x"]);
  await choose(page, "Noten.csv", "Umbenennen");
  await field(page).fill("Zeugnis.csv");
  server.ada.delete("Server", ids["Studium/Noten.csv"] ?? "");
  // The list is loaded anew when the upload has arrived.
  open();
  await row(page, "Noten.csv").waitFor({ state: "detached" });
  await field(page).waitFor({ state: "detached" });
  await page.waitForTimeout(400);
  assert.match(await spoken(page), /Noten/);
});
