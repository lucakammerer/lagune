// What people do with the app, once from the beginning to the end: with a mouse or a finger, and with the
// keyboard alone. In front of our server and of the real one.

import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { test } from "node:test";
import type { BrowserContextOptions, Locator, Page } from "playwright-core";
import {
  dialogs, field, file, heading, look, menuOf, open, openIn, row, said, SHOTS, still, tabTo, text, undo, VIEW,
} from "./chrome.ts";

type Role = "button" | "link" | "menuitemradio" | "option";

/** How somebody presses something. */
export interface Hand {
  press(role: Role, name: string | RegExp): Promise<void>;
  /** The menu of a row. */
  menu(name: string, action: string): Promise<void>;
  move(name: string, folder: string): Promise<void>;
  takeBack(): Promise<void>;
  close(): Promise<void>;
}

const isPhone = (page: Page) => (page.viewportSize()?.width ?? 0) < 800;

/** For whoever does not drag it. */
async function moveInDialog({ press, menu }: Pick<Hand, "press" | "menu">, page: Page, name: string, folder: string): Promise<void> {
  await menu(name, "Verschieben");
  await dialogs(page).getByText("Hier liegt es schon.").waitFor();
  await press("button", folder);
  await dialogs(page).getByText("Hier sind keine weiteren Ordner.").waitFor();
  await press("button", "Hierher verschieben");
}

/** What is open covers the rest. */
const within = async (page: Page): Promise<Locator> => {
  const open = dialogs(page);
  return (await open.count()) > 0 ? open.last() : page.locator("body");
};

export function mouse(page: Page): Hand {
  const press = async (role: Role, name: string | RegExp) => {
    const one = (await within(page)).getByRole(role, { name, exact: true }).filter({ visible: true });
    await one.first().click();
  };
  const menu = async (name: string, action: string) => {
    await menuOf(page, name).click();
    await dialogs(page).getByRole("menuitem", { name: action, exact: true }).click();
  };
  return {
    press,
    menu,
    // A finger scrolls instead.
    move: (name, folder) =>
      isPhone(page) ? moveInDialog({ press, menu }, page, name, folder) : file(page, name).dragTo(row(page, folder)),
    takeBack: () => undo(page).click(),
    close: () => press("button", "Schließen"),
  };
}

/** Nobody touches the mouse. */
export function keyboard(page: Page): Hand {
  const { keyboard } = page;
  /** With the arrows, until it is the one. */
  const step = async (action: string) => {
    for (let presses = 0; presses < 12; presses += 1) {
      if ((await page.evaluate(() => document.activeElement?.textContent)) === action) return keyboard.press("Enter");
      await keyboard.press("ArrowDown");
    }
    assert.fail(`the arrows do not reach ${action}`);
  };
  const press = async (role: Role, name: string | RegExp) => {
    if (role === "menuitemradio") {
      // Whoever presses Enter twice in a moment means one thing.
      await page.waitForTimeout(600);
      await step(String(name));
      return page.waitForTimeout(600);
    }
    if (role !== "option") await tabTo(page, role, name);
    await keyboard.press("Enter");
  };
  const menu = async (name: string, action: string) => {
    await page.waitForTimeout(600);
    await tabTo(page, "button", new RegExp(`^Mehr zu .${name.replaceAll(".", "\\.")}`));
    await keyboard.press("Enter");
    await dialogs(page).getByRole("menuitem", { name: action, exact: true }).waitFor();
    await step(action);
  };
  return {
    press,
    menu,
    move: (name, folder) => moveInDialog({ press, menu }, page, name, folder),
    takeBack: () => keyboard.press("ControlOrMeta+z"),
    close: () => keyboard.press("Escape"),
  };
}

/**
 * Every main task, one after the other. `Studium` is there, and `see` can look at what is on the screen.
 * `name` is for the file, and nothing else is called like that.
 */
export async function doAll(page: Page, hand: Hand, see: (what: string) => Promise<void> = async () => {}, name = "Probe"): Promise<void> {
  const { press, menu } = hand;
  const type = async (name: string) => {
    await field(page).waitFor();
    await page.keyboard.press("ControlOrMeta+a");
    await page.keyboard.type(name);
    await page.keyboard.press("Enter");
  };
  const send = async (name: string, body: string) => {
    const [chooser] = await Promise.all([page.waitForEvent("filechooser"), press("button", "Hochladen")]);
    await chooser.setFiles([{ name, mimeType: "text/plain", buffer: text(body) }]);
  };
  const gone = () => dialogs(page).waitFor({ state: "detached" });

  await press("link", "Studium");
  await heading(page, "Studium").waitFor();
  await see("folder");
  await press("button", "Neuer Ordner");
  await type("Klausuren");
  await said(page, "Klausuren ist angelegt.");

  await send("Klausur.txt", "eins");
  await file(page, "Klausur.txt").waitFor();
  await said(page, "1 Datei hochgeladen.");
  await send("Klausur.txt", "zwei");
  await dialogs(page).locator("button:enabled", { hasText: "Neue Version" }).waitFor();
  await see("question");
  // It still says the same of the first one.
  await page.evaluate(() => document.getElementById("said")?.replaceChildren());
  await press("button", "Neue Version");
  await gone();
  await said(page, "1 Datei hochgeladen.");

  await menu("Klausur.txt", "Umbenennen");
  await type(`${name}.txt`);
  await said(page, `Umbenannt in ${name}.txt.`);
  await hand.move(`${name}.txt`, "Klausuren");
  await said(page, `${name}.txt liegt jetzt in Klausuren.`);
  await file(page, `${name}.txt`).waitFor({ state: "detached" });

  await press("link", "Klausuren");
  await heading(page, "Klausuren").waitFor();
  // The file is where the folder was. A second press there in the same moment would not count.
  await page.waitForTimeout(600);
  await press("link", `${name}.txt`);
  const window = look(page, `${name}.txt`);
  await window.locator(".sheet").getByText("zwei").waitFor();
  const versions = window.locator(".vl button, .vs button, button[aria-pressed]");
  await versions.nth(1).waitFor();
  assert.equal(await versions.count(), 2);
  await see("file");
  await press("button", (await versions.nth(1).textContent()) ?? "");
  await window.locator(".sheet").getByText("eins").waitFor();
  await press("button", "Diese Version zurückholen");
  await said(page, "ist wieder aktuell.");
  await window.locator(".sheet").getByText("eins").waitFor();
  await versions.nth(2).waitFor();
  await hand.close();
  await gone();

  const [download] = await Promise.all([page.waitForEvent("download"), menu(`${name}.txt`, "Herunterladen")]);
  assert.equal(download.suggestedFilename(), `${name}.txt`);
  assert.equal(await readFile(await download.path(), "utf8"), "eins");

  await menu(`${name}.txt`, "In den Papierkorb");
  await said(page, `${name}.txt liegt im Papierkorb.`);
  await file(page, `${name}.txt`).waitFor({ state: "detached" });
  await hand.takeBack();
  await file(page, `${name}.txt`).waitFor();
  await menu(`${name}.txt`, "In den Papierkorb");
  await page.getByText("Noch keine Dateien").waitFor();
  await press("link", "Papierkorb");
  await heading(page, "Papierkorb").waitFor();
  await row(page, `${name}.txt`).waitFor();
  await see("trash");
  await press("button", new RegExp(`^.?${name}\\.txt.? zurücklegen$`));
  await said(page, `${name}.txt liegt wieder am alten Platz.`);
  await press("link", "Zuletzt");
  await heading(page, "Zuletzt").waitFor();
  await row(page, `${name}.txt`).getByText(isPhone(page) ? "· Klausuren" : "Klausuren", { exact: !isPhone(page) }).waitFor();
  await see("recent");

  await press("button", "Suchen");
  await page.keyboard.type(name.toLowerCase());
  await dialogs(page).getByText("Zuletzt", { exact: true }).waitFor({ state: "detached" });
  await page.getByRole("option", { name: new RegExp(`${name}\\.txt`) }).waitFor();
  await see("search");
  await press("option", new RegExp(`${name}\\.txt`));
  await window.locator(".sheet").getByText("eins").waitFor();
  await heading(page, "Klausuren").waitFor();
  await hand.close();
  await gone();
  // The way up is the line above.
  await press("link", "Studium");
  await heading(page, "Studium").waitFor();

  // A folder goes with all that is in it, and comes back with it.
  await menu("Klausuren", "In den Papierkorb");
  await said(page, "Klausuren liegt im Papierkorb.");
  await file(page, "Klausuren").waitFor({ state: "detached" });
  await hand.takeBack();
  await said(page, "Klausuren liegt wieder am alten Platz.");
  await row(page, "Klausuren").getByText("1 Datei").waitFor({ state: isPhone(page) ? "attached" : "visible" });

  const first = page.locator(`${VIEW} .fs .f .go`).first();
  if (isPhone(page)) {
    await press("button", "Ansicht und Sortierung");
    await press("menuitemradio", "Kacheln");
  } else await press("button", "Kacheln");
  await page.locator(`${VIEW} .fs.g`).waitFor();
  await see("tiles");
  if (isPhone(page)) {
    await press("button", "Ansicht und Sortierung");
    await press("menuitemradio", "Liste");
    await page.locator(`${VIEW} .fs:not(.g)`).waitFor();
    await press("button", "Ansicht und Sortierung");
    await press("menuitemradio", "Größe");
  } else {
    await press("button", "Liste");
    await press("button", "Größe");
  }
  await first.waitFor();
  await see("sorted");

  await press("button", "Einstellungen");
  await dialogs(page).getByText("dieser Browser").waitFor();
  await see("settings");
  await press("button", "Abmelden");
  await heading(page, "Anmelden").waitFor();
}

/** In both colours, with a picture of each step. */
export function testAll(name: string, options: BrowserContextOptions, hand: (page: Page) => Hand): void {
  for (const colorScheme of ["light", "dark"] as const) {
    test(`every main task works: ${name}, ${colorScheme}`, async (t) => {
      const { page } = await openIn(t, "", { ...options, colorScheme });
      await doAll(page, hand(page), async (what) => {
        await still(page);
        await page.screenshot({ path: `${SHOTS}${name.replace(", ", "-")}-${colorScheme}-${what}.png` });
      });
    });
  }
}
