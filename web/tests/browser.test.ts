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
  /** Has to be empty at the end. Also what the policy refused, because the app needs nothing of it. */
  errors: string[];
  server: StandIn;
}

async function open(t: TestContext): Promise<App> {
  const server = await standIn();
  const context = await browser.newContext({ locale: "en", timezoneId: "Europe/Berlin" });
  const page = await context.newPage();
  page.setDefaultTimeout(5000);
  // The time and the ids that were recorded.
  await page.clock.setFixedTime("2026-12-25T20:40:00Z");
  await page.addInitScript(() => {
    let next = 1;
    crypto.getRandomValues = (bytes) => {
      if (bytes instanceof Uint8Array) bytes.fill(next++);
      return bytes;
    };
  });
  const errors: string[] = [];
  page.on("pageerror", (error) => errors.push(String(error)));
  page.on("console", (message) => {
    if (/Content Security Policy|Trusted/.test(message.text())) errors.push(message.text());
  });
  t.after(async () => {
    await context.close();
    server.close();
    assert.deepEqual(errors, []);
    assert.deepEqual(server.unknown, []);
  });
  await page.goto(`http://localhost:${server.port}/`);
  return { page, server, errors };
}

async function signIn(page: Page): Promise<void> {
  await page.getByLabel("Name").fill("ada");
  await page.getByLabel("Password").fill(PASSWORD);
  await page.getByRole("button", { name: "Sign in" }).click();
}

async function openLoggedIn(t: TestContext): Promise<App> {
  const app = await open(t);
  await signIn(app.page);
  await app.page.getByRole("heading", { name: "Files" }).waitFor();
  return app;
}

/** Presses Tab until the element with this role and name has the focus, and shows it. */
async function tabTo(page: Page, role: "button" | "link" | "textbox", name: string): Promise<void> {
  const target = page.getByRole(role, { name, exact: true });
  for (let presses = 0; presses < 20; presses += 1) {
    if (await target.evaluate((element) => element === document.activeElement)) {
      const outline = await target.evaluate((element) => getComputedStyle(element).outlineStyle);
      assert.equal(outline, "solid", `nobody sees that ${name} has the focus`);
      return;
    }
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
  const password = page.getByLabel("Password");
  assert.equal(await password.getAttribute("aria-invalid"), "true");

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
  await signIn(page);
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

test("no name looks like something else", async (t) => {
  const { page } = await openLoggedIn(t);
  await page.getByRole("link", { name: "Names" }).click();
  await page.getByRole("heading", { name: "Names" }).waitFor();
  const buttons = page.getByRole("listitem").getByRole("button");
  const all = await buttons.allTextContents();
  const nothing = "Name without visible characters";
  assert.equal(all.filter((name) => name === nothing).length, 2);
  const names = all.filter((name) => name !== nothing);
  const long = names.find((name) => name.startsWith("long")) ?? "";
  assert.ok(long.length < 260 && long.includes(" … ") && long.endsWith("long .exe"), long);
  assert.deepEqual(
    names.filter((name) => name !== long).sort(),
    [" a.txt", "a.txt", "a\ufffd.txt", "line\ufffdbreak.txt", "שלום.txt"].sort(),
  );
  // The space can be seen.
  const left = (name: string) =>
    buttons.nth(all.indexOf(name)).evaluate((button) => {
      const range = document.createRange();
      const text = button.firstChild as Text;
      range.setStart(text, text.data.indexOf("a"));
      range.setEnd(text, text.data.indexOf("a") + 1);
      return range.getBoundingClientRect().left;
    });
  assert.ok((await left(" a.txt")) > (await left("a.txt")));
  await page.setViewportSize({ width: 320, height: 640 });
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), 320);
  await buttons.nth(all.indexOf(long)).click();
  await page.getByRole("dialog", { name: long }).getByText("harmless").waitFor();
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), 320);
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
  const { page, errors } = await openLoggedIn(t);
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
  for (const what of ["innerHTML", "script-src-attr", "connect-src", "fetch"]) {
    assert.ok(refused.includes(what), `${what} is missing in ${refused}`);
  }
  assert.ok(errors.length > 0, "the other tests would not notice a violation either");
  errors.length = 0;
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

  // Nor can it show the app in its own page, to make somebody click there, or keep hold of its window.
  await attacker.evaluate((app) => {
    const frame = document.createElement("iframe");
    frame.src = app;
    document.body.append(frame);
    return new Promise((resolve) => frame.addEventListener("load", resolve));
  }, `http://localhost:${server.port}/`);
  assert.equal(await attacker.frameLocator("iframe").locator("#login-form").count(), 0);
  const [popup] = await Promise.all([
    attacker.waitForEvent("popup"),
    attacker.evaluate((app) => {
      Object.assign(window, { popup: window.open(app) });
    }, `http://localhost:${server.port}/`),
  ]);
  await popup.getByRole("heading").waitFor();
  assert.equal(await attacker.evaluate("popup.closed"), true);
});

const LOST = "You were signed out. Please sign in again.";

/** The login, and nothing of what was there before. */
async function isSignedOut(page: Page): Promise<void> {
  await page.getByRole("heading", { name: "Sign in" }).waitFor();
  await page.waitForFunction(() => !document.querySelector("#preview-name")?.textContent);
  assert.equal(await page.evaluate(() => document.activeElement?.id), "login-name");
  assert.doesNotMatch(await page.locator("body").innerHTML(), /Documents|hello|wörld|page\.html/);
}

test("signing out leaves nothing in the page", async (t) => {
  const { page } = await openLoggedIn(t);
  await page.getByRole("link", { name: "Documents" }).click();
  await page.getByRole("button", { name: "hello.txt" }).click();
  await page.getByText("Hello, wörld!").waitFor();
  await page.getByRole("button", { name: "Close" }).click();
  await page.getByRole("button", { name: "Sign out" }).click();
  await isSignedOut(page);
  assert.equal(await page.getByRole("status").textContent(), "");
  await page.goBack();
  await isSignedOut(page);
});

/** Lets no answer for this address through until the returned function is called. */
function hold(server: StandIn, url: string): () => void {
  let release = () => {};
  server.hold = { url, until: new Promise((resolve) => (release = resolve)) };
  return () => release();
}

test("an answer that comes after signing out shows nothing", async (t) => {
  const { page, server } = await openLoggedIn(t);
  const url = `/web/folder/${"1".padStart(32, "0")}`;
  const release = hold(server, url);
  await page.getByRole("link", { name: "Documents" }).click();
  while (!server.log.includes(`GET ${url} 200`)) await page.waitForTimeout(20);
  await page.getByRole("button", { name: "Sign out" }).click();
  await isSignedOut(page);
  release();
  await page.waitForTimeout(300);
  await isSignedOut(page);
});

test("an upload goes into the folder that is shown, not into the next one", async (t) => {
  const { page, server } = await openLoggedIn(t);
  const url = `/web/folder/${"1".padStart(32, "0")}`;
  const release = hold(server, url);
  await page.getByRole("link", { name: "Documents" }).click();
  while (!server.log.includes(`GET ${url} 200`)) await page.waitForTimeout(20);
  const [chooser] = await Promise.all([
    page.waitForEvent("filechooser"),
    page.getByRole("button", { name: "Upload files" }).click(),
  ]);
  const buffer = Buffer.from("first\n");
  await chooser.setFiles({ name: "hello.txt", mimeType: "text/plain", buffer });
  const uploads = () => server.log.filter((line) => line.startsWith("POST /web/upload"));
  while (uploads().length + server.unknown.length === 0) await page.waitForTimeout(20);
  release();
  // It was sent to the first folder, where the recorded answer is that the id is taken.
  await page.getByRole("status").getByText("was not uploaded").waitFor();
  assert.deepEqual(uploads(), ["POST /web/upload 409"]);
});

test("an upload ends with signing out, and closing the page asks first", async (t) => {
  const { page, server } = await openLoggedIn(t);
  await page.getByRole("link", { name: "Documents" }).click();
  await page.getByRole("heading", { name: "Documents" }).waitFor();
  const release = hold(server, "/web/upload");
  const [chooser] = await Promise.all([
    page.waitForEvent("filechooser"),
    page.getByRole("button", { name: "Upload files" }).click(),
  ]);
  const buffer = Buffer.from("first\n");
  await chooser.setFiles(
    [NEW, "second.txt"].map((name) => ({ name, mimeType: "text/plain", buffer })),
  );
  const uploads = () => server.log.filter((line) => line.startsWith("POST /web/upload")).length;
  while (uploads() === 0) await page.waitForTimeout(20);
  const [dialog] = await Promise.all([
    page.waitForEvent("dialog"),
    page.close({ runBeforeUnload: true }),
  ]);
  assert.equal(dialog.type(), "beforeunload");
  await dialog.dismiss();

  await page.getByRole("button", { name: "Sign out" }).click();
  await isSignedOut(page);
  // Somebody else signs in here, and must not get the second file.
  await signIn(page);
  await page.getByRole("heading", { name: "Documents" }).waitFor();
  release();
  await page.waitForTimeout(300);
  assert.equal(uploads(), 1);
  assert.equal(await page.getByRole("status").textContent(), "");
});

/** Another device can do that at any time. */
test("who was signed out by somebody else is told so, whatever they do next", async (t) => {
  const next = {
    folder: (page: Page) => page.getByRole("link", { name: "Files" }).click(),
    file: (page: Page) => page.getByRole("button", { name: "hello.txt" }).click(),
    logout: (page: Page) => page.getByRole("button", { name: "Sign out" }).click(),
  };
  for (const [what, act] of Object.entries(next)) {
    await t.test(what, async (t) => {
      const { page, server } = await openLoggedIn(t);
      await page.getByRole("link", { name: "Documents" }).click();
      await page.getByRole("heading", { name: "Documents" }).waitFor();
      server.revoke();
      await act(page);
      await isSignedOut(page);
      assert.equal(await page.getByRole("status").textContent(), LOST);
    });
  }
});

test("who was signed out during an upload learns which files are missing", async (t) => {
  const { page, server } = await openLoggedIn(t);
  await page.getByRole("link", { name: "Documents" }).click();
  await page.getByRole("heading", { name: "Documents" }).waitFor();
  server.revoke();
  const [chooser] = await Promise.all([
    page.waitForEvent("filechooser"),
    page.getByRole("button", { name: "Upload files" }).click(),
  ]);
  await chooser.setFiles(
    // The first one is there already, so it is not even sent.
    ["hello.txt", NEW, "second.txt", "third.txt"].map((name) => ({
      name,
      mimeType: "text/plain",
      buffer: Buffer.from("first\n"),
    })),
  );
  await page.getByRole("heading", { name: "Sign in" }).waitFor();
  const quoted = (name: string) => `“\u2068${name}\u2069”`;
  await page.waitForFunction(() => document.querySelector("#status")?.textContent?.includes("Nor"));
  assert.equal(
    await page.getByRole("status").textContent(),
    [
      "0 files uploaded.",
      `${quoted("hello.txt")} was not uploaded: there is something with this name already. Nothing was replaced.`,
      `${quoted(NEW)} was not uploaded: you were signed out.`,
      `Nor were ${quoted("second.txt")}, ${quoted("third.txt")}.`,
    ].join("\n"),
  );
  assert.equal(server.log.filter((line) => line.startsWith("POST /web/upload")).length, 1);
});

test("a folder that is gone is no dead end", async (t) => {
  const { page, server } = await open(t);
  await page.goto(`http://localhost:${server.port}/#${"63".padStart(32, "0")}`);
  await signIn(page);
  await page.getByRole("heading", { name: "Not available" }).waitFor();
  await page.getByRole("status").getByText("it does not exist any more").waitFor();
  assert.equal(await page.getByRole("button", { name: "Upload files" }).count(), 0);
  await page.getByRole("link", { name: "Files" }).click();
  await page.getByRole("link", { name: "Documents" }).waitFor();
  await page.getByRole("button", { name: "Upload files" }).waitFor();
  assert.equal(await page.getByRole("status").textContent(), "");
});

test("without a connection the app says so and keeps working later", async (t) => {
  const { page } = await openLoggedIn(t);
  await page.context().setOffline(true);
  await page.getByRole("link", { name: "Documents" }).click();
  await page.getByRole("status").getByText("there is no connection to the server").waitFor();
  await page.context().setOffline(false);
  await page.getByRole("link", { name: "Files" }).click();
  await page.getByRole("link", { name: "Documents" }).click();
  await page.getByRole("button", { name: "hello.txt" }).waitFor();
});

test("an upload whose answer was lost is not called a failure", async (t) => {
  for (const [breaks, message] of [
    ["after", "1 file uploaded."],
    ["before", "It may still arrive, so look into the folder before you try again."],
  ] as const) {
    await t.test(breaks, async (t) => {
      const { page, server } = await openLoggedIn(t);
      await page.getByRole("link", { name: "Documents" }).click();
      await page.getByRole("heading", { name: "Documents" }).waitFor();
      server.breakUpload = breaks;
      const [chooser] = await Promise.all([
        page.waitForEvent("filechooser"),
        page.getByRole("button", { name: "Upload files" }).click(),
      ]);
      const buffer = Buffer.from("first\n");
      await chooser.setFiles({ name: NEW, mimeType: "text/plain", buffer });
      const status = page.getByRole("status");
      await status.getByText(message).waitFor();
      assert.doesNotMatch((await status.textContent()) ?? "", /was not uploaded|replaced/);
      const isThere = (await page.getByRole("button", { name: NEW }).count()) === 1;
      assert.equal(isThere, breaks === "after");
    });
  }
});

test("a folder with 100,000 files has pages", async (t) => {
  const { page, server } = await openLoggedIn(t);
  const id = "1".padStart(32, "0");
  const files = Array.from({ length: 100_000 }, (_, index) => ({
    id: (index + 1000).toString(16).padStart(32, "0"),
    name: `file ${index + 1}.txt`,
    folder: false,
  }));
  const documents = { id, name: "Documents", folder: true };
  server.large.set(id, JSON.stringify({ path: [documents], entries: files }));
  await page.getByRole("link", { name: "Documents" }).click();
  const heading = page.getByRole("heading", { name: "Documents" });
  await heading.waitFor();
  const pages = page.getByRole("navigation", { name: "Pages" });
  const rows = page.getByRole("list", { name: "Documents" }).getByRole("listitem");
  const isPage = async (range: string, count: number, first: string) => {
    await pages.getByText(range).waitFor();
    assert.equal(await rows.count(), count);
    assert.equal(await rows.first().textContent(), first);
    // A screen reader says it together with the heading, which has the focus.
    assert.equal(await page.evaluate(() => document.activeElement?.id), "heading");
    assert.equal(await heading.getAttribute("aria-describedby"), "range");
  };
  await isPage("1 to 1,000 of 100,000", 1000, "file 1.txt");
  assert.equal(await pages.getByRole("link", { name: "Previous" }).count(), 0);

  await tabTo(page, "link", "Next");
  await page.keyboard.press("Enter");
  await isPage("1,001 to 2,000 of 100,000", 1000, "file 1001.txt");
  await page.goBack();
  await isPage("1 to 1,000 of 100,000", 1000, "file 1.txt");
  // All of that was the same answer.
  assert.equal(server.log.filter((line) => line.endsWith("large")).length, 1);

  // Further up, the keyboard must not get lost behind the bar with the pages.
  await rows.nth(500).getByRole("button").focus();
  await page.keyboard.press("Shift+Tab");
  for (let presses = 0; presses < 20; presses += 1) await page.keyboard.press("Shift+Tab");
  const [bar, focused] = await page.evaluate(() => [
    document.querySelector("#pages")?.getBoundingClientRect().bottom ?? Infinity,
    document.activeElement?.getBoundingClientRect().top ?? 0,
  ]);
  assert.ok(Number(focused) >= Number(bar), `${focused} is behind ${bar}`);

  // An address from a time when there was more.
  await page.goto(`http://localhost:${server.port}/#${id}/999`);
  await isPage("99,001 to 100,000 of 100,000", 1000, "file 99001.txt");
  assert.equal(await pages.getByRole("link", { name: "Next" }).count(), 0);
  await page.reload();
  await pages.getByText("99,001 to 100,000 of 100,000").waitFor();
});

/** Every login adds a device. */
test("pressing Enter twice is one login", async (t) => {
  const { page, server } = await open(t);
  await page.getByLabel("Name").fill("ada");
  await page.getByLabel("Password").fill(PASSWORD);
  await page.evaluate(() => {
    const form = document.querySelector("form");
    form?.requestSubmit();
    form?.requestSubmit();
  });
  await page.getByRole("heading", { name: "Files" }).waitFor();
  assert.equal(server.log.filter((line) => line.startsWith("POST /web/login")).length, 1);
});

/** WCAG 2.2 AA: 4.5 for text, 3 for the border of what can be used. */
test("everything can be read, light and dark", async (t) => {
  const { page } = await open(t);
  const check = async (selector: string, property: "color" | "borderTopColor", least: number) => {
    for (const colorScheme of ["light", "dark"] as const) {
      await page.emulateMedia({ colorScheme });
      const ratio = await page.locator(selector).first().evaluate((element, property) => {
        const luminance = (color: string) => {
          const [red = 0, green = 0, blue = 0] = (color.match(/[\d.]+/g) ?? []).map((part) => {
            const value = Number(part) / 255;
            return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
          });
          return 0.2126 * red + 0.7152 * green + 0.0722 * blue;
        };
        const own = getComputedStyle(element);
        const page = getComputedStyle(document.documentElement).backgroundColor;
        const isClear = own.backgroundColor === "rgba(0, 0, 0, 0)" || property !== "color";
        const back = luminance(isClear ? page : own.backgroundColor);
        const front = luminance(own[property]);
        return (Math.max(front, back) + 0.05) / (Math.min(front, back) + 0.05);
      }, property);
      assert.ok(ratio >= least, `${selector} ${property} ${colorScheme}: ${ratio}`);
    }
  };
  for (const text of ["h1", "label", "#login-error", "#login-form button", "#status"]) {
    await check(text, "color", 4.5);
  }
  await check("#login-name", "borderTopColor", 3);
  await signIn(page);
  await page.getByRole("heading", { name: "Files" }).waitFor();
  for (const text of ["#path a", "#range", "#entries a", "#entries button", "#entries span", "#download"]) {
    await check(text, "color", 4.5);
  }
  await check("#upload", "borderTopColor", 3);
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
