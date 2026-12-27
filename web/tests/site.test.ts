// The website in the Google Chrome of this computer, served as the API of the web app says.

import assert from "node:assert/strict";
import { existsSync, mkdirSync, readFileSync } from "node:fs";
import { createServer, type Server } from "node:http";
import type { AddressInfo } from "node:net";
import { extname } from "node:path";
import { fileURLToPath } from "node:url";
import { after, before, test, type TestContext } from "node:test";
import { chromium, type Browser, type Page } from "playwright-core";

const WEB = fileURLToPath(new URL("..", import.meta.url));
/** Not that of today, to see that the page has it from the server. */
const NAME = "Testname";
const POLICY =
  "default-src 'none'; style-src 'self'; img-src 'self'; font-src 'self'; " +
  "base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
const TYPES: Record<string, string> = {
  ".html": "text/html; charset=utf-8",
  ".css": "text/css",
  ".svg": "image/svg+xml",
  ".webp": "image/webp",
  ".woff2": "font/woff2",
};

let browser: Browser;
let server: Server;
let address: string;

before(async () => {
  browser = await chromium.launch({ channel: "chrome", headless: true });
  server = createServer((request, response) => {
    const path = request.url === "/" ? "/site/index.html" : (request.url ?? "");
    const file = WEB + path.replace(/^\/shared\//, "/");
    if (!/^\/(site|shared)\/[\w/.-]+$/.test(path) || path.includes("..") || !existsSync(file)) {
      response.writeHead(404).end();
      return;
    }
    const type = TYPES[extname(file)] ?? "application/octet-stream";
    response.writeHead(200, { "content-type": type, "content-security-policy": POLICY });
    const bytes = readFileSync(file);
    response.end(path.endsWith(".html") ? String(bytes).replaceAll("{{name}}", NAME) : bytes);
  });
  await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
  address = `http://127.0.0.1:${(server.address() as AddressInfo).port}/`;
});

after(async () => {
  await browser.close();
  server.close();
});

/** Without scripts. Fails at the end if anything was refused, missing or asked of another server. */
async function open(
  t: TestContext,
  width: number,
  colorScheme: "light" | "dark" = "light",
): Promise<Page> {
  const viewport = { width, height: width < 800 ? 844 : 900 };
  const context = await browser.newContext({ viewport, colorScheme, javaScriptEnabled: false });
  const page = await context.newPage();
  const problems: string[] = [];
  page.on("console", (message) => problems.push(message.text()));
  page.on("requestfailed", (request) => problems.push(`failed: ${request.url()}`));
  page.on("response", (response) => {
    if (response.status() !== 200) problems.push(`${response.status()}: ${response.url()}`);
  });
  page.on("request", (request) => {
    if (!request.url().startsWith(address)) problems.push(`elsewhere: ${request.url()}`);
  });
  t.after(async () => {
    await context.close();
    assert.deepEqual(problems, []);
  });
  await page.goto(address, { waitUntil: "networkidle" });
  return page;
}

test("the page says what it is and leads to the app", async (t) => {
  const page = await open(t, 1440);
  assert.equal(await page.title(), `${NAME}: Deine Dateien. Dein Server.`);
  assert.equal(await page.locator("html").getAttribute("lang"), "de");
  assert.equal(await page.locator("h1").count(), 1);
  for (const landmark of ["banner", "navigation", "main", "contentinfo"] as const) {
    assert.equal(await page.getByRole(landmark).count(), 1, landmark);
  }
  assert.ok((await page.getByRole("banner").innerText()).includes(NAME));
  const links = await page
    .getByRole("link")
    .evaluateAll((all) => all.map((link) => `${link.textContent} ${link.getAttribute("href")}`));
  assert.deepEqual(links, [
    "Zum Inhalt #inhalt",
    "Funktionen #funktionen",
    "App öffnen /app",
    "App öffnen /app",
    "App öffnen /app",
    "Luca Kammerer https://lucakammerer.de",
    "Impressum https://lucakammerer.de/impressum",
    "Datenschutz https://lucakammerer.de/datenschutz",
  ]);
  const fonts = await page.evaluate(() =>
    [...document.fonts].filter((font) => font.status === "loaded").map((font) => font.family),
  );
  assert.deepEqual([...new Set(fonts)].sort(), ["Inter", "Newsreader"]);
});

test("the keyboard reaches every link, and skips the menu if asked to", async (t) => {
  const page = await open(t, 1440);
  const focused = () =>
    page.evaluate(() => {
      const element = document.activeElement as HTMLElement;
      const { outlineStyle, clipPath } = getComputedStyle(element);
      return { text: element.innerText.trim(), isSeen: outlineStyle === "solid" && clipPath === "none" };
    });
  const seen: string[] = [];
  for (let presses = 0; presses < 8; presses += 1) {
    await page.keyboard.press("Tab");
    const { text, isSeen } = await focused();
    assert.ok(isSeen, `nobody sees that ${text} has the focus`);
    seen.push(text);
  }
  assert.deepEqual(seen, await page.getByRole("link").allInnerTexts());

  await page.goto(address);
  await page.keyboard.press("Tab");
  await page.keyboard.press("Enter");
  await page.keyboard.press("Tab");
  const isInMain = await page.evaluate(() => !!document.activeElement?.closest("main"));
  assert.ok(isInMain, "the link to the content leads somewhere else");
});

test("every picture of the app has the size that the page keeps free for it", async (t) => {
  for (const [width, scheme] of [[1440, "light"], [1440, "dark"], [390, "light"], [390, "dark"]] as const) {
    const page = await open(t, width, scheme);
    const pictures = await page.locator("picture").evaluateAll((all) =>
      all.map((picture) => {
        const image = picture.querySelector("img");
        const name = image?.currentSrc ?? "";
        const used = [...picture.querySelectorAll("source, img")].find((element) =>
          name.endsWith(element.getAttribute("srcset") ?? element.getAttribute("src") ?? "none"),
        );
        const kept = `${used?.getAttribute("width")} ${used?.getAttribute("height")}`;
        return { name, kept, alt: image?.alt, real: `${image?.naturalWidth} ${image?.naturalHeight}` };
      }),
    );
    assert.equal(pictures.length, 3);
    for (const { name, kept, real, alt } of pictures) {
      assert.ok(name.endsWith(`-${scheme}.webp`), `${name} is not ${scheme}`);
      assert.equal(kept, real, name);
      assert.ok(alt, name);
    }
  }
});

test("nothing scrolls sideways", async (t) => {
  for (const width of [320, 390, 820, 1440]) {
    const page = await open(t, width);
    const inner = await page.evaluate(() => document.documentElement.scrollWidth);
    assert.ok(inner <= width, `${inner} px at ${width} px`);
  }
});

/** The lowest contrast of white with any pixel of these pictures. */
async function lowestContrast(pictures: string[]): Promise<number> {
  const page = await browser.newPage();
  const lowest = await page.evaluate(async (all) => {
    let brightest = 0;
    for (const picture of all) {
      const blob = await (await fetch(`data:image/png;base64,${picture}`)).blob();
      const bitmap = await createImageBitmap(blob);
      const canvas = new OffscreenCanvas(bitmap.width, bitmap.height);
      const context = canvas.getContext("2d");
      if (!context) throw new Error("no canvas");
      context.drawImage(bitmap, 0, 0);
      const { data } = context.getImageData(0, 0, bitmap.width, bitmap.height);
      for (let at = 0; at < data.length; at += 4) {
        const [r = 0, g = 0, b = 0] = [...data.subarray(at, at + 3)].map((value) => {
          const part = value / 255;
          return part <= 0.04045 ? part / 12.92 : ((part + 0.055) / 1.055) ** 2.4;
        });
        brightest = Math.max(brightest, 0.2126 * r + 0.7152 * g + 0.0722 * b);
      }
    }
    return 1.05 / (brightest + 0.05);
  }, pictures);
  await page.close();
  return lowest;
}

test("the text on the picture is readable", async (t) => {
  const tooLittle: string[] = [];
  const look = async (width: number) => {
    const page = await open(t, width);
    for (const selector of [".brand", ".to-features", ".lead h1", ".lead p"]) {
      const text = page.locator(selector);
      if (!(await text.isVisible())) continue;
      // Each line for itself, because the picture beside a short line does not matter.
      const lines = await text.evaluate((element) => {
        const { color } = getComputedStyle(element);
        if (color !== "rgb(255, 255, 255)") throw new Error(`the text is ${color}`);
        (element as HTMLElement).style.color = "transparent";
        const range = document.createRange();
        const texts = [...element.childNodes].filter((node) => node.nodeType === Node.TEXT_NODE);
        return texts.flatMap((node) => {
          range.selectNode(node);
          return [...range.getClientRects()].map((line) => line.toJSON());
        });
      });
      const pictures: string[] = [];
      for (const clip of lines.filter((line) => line.width > 1)) {
        pictures.push((await page.screenshot({ clip })).toString("base64"));
      }
      assert.ok(pictures.length > 0);
      const contrast = await lowestContrast(pictures);
      if (contrast < 4.5) tooLittle.push(`${selector} at ${width} px: ${contrast.toFixed(2)}`);
    }
  };
  await Promise.all([320, 390, 600, 820, 1024, 1440, 1920, 2560].map(look));
  assert.deepEqual(tooLittle, []);
});

test("pictures of the page, for people to look at", async (t) => {
  mkdirSync(`${WEB}shots`, { recursive: true });
  for (const width of [390, 1440]) {
    for (const scheme of ["light", "dark"] as const) {
      const page = await open(t, width, scheme);
      const path = `${WEB}shots/site-${width}-${scheme}.png`;
      await page.screenshot({ path, fullPage: true });
    }
  }
});
