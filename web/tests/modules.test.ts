// The modules without the view, in the real browser, with the rules of the app but on an empty page.

import assert from "node:assert/strict";
import { mkdirSync } from "node:fs";
import { after, before, test, type TestContext } from "node:test";
import { type Browser, chromium, type Page } from "playwright-core";
import { PDF, PNG } from "./samples.ts";
import { newId, PAGE_POLICY, PASSWORD, ROOT, type Server, start } from "./server.ts";

const SHOTS = new URL("../shots/", import.meta.url).pathname;

let browser: Browser;

before(async () => {
  mkdirSync(SHOTS, { recursive: true });
  browser = await chromium.launch({ channel: "chrome", headless: true });
});

after(() => browser.close());

interface Bare {
  page: Page;
  server: Server;
  /** What the policy refused, and what broke. */
  errors: string[];
}

async function open(t: TestContext, policy = PAGE_POLICY): Promise<Bare> {
  const server = await start();
  server.policy = policy;
  const page = await browser.newPage();
  t.after(async () => {
    await page.close();
    server.close();
  });
  const errors: string[] = [];
  page.on("pageerror", (error) => errors.push(String(error)));
  page.on("console", (message) => {
    if (/Content Security Policy|Trusted/.test(message.text())) errors.push(message.text());
  });
  await page.goto(`${server.url}/bare`);
  await page.evaluate(async (password) => {
    const load = (name: string) => import(`/app/${name}.js`);
    const [api, upload, preview] = await Promise.all(["api", "upload", "preview"].map(load));
    Object.assign(window, { api, upload, preview });
    await api.login("ada", password);
  }, PASSWORD);
  return { page, server, errors };
}

declare const api: typeof import("../src/api.ts");
declare const upload: typeof import("../src/upload.ts");
declare const preview: typeof import("../src/preview.ts");
declare const queue: InstanceType<typeof upload.Queue>;

test("an upload says how far it is, and stops at once", async (t) => {
  const { page, server } = await open(t);
  let release = () => {};
  server.hold = new Promise((resolve) => (release = resolve));
  const [states, sent, all] = await page.evaluate(async (root) => {
    const seen = new Set<number>();
    const queue = new upload.Queue(() => seen.add(queue.items[0]?.sent ?? 0));
    const large = new File([new Uint8Array(64 * 1024 * 1024)], "large");
    queue.add([large, new File(["small"], "small")], root, await api.folder(root));
    while (seen.size < 2) await new Promise((resolve) => setTimeout(resolve, 10));
    const { sent, all } = queue.progress;
    queue.stop(queue.items[0]!);
    Object.assign(window, { queue });
    while (queue.items[0]!.state === "sending") await new Promise((resolve) => setTimeout(resolve, 5));
    return [queue.items.map(({ state }) => state), sent, all] as const;
  }, ROOT);
  release();
  assert.equal(states[0], "stopped");
  assert.ok(sent > 0 && sent < all, `${sent} of ${all}`);
  await page.waitForFunction(() => queue.items[1]?.state === "done");
  assert.deepEqual([...server.ada.tree.values()].map(({ name }) => name), ["small"]);
});

test("only the server itself can say that an upload has arrived", async (t) => {
  const { page, server } = await open(t);
  const send = () =>
    page.evaluate(async (root) => {
      const target = { id: api.newId(), parent: root, name: "a" };
      const { signal } = new AbortController();
      return api.upload(target, new File(["x"], "a"), signal).then(() => "arrived", ({ why }) => why);
    }, ROOT);
  for (const [answer, why] of [[507, "full"], [500, "server"], [503, "offline"], [201, "server"]] as const) {
    server.answer = answer;
    assert.equal(await send(), why, String(answer));
  }
  server.answer = undefined;
  // That page is there, and says 200.
  server.elsewhere = "/bare";
  assert.equal(await send(), "offline");
  server.elsewhere = undefined;
  assert.equal(server.ada.tree.size, 0);
  assert.equal(await send(), "arrived");
});

test("an upload whose answer was lost is there once, with its name", async (t) => {
  const { page, server } = await open(t);
  server.lose = "a";
  const name = `neu "ä" 😀.txt`;
  const state = await page.evaluate(
    async ([root, name]) => {
      const queue = new upload.Queue(() => {}, { pauses: [10] });
      queue.add([new File(["x"], name)], root, await api.folder(root));
      while (queue.isBusy) await new Promise((resolve) => setTimeout(resolve, 5));
      return queue.items[0]?.state;
    },
    [ROOT, name] as const,
  );
  assert.equal(state, "done");
  assert.deepEqual([...server.ada.tree.values()].map((node) => node.name), [name]);
});

test("a preview loads only what it shows", async (t) => {
  const { page, server } = await open(t);
  const put = (name: string, bytes: Uint8Array) => {
    const id = newId();
    server.ada.put("laptop", { id, parent: ROOT, name, bytes: Buffer.from(bytes) });
    return id;
  };
  const load = (id: string, name: string, size: number) =>
    page.evaluate(
      async (file) => {
        const shown = await preview.load(file, new AbortController().signal);
        if (shown.kind === "text") return [shown.kind, shown.text.length, shown.whole];
        return "blob" in shown ? [shown.kind, shown.blob.size, shown.blob.type] : [shown.kind];
      },
      { id, name, size },
    );
  const long = new Uint8Array(5 * 1024 * 1024).fill(97);
  assert.deepEqual(await load(put("long", long), "long", long.length), ["text", 1024 * 1024, false]);
  assert.deepEqual(await load(put("a", PNG), "a", PNG.length), ["image", PNG.length, "image/png"]);
  assert.deepEqual(await load(put("p", PDF), "p", PDF.length), ["pdf", PDF.length, "application/pdf"]);
  const large = new Uint8Array(33 * 1024 * 1024);
  large.set(PNG);
  assert.deepEqual(await load(put("large", large), "large", large.length), ["large"]);
  assert.deepEqual(await load(put("empty", Buffer.of()), "empty", 0), ["text", 0, true]);
});

/** Puts a frame with these bytes on the page, and waits until the browser has decided about it. */
async function frame(page: Page, bytes: Uint8Array, type: string, name: string): Promise<string[]> {
  await page.evaluate(
    ([bytes, type]) => {
      const frame = document.createElement("iframe");
      frame.src = URL.createObjectURL(new Blob([new Uint8Array(bytes)], { type }));
      frame.width = "700";
      frame.height = "450";
      document.body.append(frame);
    },
    [[...bytes], type] as const,
  );
  await page.waitForTimeout(2000);
  await page.screenshot({ path: `${SHOTS}policy-${name}.png` });
  return page.frames().map((frame) => frame.url());
}

test("the browser shows a PDF with one more word in the policy, and only then", async (t) => {
  const { page, errors } = await open(t);
  const frames = await frame(page, PDF, "application/pdf", "pdf");
  t.diagnostic(`frames: ${frames.join(" ")}`);
  assert.deepEqual(errors, []);
  const isShown = frames.some((url) => url.startsWith("chrome-extension://"));
  assert.ok(isShown, "the viewer of the browser has not started");

  const strict = await open(t, PAGE_POLICY.replace("frame-src blob:; ", ""));
  await frame(strict.page, PDF, "application/pdf", "pdf-refused");
  assert.match(strict.errors.join(), /frame-src|default-src/);
});

/** Should there be a mistake in the app, so that it takes something else for a PDF. */
test("a frame with a page of somebody else runs nothing", async (t) => {
  const { page, errors } = await open(t);
  const html = `<title>x</title><script>parent.document.title = "attacked"</script>
    <img src=x onerror="parent.document.title = 'attacked'">`;
  await frame(page, new TextEncoder().encode(html), "text/html", "html");
  assert.equal(await page.title(), "bare");
  assert.match(errors.join(), /script-src/);
});
