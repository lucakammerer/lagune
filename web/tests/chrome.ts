// What the tests of the app in Chrome share: the app as its users have it, in front of a server that
// answers like the real one. They write pictures to web/shots. Each of their files has its own browser, so
// that they can run at the same time.

import assert from "node:assert/strict";
import { mkdirSync } from "node:fs";
import { after, before, type TestContext } from "node:test";
import { type Browser, type BrowserContextOptions, chromium, type Page } from "playwright-core";
import { PDF, PNG } from "./samples.ts";
import { newId, PASSWORD, ROOT, type Server, start } from "./server.ts";

export const SHOTS = new URL("../shots/", import.meta.url).pathname;
export const EVIL = `<img src=x onerror="document.title='attacked'">.txt`;

let browser: Browser;

before(async () => {
  mkdirSync(SHOTS, { recursive: true });
  browser = await chromium.launch({ channel: "chrome", headless: true });
});

after(() => browser.close());

export interface App {
  page: Page;
  server: Server;
  /** Of what `fill` has put there. */
  ids: Record<string, string>;
  /** Has to be empty at the end. Also what the policy refused, because the app needs nothing of it. */
  errors: string[];
}

export const text = (text: string) => Buffer.from(text);

/** Everything that the views need. The ids are by path. */
export function fill(server: Server): Record<string, string> {
  const ids: Record<string, string> = { "": ROOT };
  const put = (path: string, bytes?: Buffer) => {
    const at = path.lastIndexOf("/");
    const id = ids[path] ?? newId();
    ids[path] = id;
    const parent = ids[path.slice(0, Math.max(0, at))] ?? ROOT;
    server.ada.put("MacBook Pro", { id, parent, name: path.slice(at + 1), bytes });
  };
  for (const folder of ["Studium", "Fotos", "Leer"]) put(folder);
  for (const folder of ["Lineare Algebra", "Rechnerarchitektur", "Übungsblätter"]) {
    put(`Studium/${folder}`);
    for (let sheet = 1; sheet < 4; sheet += 1) put(`Studium/${folder}/Blatt ${sheet}.pdf`, Buffer.from(PDF));
  }
  put("Studium/Mitschrift Woche 9.md", text("# Woche 9\n"));
  put("Studium/Mitschrift Woche 9.md", text("# Woche 9\n\nEin **Eigenvektor** behält seine Richtung.\n"));
  put("Studium/Zusammenfassung.pdf", Buffer.from(PDF));
  put("Studium/Tafelbild.png", Buffer.from(PNG));
  put("Studium/Noten.csv", text("Fach;Note\nAnalysis;1,3\n"));
  put("Alt.txt", text("alt"));
  server.ada.delete("MacBook Pro", ids["Alt.txt"] ?? "");
  const now = Math.floor(Date.now() / 1000);
  server.devices = [{ name: "MacBook Pro", seen: now - 40, current: true }];
  return ids;
}

/** A window of its own. Whatever breaks or is refused in it is an error at the end of the test. */
export async function visit(t: TestContext, options: BrowserContextOptions = {}): Promise<{ page: Page; errors: string[] }> {
  const viewport = { width: 1440, height: 900 };
  const context = await browser.newContext({
    // The app speaks German all the same.
    locale: "en-US",
    timezoneId: "Europe/Berlin",
    viewport,
    ...options,
  });
  const page = await context.newPage();
  page.setDefaultTimeout(5000);
  const errors: string[] = [];
  page.on("pageerror", (error) => errors.push(String(error)));
  page.on("console", (message) => {
    if (/Content Security Policy|Trusted/.test(message.text())) errors.push(message.text());
  });
  // Otherwise Chrome may open its real window before it hears that a test waits for it.
  page.on("filechooser", () => {});
  t.after(async () => {
    await context.close();
    assert.deepEqual(errors, []);
  });
  return { page, errors };
}

export async function open(t: TestContext, options: BrowserContextOptions = {}, hash = ""): Promise<App> {
  const server = await start();
  t.after(() => server.close());
  const ids = fill(server);
  const { page, errors } = await visit(t, options);
  await page.goto(`${server.url}/app${hash && `#${ids[hash]}`}`);
  return { page, server, ids, errors };
}

export async function signIn(page: Page, name = "ada"): Promise<void> {
  await page.getByLabel("Name").fill(name);
  await page.getByLabel(/Passwor[dt]/).fill(PASSWORD);
  await page.getByRole("button", { name: /Anmelden|Sign in/ }).click();
  await page.locator("#heading").waitFor();
}

export async function signOut(page: Page): Promise<void> {
  await page.getByRole("button", { name: "Einstellungen" }).click();
  await page.getByRole("button", { name: "Abmelden" }).click();
  await page.getByRole("heading", { name: "Anmelden" }).waitFor();
}

/** Signed in, in the folder with this path. */
export async function openIn(t: TestContext, path = "", options: BrowserContextOptions = {}): Promise<App> {
  const app = await open(t, options, path);
  await signIn(app.page);
  return app;
}

export const heading = (page: Page, name: string) => page.getByRole("heading", { level: 1, name, exact: true });
export const row = (page: Page, name: string) => page.locator("tr, .g3 > li").filter({ hasText: name });
export const file = (page: Page, name: string | RegExp) =>
  page.locator("#view").getByRole("link", { name, exact: true });

/** Opens the menu of a row, and presses what stands in it. */
export async function choose(page: Page, name: string, action: string): Promise<void> {
  await row(page, name).getByRole("button", { name: /^Aktionen/ }).click();
  await page.getByRole("menuitem", { name: action, exact: true }).click();
}

/** Names are isolated from the text around them by characters that nobody sees. */
export const said = (page: Page, text: string) =>
  page.waitForFunction(
    (text) => document.getElementById("said")?.textContent?.replace(/[\u2068\u2069]/g, "").includes(text),
    text,
  );

export async function pick(page: Page, ...files: [string, string][]): Promise<void> {
  const [chooser] = await Promise.all([
    page.waitForEvent("filechooser"),
    page.getByRole("button", { name: "Hochladen", exact: true }).click(),
  ]);
  const chosen = files.map(([name, body]) => ({ name, mimeType: "text/plain", buffer: text(body) }));
  await chooser.setFiles(chosen);
}

export const names = (server: Server, parent = ROOT) =>
  [...server.ada.tree.values()].filter((node) => node.parent === parent).map(({ name }) => name).sort();

export const focused = (page: Page) =>
  page.evaluate(() => document.activeElement?.getAttribute("aria-label") ?? document.activeElement?.textContent);

/** Presses Tab until something with this role and name has the focus, and it can be seen there. */
export async function tabTo(page: Page, role: "button" | "link" | "textbox", name: string | RegExp): Promise<void> {
  const target = page.getByRole(role, { name, exact: true }).first();
  for (let presses = 0; presses < 60; presses += 1) {
    if (await target.evaluate((element) => element === document.activeElement).catch(() => false)) {
      const outline = await target.evaluate((element) => getComputedStyle(element).outlineStyle);
      assert.equal(outline, "solid", `nobody sees that ${name} has the focus`);
      return;
    }
    await page.keyboard.press("Tab");
  }
  assert.fail(`the keyboard does not reach ${name}`);
}
