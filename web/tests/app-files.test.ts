// Uploading, looking at files and changing them, in Chrome.

import assert from "node:assert/strict";
import { test } from "node:test";
import { choose, EVIL, file, focused, heading, names, open, openIn, pick, row, said, SHOTS, signIn, text } from "./chrome.ts";
import { PNG } from "./samples.ts";
import { NAME, newId, ROOT } from "./server.ts";

test("a file opens beside the list, with its preview and its older versions", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  await file(page, "Mitschrift Woche 9.md").click();
  const column = page.getByRole("complementary", { name: "Mitschrift Woche 9.md" });
  await column.getByText("Ein **Eigenvektor**").waitFor();
  assert.match(page.url(), new RegExp(`${ids["Studium"]}/${ids["Studium/Mitschrift Woche 9.md"]}$`));
  const [download] = await Promise.all([
    page.waitForEvent("download"),
    column.getByRole("link", { name: "Herunterladen" }).click(),
  ]);
  assert.equal(download.suggestedFilename(), "Mitschrift Woche 9.md");

  // How it was, and back to that.
  await column.getByRole("listitem").nth(1).getByRole("button").first().click();
  const old = page.getByRole("dialog", { name: "Mitschrift Woche 9.md" });
  await old.getByRole("region").getByText("# Woche 9").waitFor();
  assert.doesNotMatch((await old.getByRole("region").textContent()) ?? "", /Eigenvektor/);
  await old.getByRole("button", { name: "Wiederherstellen" }).click();
  await said(page, "wiederhergestellt");
  const now = server.ada.tree.get(ids["Studium/Mitschrift Woche 9.md"] ?? "");
  assert.equal(String(now?.bytes), "# Woche 9\n");
  assert.equal(await column.getByRole("listitem").count(), 3);

  await page.goBack();
  await column.waitFor({ state: "detached" });
  await heading(page, "Studium").waitFor();
});

test("previews of an image, a PDF and text, and nothing of somebody else runs", async (t) => {
  const { page, server, ids, errors } = await openIn(t, "Studium");
  const add = (name: string, body: Buffer) =>
    server.ada.put("x", { id: newId(), parent: ids["Studium"] ?? "", name, bytes: body });
  add("page.html", text(`<script>document.title = "attacked"</script>`));
  add("drawing.svg", text(`<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>`));
  add("program.exe", Buffer.from([77, 90, 0, 1, 2]));
  add("broken.png", Buffer.from(PNG.subarray(0, 40)));
  add("not.pdf", text("no"));
  add(EVIL, text("harmless"));
  await page.reload();
  const dialog = page.getByRole("dialog");
  const show = (name: string) => choose(page, name, "Öffnen");
  const close = async () => {
    await page.keyboard.press("Escape");
    await dialog.waitFor({ state: "detached" });
  };
  await show("Tafelbild.png");
  const image = dialog.getByRole("img", { name: "Tafelbild.png" });
  await image.waitFor();
  assert.equal(await image.evaluate((image: HTMLImageElement) => image.naturalWidth), 8);
  await page.screenshot({ path: `${SHOTS}preview-image.png` });
  await close();
  for (const [name, seen] of [
    ["page.html", "<script>document.title"],
    ["drawing.svg", "<svg xmlns"],
    ["Noten.csv", "Analysis;1,3"],
    ["program.exe", "keine Vorschau"],
    ["not.pdf", "keine Vorschau"],
    ["broken.png", "beschädigt"],
    [EVIL, "harmless"],
  ] as const) {
    await show(name);
    await dialog.getByText(seen).waitFor();
    if (name === "Noten.csv") await page.screenshot({ path: `${SHOTS}preview-text.png` });
    await close();
  }
  await show("Zusammenfassung.pdf");
  await dialog.locator("iframe").waitFor();
  await page.waitForTimeout(1500);
  await page.screenshot({ path: `${SHOTS}preview-pdf.png` });
  assert.ok(page.frames().some((frame) => frame.url().startsWith("chrome-extension://")), "no PDF viewer");
  await dialog.getByRole("button", { name: "Schließen" }).click();
  assert.equal(await page.title(), `Studium · ${NAME}`);
  assert.deepEqual(errors, []);
});

test("a browser without a viewer for PDFs says so", async (t) => {
  const { page } = await open(t);
  // As those of phones do.
  await page.addInitScript(() => {
    Object.defineProperty(Navigator.prototype, "pdfViewerEnabled", { get: () => false });
  });
  await page.reload();
  await signIn(page);
  await page.getByRole("link", { name: /^Studium/ }).click();
  await choose(page, "Zusammenfassung.pdf", "Öffnen");
  await page.getByText("Dieser Browser zeigt keine PDFs an.").waitFor();
  assert.equal(await page.locator("iframe").count(), 0);
});

test("what the server cannot give is said, and can be tried again", async (t) => {
  const { page, server } = await openIn(t, "Studium");
  server.isBusy = true;
  await choose(page, "Noten.csv", "Öffnen");
  const dialog = page.getByRole("dialog");
  await dialog.getByText("Gerade werden zu viele Dateien geladen.").waitFor();
  await page.screenshot({ path: `${SHOTS}busy.png` });
  server.isBusy = false;
  await dialog.getByRole("button", { name: "Nochmal versuchen" }).press("Enter");
  await dialog.getByText("Analysis").waitFor();
  assert.equal(await focused(page), "Schließen", "the focus stays in the window");
  await page.keyboard.press("Escape");
  server.leftOut = 3;
  await page.getByRole("link", { name: "Papierkorb" }).click();
  await page.getByText("3 weitere Dateien fehlen in der Liste, weil ihr Pfad zu lang ist.").waitFor();
  await page.screenshot({ path: `${SHOTS}trash-missing.png` });
});

test("whoever is faster than a window that closes is not taken back", async (t) => {
  const { page } = await openIn(t, "Studium");
  await choose(page, "Noten.csv", "Öffnen");
  // Between the two, the browser has not yet said that it is closed.
  await page.evaluate(() => {
    document.querySelector<HTMLDialogElement>("dialog[open]")?.close();
    document.querySelector<HTMLElement>("#side .search")?.focus();
  });
  // The menu before it may not be gone yet either.
  await page.waitForFunction(() => !document.querySelector("dialog"));
  assert.equal(await page.evaluate(() => document.activeElement?.className), "search");
});

test("files are uploaded with the button and by dropping them", async (t) => {
  const { page, server, ids } = await openIn(t, "Leer");
  await page.getByText("Hier ist noch nichts").waitFor();
  await page.screenshot({ path: `${SHOTS}empty.png` });
  await pick(page, ["eins.txt", "1"], ["zwei.txt", "2"]);
  await said(page, "2 Dateien hochgeladen.");
  await file(page, "eins.txt").waitFor();
  await page.locator("#uploads").waitFor({ state: "hidden" });

  const data = await page.evaluateHandle(() => {
    const data = new DataTransfer();
    data.items.add(new File(["3"], "drei.txt"));
    return data;
  });
  await page.dispatchEvent("#view", "dragover", { dataTransfer: data });
  await page.locator("#view.dropping").waitFor();
  await page.screenshot({ path: `${SHOTS}drop.png` });
  await page.dispatchEvent("#view", "drop", { dataTransfer: data });
  await file(page, "drei.txt").waitFor();
  assert.deepEqual(names(server, ids["Leer"]), ["drei.txt", "eins.txt", "zwei.txt"]);
});

test("a name that is taken asks, once for each or once for all", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  await pick(page, ["Noten.csv", "neu"], ["Mitschrift Woche 9.md", "neu"], ["Tafelbild.png", "neu"], ["d", "neu"]);
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("heading", { name: /Noten\.csv.? gibt es hier schon/ }).waitFor();
  await page.getByText("3 Dateien warten auf deine Antwort.").waitFor();
  await page.screenshot({ path: `${SHOTS}taken.png` });
  await page.setViewportSize({ width: 390, height: 844 });
  await page.screenshot({ path: `${SHOTS}phone-taken.png` });
  await page.setViewportSize({ width: 1440, height: 900 });
  // Later is an answer too, and the question can be asked again.
  await page.keyboard.press("Escape");
  await dialog.getByRole("heading", { name: /Mitschrift Woche 9\.md.? gibt es hier schon/ }).waitFor();
  await dialog.getByRole("button", { name: "Neue Version" }).click();
  await dialog.getByRole("heading", { name: "Tafelbild.png" }).waitFor();
  await dialog.getByRole("button", { name: "Weglassen" }).click();
  await dialog.waitFor({ state: "detached" });
  await page.getByRole("button", { name: "Entscheiden: Noten.csv" }).click();
  await dialog.getByRole("button", { name: "Beide behalten" }).click();
  await file(page, "Noten (2).csv").waitFor();
  await page.locator("#uploads").waitFor({ state: "hidden" });
  const now = (path: string) => String(server.ada.tree.get(ids[path] ?? "")?.bytes);
  assert.equal(now("Studium/Mitschrift Woche 9.md"), "neu");
  assert.match(now("Studium/Noten.csv"), /Analysis/);

  await pick(page, ["Noten.csv", "2"], ["d", "2"], ["Noten (2).csv", "2"]);
  await dialog.getByLabel("Auch für die 2 anderen Dateien").check();
  await dialog.getByRole("button", { name: "Weglassen" }).click();
  await page.locator("#uploads").waitFor({ state: "hidden" });
  assert.match(now("Studium/Noten.csv"), /Analysis/);
});

test("an upload can be stopped, and leaving asks first", async (t) => {
  const { page, server, ids } = await openIn(t, "Leer");
  let release = () => {};
  server.hold = new Promise((resolve) => (release = resolve));
  t.after(() => release());
  await pick(page, ["eins.txt", "1"], ["zwei.txt", "2"]);
  await page.getByText("0 von 2 hochgeladen").waitFor();
  await page.screenshot({ path: `${SHOTS}uploading.png` });
  const [dialog] = await Promise.all([
    page.waitForEvent("dialog"),
    page.close({ runBeforeUnload: true }),
  ]);
  assert.equal(dialog.type(), "beforeunload");
  await dialog.dismiss();
  await page.getByRole("button", { name: "Alle stoppen" }).click();
  await page.getByText("2 Dateien wurden nicht hochgeladen.").waitFor();
  assert.ok(await page.evaluate(() => document.activeElement?.matches("#uploads button:not([hidden])")), "the focus is not lost");
  server.hold = undefined;
  release();
  await page.getByRole("button", { name: /Nochmal versuchen: .?zwei\.txt/ }).click();
  await file(page, "zwei.txt").waitFor();
  assert.deepEqual(names(server, ids["Leer"]).filter((name) => name !== "eins.txt"), ["zwei.txt"]);
});

test("an upload ends with signing out, and nothing goes to who signs in next", async (t) => {
  const { page, server } = await openIn(t, "Leer");
  let release = () => {};
  server.hold = new Promise((resolve) => (release = resolve));
  t.after(() => release());
  await pick(page, ["eins.txt", "1"], ["zwei.txt", "2"]);
  await page.getByText("0 von 2 hochgeladen").waitFor();
  await page.getByRole("button", { name: "Einstellungen" }).click();
  await page.getByRole("button", { name: "Abmelden" }).click();
  // As closing the page does.
  const dialog = page.getByRole("dialog");
  await dialog.getByText("2 Dateien sind noch nicht hochgeladen.").waitFor();
  await page.screenshot({ path: `${SHOTS}sign-out.png` });
  await dialog.getByRole("button", { name: "Abmelden" }).click();
  await page.getByRole("heading", { name: "Anmelden" }).waitFor();
  await signIn(page);
  release();
  await page.waitForTimeout(300);
  assert.ok(!server.log.some((line) => line.startsWith("POST /web/upload 200")));
  assert.equal(await page.locator("#uploads").isVisible(), false);
});

test("new folder, rename, move, delete and restore", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  await page.getByRole("button", { name: "Neuer Ordner" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("button", { name: "Erstellen" }).click();
  await dialog.getByRole("alert").getByText("Gib einen Namen ein.").waitFor();
  await dialog.getByLabel("Name").fill("   ");
  await dialog.getByRole("alert").getByText("Gib einen Namen ein.").waitFor({ state: "detached" });
  await page.keyboard.press("Enter");
  await dialog.getByRole("alert").getByText("Gib einen Namen ein.").waitFor();
  await dialog.getByLabel("Name").fill("Fotos");
  await page.screenshot({ path: `${SHOTS}new-folder.png` });
  await page.keyboard.press("Enter");
  await dialog.waitFor({ state: "detached" });
  await row(page, "Fotos").waitFor();
  assert.ok(names(server, ids["Studium"]).includes("Fotos"));

  await choose(page, "Noten.csv", "Umbenennen");
  assert.equal(await page.evaluate(() => getSelection()?.toString()), "Noten");
  await dialog.getByLabel("Neuer Name").fill("Tafelbild.png");
  await page.keyboard.press("Enter");
  await dialog.getByText("Hier gibt es schon etwas mit diesem Namen.").waitFor();
  assert.equal(await dialog.getByLabel("Neuer Name").inputValue(), "Tafelbild.png");
  await dialog.getByLabel("Neuer Name").fill("Ergebnisse.csv");
  await page.keyboard.press("Enter");
  await dialog.waitFor({ state: "detached" });
  await file(page, "Ergebnisse.csv").waitFor();
  await page.waitForFunction(() => document.activeElement?.ariaLabel?.includes("Ergebnisse.csv"));

  await choose(page, "Ergebnisse.csv", "Verschieben");
  const here = dialog.getByRole("button", { name: "Hierher verschieben" });
  await dialog.getByText("Hier liegt es schon.").waitFor();
  assert.equal(await here.isDisabled(), true);
  const before = await here.boundingBox();
  await dialog.getByRole("button", { name: /^Zurück zu .?Dateien/ }).click();
  await dialog.getByRole("button", { name: "Leer" }).click();
  await dialog.getByText("Hier sind keine weiteren Ordner.").waitFor();
  assert.deepEqual(await here.boundingBox(), before, "the button stays where it is");
  await dialog.getByRole("button", { name: "Dateien", exact: true }).click();
  await dialog.getByRole("button", { name: "Fotos" }).waitFor();
  await page.screenshot({ path: `${SHOTS}move.png` });
  await dialog.getByRole("button", { name: "Fotos" }).click();
  await here.click();
  await dialog.waitFor({ state: "detached" });
  assert.deepEqual(names(server, ids["Fotos"]), ["Ergebnisse.csv"]);
  assert.equal(await file(page, "Ergebnisse.csv").count(), 0);

  await choose(page, "Tafelbild.png", "Löschen");
  await dialog.getByText("Du kannst die Datei im Papierkorb wiederherstellen.").waitFor();
  await page.screenshot({ path: `${SHOTS}delete.png` });
  await dialog.getByRole("button", { name: "Löschen" }).click();
  await said(page, "Tafelbild.png ist im Papierkorb.");
  assert.match((await focused(page)) ?? "", /^Aktionen für .Zusammenfassung\.pdf/, "the next row has the focus");

  await page.getByRole("link", { name: "Papierkorb" }).click();
  await heading(page, "Papierkorb").waitFor();
  await page.screenshot({ path: `${SHOTS}trash.png` });
  await page.getByRole("button", { name: "Alt.txt", exact: true }).click();
  await dialog.getByText("alt", { exact: true }).waitFor();
  await page.keyboard.press("Escape");
  await page.getByRole("button", { name: /Tafelbild\.png.? wiederherstellen/ }).click();
  await said(page, "Tafelbild.png wiederhergestellt.");
  assert.equal(await row(page, "Tafelbild.png").count(), 0);
  await page.waitForFunction(() => document.activeElement?.ariaLabel?.includes("Alt.txt"));
  assert.ok(names(server, ids["Studium"]).includes("Tafelbild.png"));
});

test("a file that is dropped on a folder goes into it", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  const drag = (what: string, folder: string) => row(page, what).dragTo(row(page, folder));
  await drag("Noten.csv", "Übungsblätter");
  await said(page, "Noten.csv nach Übungsblätter verschoben.");
  await file(page, "Noten.csv").waitFor({ state: "detached" });
  assert.ok(names(server, ids["Studium/Übungsblätter"]).includes("Noten.csv"));
  // Nothing is replaced.
  server.ada.put("Server", { id: newId(), parent: ids["Studium/Übungsblätter"] ?? "", name: "Tafelbild.png", bytes: text("x") });
  await drag("Tafelbild.png", "Übungsblätter");
  await said(page, "In Übungsblätter gibt es schon etwas mit diesem Namen.");
  assert.ok(names(server, ids["Studium"]).includes("Tafelbild.png"));
  await drag("Lineare Algebra", "Rechnerarchitektur");
  await said(page, "Lineare Algebra nach Rechnerarchitektur verschoben.");
  assert.equal(await page.locator(".drop").count(), 0);
  // The message is about what was there before.
  await page.getByRole("link", { name: "Zuletzt" }).click();
  await heading(page, "Zuletzt").waitFor();
  assert.equal(await page.locator("#toast").isVisible(), false);
});

test("the right button opens the menu where it is pressed", async (t) => {
  const { page } = await openIn(t, "Studium");
  const box = await row(page, "Noten.csv").boundingBox();
  assert.ok(box);
  const [x, y] = [box.x + 200, box.y + 20];
  await page.mouse.click(x, y, { button: "right" });
  const menu = await page.locator("dialog.menu").boundingBox();
  assert.ok(menu && Math.abs(menu.x - x) < 10 && Math.abs(menu.y - y) < 10, JSON.stringify({ menu, x, y }));
  await page.keyboard.press("Escape");
  assert.match((await focused(page)) ?? "", /^Aktionen für .Noten\.csv/);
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
  await choose(page, "Noten.csv", "Löschen");
  await page.getByRole("dialog").getByRole("button", { name: "Löschen" }).click();
  await said(page, "Ein anderes Gerät war schneller.");
  await row(page, "Noten.csv").getByText("5 KB").waitFor();
  assert.ok(names(server, ids["Studium"]).includes("Noten.csv"));

  change("y".repeat(7000));
  await choose(page, "Noten.csv", "Umbenennen");
  await page.getByLabel("Neuer Name").fill("Neu.csv");
  await page.keyboard.press("Enter");
  await page.getByRole("alert").getByText("Ein anderes Gerät war schneller.").waitFor();
  await page.keyboard.press("Enter");
  await file(page, "Neu.csv").waitFor();

  // It is not moved with the name from before.
  await choose(page, "Neu.csv", "Verschieben");
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("button", { name: "Übungsblätter" }).click();
  const rename = (name: string) =>
    server.ada.put("Server", { id: ids["Studium/Noten.csv"] ?? "", parent: ids["Studium"] ?? "", name, bytes: text("x") });
  rename("Von anderen.csv");
  const here = dialog.getByRole("button", { name: "Hierher verschieben" });
  await page.waitForFunction(() => document.querySelector("dialog .btn:not(.alt):enabled"));
  await here.click();
  await said(page, "Ein anderes Gerät war schneller.");
  await dialog.waitFor({ state: "detached" });
  await file(page, "Von anderen.csv").waitFor();
  assert.ok(names(server, ids["Studium"]).includes("Von anderen.csv"));
  rename("Neu.csv");
  await page.reload();

  // An old version of it, and one from the trash.
  const id = ids["Studium/Noten.csv"] ?? "";
  await file(page, "Neu.csv").click();
  const column = page.getByRole("complementary", { name: "Neu.csv" });
  const again = column.getByRole("button", { name: /wiederherstellen$/ });
  await again.first().waitFor();
  const before = await again.count();
  server.ada.put("Server", { id, parent: ids["Studium"] ?? "", name: "Neu.csv", bytes: text("theirs") });
  await again.first().click();
  await said(page, "Ein anderes Gerät war schneller.");
  await page.waitForFunction((count) => document.querySelectorAll(".versions .link").length === count, before + 1);
  assert.equal(String(server.ada.tree.get(id)?.bytes), "theirs");
  await again.first().click();
  await said(page, "Neu.csv wiederhergestellt.");

  await page.getByRole("link", { name: "Papierkorb" }).click();
  await row(page, "Alt.txt").waitFor();
  server.ada.put("Server", { id: newId(), parent: ROOT, name: "Alt.txt", bytes: text("new") });
  await page.getByRole("button", { name: /Alt\.txt.? wiederherstellen/ }).click();
  await said(page, "Ein anderes Gerät war schneller.");
  assert.equal(await row(page, "Alt.txt").count(), 0);
  assert.deepEqual([...server.ada.tree.values()].filter(({ name }) => name === "Alt.txt").map(({ bytes }) => String(bytes)), ["new"]);
  await page.goBack();
  await heading(page, "Studium").waitFor();
  await page.keyboard.press("Escape");

  // The folder itself.
  server.ada.delete("Server", ids["Studium"] ?? "");
  await page.getByRole("button", { name: "Neuer Ordner" }).click();
  await page.getByLabel("Name", { exact: true }).fill("a");
  await page.keyboard.press("Enter");
  await page.getByRole("alert").getByText("Das gibt es nicht mehr.").waitFor();
  await page.keyboard.press("Escape");
  await heading(page, "Dateien").waitFor();
});
