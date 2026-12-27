// The app in front of the real server, which has other rules for its pages than ours could have. Only
// with `CLOUD_SERVER`, as contract.test.ts, and after it.

import assert from "node:assert/strict";
import { test } from "node:test";
import { choose, file, heading, pick, row, said, SHOTS, signIn, visit } from "./chrome.ts";
import { PDF, PNG } from "./samples.ts";

const url = process.env["CLOUD_SERVER"];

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
  await said(page, "Übung ist im Papierkorb.");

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
