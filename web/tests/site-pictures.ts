// Takes the pictures of the app for the website, light and dark, puts them into web/site/ and their
// sizes into the page. It only looks: nothing of the account changes, and it signs out at the end.
//   APP=http://127.0.0.1:4848/app ACCOUNT=demo PASSWORD=... node tests/site-pictures.ts
// `CHROME` is the path of another Chrome than the installed one. The account has only made-up data,
// with files and folders at the top, and three versions of `Packliste.txt`,
// and `Linsensuppe (conflict).md` beside `Linsensuppe.md`.

import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { type BrowserContextOptions, chromium, type Page } from "playwright-core";

const { APP, ACCOUNT, PASSWORD, CHROME } = process.env;
if (!APP || !ACCOUNT || !PASSWORD) throw new Error("APP, ACCOUNT and PASSWORD are missing");
const SITE = fileURLToPath(new URL("../site/", import.meta.url));

interface Picture {
  name: string;
  width: number;
  height: number;
  /** What is opened, one after the other. */
  path: string[];
  /** Only this part of the window, with some space around it. */
  part?: string;
  /** The space above it, if not the usual one: without the line that begins the list. */
  above?: number;
}

/** What is at the top. The pictures are public, so nothing else that is there for now may be on them. */
const FOLDERS = ["Fotos", "Notizen", "Reisen", "Rezepte", "Studium"];
const TRIP = ["Reisen", "Lissabon 2027"];
const PICTURES: Picture[] = [
  { name: "app", width: 1360, height: 680, path: [] },
  { name: "app-phone", width: 390, height: 420, path: [] },
  { name: "folder", width: 390, height: 844, path: TRIP, part: "table.files" },
  {
    name: "versions",
    width: 390,
    height: 844,
    path: [...TRIP, "Packliste.txt"],
    part: ".versions",
    above: -2,
  },
  { name: "both", width: 390, height: 844, path: ["Rezepte"], part: "table.files" },
];
const SPACE = 16;

const browser = await chromium.launch(CHROME ? { executablePath: CHROME } : { channel: "chrome" });
const german: BrowserContextOptions = { locale: "de-DE", timezoneId: "Europe/Berlin" };

const session = await browser.newContext(german);
const signedIn = await session.newPage();
await signedIn.goto(APP);
await signedIn.locator("[autocomplete=username]").fill(ACCOUNT);
await signedIn.locator("[autocomplete=current-password]").fill(PASSWORD);
await signedIn.keyboard.press("Enter");
await signedIn.locator("#view h1").waitFor();
const storageState = await session.storageState();

async function take({ width, height, path, part, above = SPACE }: Picture, colorScheme: "light" | "dark") {
  const context = await browser.newContext({
    ...german,
    viewport: { width, height },
    deviceScaleFactor: width < 800 ? 3 : 2,
    colorScheme,
    storageState,
  });
  const page = await context.newPage();
  page.setDefaultTimeout(10_000);
  await page.goto(APP ?? "");
  const view = page.locator("#view");
  for (const name of path) await view.getByRole("link", { name }).first().click();
  if (part) await view.locator(part).getByText(/^Heute|^Gestern|\d/).first().waitFor();
  else await view.getByRole("link").first().waitFor();
  await page.mouse.move(0, 0);
  await page.waitForLoadState("networkidle");
  await page.evaluate(async () => {
    (document.activeElement as HTMLElement | null)?.blur();
    await document.fonts.ready;
  });
  if (!part) return page.screenshot();
  const box = await view.locator(part).boundingBox();
  if (!box) throw new Error(`nothing to see of ${part}`);
  const clip = {
    x: box.x - SPACE,
    y: box.y - above,
    width: box.width + 2 * SPACE,
    height: box.height + above + SPACE,
  };
  return page.screenshot({ clip });
}

/** The browser makes the small file, so nothing else has to be installed. */
async function toWebp(page: Page, png: Buffer) {
  const made = await page.evaluate(async (data) => {
    const blob = await (await fetch(`data:image/png;base64,${data}`)).blob();
    const bitmap = await createImageBitmap(blob);
    const canvas = document.createElement("canvas");
    const { width, height } = bitmap;
    Object.assign(canvas, { width, height });
    canvas.getContext("2d")?.drawImage(bitmap, 0, 0);
    return { url: canvas.toDataURL("image/webp", 0.9), width, height };
  }, png.toString("base64"));
  return { ...made, bytes: Buffer.from(made.url.slice(made.url.indexOf(",") + 1), "base64") };
}

try {
  const tiles = signedIn.locator("#view .tile b");
  await tiles.first().waitFor();
  const there = await tiles.allTextContents();
  if (String(there) !== String(FOLDERS)) throw new Error(`not only the demo is there: ${there}`);

  const blank = await browser.newPage();
  const schemes = ["light", "dark"] as const;
  const all = PICTURES.flatMap((picture) => schemes.map((scheme) => ({ picture, scheme })));
  const taken = await Promise.all(
    all.map(async ({ picture, scheme }) => ({
      file: `${picture.name}-${scheme}.webp`,
      ...(await toWebp(blank, await take(picture, scheme))),
    })),
  );
  // Only now, so that a run that fails leaves no page with half of the new pictures.
  let html = readFileSync(`${SITE}index.html`, "utf8");
  for (const { file, bytes, width, height } of taken) {
    writeFileSync(SITE + file, bytes);
    const size = new RegExp(`("/site/${file}"\\s+width=")\\d+("\\s+height=")\\d+`);
    if (!size.test(html)) throw new Error(`the page does not have ${file}`);
    html = html.replace(size, `$1${width}$2${height}`);
    console.log(`${file} ${width} x ${height}, ${Math.round(bytes.length / 1024)} KB`);
  }
  writeFileSync(`${SITE}index.html`, html);
} finally {
  await signedIn.getByRole("button", { name: "Einstellungen" }).click();
  await signedIn.getByRole("button", { name: "Abmelden" }).click();
  await signedIn.getByRole("heading", { name: "Anmelden" }).waitFor();
  await browser.close();
}
