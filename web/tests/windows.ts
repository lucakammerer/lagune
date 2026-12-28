// Two windows of one browser, in which one account comes after the other.

import assert from "node:assert/strict";
import type { TestContext } from "node:test";
import type { Page } from "playwright-core";
import { file, heading, openIn, signIn, signOut, text } from "./chrome.ts";
import { newId, ROOT, type Server } from "./server.ts";

/** What stands in the files of ada. */
export const ADA = /Studium|Noten|Algebra|Tafelbild|Mitschrift|geheim/;

export interface Windows {
  /** The one in which somebody else signs in. */
  first: Page;
  /** Of ada, in `Studium`, with the folders in it at the side. */
  second: Page;
  server: Server;
  ids: Record<string, string>;
  /** In the first window. */
  switchTo(name: string): Promise<void>;
}

/** The second window learns nothing from the browser if it `isDeaf`, only from the server. */
export async function openTwo(t: TestContext, isDeaf = false): Promise<Windows> {
  const { page: first, server, ids } = await openIn(t);
  server.bob.put("Bobs PC", { id: newId(), parent: ROOT, name: "Bobs Datei.txt", bytes: text("bob") });
  const second = await first.context().newPage();
  second.setDefaultTimeout(5000);
  second.on("filechooser", () => {});
  const errors: string[] = [];
  second.on("pageerror", (error) => errors.push(String(error)));
  t.after(() => assert.deepEqual(errors, []));
  if (isDeaf) {
    await second.addInitScript(() => {
      for (const type of ["storage", "focus", "visibilitychange"]) {
        addEventListener(type, (event) => event.isTrusted && event.stopImmediatePropagation(), { capture: true });
      }
    });
  }
  // What the app asks for as soon as it has nothing to do. On a slow computer that could come after the
  // switch, and then this window would learn from it, and not from what the test does.
  const ahead = Promise.all(["devices", "recent"].map((what) => second.waitForResponse(`**/web/${what}`)));
  await second.goto(server.url);
  await ahead;
  await second.getByRole("button", { name: /^Ordner in .Studium. zeigen$/ }).click();
  await second.locator("#side .tree").getByRole("link", { name: "Studium" }).click();
  await heading(second, "Studium").waitFor();
  const switchTo = async (name: string) => {
    await signOut(first);
    await signIn(first, name);
  };
  return { first, second, server, ids, switchTo };
}

/** `second` shows what bob has and nothing of ada, and nobody's files have changed. */
export async function isOfBob(second: Page, server: Server, before: number): Promise<void> {
  await file(second, "Bobs Datei.txt").waitFor();
  await second.waitForTimeout(200);
  assert.equal(server.bob.journal.length, 1, "nothing came to bob");
  assert.equal(server.ada.journal.length, before, "nothing happened to ada");
  assert.doesNotMatch(await second.locator("html").innerHTML(), ADA);
  assert.doesNotMatch(await second.title(), ADA);
  assert.equal(await second.locator("dialog").count(), 0);
  assert.equal(new URL(second.url()).hash, `#${ROOT}`);
  const kept = await second.evaluate(() => JSON.stringify(localStorage));
  assert.doesNotMatch(kept, ADA);
  assert.equal(await second.evaluate(() => localStorage.getItem("account")), "bob");
}

export const drop = async (page: Page, ...files: string[]) => {
  const data = await page.evaluateHandle((files) => {
    const data = new DataTransfer();
    for (const name of files) data.items.add(new File(["geheim"], name));
    return data;
  }, files);
  await page.dispatchEvent("#stage", "drop", { dataTransfer: data });
};

export const lost = (page: Page, text: string) => page.locator("#uploads").getByText(text).waitFor();
export const ONE = "1 Datei wurde nicht hochgeladen, weil ihr Konto hier abgemeldet wurde.";
export const TWO = "2 Dateien wurden nicht hochgeladen, weil ihr Konto hier abgemeldet wurde.";
