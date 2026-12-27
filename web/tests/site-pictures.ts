// Takes the pictures of the app for the website, light and dark, and puts them into web/site/:
//   APP=http://localhost:4848/app ACCOUNT=demo PASSWORD=demo node tests/site-pictures.ts
// The account has only made-up data, and at least this:
// - two devices, `Laptop` and `Arbeitsrechner`, that have confirmed the newest state
// - a folder `Studium` with three folders and with `Zusammenfassung.pdf` in three versions
// - in it `Mitschrift.md` and `Mitschrift (conflict).md`, the name that the engine gives to the second one

import { writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { chromium, type Locator, type Page } from "playwright-core";

const { APP, ACCOUNT, PASSWORD, OUT } = process.env;
if (!APP || !ACCOUNT || !PASSWORD) throw new Error("APP, ACCOUNT and PASSWORD are missing");
const SITE = OUT ?? fileURLToPath(new URL("../site/", import.meta.url));

interface Picture {
  name: string;
  width: number;
  height: number;
  /** Goes there, and says where a detail begins. Without one, the picture is the whole window. */
  show: (page: Page) => Promise<Locator | undefined>;
}

const open = (page: Page, name: string) =>
  page.getByRole("main").getByText(name, { exact: true }).first().click();

const PICTURES: Picture[] = [
  {
    name: "app",
    width: 1360,
    height: 680,
    show: async (page) => {
      await open(page, "Studium");
      await open(page, "Zusammenfassung.pdf");
      await page.getByRole("heading", { name: "Ältere Versionen" }).waitFor();
      return undefined;
    },
  },
  {
    name: "app-phone",
    width: 390,
    height: 420,
    show: async (page) => {
      await open(page, "Studium");
      await page.getByRole("heading", { name: "Studium" }).waitFor();
      return undefined;
    },
  },
  {
    name: "devices",
    width: 390,
    height: 844,
    show: async (page) => {
      await page.locator(".menu-open").click();
      return page.getByText("Geräte", { exact: true }).last();
    },
  },
  {
    name: "versions",
    width: 390,
    height: 844,
    show: async (page) => {
      await open(page, "Studium");
      await open(page, "Zusammenfassung.pdf");
      return page.getByRole("heading", { name: "Ältere Versionen" });
    },
  },
  {
    name: "both",
    width: 390,
    height: 844,
    show: async (page) => {
      await open(page, "Studium");
      return page.getByRole("main").getByText("Mitschrift (conflict).md", { exact: true });
    },
  },
];
/** A detail in pixels, with the space above what it begins with. */
const DETAIL = { width: 350, height: 175, above: 20 };

/** The browser makes the small file, so nothing else has to be installed. */
async function toWebp(page: Page, png: Buffer): Promise<Buffer> {
  const url = await page.evaluate(async (data) => {
    const blob = await (await fetch(`data:image/png;base64,${data}`)).blob();
    const bitmap = await createImageBitmap(blob);
    const canvas = document.createElement("canvas");
    canvas.width = bitmap.width;
    canvas.height = bitmap.height;
    canvas.getContext("2d")?.drawImage(bitmap, 0, 0);
    return canvas.toDataURL("image/webp", 0.9);
  }, png.toString("base64"));
  return Buffer.from(url.slice(url.indexOf(",") + 1), "base64");
}

const executablePath = process.env["CHROME"];
const browser = await chromium.launch(executablePath ? { executablePath } : { channel: "chrome" });
const blank = await browser.newPage();
for (const colorScheme of ["light", "dark"] as const) {
  for (const { name, width, height, show } of PICTURES) {
    const context = await browser.newContext({
      viewport: { width, height },
      deviceScaleFactor: width < 800 ? 3 : 2,
      colorScheme,
      locale: "de",
      timezoneId: "Europe/Berlin",
      reducedMotion: "reduce",
    });
    const page = await context.newPage();
    page.setDefaultTimeout(10_000);
    await page.goto(APP);
    await page.locator("[autocomplete=username]").fill(ACCOUNT);
    await page.locator("[autocomplete=current-password]").fill(PASSWORD);
    await page.keyboard.press("Enter");
    const start = await show(page);
    await page.waitForLoadState("networkidle");
    let clip;
    if (start) {
      await start.evaluate((element) => element.scrollIntoView({ block: "center" }));
      const box = await start.boundingBox();
      if (!box) throw new Error(`nothing to see for ${name}`);
      const { above, ...size } = DETAIL;
      clip = { x: Math.max(0, box.x - above), y: Math.max(0, box.y - above), ...size };
    }
    const png = await page.screenshot(clip ? { clip } : {});
    const webp = await toWebp(blank, png);
    writeFileSync(`${SITE}${name}-${colorScheme}.webp`, webp);
    console.log(`${name}-${colorScheme}.webp ${Math.round(webp.length / 1024)} KB`);
    await context.close();
  }
}
await browser.close();
