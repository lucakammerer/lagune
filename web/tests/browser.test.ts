// The app in the Google Chrome of this computer, with a profile of its own that is gone afterwards.

import assert from "node:assert/strict";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { after, before, test, type TestContext } from "node:test";
import { chromium, type Browser, type Page } from "playwright-core";
import { type StandIn, standIn } from "./stand-in.ts";

const PASSWORD = "Ä password";
const EVIL = `<img src=x onerror="document.title='attacked'">.txt`;
const EVIL_FOLDER = `"><img src=x onerror="document.title='attacked'">`;
const NEW = `neu "ä" 😀.txt`;

let browser: Browser;

before(async () => {
  browser = await chromium.launch({ channel: "chrome", headless: true });
});

after(() => browser.close());

interface App {
  page: Page;
  server: StandIn;
}

async function open(t: TestContext): Promise<App> {
  const server = await standIn();
  const context = await browser.newContext({ locale: "en" });
  const page = await context.newPage();
  page.setDefaultTimeout(5000);
  // The ids that were recorded.
  await page.addInitScript(() => {
    let next = 1;
    crypto.getRandomValues = (bytes) => {
      if (bytes instanceof Uint8Array) bytes.fill(next++);
      return bytes;
    };
  });
  const errors: string[] = [];
  page.on("pageerror", (error) => errors.push(String(error)));
  t.after(async () => {
    await context.close();
    server.close();
    assert.deepEqual(errors, []);
    assert.deepEqual(server.unknown, []);
  });
  await page.goto(`http://localhost:${server.port}/`);
  return { page, server };
}

async function openLoggedIn(t: TestContext): Promise<App> {
  const app = await open(t);
  await app.page.getByLabel("Name").fill("ada");
  await app.page.getByLabel("Password").fill(PASSWORD);
  await app.page.getByRole("button", { name: "Sign in" }).click();
  await app.page.getByRole("heading", { name: "Files" }).waitFor();
  return app;
}

/** Presses Tab until the element with this role and name has the focus. */
async function tabTo(page: Page, role: "button" | "link" | "textbox", name: string): Promise<void> {
  const target = page.getByRole(role, { name, exact: true });
  for (let presses = 0; presses < 20; presses += 1) {
    if (await target.evaluate((element) => element === document.activeElement)) return;
    await page.keyboard.press("Tab");
  }
  assert.fail(`the keyboard does not reach ${name}`);
}

const focused = (page: Page) => page.evaluate(() => document.activeElement?.textContent);

test("everything works with the keyboard alone", async (t) => {
  const { page, server } = await open(t);
  const { keyboard } = page;
  await tabTo(page, "textbox", "Name");
  await keyboard.type("ada");
  await tabTo(page, "textbox", "Password");
  await keyboard.type("wrong");
  await keyboard.press("Enter");
  await page.getByRole("alert").getByText("The name or the password is wrong.").waitFor();

  await keyboard.press("ControlOrMeta+a");
  await keyboard.type(PASSWORD);
  await keyboard.press("Enter");
  await page.getByRole("heading", { name: "Files" }).waitFor();
  assert.equal(await focused(page), "Files");

  await tabTo(page, "link", "Documents");
  await keyboard.press("Enter");
  await page.getByRole("heading", { name: "Documents" }).waitFor();
  assert.equal(await focused(page), "Documents");

  await tabTo(page, "button", "hello.txt");
  await keyboard.press("Enter");
  await page.getByText("Hello, wörld!").waitFor();
  await tabTo(page, "link", "Download");
  const [download] = await Promise.all([page.waitForEvent("download"), keyboard.press("Enter")]);
  assert.equal(download.suggestedFilename(), "hello.txt");
  await keyboard.press("Escape");
  await page.getByRole("dialog").waitFor({ state: "hidden" });
  assert.equal(await focused(page), "hello.txt");

  await page.getByRole("link", { name: "Documents" }).focus();
  await tabTo(page, "button", "Upload files");
  const [chooser] = await Promise.all([
    page.waitForEvent("filechooser"),
    keyboard.press("Enter"),
  ]);
  // The second one has the name of the first, which must stay as it is.
  await chooser.setFiles(
    ["first\n", "second\n"].map((text) => ({
      name: NEW,
      mimeType: "text/plain",
      buffer: Buffer.from(text),
    })),
  );
  const status = page.getByRole("status");
  await status.getByText("1 file uploaded.").waitFor();
  await status.getByText("was not uploaded: there is something with this name already").waitFor();
  assert.equal(await page.evaluate(() => document.activeElement?.id), "upload");
  await tabTo(page, "button", NEW);
  await keyboard.press("Enter");
  await page.getByRole("dialog").getByText("first").waitFor();
  await keyboard.press("Escape");

  await tabTo(page, "button", "Sign out");
  await keyboard.press("Enter");
  await page.getByRole("heading", { name: "Sign in" }).waitFor();
  assert.ok(server.log.includes("POST /web/logout 200"));
  await page.reload();
  await page.getByRole("heading", { name: "Sign in" }).waitFor();
});

test("a screen reader finds a role and a name for everything", async (t) => {
  const { page } = await open(t);
  await page.getByRole("heading", { name: "Sign in" }).waitFor();
  const snapshot = () => page.locator("body").ariaSnapshot();
  assert.equal(
    await snapshot(),
    `- main:
  - heading "Sign in" [level=1]
  - text: Name
  - textbox "Name" [required]
  - text: Password
  - textbox "Password" [required]
  - alert
  - button "Sign in"
- status`,
  );
  assert.equal(await page.evaluate(() => document.activeElement?.id), "login-name");
  await page.getByLabel("Name").fill("ada");
  await page.getByLabel("Password").fill(PASSWORD);
  await page.getByRole("button", { name: "Sign in" }).click();
  await page.getByRole("link", { name: "Documents" }).click();
  await page.getByRole("heading", { name: "Documents" }).waitFor();
  assert.equal(await page.title(), "Documents – Cloud");
  assert.equal(
    await snapshot(),
    `- banner:
  - navigation "Path":
    - list:
      - listitem:
        - link "Files":
          - /url: "#00000000000000000000000000000000"
      - listitem:
        - link "Documents":
          - /url: "#00000000000000000000000000000001"
  - button "Sign out"
- main:
  - heading "Documents" [level=1]
  - button "Upload files"
  - list "Documents":
    - listitem:
      - button "hello.txt"
- status`,
  );
  await page.getByRole("button", { name: "hello.txt" }).click();
  await page.getByText("Hello, wörld!").waitFor();
  assert.match(
    await snapshot(),
    /- dialog "hello.txt":\n  - heading "hello.txt" \[level=2\]\n  - link "Download".*\n.*\n  - button "Close"\n  - status\n  - region "Content": Hello, wörld!/,
  );
});

test("names are text, whatever is in them", async (t) => {
  const { page } = await openLoggedIn(t);
  await page.getByRole("button", { name: EVIL, exact: true }).click();
  const dialog = page.getByRole("dialog", { name: EVIL });
  await dialog.getByText("harmless").waitFor();
  await dialog.getByRole("button", { name: "Close" }).click();
  await page.getByRole("link", { name: EVIL_FOLDER, exact: true }).click();
  await page.getByRole("heading", { name: EVIL_FOLDER, exact: true }).waitFor();
  await page.getByText("This folder is empty.").waitFor();
  assert.equal(await page.locator("img:not(#preview-image)").count(), 0);
  assert.equal(await page.title(), `${EVIL_FOLDER} – Cloud`);

  // The end of this name is .exe, but it would look like exe.png.
  await page.goBack();
  await page.getByRole("button", { name: "invoice\ufffdgnp.exe" }).click();
  await page.getByText("There is no preview for this kind of file.").waitFor();
});

test("files of others run no scripts in the app", async (t) => {
  const { page, server } = await openLoggedIn(t);
  for (const [name, shown] of [
    ["page.html", "<script>document.title"],
    ["drawing.svg", "<svg xmlns"],
    ["fake.png", "This file is not an image, or it is damaged."],
  ] as const) {
    await page.getByRole("button", { name }).click();
    await page.getByRole("dialog").getByText(shown).waitFor();
    await page.getByRole("button", { name: "Close" }).click();
  }
  await page.getByRole("button", { name: "blue.png" }).click();
  const image = page.getByRole("img", { name: "blue.png" });
  await image.waitFor();
  assert.equal(await image.evaluate((image: HTMLImageElement) => image.naturalWidth), 8);

  // Not even if the address of the file is opened.
  const url = page.url();
  const [download] = await Promise.all([
    page.waitForEvent("download"),
    page.evaluate(() => {
      location.href = `/web/file/${"6".padStart(32, "0")}`;
    }),
  ]);
  await download.cancel();
  assert.equal(page.url(), url);
  assert.equal(await page.title(), "Files – Cloud");
  assert.ok(!server.log.some((line) => line.startsWith("POST /web/logout")));
});

/** Should there be a mistake in the app, this is what still protects it. */
test("the browser itself refuses scripts and hides the token", async (t) => {
  const { page } = await openLoggedIn(t);
  assert.equal(await page.evaluate(() => document.cookie), "");
  assert.deepEqual(await page.evaluate(() => [localStorage.length, sessionStorage.length]), [0, 0]);
  const [cookie, ...others] = await page.context().cookies();
  assert.deepEqual(others, []);
  assert.partialDeepStrictEqual(cookie, { httpOnly: true, secure: true, sameSite: "Strict" });

  const refused = await page.evaluate(async () => {
    const blocked: string[] = [];
    document.addEventListener("securitypolicyviolation", (event) =>
      blocked.push(event.effectiveDirective),
    );
    try {
      document.body.innerHTML = "<b>name</b>";
    } catch {
      blocked.push("innerHTML");
    }
    const button = document.createElement("button");
    try {
      button.setAttribute("onclick", "document.title = 'attacked'");
      button.click();
    } catch {
      blocked.push("onclick");
    }
    await fetch("http://127.0.0.1:1/").catch(() => blocked.push("fetch"));
    await new Promise((resolve) => setTimeout(resolve, 100));
    return blocked;
  });
  for (const what of ["innerHTML", "connect-src", "fetch"]) {
    assert.ok(refused.includes(what), `${what} is missing in ${refused}`);
  }
  assert.equal(await page.title(), "Files – Cloud");
});

test("a page of somebody else can do nothing with the login", async (t) => {
  const { page, server } = await openLoggedIn(t);
  const other = createServer((_, response) => {
    response.setHeader("content-type", "text/html").end("<title>other</title>");
  });
  await new Promise<void>((resolve) => other.listen(0, "127.0.0.1", resolve));
  t.after(() => {
    other.close();
    other.closeAllConnections();
  });
  const attacker = await page.context().newPage();
  await attacker.goto(`http://127.0.0.1:${(other.address() as AddressInfo).port}/`);
  const read = await attacker.evaluate(async (app) => {
    const folder = `${app}/web/folder/${"0".repeat(32)}`;
    const answer = fetch(folder, { credentials: "include" }).then(
      () => "read",
      () => "refused",
    );
    // Needs no permission to be sent, but the browser does not say what the answer was.
    const logout = { method: "POST", mode: "no-cors", credentials: "include" } as const;
    await fetch(`${app}/web/logout`, logout).catch(() => {});
    return answer;
  }, `http://localhost:${server.port}`);
  assert.equal(read, "refused");
  assert.ok(server.log.includes("POST /web/logout 403"));
  assert.ok(server.log.includes(`GET /web/folder/${"0".repeat(32)} 403`));
  await page.reload();
  await page.getByRole("heading", { name: "Files" }).waitFor();
});

test("who is not logged in any more gets the login", async (t) => {
  const { page, server } = await openLoggedIn(t);
  server.revoke();
  await page.getByRole("link", { name: "Files" }).click();
  await page.reload();
  await page.getByRole("heading", { name: "Sign in" }).waitFor();
  assert.equal(await page.getByRole("button", { name: "page.html" }).count(), 0);
});

test("the app fits on a phone, light and dark", async (t) => {
  const { page } = await openLoggedIn(t);
  await page.setViewportSize({ width: 320, height: 640 });
  const pictures = process.env["PICTURES"];
  const backgrounds = new Set<string>();
  for (const colorScheme of ["light", "dark"] as const) {
    await page.emulateMedia({ colorScheme });
    const [width, background] = await page.evaluate(() => [
      document.documentElement.scrollWidth,
      getComputedStyle(document.documentElement).backgroundColor,
    ]);
    assert.equal(width, 320);
    backgrounds.add(String(background));
    if (pictures) await page.screenshot({ path: `${pictures}/phone-${colorScheme}.png` });
  }
  assert.equal(backgrounds.size, 2);
  if (!pictures) return;
  await page.setViewportSize({ width: 1000, height: 640 });
  await page.screenshot({ path: `${pictures}/wide-dark.png` });
  await page.emulateMedia({ colorScheme: "light" });
  await page.getByRole("button", { name: "page.html" }).click();
  await page.getByText("<script>").waitFor();
  await page.screenshot({ path: `${pictures}/preview.png` });
  await page.getByRole("button", { name: "Close" }).click();
  await page.getByRole("button", { name: "Sign out" }).click();
  await page.getByRole("heading", { name: "Sign in" }).waitFor();
  await page.screenshot({ path: `${pictures}/login.png` });
});
