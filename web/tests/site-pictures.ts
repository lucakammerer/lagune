// Makes the pictures that show the app: node web/tests/site-pictures.ts http://localhost:8000
// The address is that of a running `lagune-server site`. For the website (site/social-*.png), for the preview of the
// repository (docs/github.png) and for the README (docs/lagune.png).

import { readFileSync } from "node:fs";
import { argv } from "node:process";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright-core";

const web = (file: string) => fileURLToPath(new URL(`../${file}`, import.meta.url));
const name = readFileSync(web("name.txt"), "utf8").trim();
const icon = readFileSync(web("icons/icon.svg"), "utf8");
const lagoon = readFileSync(web("site/day.webp")).toString("base64");

const PICTURES = [
  { file: "site/social-de.png", language: "de", width: 1200, height: 630, words: "Dateien auf dem eigenen Server" },
  { file: "site/social-en.png", language: "en", width: 1200, height: 630, words: "Files on your own server" },
  { file: "../docs/github.png", language: "en", width: 1280, height: 640, words: "Files on your own server" },
];

const browser = await chromium.launch({ channel: "chrome", headless: true, args: ["--force-color-profile=srgb"] });

async function openApp(language: string, width: number, height: number) {
  const locale = language === "de" ? "de-DE" : "en-GB";
  const page = await browser.newPage({ viewport: { width, height }, colorScheme: "light", locale, timezoneId: "Europe/Berlin" });
  await page.goto(new URL(`/demo/?lang=${language}`, argv[2]).href, { waitUntil: "networkidle" });
  return page;
}

for (const { file, language, width, height, words } of PICTURES) {
  // As on the website: the app stands in the lagoon, and what does not fit goes over the lower edge.
  const app = await openApp(language, 1280, 900);
  await app.waitForTimeout(1000);
  const shot = (await app.screenshot()).toString("base64");
  const page = await browser.newPage({ viewport: { width, height } });
  // The horizon is at 40.385 % of the picture, see --share in site.css, and here 330 px from the top.
  await page.setContent(`<!doctype html><style>
      body { margin: 0; height: 100vh; overflow: hidden; color: #06282d; text-align: center;
             background: url(data:image/webp;base64,${lagoon}) 50% -258px / 1400px 1456px;
             font: 600 26px/36px -apple-system, system-ui, sans-serif; -webkit-font-smoothing: antialiased; }
      p { display: flex; justify-content: center; gap: 12px; margin: 44px 0 14px; }
      svg { width: 36px; height: 36px; }
      h1 { margin: 0; font-size: 68px; line-height: 76px; font-weight: 650; letter-spacing: -0.042em; }
      img { width: 960px; margin-top: 44px; border-radius: 14px; box-shadow: 0 0 0 0.5px rgb(0 0 0 / 0.085), 0 24px 60px rgb(3 34 40 / 0.28); }
    </style><p>${icon}${name}</p><h1>${words}</h1><img alt="" src="data:image/png;base64,${shot}">`);
  await page.locator("img").evaluate((image) => (image as HTMLImageElement).decode());
  await page.screenshot({ path: web(file) });
}

const page = await openApp("en", 1440, 900);
await page.locator("nav, aside").getByText("Studium", { exact: true }).click();
await page.getByText("Zusammenfassung.pdf").waitFor();
await page.mouse.move(720, 860);
await page.waitForTimeout(1500);
await page.screenshot({ path: web("../docs/lagune.png") });
await browser.close();
