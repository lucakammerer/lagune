// Makes the pictures of the website from its mark: node web/tests/site-pictures.ts

import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright-core";

const at = (name: string) => fileURLToPath(new URL(`../site/${name}`, import.meta.url));
const icon = readFileSync(at("icon.svg"), "utf8");
/** Without its round corners. A phone cuts those itself, and shows black where there is nothing. */
const square = icon.replace(' rx="12"', "");

const PAGES: [string, number, number, string][] = [
  ["icon-180.png", 180, 180, square],
  [
    "social.png",
    1200,
    630,
    `<style>
      body { display: grid; align-content: center; padding: 0 96px; background: #eaf0f1; color: #1d1d1f;
             font: 700 92px/1.04 -apple-system, system-ui, sans-serif; letter-spacing: -0.036em; }
      p { display: flex; align-items: center; gap: 24px; margin: 0 0 48px; font-size: 44px; letter-spacing: -0.02em; }
      p svg { width: 84px; height: 84px; }
    </style><p>${icon}Lagune</p><div>Dateien auf dem<br>eigenen Server</div>`,
  ],
];

const browser = await chromium.launch({ channel: "chrome", headless: true });
for (const [name, width, height, body] of PAGES) {
  const page = await browser.newPage({ viewport: { width, height } });
  await page.setContent(`<!doctype html><style>body { margin: 0; height: 100vh; }</style>${body}`);
  await page.locator("svg").evaluate((svg, isAlone) => {
    if (isAlone) svg.setAttribute("style", "display: block; width: 100vw; height: 100vh");
  }, name.startsWith("icon"));
  await page.screenshot({ path: at(name) });
}
await browser.close();
