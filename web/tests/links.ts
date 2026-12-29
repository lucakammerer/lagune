// A link from its beginning to its end: somebody makes it, somebody without an account uses it, and it is
// ended. In front of our server and of the real one, in every browser.

import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import type { TestContext } from "node:test";
import type { Browser, BrowserContextOptions, Page } from "playwright-core";
import { ascii } from "../src/api.ts";
import { choose, dialogs, file, heading, look, openSettings, row, said, signIn } from "./chrome.ts";
import { PNG } from "./samples.ts";
import { browse, newId, ROOT } from "./server.ts";

export const SECRET = "only for the family";

/** Puts files there as ada. A path that ends with a slash is a folder. The ids are by path. */
export async function put(url: string, files: Record<string, string | Uint8Array<ArrayBuffer>>): Promise<Record<string, string>> {
  const ask = await browse(url, "ada", "MacBook Pro");
  const ids: Record<string, string> = {};
  for (const [path, body] of Object.entries(files)) {
    const names = path.replace(/\/$/, "").split("/");
    const place = { id: newId(), parent: ids[`${names.slice(0, -1).join("/")}/`] ?? ROOT, name: names.at(-1) ?? "" };
    const [what, headers, sent] = path.endsWith("/")
      ? ["create", { "content-type": "application/json" }, JSON.stringify(place)] as const
      : ["upload", { "lagune-file": ascii(place) }, body] as const;
    const answer = await ask(`/web/${what}`, { method: "POST", headers, body: sent });
    assert.equal(answer.status, 200, path);
    ids[path] = place.id;
  }
  return ids;
}

/** As somebody does it in the app, who then sees the link. */
export async function makeLink(page: Page, name: string, password = ""): Promise<string> {
  await choose(page, name, "Link erstellen");
  const field = dialogs(page).getByLabel("Passwort, wenn du eines möchtest");
  if (password) {
    await field.fill("kurz");
    await page.keyboard.press("Enter");
    await dialogs(page).getByText("Das neue Passwort braucht mindestens 12 Zeichen.").waitFor();
    await field.fill(password);
  }
  await dialogs(page).getByRole("button", { name: "Link erstellen" }).click();
  const made = page.getByRole("dialog", { name: "Der Link ist fertig" });
  const link = (await made.locator("pre").textContent()) ?? "";
  assert.match(link, /\/share\/[0-9a-f]{16}\/#[0-9a-f]{64}$/);
  await made.getByRole("button", { name: "Schließen" }).click();
  await dialogs(page).waitFor({ state: "detached" });
  return link;
}

/** `see` looks at each view of the visitor. */
export async function useLink(
  t: TestContext,
  browser: Browser,
  url: string,
  options: BrowserContextOptions = {},
  see = async (_page: Page, _what: string) => {},
): Promise<void> {
  const open = async () => {
    const context = await browser.newContext(options);
    t.after(() => context.close());
    const page = await context.newPage();
    page.setDefaultTimeout(10_000);
    return page;
  };
  const top = `Familie ${newId().slice(0, 8)}`;
  const ids = await put(url, {
    [`${top}/`]: "",
    [`${top}/Geheim.txt`]: "geheim",
    [`${top}/Reise/`]: "",
    [`${top}/Reise/Notizen.md`]: "Der Zug fährt um neun.",
    [`${top}/Reise/Bild.png`]: new Uint8Array(PNG),
    [`${top}/Reise/Karten/`]: "",
    [`${top}/Reise/Karten/Weg.txt`]: "links",
  });
  const owner = await open();
  await owner.goto(`${url}/#${ids[`${top}/`]}`);
  await signIn(owner);
  await heading(owner, top).waitFor();
  const link = await makeLink(owner, "Reise", SECRET);
  const other = await makeLink(owner, "Geheim.txt");

  const guest = await open();
  const asked: string[] = [];
  guest.context().on("request", (request) => {
    asked.push(request.url(), request.headers()["referer"] ?? "");
  });
  await guest.goto(link);
  await heading(guest, "Passwort eingeben").waitFor();
  await see(guest, "password");
  await guest.getByLabel("Passwort").fill("falsch, aber lang");
  await guest.keyboard.press("Enter");
  await guest.getByRole("alert").getByText("Das Passwort ist falsch.").waitFor();
  await guest.getByLabel("Passwort").fill(SECRET);
  await guest.keyboard.press("Enter");
  await heading(guest, "Reise").waitFor();
  await row(guest, "Bild.png").locator(".th canvas").waitFor();
  assert.equal(await row(guest, "").count(), 3);
  await see(guest, "folder");
  // There is nothing else for a visitor, and nothing of what is around it.
  assert.doesNotMatch(await guest.locator("html").innerHTML(), new RegExp(`Geheim|${top}|Hochladen|Papierkorb|Einstellungen|MacBook`));

  await file(guest, "Notizen.md").click();
  const notes = look(guest, "Notizen.md");
  await notes.getByText("Der Zug fährt um neun.").waitFor();
  assert.equal(await notes.getByText("Versionen").count(), 0);
  assert.equal(await notes.getByRole("button", { name: "In den Papierkorb" }).count(), 0);
  await see(guest, "file");
  const [saved] = await Promise.all([guest.waitForEvent("download"), notes.getByRole("link", { name: "Herunterladen" }).click()]);
  assert.equal(saved.suggestedFilename(), "Notizen.md");
  assert.equal(await readFile(await saved.path(), "utf8"), "Der Zug fährt um neun.");
  await guest.keyboard.press("ArrowLeft");
  await look(guest, "Bild.png").getByRole("img", { name: "Bild.png" }).waitFor();
  await guest.keyboard.press("Escape");
  await dialogs(guest).waitFor({ state: "detached" });
  const [picture] = await Promise.all([
    guest.waitForEvent("download"),
    row(guest, "Bild.png").getByRole("button", { name: /^.?Bild\.png.? herunterladen$/ }).click(),
  ]);
  assert.ok((await readFile(await picture.path())).equals(PNG));

  await file(guest, "Karten").click();
  await heading(guest, "Karten").waitFor();
  await file(guest, "Weg.txt").waitFor();
  await guest.goBack();
  await heading(guest, "Reise").waitFor();
  // The browser is let in already.
  await guest.reload();
  await file(guest, "Karten").waitFor();

  // Two links in one browser, and one in the browser that is signed in.
  for (const page of [guest, owner]) {
    const second = await page.context().newPage();
    await second.goto(other);
    await heading(second, "Für dich freigegeben").waitFor();
    await file(second, "Geheim.txt").waitFor();
    await second.close();
  }
  await guest.reload();
  await file(guest, "Karten").waitFor();
  await owner.reload();
  await heading(owner, top).waitFor();

  await openSettings(owner);
  await dialogs(owner).getByRole("button", { name: new RegExp(`^Link zu .?${top}/Reise.? beenden$`) }).click();
  await dialogs(owner).last().getByRole("button", { name: "Beenden", exact: true }).click();
  await said(owner, "Der Link ist beendet.");
  await file(guest, "Karten").click();
  await heading(guest, "Dieser Link gilt nicht").waitFor();
  assert.doesNotMatch(await guest.locator("body").innerHTML(), /Reise|Karten|Notizen/);
  await see(guest, "over");

  const secrets = [link, other].map((one) => one.split("#")[1] ?? "?");
  assert.ok(asked.some((address) => address.includes("/file/")));
  assert.deepEqual(asked.filter((address) => secrets.some((secret) => address.includes(secret))), []);
}
