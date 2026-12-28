// New folders, other names, other places, the trash, and taking all of that back, in Chrome.

import assert from "node:assert/strict";
import { test } from "node:test";
import {
  choose, dialogs, field, file, focused, heading, look, names, openIn, row, said, signOut, still, text, undo, VIEW,
} from "./chrome.ts";
import { newId, ROOT } from "./server.ts";

test("new folder, rename, move, delete, and all of it taken back", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  const wrong = page.locator(`#stage [role=alert]`);
  await page.getByRole("button", { name: "Neuer Ordner" }).click();
  assert.equal(await page.evaluate(() => getSelection()?.toString()), "Neuer Ordner");
  for (const empty of ["", "   "]) {
    await field(page).fill(empty);
    await page.keyboard.press("Enter");
    await wrong.getByText("Gib einen Namen ein.").waitFor();
  }
  await field(page).fill("Übungsblätter");
  await wrong.getByText("Gib einen Namen ein.").waitFor({ state: "detached" });
  await page.keyboard.press("Enter");
  await wrong.getByText("Hier gibt es schon etwas mit diesem Namen.").waitFor();
  assert.equal(await field(page).inputValue(), "Übungsblätter", "what was typed stays");
  await field(page).fill("Fotos");
  await page.keyboard.press("Enter");
  await field(page).waitFor({ state: "detached" });
  await file(page, "Fotos").waitFor();
  assert.ok(names(server, ids["Studium"]).includes("Fotos"));
  // The tree at the side has it too.
  await page.getByRole("button", { name: /^Ordner in .Studium. zeigen$/ }).click();
  assert.equal(await page.locator("#side .tree").getByRole("link", { name: "Fotos" }).count(), 2);
  // Escape makes nothing.
  await page.getByRole("button", { name: "Neuer Ordner" }).click();
  await field(page).fill("Nichts");
  await page.keyboard.press("Escape");
  await row(page, "Nichts").waitFor({ state: "detached" });
  assert.ok(!names(server, ids["Studium"]).includes("Nichts"));

  await choose(page, "Noten.csv", "Umbenennen");
  assert.equal(await page.evaluate(() => getSelection()?.toString()), "Noten");
  await field(page).fill("Tafelbild.png");
  await page.keyboard.press("Enter");
  await wrong.getByText("Hier gibt es schon etwas mit diesem Namen.").waitFor();
  await field(page).fill("Ergebnisse.csv");
  await page.keyboard.press("Enter");
  await file(page, "Ergebnisse.csv").waitFor();
  assert.equal(await focused(page), "Ergebnisse.csv", "its row has the focus");

  const dialog = dialogs(page);
  await choose(page, "Ergebnisse.csv", "Verschieben");
  const here = dialog.getByRole("button", { name: "Hierher verschieben" });
  await dialog.getByText("Hier liegt es schon.").waitFor();
  assert.equal(await here.isDisabled(), true);
  const way = dialog.getByRole("navigation", { name: "Pfad" });
  await still(page);
  const before = await here.boundingBox();
  await way.getByRole("button", { name: "Dateien" }).click();
  await dialog.getByRole("button", { name: "Leer" }).click();
  await dialog.getByText("Hier sind keine weiteren Ordner.").waitFor();
  await still(page);
  assert.deepEqual(await here.boundingBox(), before, "the button stays where it is");
  await way.getByRole("button", { name: "Dateien" }).click();
  await dialog.getByRole("button", { name: "Fotos" }).click();
  await here.click();
  await dialog.waitFor({ state: "detached" });
  await said(page, "Ergebnisse.csv liegt jetzt in Fotos.");
  assert.deepEqual(names(server, ids["Fotos"]), ["Ergebnisse.csv"]);
  await file(page, "Ergebnisse.csv").waitFor({ state: "detached" });
  await undo(page).click();
  await file(page, "Ergebnisse.csv").waitFor();
  assert.deepEqual(names(server, ids["Fotos"]), []);

  // Nothing asks, and it can be taken back.
  await choose(page, "Tafelbild.png", "In den Papierkorb");
  await said(page, "Tafelbild.png liegt im Papierkorb.");
  await file(page, "Tafelbild.png").waitFor({ state: "detached" });
  assert.match((await focused(page)) ?? "", /^Mehr zu .Zusammenfassung\.pdf/, "the next row has the focus");
  assert.ok(!names(server, ids["Studium"]).includes("Tafelbild.png"));
  await undo(page).click();
  await said(page, "Tafelbild.png liegt wieder am alten Platz.");
  await file(page, "Tafelbild.png").waitFor();
  await choose(page, "Tafelbild.png", "In den Papierkorb");
  await said(page, "Tafelbild.png liegt im Papierkorb.");

  await page.getByRole("link", { name: "Papierkorb" }).click();
  await file(page, "Alt.txt").click();
  await look(page, "Alt.txt").getByText("alt", { exact: true }).waitFor();
  await page.keyboard.press("Escape");
  await look(page, "Alt.txt").waitFor({ state: "detached" });
  await page.getByRole("button", { name: /Tafelbild\.png.? zurücklegen/ }).click();
  await said(page, "Tafelbild.png liegt wieder am alten Platz.");
  await row(page, "Tafelbild.png").waitFor({ state: "detached" });
  assert.match((await focused(page)) ?? "", /Alt\.txt/);
  assert.ok(names(server, ids["Studium"]).includes("Tafelbild.png"));
});

test("a deleted folder comes back with everything that was in it, and nothing else", async (t) => {
  const { page, server, ids } = await openIn(t);
  const deep = { id: newId(), parent: ids["Studium/Übungsblätter"] ?? "", name: "Leer und tief", bytes: undefined };
  server.ada.put("Server", deep);
  // Somebody deleted this one long ago, so it stays deleted.
  const old = { id: newId(), parent: ids["Studium"] ?? "", name: "Längst weg.txt", bytes: text("x") };
  server.ada.put("Server", old);
  server.ada.delete("Server", old.id);
  await page.reload();
  const all = () => {
    const { tree } = server.ada;
    const pathOf = (id: string): string => {
      const node = tree.get(id);
      return node ? `${pathOf(node.parent)}/${node.name}` : "";
    };
    return [...tree.values()].map(({ id, bytes }) => `${pathOf(id)} ${bytes?.length}`).sort();
  };
  const before = all();
  await choose(page, "Studium", "In den Papierkorb");
  await said(page, "Studium liegt im Papierkorb.");
  await row(page, "Studium").waitFor({ state: "detached" });
  assert.ok(!all().some((path) => path.startsWith("/Studium")));
  await undo(page).click();
  await said(page, "Studium liegt wieder am alten Platz.");
  await file(page, "Studium").waitFor();
  assert.deepEqual(all(), before);
  await file(page, "Studium").click();
  await file(page, "Übungsblätter").click();
  await file(page, "Leer und tief").waitFor();
});

test("a deleted folder that cannot come back whole says what is missing", async (t) => {
  const { page, server, ids } = await openIn(t);
  // As many as before, and those are of something else.
  server.leftOut = 1;
  await choose(page, "Studium", "In den Papierkorb");
  await said(page, "Studium liegt im Papierkorb.");
  server.leftOut = 3;
  await undo(page).click();
  await said(page, "Studium liegt wieder am alten Platz, aber 2 Dateien darin fehlen, weil ihr Pfad zu lang ist.");
  // The side bar gets no more than 1,000 folders.
  for (let index = 0; index < 1001; index += 1) {
    server.ada.put("Server", { id: newId(), parent: ids["Fotos"] ?? "", name: `Ordner ${index}`, bytes: undefined });
  }
  await page.reload();
  await choose(page, "Leer", "Löschen");
  await said(page, "Leer ist gelöscht.");
  await undo(page).click();
  await said(page, "Leer liegt wieder am alten Platz. Leere Ordner darin können fehlen.");
});

test("a folder that is gone is in the trash as one, with its files, and comes back as one", async (t) => {
  const { page, server, ids } = await openIn(t);
  const below = () => [...server.ada.tree.values()].filter(({ bytes }) => bytes).map(({ id }) => server.ada.path(id)).sort();
  const before = below();
  await choose(page, "Studium", "In den Papierkorb");
  await row(page, "Studium").waitFor({ state: "detached" });
  // This one is not in a folder that is gone.
  server.ada.put("Server", { id: newId(), parent: ids["Fotos"] ?? "", name: "Alt.txt", bytes: text("x") });
  await page.reload();
  await file(page, "Fotos").click();
  await choose(page, "Alt.txt", "In den Papierkorb");
  await page.getByRole("link", { name: "Papierkorb" }).click();
  await row(page, "Alt.txt").getByText("Fotos", { exact: true }).waitFor();
  const inside = before.filter((path) => path.startsWith("Studium/"));
  const folder = page.getByRole("button", { name: /^Dateien in .Studium. zeigen$/ });
  await row(page, "Studium").first().getByText(`${inside.length} Dateien`).waitFor();
  assert.equal(await row(page, "Studium").count(), 1);
  assert.equal(await row(page, "Noten.csv").count(), 0);
  await folder.click();
  await row(page, "Noten.csv").getByText("Studium", { exact: true }).waitFor();
  await page.locator(`${VIEW} .where`, { hasText: "Studium / Lineare Algebra" }).first().waitFor();
  assert.equal(await page.locator(`${VIEW} .fs .f.inside`).count(), inside.length);
  // One of them can be looked at, also after the page has been loaded anew.
  await file(page, "Noten.csv").click();
  await look(page, "Noten.csv").waitFor();
  await page.reload();
  await look(page, "Noten.csv").waitFor();
  await page.keyboard.press("Escape");
  await look(page, "Noten.csv").waitFor({ state: "detached" });
  await row(page, "Studium").first().getByRole("button", { name: /^.Studium. zurücklegen$/ }).click();
  await said(page, "Studium liegt wieder am alten Platz. Leere Ordner darin können fehlen.");
  await page.locator(`${VIEW} .fs .f.inside`).first().waitFor({ state: "detached" });
  await row(page, "Alt.txt").first().waitFor();
  assert.deepEqual(below(), before);
  assert.equal(names(server).filter((name) => name.startsWith("Studium")).length, 1);
});

test("in the list of the last changes something can be done at once, also if the app begins there", async (t) => {
  const { page, server, ids } = await openIn(t);
  await page.getByRole("link", { name: "Zuletzt" }).click();
  await row(page, "Noten.csv").waitFor();
  await page.reload();
  await choose(page, "Noten.csv", "In den Papierkorb");
  await said(page, "Noten.csv liegt im Papierkorb.");
  await undo(page).click();
  await said(page, "Noten.csv liegt wieder am alten Platz.");
  assert.ok(names(server, ids["Studium"]).includes("Noten.csv"));
});

test("the keyboard takes the last change back, but not what is typed in a field", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  await choose(page, "Noten.csv", "In den Papierkorb");
  await undo(page).waitFor();
  await page.keyboard.press("ControlOrMeta+z");
  await file(page, "Noten.csv").waitFor();
  assert.ok(names(server, ids["Studium"]).includes("Noten.csv"));
  await choose(page, "Noten.csv", "In den Papierkorb");
  await undo(page).waitFor();
  await choose(page, "Tafelbild.png", "Umbenennen");
  await page.keyboard.type("x");
  await page.keyboard.press("ControlOrMeta+z");
  await page.waitForTimeout(300);
  assert.ok(!names(server, ids["Studium"]).includes("Noten.csv"));
});

test("a file that is dropped on a folder goes into it", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  const drag = (what: string, folder: string) => row(page, what).dragTo(row(page, folder));
  await drag("Noten.csv", "Übungsblätter");
  await said(page, "Noten.csv liegt jetzt in Übungsblätter.");
  await file(page, "Noten.csv").waitFor({ state: "detached" });
  assert.ok(names(server, ids["Studium/Übungsblätter"]).includes("Noten.csv"));
  await undo(page).click();
  await said(page, "Noten.csv liegt wieder am alten Platz.");
  await file(page, "Noten.csv").waitFor();
  // Nothing is replaced.
  server.ada.put("Server", { id: newId(), parent: ids["Studium/Übungsblätter"] ?? "", name: "Tafelbild.png", bytes: text("x") });
  await drag("Tafelbild.png", "Übungsblätter");
  await said(page, "In Übungsblätter gibt es schon etwas mit diesem Namen.");
  assert.ok(names(server, ids["Studium"]).includes("Tafelbild.png"));
  await drag("Lineare Algebra", "Rechnerarchitektur");
  await said(page, "Lineare Algebra liegt jetzt in Rechnerarchitektur.");
  assert.equal(await page.locator(".drop").count(), 0);
  // The tree and the way above the list take files too.
  await row(page, "Noten.csv").dragTo(page.locator("#side .tree").getByRole("link", { name: "Fotos" }));
  await said(page, "Noten.csv liegt jetzt in Fotos.");
  assert.deepEqual(names(server, ids["Fotos"]), ["Noten.csv"]);
  await row(page, "Zusammenfassung.pdf").dragTo(page.getByRole("navigation", { name: "Pfad" }).getByRole("link", { name: "Dateien" }));
  await said(page, "Zusammenfassung.pdf liegt jetzt in Dateien.");
  assert.ok(names(server).includes("Zusammenfassung.pdf"));
});

test("the right button opens the menu where it is pressed", async (t) => {
  const { page } = await openIn(t, "Studium");
  const box = await row(page, "Noten.csv").boundingBox();
  assert.ok(box);
  const [x, y] = [box.x + 200, box.y + 20];
  await page.mouse.click(x, y, { button: "right" });
  await page.waitForTimeout(500);
  const menu = await page.locator("dialog.menu").boundingBox();
  assert.ok(menu && Math.abs(menu.x - x) < 10 && Math.abs(menu.y - y) < 10, JSON.stringify({ menu, x, y }));
  await page.keyboard.press("Escape");
  assert.equal(await focused(page), "Noten.csv");
});

test("what another device has changed is shown before anything happens to it", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  const change = (body: string) =>
    server.ada.put("Server", {
      id: ids["Studium/Noten.csv"] ?? "",
      parent: ids["Studium"] ?? "",
      name: "Noten.csv",
      bytes: text(body),
    });
  change("x".repeat(5000));
  await choose(page, "Noten.csv", "In den Papierkorb");
  await said(page, "Ein anderes Gerät war schneller.");
  await row(page, "Noten.csv").getByText("5 KB").waitFor();
  assert.ok(names(server, ids["Studium"]).includes("Noten.csv"));

  change("y".repeat(7000));
  await choose(page, "Noten.csv", "Umbenennen");
  await field(page).fill("Neu.csv");
  await page.keyboard.press("Enter");
  await page.locator("#stage [role=alert]").getByText("Ein anderes Gerät war schneller.").waitFor();
  await page.keyboard.press("Enter");
  await file(page, "Neu.csv").waitFor();

  // It is not moved with the name from before.
  await choose(page, "Neu.csv", "Verschieben");
  const dialog = dialogs(page);
  await dialog.getByRole("button", { name: "Übungsblätter" }).click();
  const rename = (name: string) =>
    server.ada.put("Server", { id: ids["Studium/Noten.csv"] ?? "", parent: ids["Studium"] ?? "", name, bytes: text("x") });
  rename("Von anderen.csv");
  await dialog.getByRole("button", { name: "Hierher verschieben" }).click();
  await said(page, "Ein anderes Gerät war schneller.");
  await dialog.waitFor({ state: "detached" });
  await file(page, "Von anderen.csv").waitFor();
  assert.ok(names(server, ids["Studium"]).includes("Von anderen.csv"));
  rename("Neu.csv");
  await page.reload();

  // An old version of it, and one from the trash.
  const id = ids["Studium/Noten.csv"] ?? "";
  await file(page, "Neu.csv").click();
  const window = look(page, "Neu.csv");
  const versions = window.locator(".vs button");
  await versions.nth(1).waitFor();
  const before = await versions.count();
  const bringBack = async () => {
    await versions.nth(1).click();
    await window.getByRole("button", { name: "Diese Version zurückholen" }).click();
  };
  server.ada.put("Server", { id, parent: ids["Studium"] ?? "", name: "Neu.csv", bytes: text("theirs") });
  await bringBack();
  await said(page, "Ein anderes Gerät war schneller.");
  await page.waitForFunction((count) => document.querySelectorAll(".vs button").length === count, before + 1);
  assert.equal(String(server.ada.tree.get(id)?.bytes), "theirs");
  await window.getByText("theirs").waitFor();
  await bringBack();
  await said(page, "ist wieder aktuell.");
  await page.keyboard.press("Escape");
  await window.waitFor({ state: "detached" });

  await page.getByRole("link", { name: "Papierkorb" }).click();
  await row(page, "Alt.txt").waitFor();
  server.ada.put("Server", { id: newId(), parent: ROOT, name: "Alt.txt", bytes: text("new") });
  await page.getByRole("button", { name: /Alt\.txt.? zurücklegen/ }).click();
  await said(page, "Ein anderes Gerät war schneller.");
  await row(page, "Alt.txt").waitFor({ state: "detached" });
  assert.deepEqual([...server.ada.tree.values()].filter(({ name }) => name === "Alt.txt").map(({ bytes }) => String(bytes)), ["new"]);
  await page.goBack();
  await heading(page, "Studium").waitFor();

  // The folder itself.
  server.ada.delete("Server", ids["Studium"] ?? "");
  await page.getByRole("button", { name: "Neuer Ordner" }).click();
  await field(page).fill("a");
  await page.keyboard.press("Enter");
  await heading(page, "Dateien").waitFor();
  assert.equal(new URL(page.url()).hash, `#${ROOT}`);
  await said(page, "Das gibt es nicht mehr.");
});

test("a file in the list of the last changes is deleted as it is, and comes back", async (t) => {
  const { page, server, ids } = await openIn(t);
  await page.getByRole("link", { name: "Zuletzt" }).click();
  await row(page, "Noten.csv").waitFor();
  const id = ids["Studium/Noten.csv"] ?? "";
  server.ada.put("Server", { id, parent: ids["Studium"] ?? "", name: "Noten.csv", bytes: text("theirs") });
  await choose(page, "Noten.csv", "In den Papierkorb");
  await said(page, "Ein anderes Gerät war schneller.");
  assert.ok(server.ada.tree.has(id));
  await choose(page, "Tafelbild.png", "In den Papierkorb");
  await said(page, "Tafelbild.png liegt im Papierkorb.");
  await row(page, "Tafelbild.png").waitFor({ state: "detached" });
  await undo(page).click();
  await row(page, "Tafelbild.png").waitFor();
  assert.ok(names(server, ids["Studium"]).includes("Tafelbild.png"));
  await signOut(page);
});

test("putting back works after the trash was loaded anew", async (t) => {
  const { page, server, errors } = await openIn(t);
  await page.goto(`${server.url}/#deleted`);
  await page.reload();
  await row(page, "Alt.txt").waitFor();
  await page.getByRole("button", { name: /Alt\.txt.? zurücklegen/ }).click();
  await page.waitForTimeout(1000);
  assert.ok(names(server).includes("Alt.txt"), String(errors));
});

test("deleting works after the last changes were loaded anew", async (t) => {
  const { page, server, ids } = await openIn(t);
  await page.goto(`${server.url}/#recent`);
  await page.reload();
  await choose(page, "Noten.csv", "In den Papierkorb");
  await page.waitForTimeout(1000);
  assert.ok(!names(server, ids["Studium"]).includes("Noten.csv"));
});

test("a folder that is dropped into one of its own", async (t) => {
  const { page, server, ids } = await openIn(t);
  await page.locator("#side .tree").getByRole("button", { name: /^Ordner in .Studium. zeigen$/ }).click();
  await row(page, "Studium").dragTo(page.locator("#side .tree").getByRole("link", { name: "Lineare Algebra" }));
  await page.waitForFunction(() => document.getElementById("said")?.textContent !== "");
  assert.equal(server.ada.tree.get(ids["Studium"] ?? "")?.parent, ROOT);
  assert.doesNotMatch((await page.locator("#said").textContent()) ?? "", /anderes Gerät/);
});
