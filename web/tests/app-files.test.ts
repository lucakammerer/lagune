// Uploading and looking at files, in Chrome.

import assert from "node:assert/strict";
import { test } from "node:test";
import { PNG } from "./samples.ts";
import {
  choose, dialogs, EVIL, file, heading, look, names, open, openIn, pick, row, said, SHOTS, signIn, text, undo,
} from "./chrome.ts";
import { NAME, newId } from "./server.ts";
import { drop } from "./windows.ts";

test("a file opens with its preview and its older versions", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  const NOTES = "Mitschrift Woche 9.md";
  await file(page, NOTES).click();
  const window = look(page, NOTES);
  await window.getByText("Ein **Eigenvektor**").waitFor();
  assert.match(page.url(), new RegExp(`${ids["Studium"]}/${ids[`Studium/${NOTES}`]}$`));
  const load = async () => {
    const link = window.getByRole("link", { name: "Herunterladen" });
    const [download] = await Promise.all([page.waitForEvent("download"), link.click()]);
    return download;
  };
  assert.equal((await load()).suggestedFilename(), NOTES);

  // How it was, and back to that.
  const versions = window.locator(".vs button");
  assert.equal(await versions.count(), 2);
  await versions.nth(1).click();
  const paper = window.getByRole("region", { name: NOTES });
  await window.locator(".sheet").getByText(/^# Woche 9\s*$/).waitFor();
  assert.doesNotMatch((await paper.textContent()) ?? "", /Eigenvektor/);
  assert.match((await load()).url(), /version=\d+$/);
  await window.getByRole("button", { name: "Diese Version zurückholen" }).click();
  await said(page, "ist wieder aktuell.");
  const now = () => String(server.ada.tree.get(ids[`Studium/${NOTES}`] ?? "")?.bytes);
  assert.equal(now(), "# Woche 9\n");
  await page.waitForFunction(() => document.querySelectorAll(".vs button").length === 3);
  assert.equal(await versions.first().getAttribute("aria-pressed"), "true", "it shows what is there now");
  // The server does not know who has brought it back.
  await window.getByRole("term").filter({ hasText: "Geändert" }).waitFor();
  await window.locator("dt.unseen").waitFor({ state: "attached" });
  assert.equal(await window.getByText("Unbekannt").count(), 0);
  await undo(page).click();
  await said(page, "Die vorherige Version ist wieder aktuell.");
  assert.match(now(), /Eigenvektor/);
  await window.getByText("Ein **Eigenvektor**").waitFor();

  await page.goBack();
  await window.waitFor({ state: "detached" });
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
  const dialog = dialogs(page);
  const show = (name: string) => choose(page, name, "Öffnen");
  const close = async () => {
    await page.keyboard.press("Escape");
    await dialog.waitFor({ state: "detached" });
  };
  await show("Tafelbild.png");
  const image = dialog.getByRole("img", { name: "Tafelbild.png" });
  await image.waitFor();
  assert.equal(await image.evaluate((image: HTMLImageElement) => image.naturalWidth), 8);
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
  await dialog.waitFor({ state: "detached" });
  // In tiles, the small pictures are made of the same files.
  await page.getByRole("button", { name: "Kacheln" }).click();
  await row(page, "Tafelbild.png").locator("canvas, img").waitFor();
  await page.waitForTimeout(300);
  assert.equal(await row(page, "broken.png").locator("canvas, img").count(), 0);
  assert.equal(await row(page, "drawing.svg").locator("canvas, img").count(), 0);
  assert.equal(await page.title(), `Studium · ${NAME}`);
  assert.deepEqual(errors, []);
});

test("a PDF is a white page until it is there, and another version comes when it can be seen", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  const id = ids["Studium/Zusammenfassung.pdf"] ?? "";
  const node = server.ada.tree.get(id);
  assert.ok(node?.bytes);
  server.ada.put("Server", { ...node, bytes: Buffer.concat([node.bytes, Buffer.from("\n")]) });
  await page.reload();
  // What lies on top in the middle of the stage, in every frame.
  await page.evaluate(() => {
    const seen: string[] = ((window as unknown as { seen: string[] }).seen = []);
    const step = () => {
      const stage = document.querySelector("dialog[open] .pv");
      const sheets = [...(stage?.querySelectorAll(".sheet") ?? [])];
      const top = sheets.at(-1);
      const what = !stage ? "" : !top ? "nothing" : top.querySelector(".paper") ? "paper" : top.querySelector("iframe.drawn") ? "page" : top.querySelector("iframe") ? "dark" : "else";
      if (seen.at(-1) !== what) seen.push(what);
      requestAnimationFrame(step);
    };
    step();
  });
  const seen = () => page.evaluate(() => (window as unknown as { seen: string[] }).seen);
  await file(page, "Zusammenfassung.pdf").click();
  const window_ = look(page, "Zusammenfassung.pdf");
  await window_.locator("iframe.drawn").waitFor();
  await page.waitForFunction(() => !document.querySelector(".paper"));
  assert.deepEqual((await seen()).filter((what) => what), ["paper", "page"]);
  await window_.locator(".vs button").nth(1).click();
  await page.waitForFunction(() => document.querySelectorAll(".pv iframe").length === 2);
  await page.waitForFunction(() => document.querySelectorAll(".pv iframe").length === 1);
  assert.deepEqual((await seen()).filter((what) => what), ["paper", "page"], "there was always a page");
});

test("a browser without a viewer for PDFs says so", async (t) => {
  const { page } = await open(t);
  // As those of phones do.
  await page.addInitScript(() => {
    Object.defineProperty(Navigator.prototype, "pdfViewerEnabled", { get: () => false });
  });
  await page.reload();
  await signIn(page);
  await file(page, "Studium").click();
  await choose(page, "Zusammenfassung.pdf", "Öffnen");
  await page.getByText("Dieser Browser zeigt keine PDFs an.").waitFor();
  assert.equal(await page.locator("iframe").count(), 0);
});

test("what the server cannot give is said, and can be tried again", async (t) => {
  const { page, server } = await openIn(t, "Studium");
  server.isBusy = true;
  await choose(page, "Noten.csv", "Öffnen");
  const window = look(page, "Noten.csv");
  await window.getByText("Gerade ist zu viel los.").waitFor();
  server.isBusy = false;
  await window.getByRole("button", { name: "Nochmal versuchen" }).press("Enter");
  await window.getByText("Analysis").waitFor();
  assert.ok(await window.evaluate((dialog) => dialog.contains(document.activeElement)), "the focus stays in the window");
  await page.keyboard.press("Escape");
  server.leftOut = 3;
  await page.getByRole("link", { name: "Papierkorb" }).click();
  await page.getByText("3 weitere Dateien fehlen in der Liste, weil ihr Pfad zu lang ist.").waitFor();
});

test("whoever is faster than a window that closes is not taken back", async (t) => {
  const { page } = await openIn(t, "Studium");
  await choose(page, "Noten.csv", "Öffnen");
  // Between the two, the browser has not yet said that it is closed.
  await page.evaluate(() => {
    document.querySelector<HTMLDialogElement>("dialog[open]")?.close();
    document.querySelector<HTMLElement>("#side .find")?.focus();
  });
  // The menu before it may not be gone yet either.
  await page.waitForFunction(() => !document.querySelector("dialog"));
  await page.waitForTimeout(100);
  assert.equal(await page.evaluate(() => document.activeElement?.className), "find");
});

test("files are uploaded with the button and by dropping them", async (t) => {
  const { page, server, ids } = await openIn(t, "Leer");
  await page.getByText("Noch keine Dateien").waitFor();
  await pick(page, ["eins.txt", "1"], ["zwei.txt", "2"]);
  await said(page, "2 Dateien hochgeladen.");
  await file(page, "eins.txt").waitFor();
  assert.equal(await page.locator("#uploads").isVisible(), false, "whoever sees them in the list needs no window");

  const data = await page.evaluateHandle(() => {
    const data = new DataTransfer();
    data.items.add(new File(["3"], "drei.txt"));
    return data;
  });
  await page.dispatchEvent("#stage", "dragenter", { dataTransfer: data });
  await page.dispatchEvent("#stage", "dragover", { dataTransfer: data });
  await page.getByText("Hier ablegen").waitFor();
  await page.screenshot({ path: `${SHOTS}drop.png` });
  await page.dispatchEvent("#stage", "drop", { dataTransfer: data });
  await said(page, "1 Datei hochgeladen.");
  await file(page, "drei.txt").waitFor();
  await page.getByText("Hier ablegen").waitFor({ state: "hidden" });
  assert.deepEqual(names(server, ids["Leer"]), ["drei.txt", "eins.txt", "zwei.txt"]);
});

test("a name that is taken asks, once for each or once for all", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  await pick(page, ["Noten.csv", "neu"], ["Mitschrift Woche 9.md", "neu"], ["Tafelbild.png", "neu"], ["d", "neu"]);
  const dialog = dialogs(page);
  await dialog.getByRole("heading", { name: /Noten\.csv.? gibt es hier schon/ }).waitFor();
  await page.getByRole("heading", { name: "3 Dateien warten auf deine Antwort" }).waitFor();
  await page.screenshot({ path: `${SHOTS}taken.png` });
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
  // The rows are there at once, the window only for those who have to wait.
  await row(page, "zwei.txt").waitFor();
  assert.equal(await page.locator("#uploads").isVisible(), false);
  await page.getByText("0 von 2 hochgeladen").waitFor();
  await page.screenshot({ path: `${SHOTS}uploading.png` });
  const [dialog] = await Promise.all([
    page.waitForEvent("dialog"),
    page.close({ runBeforeUnload: true }),
  ]);
  assert.equal(dialog.type(), "beforeunload");
  await dialog.dismiss();
  await row(page, "eins.txt").getByRole("button", { name: /^Hochladen von .eins\.txt. stoppen$/ }).waitFor();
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
  await dialogs(page).getByRole("button", { name: "Abmelden", exact: true }).click();
  // As closing the page does.
  const dialog = look(page, "Trotzdem abmelden?");
  await dialog.getByText("2 Dateien sind noch nicht hochgeladen.").waitFor();
  await dialog.getByRole("button", { name: "Abmelden" }).click();
  await heading(page, "Anmelden").waitFor();
  await signIn(page);
  release();
  await page.waitForTimeout(300);
  assert.ok(!server.log.some((line) => line.startsWith("POST /web/upload 200")));
  assert.equal(await page.locator("#uploads").isVisible(), false);
});
