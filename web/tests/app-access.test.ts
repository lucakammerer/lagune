// Who can use it: with a screen reader, with little contrast. In Chrome.

import { test } from "node:test";
import { file, heading, openDemo, openIn, pick, still } from "./chrome.ts";
import { newId } from "./server.ts";
import { check, visitAll } from "./visit.ts";

for (const colorScheme of ["light", "dark"] as const) {
  test(`everything has a role, a name and contrast: desk, ${colorScheme}`, async (t) => {
    const { page } = await openIn(t, "Studium", { colorScheme });
    await visitAll(page, async (what) => {
      // What fades in has less contrast for a moment.
      await still(page);
      await check(page, `${what}, ${colorScheme}`);
    });
  });
}

test("tiles, an empty folder, failures and the demo have roles, names and contrast", async (t) => {
  const { page, server } = await openIn(t, "Studium");
  for (const colorScheme of ["light", "dark"] as const) {
    await page.emulateMedia({ colorScheme });
    const see = async (what: string) => {
      await still(page);
      await check(page, `${what}, ${colorScheme}`);
    };
    await page.getByRole("button", { name: "Kacheln" }).click();
    await see("tiles");
    await page.getByRole("button", { name: "Liste" }).click();
    server.answer = 507;
    await pick(page, ["voll.txt", "x"]);
    await page.getByText("Der Speicher des Servers ist voll.").first().waitFor();
    await see("full");
    await page.locator("#uploads").getByRole("button", { name: "Schließen" }).click();
    server.answer = undefined;
    await page.getByRole("link", { name: "Leer" }).click();
    await page.getByText("Noch keine Dateien").waitFor();
    await see("empty");
    await page.goto(`${server.url}/#${newId()}`);
    await page.getByRole("heading", { name: "Das gibt es nicht mehr." }).waitFor();
    await see("gone");
    await page.getByRole("button", { name: "Zu den Dateien" }).click();
    await file(page, "Studium").click();
    await heading(page, "Studium").waitFor();
  }
  const demo = await openDemo(t);
  await check(demo.page, "demo");
  demo.server.isOver = true;
  await file(demo.page, "Studium").click();
  await demo.page.getByText("Diese Demo ist abgelaufen").waitFor();
  await still(demo.page);
  await check(demo.page, "demo is over");
});
