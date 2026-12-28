// Who may see what, and who can use it: screen readers, phones, strangers. In Chrome.

import assert from "node:assert/strict";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { test } from "node:test";
import axe from "axe-core";
import type { Page } from "playwright-core";
import { choose, file, heading, open, openIn, pick, row, SHOTS, signIn, signOut } from "./chrome.ts";
import { NAME, newId, PASSWORD } from "./server.ts";

/** Roles, names, contrast and whatever else can be found by looking at the page. */
async function check(page: Page, what: string): Promise<void> {
  await page.evaluate(axe.source);
  const found = await page.evaluate(async () => {
    const { violations } = await (window as unknown as { axe: typeof axe }).axe.run(document, {
      runOnly: ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa", "best-practice"],
    });
    return violations.map(({ id, nodes }) => `${id}: ${nodes.map(({ html }) => html).join(" ")}`);
  });
  assert.deepEqual(found, [], what);
}

test("a screen reader finds a role and a name for everything", async (t) => {
  const { page } = await openIn(t, "Studium");
  for (const colorScheme of ["light", "dark"] as const) {
    await page.emulateMedia({ colorScheme });
    await check(page, `folder, ${colorScheme}`);
  }
  await page.emulateMedia({ colorScheme: "light" });
  await file(page, "Mitschrift Woche 9.md").click();
  await page.getByText("Eigenvektor").waitFor();
  await check(page, "file");
  await page.getByRole("button", { name: "Ansehen" }).click();
  await page.getByRole("dialog").getByText("Eigenvektor").waitFor();
  await check(page, "preview");
  await page.keyboard.press("Escape");
  await row(page, "Noten.csv").getByRole("button").click();
  await check(page, "menu");
  await page.getByRole("menuitem", { name: "Verschieben" }).click();
  await page.getByText("Hier liegt es schon.").waitFor();
  await check(page, "move");
  await page.keyboard.press("Escape");
  await page.getByRole("button", { name: "Suchen" }).click();
  await page.getByRole("combobox").fill("blatt");
  await page.getByRole("option").first().waitFor();
  await check(page, "search");
  await page.keyboard.press("Escape");
  await page.getByRole("button", { name: "Einstellungen" }).click();
  await check(page, "settings");
  await page.keyboard.press("Escape");
  for (const name of ["Zuletzt", "Papierkorb"]) {
    await page.getByRole("link", { name }).click();
    await heading(page, name).waitFor();
    await check(page, name);
  }
  await page.getByRole("button", { name: "Einstellungen" }).click();
  await page.getByRole("button", { name: "Abmelden" }).click();
  await page.getByRole("heading", { name: "Anmelden" }).waitFor();
  await check(page, "sign-in");
});

test("questions, errors and lists have roles, names and contrast in both colours", async (t) => {
  const { page, server } = await openIn(t, "Studium");
  const dialog = page.getByRole("dialog");
  for (const colorScheme of ["light", "dark"] as const) {
    await page.emulateMedia({ colorScheme });
    await pick(page, ["Noten.csv", "x"], ["Zusammenfassung.pdf", "x"]);
    await dialog.locator("button:enabled", { hasText: "Neue Version" }).waitFor();
    await check(page, `${colorScheme} question`);
    await dialog.getByRole("checkbox").check();
    server.answer = 507;
    await dialog.getByRole("button", { name: "Neue Version" }).click();
    await page.getByText("Der Speicher des Servers ist voll.").first().waitFor();
    await check(page, `${colorScheme} failed uploads`);
    await page.locator("#uploads").getByRole("button", { name: "Schließen" }).click();
    server.answer = undefined;
    await choose(page, "Noten.csv", "Löschen");
    await check(page, `${colorScheme} delete`);
    await page.keyboard.press("Escape");
    await choose(page, "Noten.csv", "Umbenennen");
    await page.getByLabel("Neuer Name").fill("");
    await page.keyboard.press("Enter");
    await page.getByText("Gib einen Namen ein.").waitFor();
    await check(page, `${colorScheme} rename`);
    await page.keyboard.press("Escape");
    await page.getByRole("button", { name: "Einstellungen" }).click();
    await check(page, `${colorScheme} settings`);
    await page.keyboard.press("Escape");
    for (const name of ["Zuletzt", "Papierkorb"]) {
      await page.getByRole("link", { name }).click();
      await heading(page, name).waitFor();
      await check(page, `${colorScheme} ${name}`);
    }
    await page.goBack();
    await page.goBack();
    await heading(page, "Studium").waitFor();
  }
  await signOut(page);
  await check(page, "dark sign-in");
});

test("the app works on a phone", async (t) => {
  const { page } = await openIn(t, "Studium", {
    viewport: { width: 390, height: 844 },
    hasTouch: true,
    isMobile: true,
    deviceScaleFactor: 2,
  });
  const fits = async (what: string) => {
    const width = await page.evaluate(() => document.documentElement.scrollWidth);
    assert.equal(width, 390, what);
    assert.equal(await page.evaluate(() => document.documentElement.scrollHeight), 844, what);
    await page.screenshot({ path: `${SHOTS}phone-${what}.png` });
  };
  await page.getByText("Alles synchronisiert").waitFor();
  await fits("folder");
  await page.getByRole("button", { name: "Menü öffnen" }).tap();
  await page.getByRole("dialog", { name: "Menü" }).getByRole("link", { name: "Zuletzt" }).waitFor();
  await page.waitForTimeout(200);
  await fits("menu");
  await page.getByRole("link", { name: "Zuletzt" }).tap();
  await heading(page, "Zuletzt").waitFor();
  await fits("recent");
  await page.goBack();
  await heading(page, "Studium").waitFor();
  await row(page, "Mitschrift").getByRole("button").tap();
  await page.getByRole("menuitem", { name: "Ältere Versionen" }).tap();
  await page.getByText(/^Aktuell,/).waitFor();
  await page.getByText("Eigenvektor").waitFor();
  await fits("file");
  const close = page.getByRole("button", { name: "Schließen", exact: true });
  const [name, shut] = [await page.locator(".insp h3").first().boundingBox(), await close.boundingBox()];
  assert.ok(name && shut && shut.y < name.y + name.height, "the button is beside the name");
  await page.getByRole("button", { name: "Ansehen" }).tap();
  await page.getByRole("dialog").getByText("Eigenvektor").waitFor();
  await fits("preview");
  await page.getByRole("dialog").getByRole("button", { name: "Schließen" }).tap();
  await close.tap();
  await file(page, "Noten.csv").waitFor();
  await page.getByRole("button", { name: "Neuer Tab" }).tap();
  await heading(page, "Dateien").waitFor();
  await page.getByRole("button", { name: "Menü öffnen" }).tap();
  await page.getByRole("link", { name: "Papierkorb" }).tap();
  await heading(page, "Papierkorb").waitFor();
  await row(page, "Alt.txt").locator(".when").getByText("Heute, ").waitFor();
  await fits("trash");
  await page.getByRole("button", { name: "Menü öffnen" }).tap();
  await page.getByRole("button", { name: "Einstellungen" }).tap();
  await page.getByRole("button", { name: "Abmelden" }).waitFor();
  await fits("settings");
  // Whatever can be pressed is large enough for a finger.
  const small = await page.evaluate(() =>
    [...document.querySelectorAll("button, a")]
      .map((one) => [one.textContent || one.ariaLabel, one.getBoundingClientRect()] as const)
      .filter(([, { width, height }]) => width > 0 && (height < 40 || width < 24))
      .map(([name, { width, height }]) => `${name}: ${width} x ${height}`),
  );
  assert.deepEqual(small, []);
});

test("names of any length fit, in English too", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  await page.evaluate(() => localStorage.setItem("language", "en"));
  const parent = ids["Studium"] ?? "";
  const long = "Donaudampfschifffahrtsgesellschaft".repeat(7);
  const folder = { id: newId(), parent, name: long, bytes: undefined };
  const fileId = newId();
  server.ada.put("Server", folder);
  server.ada.put("Server", { id: fileId, parent, name: `${long}.txt`, bytes: Buffer.from("x") });
  server.ada.put("Server", { id: newId(), parent: folder.id, name: "many words ".repeat(20), bytes: Buffer.from("x") });
  await page.reload();
  await heading(page, "Studium").waitFor();
  await row(page, `${long}.txt`).getByRole("link").click();
  await page.getByRole("complementary", { name: `${long}.txt` }).getByText("Current").waitFor();
  for (const width of [1440, 900, 390]) {
    await page.setViewportSize({ width, height: 844 });
    for (const what of ["file", "folder", "menu", "delete"]) {
      if (what === "folder") await page.goto(`${server.url}/app#${folder.id}`);
      if (what === "folder") await heading(page, long).waitFor();
      if (what === "menu") await row(page, "many words").getByRole("button").click();
      if (what === "delete") await page.getByRole("menuitem", { name: "Delete" }).click();
      const wide = await page.evaluate(() =>
        [document.documentElement, ...document.querySelectorAll("#view, dialog")]
          .filter((one) => one.scrollWidth > one.clientWidth)
          .map((one) => `${one.tagName} ${one.scrollWidth} > ${one.clientWidth}`),
      );
      await page.screenshot({ path: `${SHOTS}long-${what}-${width}.png` });
      assert.deepEqual(wide, [], `${what}, ${width}`);
    }
    await page.keyboard.press("Escape");
    await page.goto(`${server.url}/app#${parent}/${fileId}`);
    await page.getByRole("complementary").filter({ hasText: "Older versions" }).waitFor();
  }
});

test("nothing empties the sign-in while somebody types", async (t) => {
  const { page, server } = await openIn(t);
  await row(page, "Studium").getByRole("link").click();
  // Otherwise the sign-in may come instead of this folder.
  await heading(page, "Studium").waitFor();
  // Two answers say that nobody is signed in any more, and one of them takes its time.
  let release = () => {};
  const until = new Promise<void>((resolve) => (release = resolve));
  await page.route("**/web/delete", (route) => until.then(() => route.continue()));
  server.revokeAll();
  await choose(page, "Noten.csv", "Löschen");
  await page.getByRole("dialog").getByRole("button", { name: "Löschen" }).click();
  await page.goBack();
  await page.getByLabel("Name").fill("ada");
  const late = page.waitForResponse("**/web/delete");
  release();
  await late;
  await page.waitForTimeout(200);
  assert.equal(await page.getByLabel("Name").inputValue(), "ada");
  await page.getByRole("alert").getByText("Du wurdest abgemeldet.").waitFor();
});

test("a browser that does not keep the sign-in gets a reason", async (t) => {
  const { page } = await open(t);
  // As without cookies.
  await page.route("**/web/folder/*", (route) => route.fulfill({ status: 401 }));
  await page.getByLabel("Name").fill("ada");
  await page.getByLabel("Passwort").fill(PASSWORD);
  await page.keyboard.press("Enter");
  await page.getByRole("alert").getByText("Erlaube Cookies").waitFor();
  assert.equal(await page.getByLabel("Name").inputValue(), "ada");
});

test("who was signed out by another device is told so", async (t) => {
  const { page, server } = await openIn(t, "Studium");
  server.revokeAll();
  await choose(page, "Noten.csv", "Umbenennen");
  await page.getByLabel("Neuer Name").fill("a");
  await page.keyboard.press("Enter");
  await page.getByRole("alert").getByText("Du wurdest abgemeldet. Bitte melde dich neu an.").waitFor();
  assert.equal(await page.getByRole("dialog").count(), 0);
  assert.doesNotMatch(await page.locator("body").innerHTML(), /Noten|Studium/);
  await signIn(page);
});

/** Should there be a mistake in the app, this is what still protects it. */
test("the browser itself refuses scripts and hides the token", async (t) => {
  const { page, errors } = await openIn(t);
  assert.equal(await page.evaluate(() => document.cookie), "");
  const [cookie, ...others] = await page.context().cookies();
  assert.deepEqual(others, []);
  assert.partialDeepStrictEqual(cookie, { httpOnly: true, secure: true, sameSite: "Strict" });
  const refused = await page.evaluate(async () => {
    const blocked: string[] = [];
    document.addEventListener("securitypolicyviolation", (event) => blocked.push(event.effectiveDirective));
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
  // The browser refuses it when it is set, or, before Chrome had that, when it should run.
  assert.ok(refused.includes("onclick") || refused.includes("script-src-attr"), String(refused));
  for (const what of ["innerHTML", "connect-src", "fetch"]) {
    assert.ok(refused.includes(what), `${what} is missing in ${refused}`);
  }
  assert.ok(errors.length > 0, "the other tests would not notice a violation either");
  errors.length = 0;
  assert.equal(await page.title(), `Dateien · ${NAME}`);
});

test("a page of somebody else can do nothing with the login", async (t) => {
  const { page, server } = await openIn(t);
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
    const answer = fetch(`${app}/web/deleted`, { credentials: "include" }).then(
      () => "read",
      () => "refused",
    );
    // Needs no permission to be sent, but the browser does not say what the answer was.
    const logout = { method: "POST", mode: "no-cors", credentials: "include" } as const;
    await fetch(`${app}/web/logout`, logout).catch(() => {});
    return answer;
  }, server.url);
  assert.equal(read, "refused");
  assert.ok(server.log.includes("POST /web/logout 403"));
  // Nor can it show the app in its own page, to make somebody click there.
  await attacker.evaluate((app) => {
    const frame = document.createElement("iframe");
    frame.src = app;
    document.body.append(frame);
    return new Promise((resolve) => frame.addEventListener("load", resolve));
  }, `${server.url}/app`);
  assert.equal(await attacker.frameLocator("iframe").locator("#app").count(), 0);
  await page.reload();
  await heading(page, "Dateien").waitFor();
});

test("pictures to look at", async (t) => {
  const { page } = await openIn(t, "Studium");
  await choose(page, "Lineare Algebra", "Anheften");
  await file(page, "Mitschrift Woche 9.md").click();
  await page.getByText("Eigenvektor").waitFor();
  await page.getByText(/^Aktuell,/).waitFor();
  for (const colorScheme of ["light", "dark"] as const) {
    await page.emulateMedia({ colorScheme });
    await page.screenshot({ path: `${SHOTS}files-1440-${colorScheme}.png` });
    await page.setViewportSize({ width: 390, height: 844 });
    await page.getByRole("button", { name: "Schließen", exact: true }).click();
    await page.screenshot({ path: `${SHOTS}files-390-${colorScheme}.png` });
    await page.setViewportSize({ width: 1440, height: 900 });
    await file(page, "Mitschrift Woche 9.md").click();
    await page.getByText("Eigenvektor").waitFor();
  }
  await page.getByRole("button", { name: "Einstellungen" }).click();
  await page.getByRole("button", { name: "Abmelden" }).click();
  await page.getByRole("heading", { name: "Anmelden" }).waitFor();
  await page.screenshot({ path: `${SHOTS}login-dark.png` });
  await page.emulateMedia({ colorScheme: "light" });
  await page.screenshot({ path: `${SHOTS}login-light.png` });
});
