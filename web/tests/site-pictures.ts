// Makes the pictures of the website from its mark: node web/tests/site-pictures.ts
// With the address of a running `lagune-server site` it takes the picture for the README too:
// node web/tests/site-pictures.ts http://localhost:8000

import { mkdirSync, readFileSync } from "node:fs";
import { argv } from "node:process";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright-core";

const at = (file: string) => fileURLToPath(new URL(`../site/${file}`, import.meta.url));
const icon = readFileSync(at("icon.svg"), "utf8");
const name = readFileSync(at("../name.txt"), "utf8").trim();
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
    </style><p>${icon}${name}</p><div>Dateien auf dem<br>eigenen Server</div>`,
  ],
];

const browser = await chromium.launch({ channel: "chrome", headless: true });
for (const [file, width, height, body] of PAGES) {
  const page = await browser.newPage({ viewport: { width, height } });
  await page.setContent(`<!doctype html><style>body { margin: 0; height: 100vh; }</style>${body}`);
  await page.locator("svg").evaluate((svg, isAlone) => {
    if (isAlone) svg.setAttribute("style", "display: block; width: 100vw; height: 100vh");
  }, file.startsWith("icon"));
  await page.screenshot({ path: at(file) });
}
if (argv[2]) {
  // In English, as the README.
  const viewport = { width: 1440, height: 900 };
  const page = await browser.newPage({ viewport, colorScheme: "light", locale: "en-GB", timezoneId: "Europe/Berlin" });
  await page.goto(new URL("/demo/?lang=en", argv[2]).href, { waitUntil: "networkidle" });
  await page.locator("nav, aside").getByText("Studium", { exact: true }).click();
  await page.getByText("Zusammenfassung.pdf").waitFor();
  await page.mouse.move(viewport.width / 2, viewport.height - 40);
  await page.waitForTimeout(1500);
  const docs = fileURLToPath(new URL("../../docs/", import.meta.url));
  mkdirSync(docs, { recursive: true });
  await page.screenshot({ path: `${docs}lagune.png` });
}
await browser.close();
