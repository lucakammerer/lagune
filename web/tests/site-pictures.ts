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
const [, back, front] = /<rect.* fill="(#\w+)".*fill="(#\w+)"/.exec(icon) ?? [];
const mark = icon.replace(/<rect.*?\/>/, "");

const PICTURES = [
  { file: "site/social-de.png", language: "de", width: 1200, height: 630, words: "Dateien auf dem<br>eigenen Server" },
  { file: "site/social-en.png", language: "en", width: 1200, height: 630, words: "Files on your<br>own server" },
  { file: "../docs/github.png", language: "en", width: 1280, height: 640, words: "Files on your<br>own server" },
];

const browser = await chromium.launch({ channel: "chrome", headless: true, args: ["--force-color-profile=srgb"] });

async function openApp(language: string, width: number, height: number) {
  const locale = language === "de" ? "de-DE" : "en-GB";
  const page = await browser.newPage({ viewport: { width, height }, colorScheme: "light", locale, timezoneId: "Europe/Berlin" });
  await page.goto(new URL(`/demo/?lang=${language}`, argv[2]).href, { waitUntil: "networkidle" });
  return page;
}

for (const { file, language, width, height, words } of PICTURES) {
  // Larger than its place, so that no button is cut in the middle: what does not fit goes over the edge.
  const app = await openApp(language, 1280, 900);
  await app.waitForTimeout(1000);
  const shot = (await app.screenshot()).toString("base64");
  const page = await browser.newPage({ viewport: { width, height } });
  await page.setContent(`<!doctype html><style>
      body { margin: 0; height: 100vh; overflow: hidden; background: ${back}; color: ${front};
             font: 34px/40px -apple-system, system-ui, sans-serif; -webkit-font-smoothing: antialiased; }
      svg { position: absolute; left: 50px; top: 45px; width: 142px; }
      div { position: absolute; left: 73px; bottom: 66px; }
      b { display: block; margin-bottom: 16px; font-size: 60px; line-height: 64px; font-weight: 600; letter-spacing: -0.03em; }
      img { position: absolute; left: 500px; top: 72px; border-radius: 18px 0 0; }
    </style>${mark}<div><b>${name}</b>${words}</div><img alt="" src="data:image/png;base64,${shot}">`);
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
