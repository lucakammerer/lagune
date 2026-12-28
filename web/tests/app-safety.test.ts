// Who may see what, and what names, strangers and other pages can do. In Chrome.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { test } from "node:test";
import { crc32, deflateSync } from "node:zlib";
import {
  choose, dialogs, field, file, heading, item, look, open, openDemo, openIn, row, SHOTS, signIn, signOut, still, undo,
} from "./chrome.ts";
import { NAME, newId, PASSWORD } from "./server.ts";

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
  const fits = async (what: string) => {
    await still(page);
    const wide = await page.evaluate(() =>
      [document.documentElement, ...document.querySelectorAll("#stage > .view, dialog, #side .inner, #bar")]
        .filter((one) => one.scrollWidth > one.clientWidth)
        .map((one) => `${one.tagName} ${one.scrollWidth} > ${one.clientWidth}`),
    );
    await page.screenshot({ path: `${SHOTS}long-${what}.png` });
    assert.deepEqual(wide, [], what);
  };
  const window = look(page, `${long}.txt`);
  for (const width of [1440, 900, 390]) {
    await page.setViewportSize({ width, height: 844 });
    await page.goto(`${server.url}/#${parent}/${fileId}`);
    await window.getByText("Current").waitFor();
    await fits(`file-${width}`);
    await page.keyboard.press("Escape");
    await window.waitFor({ state: "detached" });
    await fits(`list-${width}`);
    await page.goto(`${server.url}/#${folder.id}`);
    await heading(page, long).waitFor();
    await fits(`folder-${width}`);
    await row(page, "many words").getByRole("button").click();
    await fits(`menu-${width}`);
    await item(page, "Move").click();
    await dialogs(page).getByText("It is already here.").waitFor();
    await fits(`move-${width}`);
    await page.keyboard.press("Escape");
    await choose(page, "many words", "Move to trash");
    await page.locator(".toast").waitFor();
    await fits(`undo-${width}`);
    await page.keyboard.press("ControlOrMeta+z");
    await row(page, "many words").waitFor();
  }
});

test("nothing empties the sign-in while somebody types", async (t) => {
  const { page, server } = await openIn(t);
  await row(page, "Studium").getByRole("link").click();
  // Otherwise the sign-in may come instead of this folder.
  await heading(page, "Studium").waitFor();
  await page.waitForTimeout(400);
  // Two answers say that nobody is signed in any more, and one of them takes its time.
  let release = () => {};
  const until = new Promise<void>((resolve) => (release = resolve));
  await page.route("**/web/delete", (route) => until.then(() => route.continue()));
  server.revokeAll();
  await choose(page, "Noten.csv", "In den Papierkorb");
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
  await page.route(/\/web\/(folder|folders)\b/, (route) => route.fulfill({ status: 401 }));
  await page.getByLabel("Name").fill("ada");
  await page.getByLabel("Passwort").fill(PASSWORD);
  await page.keyboard.press("Enter");
  await page.getByRole("alert").getByText("Erlaube Cookies").waitFor();
  assert.equal(await page.getByLabel("Name").inputValue(), "ada");
});

test("who was signed out by another device is told so", async (t) => {
  const { page, server } = await openIn(t, "Studium");
  await choose(page, "Noten.csv", "Umbenennen");
  await field(page).fill("a");
  // Not before: the app looks for changes now and then, and the row would go while the menu opens.
  server.revokeAll();
  await page.keyboard.press("Enter");
  await page.getByRole("alert").getByText("Du wurdest abgemeldet. Bitte melde dich neu an.").waitFor();
  assert.equal(await page.locator("dialog").count(), 0);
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
  }, `${server.url}/`);
  assert.equal(await attacker.frameLocator("iframe").locator("#app").count(), 0);
  await page.reload();
  await heading(page, "Dateien").waitFor();
});

test("the demo is the same app, with the same rules", async (t) => {
  const { page, errors } = await openDemo(t);
  assert.equal(await page.evaluate(() => document.cookie), "");
  const refused = await page.evaluate(() => {
    try {
      document.body.innerHTML = "<b>name</b>";
      return false;
    } catch {
      return true;
    }
  });
  assert.ok(refused);
  errors.length = 0;
});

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

test("small pictures of huge images do not fill the memory", async (t) => {
  const { page, server, ids } = await openIn(t);
  const bytes = bomb(14_000);
  for (let index = 0; index < 4; index += 1) {
    server.ada.put("Server", { id: newId(), parent: ids["Leer"] ?? "", name: `Karte ${index}.png`, bytes });
  }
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

test("small pictures do not stay in the memory for the next one", async (t) => {
  const { page, server, ids } = await openIn(t, "Studium");
  const path = `GET /web/file/${ids["Studium/Tafelbild.png"]} 200`;
  const picture = row(page, "Tafelbild.png").locator("canvas");
  const loads = () => server.log.filter((line) => line === path).length;
  await picture.waitFor();
  // Whoever comes back to the folder sees it without another request.
  await page.getByRole("link", { name: "Zuletzt" }).click();
  await picture.waitFor();
  assert.equal(loads(), 1);
  await signOut(page);
  await signIn(page);
  await file(page, "Studium").click();
  await picture.waitFor();
  assert.equal(loads(), 2);
});
