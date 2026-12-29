// The app on the home screen of a phone: photos from there, and what happens while nobody sees it. In Chrome
// and in WebKit, with a finger.

import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { test, type TestContext } from "node:test";
import { chromium, type Page, webkit } from "playwright-core";
import {
  dialogs, file, fill, heading, look, menuOf, PHONE, pick as choose, row, said, SHOTS, signIn, still, text, visit,
} from "./chrome.ts";
import { startProxy } from "./proxy.ts";
import { newId, ROOT, type Server, start } from "./server.ts";
import { visitAll } from "./visit.ts";

/** What a phone has that no browser on this computer does. */
declare global {
  interface Window {
    isAway: boolean;
    /** That keep the screen on. */
    locks: number;
  }
}

/** As in a window without the bar of the browser. */
const asApp = () => {
  const real = window.matchMedia.bind(window);
  window.matchMedia = (query) => real(query === "(display-mode: standalone)" ? "all" : query);
  window.isAway = false;
  window.locks = 0;
  Object.defineProperty(document, "hidden", { get: () => window.isAway });
  const request = async () => {
    window.locks += 1;
    return { release: async () => void (window.locks -= 1) };
  };
  Object.defineProperty(navigator, "wakeLock", { value: { request } });
};

const leave = (page: Page) =>
  page.evaluate(() => {
    window.isAway = true;
    // The system does that.
    window.locks = 0;
    document.dispatchEvent(new Event("visibilitychange"));
  });

const comeBack = (page: Page) =>
  page.evaluate(() => {
    window.isAway = false;
    document.dispatchEvent(new Event("visibilitychange"));
  });

const browsers = {
  chrome: () => chromium.launch({ channel: "chrome" }),
  webkit: () => webkit.launch(),
};

for (const [name, launch] of Object.entries(browsers)) {
  /** Every call is a phone that knows nothing of the one before. */
  const openPhone = async (t: TestContext) => {
    const browser = await launch();
    t.after(() => browser.close());
    return async () => {
      const context = await browser.newContext({ ...PHONE, locale: "de-DE" });
      await context.addInitScript(asApp);
      const page = await context.newPage();
      page.setDefaultTimeout(10_000);
      page.on("filechooser", () => {});
      const errors: string[] = [];
      page.on("pageerror", (error) => errors.push(String(error)));
      t.after(() => assert.deepEqual(errors, []));
      return { context, page };
    };
  };

  const pick = async (page: Page, files: { name: string; buffer: Buffer }[]) => {
    const [chooser] = await Promise.all([
      page.waitForEvent("filechooser"),
      page.getByRole("button", { name: "Hochladen", exact: true }).tap(),
    ]);
    // No kind is asked for, so a phone offers its photos, its camera and its files.
    assert.ok(chooser.isMultiple());
    assert.equal(await chooser.element().getAttribute("accept"), null);
    assert.ok(await chooser.element().evaluate((input) => input.isConnected), "Safari may forget it");
    await chooser.setFiles(files.map((file) => ({ ...file, mimeType: "" })));
  };

  const inRoot = (server: Server) => [...server.ada.tree.values()].filter(({ parent }) => parent === ROOT);

  test(`${name}: 50 photos with one name all arrive, with one question`, async (t) => {
    const server = await start();
    t.after(() => server.close());
    server.ada.put("Server", { id: newId(), parent: ROOT, name: "image.jpg", bytes: text("there") });
    const { page } = await (await openPhone(t))();
    await page.goto(server.url);
    await signIn(page);
    const photos = Array.from({ length: 50 }, (_, index) => `photo ${index}`);
    await pick(page, photos.map((photo) => ({ name: "image.jpg", buffer: text(photo) })));
    await dialogs(page).getByRole("heading", { name: /image\.jpg.? gibt es hier schon/ }).waitFor();
    await still(page);
    await page.screenshot({ path: `${SHOTS}home-${name}-question.png` });
    await dialogs(page).locator("button:enabled", { hasText: "Beide behalten" }).tap();
    while (server.ada.tree.size < 51) await page.waitForTimeout(20);
    await file(page, "image (51).jpg").waitFor();
    assert.equal(await dialogs(page).count(), 0);
    assert.deepEqual(inRoot(server).map(({ bytes }) => String(bytes)).sort(), [...photos, "there"].sort());
    assert.equal(server.ada.journal.length, 51, "something got a new version");
  });

  test(`${name}: an upload goes on by itself when the app is there again`, async (t) => {
    const server = await start();
    t.after(() => server.close());
    const proxy = await startProxy(server.url, { speed: 3000 });
    t.after(() => proxy.close());
    const { page } = await (await openPhone(t))();
    // So nobody has to wait until the app would have given up.
    await page.clock.install();
    await page.goto(proxy.url);
    await signIn(page);
    const film = randomBytes(12_000_000);
    await pick(page, [{ name: "IMG_1.MOV", buffer: film }, { name: "IMG_2.HEIC", buffer: text("photo") }]);
    await page.getByText("Lass die App offen, bis alles hochgeladen ist.").waitFor();
    await still(page);
    await page.screenshot({ path: `${SHOTS}home-${name}-upload.png` });
    assert.equal(await page.evaluate(() => window.locks), 1);
    while (!server.log.includes("POST /web/part 200")) await page.waitForTimeout(20);
    await leave(page);
    proxy.isDown = true;
    for (let pauses = 0; pauses < 10; pauses += 1) {
      await page.clock.fastForward(60_000);
      await page.waitForTimeout(100);
    }
    assert.ok(proxy.broken > 5, `only ${proxy.broken} tries`);
    assert.equal(await page.getByText("Keine Verbindung zum Server.").count(), 0);
    proxy.isDown = false;
    await comeBack(page);
    await said(page, "2 Dateien hochgeladen.", 20_000);
    assert.deepEqual(inRoot(server).map(({ name }) => name).sort(), ["IMG_1.MOV", "IMG_2.HEIC"]);
    assert.ok(inRoot(server).find(({ name }) => name === "IMG_1.MOV")?.bytes?.equals(film));
    assert.equal(await page.evaluate(() => window.locks), 0);
  });

  test(`${name}: whoever closes the app is still signed in, and it has its own way back`, async (t) => {
    const server = await start();
    t.after(() => server.close());
    fill(server);
    const open = await openPhone(t);
    const { context, page: first } = await open();
    await first.goto(server.url);
    await signIn(first);
    const kept = (await context.cookies()).filter(({ expires }) => expires > 0);
    await context.close();
    const { context: again, page } = await open();
    await again.addCookies(kept);
    await page.goto(server.url);
    await heading(page, "Dateien").waitFor();
    const back = page.getByRole("button", { name: "Zurück", exact: true });
    assert.ok(await back.isDisabled());
    await row(page, "Studium").tap();
    await heading(page, "Studium").waitFor();
    await still(page);
    await row(page, "Mitschrift Woche 9.md").tap();
    await look(page, "Mitschrift Woche 9.md").getByRole("button", { name: "Schließen" }).tap();
    await dialogs(page).waitFor({ state: "detached" });
    await menuOf(page, "Noten.csv").waitFor();
    // It is where the button to close was, and a second press there in the same moment would not count.
    await page.waitForTimeout(600);
    await back.tap();
    await heading(page, "Dateien").waitFor();
    await still(page);
    await page.screenshot({ path: `${SHOTS}home-${name}.png` });
  });
}

test("in a tab of the browser, closing it still ends the session", async (t) => {
  const server = await start();
  t.after(() => server.close());
  const { page } = await visit(t);
  await page.goto(server.url);
  await signIn(page);
  assert.deepEqual((await page.context().cookies()).map(({ expires }) => expires), [-1]);
});

test("Chrome takes the app for one that can be installed", async (t) => {
  const server = await start();
  t.after(() => server.close());
  const { page } = await visit(t, PHONE);
  await page.goto(server.url);
  const chrome = await page.context().newCDPSession(page);
  const { url, errors, data = "" } = await chrome.send("Page.getAppManifest");
  assert.deepEqual(errors, []);
  const { start_url, scope, display } = JSON.parse(data);
  assert.deepEqual([start_url, scope].map((path) => new URL(path, url).href), [`${server.url}/`, `${server.url}/`]);
  assert.equal(display, "standalone");
  const { installabilityErrors } = await chrome.send("Page.getInstallabilityErrors");
  // The windows of the tests are private ones.
  assert.deepEqual(installabilityErrors.map(({ errorId }) => errorId).filter((id) => id !== "in-incognito"), []);
});

const SCREENS = {
  upright: { size: { width: 390, height: 844 }, insets: { top: 47, right: 0, bottom: 34, left: 0 } },
  sideways: { size: { width: 844, height: 390 }, insets: { top: 0, right: 47, bottom: 21, left: 47 } },
  tablet: { size: { width: 1180, height: 820 }, insets: { top: 0, right: 0, bottom: 20, left: 0 } },
};

for (const [how, { size, insets }] of Object.entries(SCREENS)) {
  test(`whatever can be pressed is large enough, and not behind the camera or the edge: ${how}`, async (t) => {
    const server = await start();
    t.after(() => server.close());
    const ids = fill(server);
    const { page } = await visit(t, { ...PHONE, viewport: size });
    const chrome = await page.context().newCDPSession(page);
    await chrome.send("Emulation.setSafeAreaInsetsOverride", { insets });
    await page.goto(`${server.url}/#${ids["Studium"]}`);
    await signIn(page);
    await visitAll(page, async (what) => {
      await still(page);
      await page.screenshot({ path: `${SHOTS}home-${how}-${what}.png` });
      const wrong = await page.evaluate(({ size, insets }) => {
        const open = [...document.querySelectorAll("dialog[open]")].at(-1);
        return [...(open ?? document).querySelectorAll("button, a, input, label.check")]
          .map((one) => (one.matches(".f .go") ? (one.closest(".f") ?? one) : one))
          .filter((one) => one.checkVisibility() && !one.matches("#skip, #chosen, input[type=checkbox]") && !one.closest("[inert]"))
          .filter((one) => {
            const { width, height, left, right, top, bottom } = one.getBoundingClientRect();
            if (width === 0) return false;
            // Everything else can be scrolled.
            const isAbove = one.closest("#bar, .ql header, .pal label, #uploads") && top < insets.top;
            const isBelow = one.closest("#tabs, #uploads, .toast") && bottom > size.height - insets.bottom;
            const isBeside = left < insets.left || right > size.width - insets.right;
            return height < 44 || width < 44 || isAbove || isBelow || isBeside;
          })
          .map((one) => `${one.textContent || one.ariaLabel}: ${JSON.stringify(one.getBoundingClientRect())}`);
      }, { size, insets });
      assert.deepEqual(wrong, [], what);
    });
  });
}

// The second one is with the bar of a browser above it.
for (const height of [390, 340]) {
  test(`sideways, many uploads and a question leave their buttons on the screen: ${height}`, async (t) => {
    const server = await start();
    t.after(() => server.close());
    fill(server);
    const { page } = await visit(t, { ...PHONE, viewport: { width: 844, height } });
    const chrome = await page.context().newCDPSession(page);
    await chrome.send("Emulation.setSafeAreaInsetsOverride", { insets: SCREENS.sideways.insets });
    await page.goto(server.url);
    await signIn(page);
    await row(page, "Studium").tap();
    await heading(page, "Studium").waitFor();
    /** Whether a finger gets all of them without scrolling. */
    const areThere = (selector: string) =>
      page.locator(selector).filter({ visible: true }).evaluateAll((all) =>
        all.length > 0 && all.every((one) => {
          const { left, right, top, bottom } = one.getBoundingClientRect();
          const isOnTop = (y: number) => one.contains(document.elementFromPoint((left + right) / 2, y));
          return isOnTop(top + 2) && isOnTop(bottom - 2);
        }));

    await choose(page, ["Noten.csv", "x"], ["Zusammenfassung.pdf", "x"]);
    await dialogs(page).locator("button:enabled", { hasText: "Neue Version" }).waitFor();
    await still(page);
    await page.screenshot({ path: `${SHOTS}home-sideways-${height}-question.png` });
    assert.ok(await areThere("dialog[open] .acts button"), "an answer is hidden");
    await dialogs(page).getByRole("checkbox").tap();
    await dialogs(page).getByRole("button", { name: "Weglassen" }).tap();
    await dialogs(page).waitFor({ state: "detached" });

    await page.route("**/web/upload", () => {});
    await choose(page, ...Array.from({ length: 12 }, (_, index): [string, string] => [`IMG_${index}.jpg`, "x"]));
    const uploads = page.locator("#uploads");
    await uploads.getByRole("button", { name: "Alle stoppen" }).waitFor();
    await still(page);
    await page.screenshot({ path: `${SHOTS}home-sideways-${height}-uploads.png` });
    assert.ok(await areThere("#uploads .uh button, #bar button, #tabs > *"), "a button is hidden");
    await uploads.getByRole("button", { name: /^Stoppen: .*IMG_11\.jpg/ }).tap();
    await uploads.getByText("Gestoppt").waitFor();
    await uploads.getByRole("button", { name: "Alle stoppen" }).tap();
    await uploads.getByRole("button", { name: "Schließen" }).waitFor();
  });
}
