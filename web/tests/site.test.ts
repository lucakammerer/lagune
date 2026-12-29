// The website in the Google Chrome of this computer, with the policy of the server. A small page stands
// in for the app: here only the way to it matters.

import assert from "node:assert/strict";
import { existsSync, mkdirSync, readdirSync, readFileSync, statSync } from "node:fs";
import { createServer, type Server } from "node:http";
import { createRequire } from "node:module";
import type { AddressInfo } from "node:net";
import { extname } from "node:path";
import { fileURLToPath } from "node:url";
import { after, before, test, type TestContext } from "node:test";
import { type Browser, type BrowserContextOptions, chromium, type Page } from "playwright-core";
import { pages } from "../site/make.ts";

const SITE = fileURLToPath(new URL("../site/", import.meta.url));
const SAMPLES = fileURLToPath(new URL("../../demo/", import.meta.url));
const SHOTS = fileURLToPath(new URL("../shots/", import.meta.url));
const AXE = readFileSync(createRequire(import.meta.url).resolve("axe-core/axe.min.js"), "utf8");

const HOME = "https://lagune.lucakammerer.de";
const ADDRESSES: Record<string, string> = {
  "/": "index.html",
  "/en": "en.html",
  "/datenschutz": "datenschutz.html",
};
const POLICY =
  "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; frame-src 'self'; " +
  "base-uri 'none'; form-action 'none'; frame-ancestors 'none'; " +
  "require-trusted-types-for 'script'; trusted-types 'none'";
const TYPES: Record<string, string> = {
  ".html": "text/html",
  ".css": "text/css",
  ".js": "text/javascript",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".webp": "image/webp",
  ".ico": "image/x-icon",
  ".xml": "application/xml",
};
/** The app, as far as the website knows it: its name in the transition, and a way back. */
const APP = `<!doctype html><title>Demo</title><meta name="viewport" content="width=device-width, initial-scale=1">
  <link rel="icon" href="/site/icon.svg"><link rel="stylesheet" href="/demo/app.css">
  <div id="app"><a id="leave" href="/" target="_top">Demo beenden</a></div>`;
const APP_STYLE = `@view-transition { navigation: auto; } body { margin: 0; }
  #app { position: fixed; inset: 0; background: #eceeee; view-transition-name: window; }`;

let browser: Browser;
let server: Server;
let address: string;

before(async () => {
  browser = await chromium.launch({ channel: "chrome", headless: true });
  server = createServer((request, response) => {
    const path = new URL(request.url ?? "", "http://x").pathname;
    const send = (type: string, body: string | Buffer, policy: string) => {
      response.writeHead(200, {
        "content-type": type,
        "content-security-policy": policy,
        "cross-origin-opener-policy": "same-origin",
        // Of the app the website learns by this what was on the screen, and nobody else anything.
        "referrer-policy": path === "/demo/" ? "same-origin" : "no-referrer",
      });
      response.end(body);
    };
    const own = "default-src 'self'; frame-ancestors 'self'";
    if (path === "/demo/") return send("text/html", APP, own);
    if (path === "/demo/app.css") return send("text/css", APP_STYLE, own);
    const name = ADDRESSES[path] ?? /^\/(?:site\/)?([\w-]+\.\w+)$/.exec(path)?.[1];
    // As on the server: a page has only its own address, and what has no type is not there.
    const type = TYPES[extname(name ?? "")];
    const isHidden = path.endsWith(".html") || path.startsWith("/site/") === /\.(ico|xml)$/.test(path);
    if (!name || !type || (!ADDRESSES[path] && isHidden) || !existsSync(SITE + name)) return response.writeHead(404).end();
    send(type, readFileSync(SITE + name), POLICY);
  });
  await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
  address = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
});

after(async () => {
  await browser.close();
  server.close();
});

const WIDE = { width: 1440, height: 900 };
const PHONE = { width: 390, height: 844 };
const finger = { viewport: PHONE, hasTouch: true, isMobile: true };

/** With `pace` every picture comes that many milliseconds after the one before, however fast the computer is, and the page
 * counts them in `data-pictures`. The water is there without a graphics card too then. Fails at the end if anything was refused, missing, broken or asked of another server. */
async function open(t: TestContext, path = "/", options: BrowserContextOptions = {}, pace?: number): Promise<Page> {
  const context = await browser.newContext({ viewport: WIDE, ...options });
  const page = await context.newPage();
  page.setDefaultTimeout(5000);
  const problems: string[] = [];
  // Without a graphics card Chrome says of itself that it is slow to look at a picture, for a screenshot or for the water.
  const isOwn = /^\[\.WebGL-\w+\]GL Driver Message \(OpenGL, Performance, .*GPU stall due to ReadPixels/;
  page.on("console", (message) => void (isOwn.test(message.text()) || problems.push(message.text())));
  page.on("pageerror", (error) => problems.push(String(error)));
  page.on("requestfailed", (request) => {
    // The browser asks for the icon last, and gives up on it if the test leaves the page before it is there.
    const isLeft = request.failure()?.errorText === "net::ERR_ABORTED" && request.url() === `${address}/site/icon.svg`;
    if (!isLeft) problems.push(`failed: ${request.url()}`);
  });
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
  if (pace) await page.addInitScript(keepPace, pace);
  await page.goto(address + path, { waitUntil: "networkidle" });
  return page;
}

function keepPace(pace: number) {
  const { getContext } = HTMLCanvasElement.prototype;
  HTMLCanvasElement.prototype.getContext = function (this: HTMLCanvasElement, kind: string, options?: object) {
    return getContext.call(this, kind, { ...options, failIfMajorPerformanceCaveat: false });
  } as typeof getContext;
  // Then the water does not wait for what it draws, and takes every computer for a fast one.
  WebGLRenderingContext.prototype.readPixels = () => {};
  const ask = window.requestAnimationFrame.bind(window);
  let now = 0;
  let pictures = 0;
  window.requestAnimationFrame = (draw) =>
    ask(() => {
      now = now ? now + pace : performance.now();
      document.documentElement.dataset.pictures = String((pictures += 1));
      draw(now);
    });
}

test("both languages come from page.html, and none is left in it", () => {
  for (const [name, content] of pages()) {
    assert.equal(readFileSync(SITE + name, "utf8"), content, `run node web/site/make.ts for ${name}`);
    assert.doesNotMatch(content, /\[\[|\]\]|\|\|/);
  }
});

test("every page has one heading, its landmarks, and links that lead somewhere", async (t) => {
  const elsewhere = new Set<string>();
  for (const path of Object.keys(ADDRESSES)) {
    const page = await open(t, path);
    assert.equal(await page.locator("html").getAttribute("lang"), path === "/en" ? "en" : "de");
    assert.equal(await page.locator("link[rel=canonical]").getAttribute("href"), HOME + path);
    assert.equal(await page.locator("h1").count(), 1);
    for (const landmark of ["banner", "main", "contentinfo"] as const) {
      assert.equal(await page.getByRole(landmark).count(), 1, `${landmark} in ${path}`);
    }
    const levels = await page.locator("h1, h2, h3").evaluateAll((all) => all.map(({ tagName }) => Number(tagName[1])));
    assert.ok(levels.every((level, at) => level <= (levels[at - 1] ?? 0) + 1), `${levels} in ${path}`);
    for (const link of await page.locator("a, link, script[src]").all()) {
      const target = (await link.getAttribute("href")) ?? (await link.getAttribute("src")) ?? "";
      if (target.startsWith("#")) assert.equal(await page.locator(target).count(), 1, target);
      else if (target.startsWith("/")) {
        const { status } = await fetch(address + target);
        assert.equal(status, 200, target);
      } else if (!target.startsWith(HOME)) elsewhere.add(target);
    }
  }
  assert.deepEqual([...elsewhere].sort(), [
    "https://github.com/lucakammerer/lagune",
    "https://github.com/lucakammerer/lagune#sync-a-folder",
    "https://github.com/lucakammerer/lagune/blob/main/docs/self-hosting.md#proxy-with-tls",
    "https://lucakammerer.de",
    "https://lucakammerer.de/impressum",
    "https://www.baden-wuerttemberg.datenschutz.de/",
    "https://www.cloudflare.com/de-de/privacypolicy/",
    "mailto:kontakt@lucakammerer.de",
  ]);
});

test("every page leads to the imprint and to the privacy page", async (t) => {
  for (const path of Object.keys(ADDRESSES)) {
    const footer = (await open(t, path)).getByRole("contentinfo");
    await footer.locator('a[href="https://lucakammerer.de/impressum"]').waitFor();
    await footer.locator('a[href="/datenschutz"]').waitFor();
    const author = footer.getByText(path === "/en" ? /^By Luca Kammerer$/ : /^Von Luca Kammerer$/);
    assert.equal(await author.getByRole("link").getAttribute("href"), "https://lucakammerer.de");
  }
});

test("the social pictures have the size that the pages say", () => {
  for (const [name, page] of pages()) {
    const file = name === "en.html" ? "social-en.png" : "social-de.png";
    assert.ok(page.includes(`"og:image" content="${HOME}/site/${file}"`));
    const picture = readFileSync(SITE + file);
    assert.ok(page.includes(`"og:image:width" content="${picture.readUInt32BE(16)}"`));
    assert.ok(page.includes(`"og:image:height" content="${picture.readUInt32BE(20)}"`));
  }
});

test("a search engine finds each page with its language, and what it is about", async (t) => {
  const seen = new Set<string>();
  for (const path of Object.keys(ADDRESSES)) {
    const page = await open(t, path);
    const about = await page.locator('meta[name="description"]').getAttribute("content");
    seen.add(`${await page.title()}: ${about}`);
    assert.equal(await page.locator('meta[name="robots"]').count(), 0);
    if (path === "/datenschutz") continue;
    const others = await page.locator("link[hreflang]").evaluateAll((all) =>
      all.map((link) => [link.getAttribute("hreflang"), link.getAttribute("href")]),
    );
    assert.deepEqual(others, [["de", `${HOME}/`], ["en", `${HOME}/en`], ["x-default", `${HOME}/`]]);
    const { offers, ...what } = JSON.parse((await page.locator('script[type="application/ld+json"]').textContent()) ?? "");
    assert.deepEqual([what["@type"], what.url, offers.price], ["SoftwareApplication", HOME + path, "0"]);
    // Nobody has rated it.
    assert.ok(!("aggregateRating" in what) && !("review" in what));
  }
  assert.equal(seen.size, Object.keys(ADDRESSES).length);
  const places = [...readFileSync(`${SITE}sitemap.xml`, "utf8").matchAll(/<loc>(.*?)<\/loc>/g)].map(([, place]) => place);
  assert.deepEqual(places, Object.keys(ADDRESSES).map((path) => HOME + path));
});

test("the command to install is the one in the README, and can be copied", async (t) => {
  /** Without the line breaks, which are only for the eye. */
  const plain = (command: string | undefined) => command?.replace(/\\\n/g, " ").replace(/\s+/g, " ").trim();
  const readme = readFileSync(new URL("../../README.md", import.meta.url), "utf8");
  const expected = plain(/docker run(?:.*\\\n)*.*/.exec(readme)?.[0]);
  assert.ok(expected, "the README has no command");
  for (const path of ["/", "/en"]) {
    const page = await open(t, path);
    const command = plain((await page.locator("pre").textContent()) ?? "");
    // The two values are only examples, and in the language of the page.
    const general = (command: string | undefined) => command?.replace(/(LAGUNE_ACCOUNT|LAGUNE_PASSWORD)=\S+/g, "$1=");
    assert.equal(general(command), general(expected));
    assert.match(command ?? "", path === "/" ? /=du .*=dein-passwort / : /=you .*=your-password /);
    await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
    const button = page.locator("[data-copy]");
    await button.click();
    await page.getByRole("button", { name: /^(Kopiert|Copied)$/ }).waitFor();
    assert.equal(plain(await page.evaluate(() => navigator.clipboard.readText())), command);
  }
});

test("what the page tells about files is so in the sample files", async (t) => {
  const page = await open(t);
  const devices = readdirSync(SAMPLES, { withFileTypes: true }).filter((entry) => entry.isDirectory());
  const paths = devices.flatMap(({ name }) =>
    readdirSync(SAMPLES + name, { recursive: true, encoding: "utf8" })
      .filter((path) => statSync(`${SAMPLES}${name}/${path}`).isFile())
      .map((path) => ({ path: path.normalize("NFC"), bytes: readFileSync(`${SAMPLES}${name}/${path}`) })),
  );
  const path = (await page.locator("#versions .path").evaluate((it) => it.childNodes[2]?.textContent ?? "")).trim();
  const versions = paths.filter((file) => file.path === path.replaceAll(" / ", "/")).map(({ bytes }) => String(bytes));
  assert.equal(new Set(versions).size, await page.locator(".versions li").count());

  await page.getByRole("button", { name: "Abgleichen" }).click();
  const names = await page.locator(".device li > span").evaluateAll((all) =>
    all.map((it) => it.firstChild?.textContent ?? ""),
  );
  assert.equal(new Set(names).size, 2);
  for (const name of names) assert.ok(paths.some((file) => file.path.endsWith(`/${name}`)), name);

  const size = paths.reduce((sum, { bytes }) => sum + bytes.length, 0);
  assert.ok(size < 3_000_000, `every visitor gets ${size} bytes`);
});

test("a version that comes back becomes a new one, and all the others stay", async (t) => {
  const page = await open(t);
  const rows = () => page.locator(".versions li").evaluateAll((all) =>
    all.map((row) => [...row.children].slice(0, 2).map((it) => it.textContent).join(": ")),
  );
  const before = await rows();
  const height = await page.evaluate(() => document.body.scrollHeight);
  await page.locator(".versions li").nth(2).getByRole("button").click();
  assert.deepEqual(await rows(), ["Gerade eben: Kapitel 1 und 2", ...before]);
  assert.equal(await page.evaluate(() => document.body.scrollHeight), height);
  await page.keyboard.press("Enter");
  assert.deepEqual(await rows(), before);
});

test("two changes become two files on both devices", async (t) => {
  const page = await open(t);
  const names = () => page.locator(".device").evaluateAll((all) =>
    all.map((device) =>
      [...device.querySelectorAll("li")].filter((row) => row.checkVisibility()).map((row) => row.innerText.split("\n")[0]),
    ),
  );
  const one = ["Mitschrift Woche 8.md"];
  assert.deepEqual(await names(), [one, one]);
  await page.getByRole("button", { name: "Abgleichen" }).click();
  // The name is that of `conflict_name` in the engine.
  const two = [...one, "Mitschrift Woche 8 (conflict).md"];
  assert.deepEqual(await names(), [two, two]);
  await page.getByRole("button", { name: "Nochmal von vorn" }).click();
  assert.deepEqual(await names(), [one, one]);
});

test("the window has the shape of the browser, and grows to the app at the same address", async (t) => {
  for (const options of [{ viewport: WIDE }, finger]) {
    const page = await open(t, "/", options);
    const { width, height } = options.viewport;
    const box = await page.locator(".window").boundingBox();
    // On a phone it is the upper part: as high as the screen it would be all there is.
    const shape = options === finger ? 1 / 1.16 : width / height;
    assert.ok(box && Math.abs(box.width / box.height - shape) < 0.01, JSON.stringify(box));
    const inner = await page.frames()[1]?.evaluate(() => [innerWidth, innerHeight]);
    assert.deepEqual(inner, [width, height]);

    await page.context().addInitScript(() => {
      if (self !== top) return;
      addEventListener("pagereveal", (event) => {
        document.documentElement.dataset["grows"] = String(!!(event as PageRevealEvent).viewTransition);
      });
    });
    await page.frames()[1]?.evaluate(() => (location.hash = "somewhere"));
    if (options === finger) await page.touchscreen.tap(box.x + box.width / 2, box.y + 60);
    else await page.locator(".lead").getByRole("link", { name: "Demo öffnen" }).click();
    await page.waitForURL(`${address}/demo/#somewhere`);
    await page.locator("[data-grows=true]").waitFor({ state: "attached" });

    await page.locator("#leave").click();
    await page.waitForURL(`${address}/`);
    await page.locator("[data-grows=true]").waitFor({ state: "attached" });
    // Not the first page of the app, but what was on the screen until now.
    await page.waitForFunction(() => document.querySelector("iframe")?.contentWindow?.location.hash === "#somewhere");
  }
});

test("on a phone the finger scrolls past the window, and the keyboard does not get lost in it", async (t) => {
  const page = await open(t, "/", finger);
  assert.ok(await page.locator("iframe").evaluate((it) => (it as HTMLElement).inert));
  await page.getByText("Tippen öffnet sie").waitFor();
  const wide = await open(t);
  assert.ok(!(await wide.locator("iframe").evaluate((it) => (it as HTMLElement).inert)));
  await wide.getByText("Klick hinein").waitFor();
});

test("whoever wants less motion gets none", async (t) => {
  const page = await open(t, "/", { reducedMotion: "reduce" });
  const name = await page.locator(".window").evaluate((it) => getComputedStyle(it).viewTransitionName);
  assert.equal(name, "none");
  await page.getByRole("button", { name: "Abgleichen" }).click();
  const frames = await page.evaluate(() =>
    document.getAnimations().flatMap((it) => (it.effect as KeyframeEffect).getKeyframes()).map((it) => it["transform"]),
  );
  assert.ok(frames.every((transform) => transform === undefined), String(frames));
});

test("light or dark is what the visitor has chosen in the app, otherwise what the system says", async (t) => {
  const page = await open(t, "/", { colorScheme: "dark" });
  const isDark = () => page.evaluate(() => getComputedStyle(document.body).backgroundColor !== "rgb(255, 255, 255)");
  assert.ok(await isDark());
  const choose = (theme: string) => page.frames()[1]?.evaluate((it) => localStorage.setItem("theme", it), theme);
  // At once, without loading the page again.
  await choose("light");
  await page.locator("html[data-theme=light]").waitFor();
  assert.ok(!(await isDark()));
  await page.goto(`${address}/datenschutz`, { waitUntil: "networkidle" });
  assert.ok(!(await isDark()));
  await page.goto(`${address}/`, { waitUntil: "networkidle" });
  await choose("system");
  await page.locator("html:not([data-theme])").waitFor();
  assert.ok(await isDark());
});

test("nothing moves while the page loads", async (t) => {
  for (const viewport of [WIDE, PHONE]) {
    const page = await open(t, "/", { viewport });
    const shift = await page.evaluate(
      () =>
        new Promise<number>((done) => {
          let sum = 0;
          new PerformanceObserver((list) => {
            for (const entry of list.getEntries()) sum += (entry as PerformanceEntry & { value: number }).value;
          }).observe({ type: "layout-shift", buffered: true });
          setTimeout(() => done(sum), 300);
        }),
    );
    assert.equal(shift, 0);
  }
});

test("nothing scrolls sideways", async (t) => {
  for (const path of Object.keys(ADDRESSES)) {
    const page = await open(t, path);
    for (const width of [320, 390, 821, 1440]) {
      await page.setViewportSize({ width, height: 800 });
      const inner = await page.evaluate(() => document.documentElement.scrollWidth);
      assert.ok(inner <= width, `${inner} px at ${width} px in ${path}`);
    }
  }
});

test("nothing sticks out of its card or lies on something else, and the cards leave no hole", async (t) => {
  for (const path of ["/", "/en"]) {
    const page = await open(t, path);
    for (const width of [320, 360, 390, 620, 821, 1440]) {
      await page.setViewportSize({ width, height: 800 });
      const out = await page.locator(".card").evaluateAll((cards) =>
        cards.flatMap((card) => {
          const { left, right } = card.getBoundingClientRect();
          return [...card.querySelectorAll(".art, .art *")]
            .filter((it) => it.checkVisibility())
            .filter((it) => it.getBoundingClientRect().left < left || it.getBoundingClientRect().right > right)
            .map((it) => it.outerHTML.slice(0, 80));
        }),
      );
      assert.deepEqual(out, [], `at ${width} px`);
      const covered = await page.locator(".versions li").evaluateAll((rows) =>
        rows.filter((row) => {
          const [when, what, action] = [...row.children].map((it) => it.getBoundingClientRect());
          return !when || !what || !action || Math.max(when.right, what.right) > action.left + 1;
        }).map((row) => (row as HTMLElement).innerText),
      );
      assert.deepEqual(covered, [], `at ${width} px`);
      const holes = await page.locator(".cards").evaluate((grid) => {
        const boxes = [...grid.children].map((it) => it.getBoundingClientRect());
        const last = boxes.filter(({ top, left }) => !boxes.some((it) => it.top === top && it.left > left));
        return last.filter(({ right }) => Math.abs(right - grid.getBoundingClientRect().right) > 1).length;
      });
      assert.equal(holes, 0, `at ${width} px`);
    }
  }
});

test("the keyboard reaches everything, and it can be seen where it is", async (t) => {
  const page = await open(t);
  const all = await page
    .locator("a, button, summary, pre, iframe")
    .evaluateAll((all) => all.filter((it) => it.checkVisibility() && (it as HTMLElement).tabIndex >= 0).length);
  const seen = new Set<string>();
  for (let presses = 0; presses < all + 3; presses += 1) {
    await page.keyboard.press("Tab");
    const now = await page.evaluate(() => {
      const element = document.activeElement as HTMLElement;
      const { outlineStyle, clipPath } = getComputedStyle(element);
      const isSeen = element.localName === "iframe" || (outlineStyle === "solid" && clipPath === "none");
      const at = [...document.querySelectorAll("*")].indexOf(element);
      return { id: `${at} ${element.localName}`, isSeen, text: element.innerText };
    });
    if (now.id.endsWith("body")) continue;
    assert.ok(now.isSeen, `nobody sees that ${now.text} has the focus`);
    seen.add(now.id);
  }
  assert.equal(seen.size, all);

  await page.goto(address);
  await page.keyboard.press("Tab");
  await page.keyboard.press("Enter");
  await page.keyboard.press("Tab");
  assert.ok(await page.evaluate(() => !!document.activeElement?.closest("main")));
});

test("without scripts everything can be read, and nothing is there that does nothing", async (t) => {
  for (const path of ["/", "/en"]) {
    const page = await open(t, path, { javaScriptEnabled: false });
    assert.equal(await page.locator("button:visible, iframe:visible").count(), 0);
    assert.equal(await page.locator("h2:visible").count(), 5);
    assert.equal(await page.locator(".device li:visible").count(), 4);
    assert.ok(await page.locator("pre").isVisible());
  }
});

for (const [name, viewport] of [["1440", WIDE], ["390", PHONE]] as const) {
  for (const colorScheme of ["light", "dark"] as const) {
    test(`axe finds nothing at ${name} px, ${colorScheme}`, async (t) => {
      mkdirSync(SHOTS, { recursive: true });
      for (const path of Object.keys(ADDRESSES)) {
        const page = await open(t, path, { viewport, colorScheme });
        const look = async () => {
          await page.waitForFunction(() => document.getAnimations().length === 0);
          // The bar stays at the top of the screen, and axe cannot judge what is under it.
          await page.evaluate(() => scrollTo({ top: 0, behavior: "instant" }));
          await page.evaluate(AXE);
          return page.evaluate(async () => {
            const { axe } = window as unknown as { axe: typeof import("axe-core") };
            const { violations, incomplete } = await axe.run({ exclude: ["iframe"] });
            const all = [...violations, ...incomplete.filter(({ id }) => id === "color-contrast")];
            // axe cannot judge what stands on a picture. The next test does.
            const isOnPicture = (target: unknown) => !!document.querySelector(String(target))?.closest(".scene, .top");
            return all.flatMap(({ id, nodes }) =>
              nodes
                .filter(({ target }) => id !== "color-contrast" || !isOnPicture(target[0]))
                .map((it) => `${id}: ${it.html}`),
            );
          });
        };
        assert.deepEqual(await look(), [], path);
        await page.screenshot({
          path: `${SHOTS}site-${ADDRESSES[path]?.replace(".html", "")}-${name}-${colorScheme}.png`,
          fullPage: true,
        });
        if (path === "/datenschutz") continue;
        await page.locator(".versions button").first().click();
        await page.locator("#conflict button").click();
        assert.deepEqual(await look(), [], `${path}, after pressing everything`);
      }
    });
  }
}

for (const [width, height] of [[320, 568], [360, 640], [390, 844], [820, 1180], [1440, 900], [1920, 1080], [2560, 1440]] as const) {
  test(`everything on the picture can be read at ${width} px, by day and in the evening`, async (t) => {
    // For the picture of the page, which the page itself would not let us look into.
    const lens = await browser.newPage();
    t.after(() => lens.close());
    const viewport = { width, height };
    for (const colorScheme of ["light", "dark"] as const) {
      const page = await open(t, "/", { viewport, colorScheme });
      const tops = await page.locator(".view").evaluateAll((all) => all.map((it) => parseFloat(getComputedStyle(it).backgroundPositionY)));
      assert.ok(tops.every((top) => top <= 0), `the picture begins at ${tops}`);
      for (const text of await page.locator(".scene :is(h1, h2, p, .btn), .top a").filter({ visible: true }).all()) {
        await text.scrollIntoViewIfNeeded();
        // The colour of the text, and then the same place without it.
        await page.evaluate(() => (document.adoptedStyleSheets = []));
        const { ink, limit, what } = await text.evaluate((it) => {
          const { color, fontSize } = getComputedStyle(it);
          return { ink: color, limit: parseFloat(fontSize) >= 24 ? 3 : 4.5, what: (it as HTMLElement).innerText };
        });
        await page.evaluate(() => {
          const sheet = new CSSStyleSheet();
          sheet.replaceSync("* { color: transparent !important; transition: none !important; } .mark { visibility: hidden; }");
          document.adoptedStyleSheets = [sheet];
        });
        // Only as wide as the words are.
        const clip = await text.evaluate((it) => {
          const range = document.createRange();
          range.selectNodeContents(it);
          const { x, y, width, height } = range.getBoundingClientRect();
          return { x, y, width, height };
        });
        const shot = await page.screenshot({ clip });
        const worst = await lens.evaluate(
          async ([data, ink]) => {
            const image = new Image();
            image.src = `data:image/png;base64,${data}`;
            await image.decode();
            const { width, height } = image;
            const context = new OffscreenCanvas(width, height).getContext("2d") as OffscreenCanvasRenderingContext2D;
            context.drawImage(image, 0, 0);
            const { data: dots } = context.getImageData(0, 0, width, height);
            const light = (rgb: number[]) => {
              const [r = 0, g = 0, b = 0] = rgb.map((it) => (it <= 10 ? it / 3294.6 : ((it / 255 + 0.055) / 1.055) ** 2.4));
              return 0.2126 * r + 0.7152 * g + 0.0722 * b + 0.05;
            };
            const own = light((ink ?? "").match(/[\d.]+/g)?.slice(0, 3).map(Number) ?? []);
            let worst = 21;
            for (let at = 0; at < dots.length; at += 4) {
              const other = light([...dots.slice(at, at + 3)]);
              worst = Math.min(worst, Math.max(own, other) / Math.min(own, other));
            }
            return worst;
          },
          [shot.toString("base64"), ink],
        );
        assert.ok(worst >= limit, `${worst.toFixed(2)} for ${what} at ${viewport.width}, ${colorScheme}`);
      }
    }
  });
}

test("the water moves, and stands still for whoever wants less motion", async (t) => {
  const page = await open(t, "/", {}, 16);
  await page.locator(".scene canvas[data-ready]").first().waitFor();
  const clip = { x: 20, y: 600, width: 120, height: 200 };
  const before = await page.screenshot({ clip });
  for (let tries = 20; before.equals(await page.screenshot({ clip })); tries -= 1) {
    assert.ok(tries, "it stands still");
    await page.waitForTimeout(200);
  }
  const still = await open(t, "/", { reducedMotion: "reduce" });
  assert.equal(await still.locator(".scene canvas:visible").count(), 0);
  await still.locator("[data-play]").last().scrollIntoViewIfNeeded();
  assert.equal(await still.locator(".run").count(), 0);
});

test("the water stops where the computer is too slow for it, and the picture stays", async (t) => {
  const page = await open(t, "/", {}, 60);
  const pictures = () => page.evaluate(() => Number(document.documentElement.dataset.pictures));
  await page.locator(".scene canvas[data-ready]").first().waitFor();
  let last = -1;
  for (let now = await pictures(); now !== last; now = await pictures()) {
    last = now;
    assert.ok(now < 40, `${now} pictures`);
    await page.waitForTimeout(1000);
  }
  assert.ok(last > 5, `only ${last} pictures`);
  assert.ok(await page.locator(".scene canvas[data-ready]").first().isVisible());
});

test("the water does not begin where a picture of it takes long", async (t) => {
  const page = await open(t);
  await page.context().addInitScript(() => {
    WebGLRenderingContext.prototype.readPixels = () => {
      for (const end = performance.now() + 30; performance.now() < end; );
    };
  });
  await page.reload({ waitUntil: "networkidle" });
  assert.equal(await page.locator(".scene").first().locator("canvas").count(), 0);
});

test("the water ends when the window grows and a picture of it takes long then", async (t) => {
  const page = await open(t, "/", { viewport: { width: 900, height: 700 } });
  await page.context().addInitScript(() => {
    WebGLRenderingContext.prototype.readPixels = function (this: WebGLRenderingContext) {
      if (this.canvas.width > 1000) for (const end = performance.now() + 30; performance.now() < end; );
    };
  });
  await page.reload({ waitUntil: "networkidle" });
  const water = page.locator(".scene").first().locator("canvas");
  await water.and(page.locator("[data-ready]")).waitFor();
  await page.setViewportSize(WIDE);
  await water.waitFor({ state: "detached" });
});

test("a small scene plays once when it comes into view, and again under the mouse", async (t) => {
  const page = await open(t);
  const card = page.locator("[data-play]").first();
  const isPlaying = () => card.evaluate((it) => it.getAnimations({ subtree: true }).length > 0);
  assert.ok(!(await isPlaying()));
  await card.scrollIntoViewIfNeeded();
  await card.and(page.locator(".run")).waitFor();
  assert.ok(await isPlaying());
  await card.evaluate((it) => it.getAnimations({ subtree: true }).forEach((one) => one.finish()));
  await page.mouse.move(0, 0);
  await card.hover();
  assert.ok(await isPlaying());
});
