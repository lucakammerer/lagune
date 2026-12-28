// Safety, the settings, the demo, and what somebody without a mouse or a screen gets. Each of these is red
// until it is repaired.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { test } from "node:test";
import { crc32, deflateSync } from "node:zlib";
import type { Page } from "playwright-core";
import {
  dialogs, file, menuOf, names, openIn, openSettings, row, said, text, undo,
} from "./chrome.ts";
import { newId, PASSWORD, type Server } from "./server.ts";

const put = (server: Server, parent: string, name: string, bytes?: Buffer, id = newId()) => {
  server.ada.put("Server", { id, parent, name, bytes });
  return id;
};

/** An image of one colour: few bytes in the file, and very many in the memory. */
function bomb(side: number): Buffer {
  const chunk = (type: string, body: Buffer) => {
    const inside = Buffer.concat([Buffer.from(type), body]);
    const [length, sum] = [Buffer.alloc(4), Buffer.alloc(4)];
    length.writeUInt32BE(body.length);
    sum.writeUInt32BE(crc32(inside));
    return Buffer.concat([length, inside, sum]);
  };
  const head = Buffer.alloc(13);
  head.writeUInt32BE(side, 0);
  head.writeUInt32BE(side, 4);
  head.set([8, 2], 8);
  const lines = deflateSync(Buffer.alloc((side * 3 + 1) * side), { level: 9 });
  return Buffer.concat([Buffer.from("89504e470d0a1a0a", "hex"), chunk("IHDR", head), chunk("IDAT", lines), chunk("IEND", Buffer.alloc(0))]);
}

/** Of all windows of the Chrome of this test, in megabytes. */
function memory(): number {
  const lines = execFileSync("ps", ["-axo", "ppid=,pid=,rss=,command="]).toString().split("\n");
  const all = lines.map((line) => line.trim().split(/\s+/));
  const own = new Set(all.filter(([above]) => above === String(process.pid)).map(([, pid]) => pid));
  const inside = all.filter(([above = "", , , ...command]) => own.has(above) && /type=(renderer|gpu)/.test(command.join(" ")));
  return inside.reduce((sum, [, , size]) => sum + Number(size), 0) / 1024;
}

const isRead = async (page: Page, id: string): Promise<boolean> => {
  const session = await page.context().newCDPSession(page);
  const { result } = await session.send("Runtime.evaluate", { expression: `document.getElementById("${id}")` });
  const { nodes } = await session.send("Accessibility.getPartialAXTree", { objectId: result.objectId ?? "", fetchRelatives: false });
  return nodes[0]?.ignored === false;
};

/** Whatever the menu calls it. */
async function removeFolder(page: Page, name: string): Promise<void> {
  await menuOf(page, name).click();
  await dialogs(page).getByRole("menuitem", { name: /^(Löschen|In den Papierkorb)$/ }).click();
}

test("small pictures of huge images do not fill the memory", async (t) => {
  const { page, server, ids } = await openIn(t);
  const bytes = bomb(14_000);
  for (let index = 0; index < 4; index += 1) put(server, ids["Leer"] ?? "", `Karte ${index}.png`, bytes);
  const before = memory();
  let most = before;
  await file(page, "Leer").click();
  for (let round = 0; round < 60; round += 1) {
    most = Math.max(most, memory());
    await page.waitForTimeout(100);
  }
  t.diagnostic(`one file: ${bytes.length} bytes, before ${before.toFixed()} MB, at most ${most.toFixed()} MB`);
  assert.ok(most - before < 500, `${(most - before).toFixed()} MB more`);
});

test("the last change can be taken back with the keyboard also after ten seconds", async (t) => {
  const { page, server } = await openIn(t);
  await removeFolder(page, "Studium");
  await undo(page).waitFor();
  await page.waitForTimeout(8000);
  await page.keyboard.press("ControlOrMeta+z");
  await page.waitForTimeout(1500);
  assert.ok(names(server).includes("Studium"));
});

test("a screen reader hears what was done in the settings", async (t) => {
  const { page } = await openIn(t);
  assert.ok(await isRead(page, "said"), "without a window it is read");
  await openSettings(page);
  await dialogs(page).getByRole("button", { name: "Passwort ändern" }).click();
  await page.getByLabel("Bisheriges Passwort").fill(PASSWORD);
  await page.getByLabel("Neues Passwort").fill("a new long password");
  await page.keyboard.press("Enter");
  await said(page, "Das Passwort ist geändert.");
  await page.waitForTimeout(500);
  const where = await page.locator(".toast").evaluate((toast) => toast.closest("[role=status], [role=alert], [aria-live]")?.outerHTML ?? "");
  assert.ok((await isRead(page, "said")) || where !== "", "the text is behind the open window, where nobody reads it");
});

test("a table with more rows than are made says how many there are", async (t) => {
  const { page, server, ids } = await openIn(t);
  for (let index = 0; index < 400; index += 1) put(server, ids["Leer"] ?? "", `${index}.txt`, text("x"));
  await file(page, "Leer").click();
  await row(page, "0.txt").first().waitFor();
  const count = await page.getByRole("table", { name: "Leer" }).getAttribute("aria-rowcount");
  assert.ok(Number(count) >= 400, `aria-rowcount is ${count}`);
});
