// The app on a phone. In Chrome.

import assert from "node:assert/strict";
import { test } from "node:test";
import { choose, dialogs, look, openIn, PHONE, row, said, SHOTS, still, undo } from "./chrome.ts";
import { check, visitAll } from "./visit.ts";

for (const colorScheme of ["light", "dark"] as const) {
  test(`everything has a role, a name and contrast: phone, ${colorScheme}`, async (t) => {
    const { page } = await openIn(t, "Studium", { ...PHONE, colorScheme });
    await visitAll(page, async (what) => {
      // What fades in has less contrast for a moment.
      await still(page);
      await check(page, `${what}, ${colorScheme}`);
    });
  });
}

test("the app fits a phone, and a finger", async (t) => {
  const { page } = await openIn(t, "Studium", { ...PHONE, deviceScaleFactor: 2 });
  await visitAll(page, async (what) => {
    await still(page);
    const [width, height] = await page.evaluate(() => {
      const { scrollWidth, scrollHeight } = document.documentElement;
      return [scrollWidth, scrollHeight];
    });
    assert.deepEqual([width, height], [390, 844], what);
    await page.screenshot({ path: `${SHOTS}phone-${what}.png` });
    // Whatever can be pressed is large enough for a finger, and in the window.
    const small = await page.evaluate(() => {
      const open = [...document.querySelectorAll("dialog[open]")].at(-1);
      return [...(open ?? document).querySelectorAll("button, a, input, label.check")]
        // The whole row of a file can be pressed.
        .map((one) => (one.matches(".f .go") ? (one.closest(".f") ?? one) : one))
        .filter((one) => one.checkVisibility() && !one.matches("#skip, input[type=checkbox]") && !one.closest("[inert]"))
        .map((one) => [one.textContent || one.ariaLabel, one.getBoundingClientRect()] as const)
        .filter(([, { width, height, left, right }]) => width > 0 && (height < 44 || width < 44 || left < 0 || right > 390))
        .map(([name, { width, height, left, right }]) => `${name}: ${width} x ${height}, ${left} to ${right}`);
    });
    assert.deepEqual(small, [], what);
  });
});

test("a finger near the upper line of a row opens that one, and not the one above it", async (t) => {
  const { page } = await openIn(t, "Studium", PHONE);
  for (const [name, below] of [["Noten.csv", 1], ["Tafelbild.png", 3], ["Zusammenfassung.pdf", 5]] as const) {
    await still(page);
    const place = await row(page, name).boundingBox();
    assert.ok(place);
    // Where the name begins, and at the left.
    for (const x of [place.x + 90, place.x + 12]) {
      await page.touchscreen.tap(x, place.y + below);
      await look(page, name).waitFor();
      await page.waitForTimeout(600);
      await page.goBack();
      await dialogs(page).waitFor({ state: "detached" });
      await page.waitForTimeout(600);
    }
  }
});

test("a folder in the trash shows on a phone too how many files are in it, and unfolds", async (t) => {
  const { page } = await openIn(t, "", PHONE);
  await choose(page, "Fotos", "In den Papierkorb");
  await undo(page).waitFor();
  await choose(page, "Studium", "In den Papierkorb");
  await said(page, "Studium liegt im Papierkorb.");
  await page.locator("#tabs").getByRole("link", { name: "Papierkorb" }).click();
  await row(page, "Studium").waitFor();
  assert.match(await row(page, "Studium").locator(".dt").innerText(), /^Heute, \d\d:\d\d · 13 Dateien$/);
  const arrow = row(page, "Studium").first().locator(".go > svg");
  const turned = () => arrow.evaluate((element) => getComputedStyle(element).transform);
  assert.equal(await turned(), "none");
  await still(page);
  await page.screenshot({ path: `${SHOTS}phone-trash-closed.png` });
  await row(page, "Studium").first().tap();
  await row(page, "Noten.csv").waitFor();
  await still(page);
  assert.match(await turned(), /^matrix\(0, 1, -1, 0/);
  await page.screenshot({ path: `${SHOTS}phone-trash-open.png` });
});
