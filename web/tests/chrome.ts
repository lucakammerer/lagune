// What the tests of the app in Chrome share: the app as its users have it, in front of a server that
// answers like the real one. They write pictures to web/shots. Each of their files has its own browser, so
// that they can run at the same time.

import assert from "node:assert/strict";
import { mkdirSync } from "node:fs";
import { after, before, type TestContext } from "node:test";
import { type Browser, type BrowserContextOptions, chromium, type Page, type Request } from "playwright-core";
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
  await page.goto(`${server.url}/${hash && `#${ids[hash]}`}`);
  return { page, server, ids, errors };
}

/** The demo as a visitor has it, who has never been there. */
export async function openDemo(t: TestContext, options: BrowserContextOptions = {}): Promise<App> {
  const server = await start({ isDemo: true });
  t.after(() => server.close());
  const ids = fill(server);
  const { page, errors } = await visit(t, options);
  await page.goto(`${server.url}/demo/`);
  await heading(page, "Dateien").waitFor();
  return { page, server, ids, errors };
}

/**
 * Does `act`, after which the app begins, and waits for what it loads ahead as soon as it has nothing to do.
 * On a slow computer that could come in the middle of the test, and then the app would learn from it what
 * the test has just done on the server.
 */
export async function begins(page: Page, act: () => Promise<unknown>): Promise<void> {
  const asked = new Set<Request>();
  const add = (request: Request) => void asked.add(request);
  page.on("request", add);
  await Promise.all([page.waitForRequest("**/web/recent"), act()]);
  page.off("request", add);
  await Promise.all([...asked].map((request) => request.response()));
}

export async function signIn(page: Page, name = "ada"): Promise<void> {
  await page.getByLabel("Name").fill(name);
  await page.getByLabel(/Passwor[dt]/).fill(PASSWORD);
  await page.getByRole("button", { name: /Anmelden|Sign in/ }).click();
  await page.locator(`${VIEW} h1`).waitFor();
}

export async function signOut(page: Page): Promise<void> {
  await openSettings(page);
  await dialogs(page).getByRole("button", { name: "Abmelden", exact: true }).click();
  await page.getByRole("heading", { name: "Anmelden" }).waitFor();
}

/** Signed in, in the folder with this path. */
export async function openIn(t: TestContext, path = "", options: BrowserContextOptions = {}): Promise<App> {
  const app = await open(t, options, path);
  await begins(app.page, () => signIn(app.page));
  return app;
}

/** For a finger. */
export const PHONE = { viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true };

/** Without those that are just leaving. */
export const VIEW = "#stage > .view:not(.gone)";

/** At the side, or above on a phone. */
export const openSettings = (page: Page) =>
  page.getByRole("button", { name: "Einstellungen" }).filter({ visible: true }).click();

export const heading = (page: Page, name: string) =>
  page.locator(`${VIEW} h1, #login h1`).and(page.getByRole("heading", { level: 1, name, exact: true }));
export const row = (page: Page, name: string) => page.locator(`${VIEW} .fs .f`).filter({ hasText: name });
export const file = (page: Page, name: string | RegExp) =>
  page.locator(VIEW).getByRole("link", { name, exact: true });
export const menuOf = (page: Page, name: string) => row(page, name).getByRole("button", { name: /^(Mehr zu|More about)/ });

/** Opens the menu of a row, and presses what stands in it. */
export async function choose(page: Page, name: string, action: string): Promise<void> {
  await menuOf(page, name).click();
  await item(page, action).click();
}

/** What is open above the rest. The one before it may still be seen to leave. */
export const dialogs = (page: Page) => page.locator("dialog[open]");
export const item = (page: Page, name: string) =>
  dialogs(page).getByRole("menuitem", { name, exact: true });

/** A file in its window. */
export const look = (page: Page, name: string) => dialogs(page).and(page.getByRole("dialog", { name, exact: true }));
/** The line that takes back what was done. */
export const undo = (page: Page) => page.locator(".toast:not(.gone)").getByRole("button", { name: "Rückgängig" });
/** The place where a name is typed, in the list itself. */
export const field = (page: Page) => page.locator(VIEW).getByRole("textbox", { name: "Name" });

/** Until nothing moves any more. */
export const still = (page: Page) =>
  page.waitForFunction(() => document.getAnimations().every(({ playState }) => playState !== "running"));

/** Names are isolated from the text around them by characters that nobody sees. */
export const said = (page: Page, text: string, timeout = 5000) =>
  page.waitForFunction(
    (text) => document.getElementById("said")?.textContent?.replace(/[\u2068\u2069]/g, "").includes(text),
    text,
    { timeout },
  );

/** All that is said now, to those who see it and to those who hear it. */
export const spoken = async (page: Page) =>
  (await page.locator("#said, .toast:not(.gone)").allTextContents()).join(" | ").replace(/[\u2068\u2069]/g, "");

/** Something waits for it until it is opened. */
export function gate(): { wait: Promise<void>; open: () => void } {
  let open = () => {};
  const wait = new Promise<void>((resolve) => (open = resolve));
  return { wait, open };
}

export async function pick(page: Page, ...files: [string, string | Uint8Array][]): Promise<void> {
  const [chooser] = await Promise.all([
    page.waitForEvent("filechooser"),
    page.getByRole("button", { name: "Hochladen", exact: true }).click(),
  ]);
  const chosen = files.map(([name, body]) => ({ name, mimeType: "text/plain", buffer: typeof body === "string" ? text(body) : Buffer.from(body) }));
  await chooser.setFiles(chosen);
}

export const names = (server: Server, parent = ROOT) =>
  [...server.ada.tree.values()].filter((node) => node.parent === parent).map(({ name }) => name).sort();

export const focused = (page: Page) =>
  page.evaluate(() => document.activeElement?.getAttribute("aria-label") ?? document.activeElement?.textContent);

/** Presses Tab until something with this role and name has the focus, and it can be seen there. */
export async function tabTo(page: Page, role: "button" | "link" | "textbox", name: string | RegExp): Promise<void> {
  // Behind a window that is open, nothing can have it.
  const all = page.getByRole(role, { name, exact: true }).filter({ visible: true });
  await all.first().waitFor();
  const isThere = (elements: Element[]) => elements.some((element) => element === document.activeElement);
  for (let presses = 0; presses < 80; presses += 1) {
    if (await all.evaluateAll(isThere)) {
      const outline = await page.evaluate(() => {
        // The whole row of a file is marked, and not only its name.
        const at = document.activeElement?.closest(".f:has(.go:focus)") ?? document.activeElement;
        return at && getComputedStyle(at).outlineStyle;
      });
      assert.equal(outline, "solid", `nobody sees that ${name} has the focus`);
      return;
    }
    await page.keyboard.press("Tab");
  }
  assert.fail(`the keyboard does not reach ${name}`);
}
