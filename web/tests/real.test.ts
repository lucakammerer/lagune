// The app in front of the real server, which has other rules for its pages than ours could have. Only
// with `LAGUNE_SERVER`, as contract.test.ts, and after it.

import assert from "node:assert/strict";
import { test } from "node:test";
import { ascii, ROOT } from "../src/api.ts";
import { choose, file, heading, pick, row, said, SHOTS, signIn, tabTo, visit } from "./chrome.ts";
import { PDF, PNG } from "./samples.ts";
import { browse, newId, PASSWORD } from "./server.ts";

const url = process.env["LAGUNE_SERVER"];

test("the app works with the real server", { skip: !url }, async (t) => {
  const { page } = await visit(t);
  await page.goto(`${url}/app`);
  await signIn(page);
  await page.getByRole("button", { name: "Neuer Ordner" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByLabel("Name").fill("Übung");
  await page.keyboard.press("Enter");
  await row(page, "Übung").getByRole("link").click();
  await heading(page, "Übung").waitFor();

  const send = async (...files: { name: string; mimeType: string; buffer: Buffer }[]) => {
    const [chooser] = await Promise.all([
      page.waitForEvent("filechooser"),
      page.getByRole("button", { name: "Hochladen", exact: true }).click(),
    ]);
    await chooser.setFiles(files);
  };
  await send(
    { name: "ä.txt", mimeType: "text/plain", buffer: Buffer.from("eins") },
    { name: "Bild.png", mimeType: "image/png", buffer: Buffer.from(PNG) },
    { name: "Blatt.pdf", mimeType: "application/pdf", buffer: Buffer.from(PDF) },
    { name: "groß.bin", mimeType: "application/octet-stream", buffer: Buffer.alloc(20_000_000, 7) },
  );
  // Without optimizations, the server takes seconds for the large one.
  await file(page, "groß.bin").waitFor({ timeout: 40_000 });
  await said(page, "4 Dateien hochgeladen.");
  await row(page, "groß.bin").getByText("20 MB").waitFor();

  // Each kind of preview needs a word in the policy.
  await choose(page, "Bild.png", "Öffnen");
  await dialog.getByRole("img", { name: "Bild.png" }).waitFor();
  await page.keyboard.press("Escape");
  await choose(page, "Blatt.pdf", "Öffnen");
  await page.waitForTimeout(1500);
  assert.ok(page.frames().some((frame) => frame.url().startsWith("chrome-extension://")), "no PDF viewer");
  await page.screenshot({ path: `${SHOTS}real-pdf.png` });
  await page.keyboard.press("Escape");

  await pick(page, ["ä.txt", "zwei"]);
  await dialog.getByRole("button", { name: "Neue Version" }).click();
  await said(page, "1 Datei hochgeladen.");
  await file(page, "ä.txt").click();
  const column = page.getByRole("complementary", { name: "ä.txt" });
  await column.getByText("zwei").waitFor();
  await column.getByRole("button", { name: /wiederherstellen$/ }).click();
  await said(page, "ä.txt wiederhergestellt.");
  await column.getByText("eins").waitFor();
  await page.screenshot({ path: `${SHOTS}real-file.png` });

  // The server refuses it before it has all of it, and the app has to hear why.
  const ask = await browse(url ?? "", "ada", "MacBook Pro");
  const [, parent = ""] = /#([0-9a-f]{32})/.exec(page.url()) ?? [];
  const late = { id: newId(), parent, name: "spät.bin" };
  const answer = await ask("/web/upload", { method: "POST", headers: { "lagune-file": ascii(late) }, body: "late" });
  assert.equal(answer.status, 200);
  await send({ name: "spät.bin", mimeType: "application/octet-stream", buffer: Buffer.alloc(20_000_000, 8) });
  await dialog.getByRole("heading", { name: /spät\.bin.? gibt es hier schon/ }).waitFor({ timeout: 20_000 });
  await dialog.getByRole("button", { name: "Weglassen" }).click();

  await choose(page, "ä.txt", "Umbenennen");
  await dialog.getByLabel("Neuer Name").fill("ö.txt");
  await page.keyboard.press("Enter");
  await said(page, "Umbenannt in ö.txt.");
  await choose(page, "ö.txt", "Verschieben");
  await dialog.getByRole("button", { name: "Dateien", exact: true }).click();
  await dialog.getByRole("button", { name: "Hierher verschieben" }).click();
  await said(page, "ö.txt nach Dateien verschoben.");
  await page.getByRole("link", { name: "Dateien" }).first().click();
  await heading(page, "Dateien").waitFor();
  await choose(page, "Übung", "Löschen");
  await dialog.getByRole("button", { name: "Löschen" }).click();
  await said(page, "Übung gelöscht.");

  await page.getByRole("link", { name: "Papierkorb" }).click();
  await heading(page, "Papierkorb").waitFor();
  await page.getByRole("button", { name: "Bild.png", exact: true }).click();
  await dialog.getByRole("img", { name: "Bild.png" }).waitFor();
  await page.keyboard.press("Escape");
  await page.screenshot({ path: `${SHOTS}real-trash.png` });
  await page.getByRole("button", { name: /Bild\.png.? wiederherstellen/ }).click();
  await said(page, "Bild.png wiederhergestellt.");
  await page.getByRole("link", { name: "Zuletzt" }).click();
  await heading(page, "Zuletzt").waitFor();
  await row(page, "Bild.png").getByText("Übung").waitFor();

  await page.keyboard.press("ControlOrMeta+k");
  await page.getByRole("combobox").fill("BILD");
  await page.getByRole("option", { name: /Bild\.png/ }).first().click();
  await page.getByRole("complementary", { name: "Bild.png" }).waitFor();
  await page.screenshot({ path: `${SHOTS}real-folder.png` });
  await page.getByRole("button", { name: "Einstellungen" }).click();
  await page.getByRole("button", { name: "Abmelden" }).click();
  await page.getByRole("heading", { name: "Anmelden" }).waitFor();
});

test("the keyboard alone is enough, in all sizes and colours", { skip: !url }, async (t) => {
  // The folder of the model.
  const ask = await browse(url ?? "", "ada", "MacBook Pro");
  const add = async (parent: string, name: string, bytes?: Uint8Array<ArrayBuffer>) => {
    const id = newId();
    const target = { id, parent, name };
    const answer = bytes
      ? await ask("/web/upload", { method: "POST", headers: { "lagune-file": ascii(target) }, body: bytes })
      : await ask("/web/create", {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify(target),
        });
    assert.equal(answer.status, 200);
    return id;
  };
  const studium = await add(ROOT, "Studium");
  for (const name of ["Lineare Algebra", "Rechnerarchitektur", "Übungsblätter"]) {
    const parent = await add(studium, name);
    for (let sheet = 1; sheet < 4; sheet += 1) await add(parent, `Blatt ${sheet}.pdf`, Buffer.from(PDF));
  }
  for (const name of ["Zusammenfassung.pdf", "Klausur 2025.pdf"]) await add(studium, name, Buffer.from(PDF));
  await add(studium, "Mitschrift Woche 9.md", Buffer.from("# Woche 9\n\nEin **Eigenvektor** behält seine Richtung.\n"));
  await add(studium, "Tafelbild.png", Buffer.from(PNG));

  const { page } = await visit(t);
  const { keyboard } = page;
  await page.goto(`${url}/app`);
  await tabTo(page, "textbox", "Name");
  await keyboard.type("ada");
  await tabTo(page, "textbox", "Passwort");
  await keyboard.type(PASSWORD);
  await keyboard.press("Enter");
  await heading(page, "Dateien").waitFor();
  await tabTo(page, "link", /^Studium/);
  await keyboard.press("Enter");
  await heading(page, "Studium").waitFor();

  await tabTo(page, "button", "Neuer Ordner");
  await keyboard.press("Enter");
  await keyboard.type("Klausuren");
  await keyboard.press("Enter");
  await said(page, "Klausuren erstellt.");
  await tabTo(page, "button", /^Aktionen für .Klausur 2025/);
  await keyboard.press("Enter");
  // Open, download, older versions, rename, move.
  for (let presses = 0; presses < 4; presses += 1) await keyboard.press("ArrowDown");
  await keyboard.press("Enter");
  await page.getByRole("dialog").getByText("Hier liegt es schon.").waitFor();
  await tabTo(page, "button", "Klausuren");
  await keyboard.press("Enter");
  await page.getByRole("dialog").getByText("Hier sind keine weiteren Ordner.").waitFor();
  await tabTo(page, "button", "Hierher verschieben");
  await keyboard.press("Enter");
  await said(page, "Klausur 2025.pdf nach Klausuren verschoben.");
  await tabTo(page, "button", /^Aktionen für .Klausuren/);
  await keyboard.press("Enter");
  await keyboard.press("End");
  await keyboard.press("Enter");
  await tabTo(page, "button", "Löschen");
  await keyboard.press("Enter");
  await said(page, "Klausuren gelöscht.");

  await keyboard.press("Control+k");
  await keyboard.type("mitschrift");
  await page.getByRole("option", { name: /Mitschrift/ }).waitFor();
  await keyboard.press("Enter");
  await page.getByRole("complementary", { name: "Mitschrift Woche 9.md" }).getByText("Eigenvektor").waitFor();

  const press = async (name: string | RegExp) => {
    await tabTo(page, "button", name);
    await keyboard.press("Enter");
  };
  const views: [string, () => Promise<unknown>][] = [
    ["file", async () => {}],
    ["look", () => press("Ansehen")],
    ["folder", async () => {
      await keyboard.press("Escape");
      await page.getByRole("dialog").waitFor({ state: "detached" });
      await press("Schließen");
      await file(page, "Tafelbild.png").waitFor();
    }],
    ["menu", () => press(/^Aktionen für .Tafelbild\.png/)],
    ["search", async () => {
      await keyboard.press("Escape");
      await keyboard.press("Control+k");
      await keyboard.type("blatt");
      await page.getByRole("option").first().waitFor();
    }],
    ["trash", async () => {
      await keyboard.press("Escape");
      await page.goto(`${url}/app#deleted`);
      await heading(page, "Papierkorb").waitFor();
    }],
    ["recent", async () => {
      await page.goto(`${url}/app#recent`);
      await heading(page, "Zuletzt").waitFor();
    }],
  ];
  const place = page.url();
  for (const width of [1440, 900, 390]) {
    await page.setViewportSize({ width, height: 844 });
    await page.goto(place);
    await page.getByText("Eigenvektor").first().waitFor();
    for (const [what, go] of views) {
      await go();
      for (const colorScheme of ["light", "dark"] as const) {
        await page.emulateMedia({ colorScheme });
        await page.waitForTimeout(150);
        await page.screenshot({ path: `${SHOTS}real-${what}-${width}-${colorScheme}.png` });
      }
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), width, `${what}, ${width}`);
    }
  }
});
