// The app on a phone. In Chrome.

import assert from "node:assert/strict";
import { test } from "node:test";
import { file, open, openIn, PHONE, row, SHOTS, still } from "./chrome.ts";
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
