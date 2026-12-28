// What moves ends where it belongs, holds nobody up, and is calm for those who want that. In Chrome.

import assert from "node:assert/strict";
import { test } from "node:test";
import type { Page } from "playwright-core";
import { file, heading, item, menuOf, openIn, row, still, undo, VIEW } from "./chrome.ts";

/** Everything that somebody can do here and that is seen to move. */
const STEPS: Record<string, (page: Page) => Promise<void>> = {
  "a folder": (page) => file(page, "Studium").click(),
  "a file": (page) => file(page, "Tafelbild.png").click(),
  "the next file": (page) => page.keyboard.press("ArrowRight"),
  "closing the file": (page) => page.keyboard.press("Escape"),
  tiles: (page) => page.getByRole("button", { name: "Kacheln" }).click(),
  list: (page) => page.getByRole("button", { name: "Liste" }).click(),
  "another order": (page) => page.getByRole("button", { name: "Größe" }).click(),
  "a menu": (page) => menuOf(page, "Noten.csv").click(),
  "deleting it": (page) => item(page, "In den Papierkorb").click(),
  "taking it back": (page) => undo(page).click(),
  "no sidebar": (page) => page.keyboard.press("ControlOrMeta+."),
  "the sidebar": (page) => page.keyboard.press("ControlOrMeta+."),
  "the search": (page) => page.keyboard.press("ControlOrMeta+k"),
  "closing the search": (page) => page.keyboard.press("Escape"),
  back: async (page) => void (await page.goBack()),
};

/** Where everything is that can be seen, to a hundredth of a pixel. */
const places = (page: Page) =>
  page.evaluate(() =>
    [...document.querySelectorAll("#app *, dialog, dialog *")]
      .filter((one) => !one.closest(".gone, .leaving") && one.checkVisibility())
      .map((one) => {
        const { left, top, width, height } = one.getBoundingClientRect();
        return [`${one.localName}.${one.classList}`, ...[left, top, width, height].map((at) => Math.round(at * 100) / 100)];
      }),
  );

test("every motion ends exactly where things stay, and lasts less than a second", async (t) => {
  const { page } = await openIn(t);
  for (const [what, act] of Object.entries(STEPS)) {
    await act(page);
    await page.waitForTimeout(60);
    const times = await page.evaluate(() => {
      const all = document.getAnimations().filter((one) => !(one.effect as KeyframeEffect).target?.closest(".gone, .leaving"));
      return all.map((one) => {
        one.pause();
        const end = Number(one.effect?.getComputedTiming().endTime ?? 0);
        one.currentTime = end - 0.001;
        return end;
      });
    });
    assert.ok(times.every((time) => time <= 700), `${what}: ${times}`);
    const before = await places(page);
    await page.evaluate(() => {
      for (const one of document.getAnimations()) if (one.playState === "paused") one.finish();
    });
    await still(page);
    const after = await places(page);
    const moved = after.filter((place, at) => {
      const was = before[at];
      return !was || was[0] !== place[0] || place.some((value, index) => index > 0 && Math.abs(Number(value) - Number(was[index])) > 0.6);
    });
    assert.deepEqual(moved.slice(0, 3), [], `${what} jumps at its end`);
  }
});

test("nobody waits for a motion: the next press counts, and only the last one stays", async (t) => {
  const { page, ids } = await openIn(t);
  await file(page, "Studium").click();
  await file(page, "Noten.csv").waitFor();
  // Faster than anybody: each one comes in the middle of the one before.
  await page.evaluate((id) => {
    const link = (name: string) =>
      [...document.querySelectorAll<HTMLElement>("#side a, #stage > .view:not(.gone) .go")].find((one) => one.textContent === name);
    for (const name of ["Papierkorb", "Zuletzt", "Alle Dateien", "Studium", "Lineare Algebra"]) link(name)?.click();
    if (!id) throw new Error("no folder");
  }, ids["Studium"]);
  await heading(page, "Lineare Algebra").waitFor();
  for (let presses = 0; presses < 6; presses += 1) await page.keyboard.press("ControlOrMeta+.");
  for (const name of ["Kacheln", "Liste", "Kacheln"]) await page.getByRole("button", { name }).click();
  await still(page);
  await page.waitForTimeout(300);
  assert.equal(await page.locator("#stage > .view").count(), 1);
  assert.equal(await page.locator(".ghosts > *, .moving").count(), 0);
  assert.equal(await row(page, "Blatt").count(), 3);
  await page.locator(`${VIEW} .fs.g`).waitFor();
});

test("whoever wants less motion gets short fades, and nothing that travels", async (t) => {
  const { page } = await openIn(t, "", { reducedMotion: "reduce" });
  await page.evaluate(() => {
    const seen: string[] = [];
    Object.assign(window, { seen });
    const { animate } = Element.prototype;
    Element.prototype.animate = function (keys, options) {
      const time = typeof options === "number" ? options : Number(options?.duration);
      if (time > 200 || /transform|translate|scale/.test(JSON.stringify(keys))) seen.push(`${this.className}: ${time} ${JSON.stringify(keys)}`);
      return animate.call(this, keys, options);
    };
  });
  for (const act of Object.values(STEPS)) {
    await act(page);
    await still(page);
    const slow = await page.evaluate(() =>
      document.getAnimations().filter((one) => Number(one.effect?.getComputedTiming().endTime) > 200).length,
    );
    assert.equal(slow, 0);
  }
  assert.deepEqual(await page.evaluate(() => (window as unknown as { seen: string[] }).seen), []);
});
