// The server has the compiled files in it, and it is built where there is no Node. So they are in the
// repository, and this checks that they are those of today.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { test } from "node:test";

test("dist is up to date, otherwise run `npm run build`", (t) => {
  const web = fileURLToPath(new URL("..", import.meta.url));
  const fresh = mkdtempSync(join(tmpdir(), "web-"));
  t.after(() => rmSync(fresh, { recursive: true }));
  execFileSync(join(web, "node_modules/.bin/tsc"), ["-p", web, "--outDir", fresh]);
  const dist = join(web, "dist");
  assert.deepEqual(readdirSync(dist), readdirSync(fresh));
  for (const file of readdirSync(fresh)) {
    assert.equal(readFileSync(join(dist, file), "utf8"), readFileSync(join(fresh, file), "utf8"));
  }
});

test("the page asks for all parts of the script at once", () => {
  const web = new URL("..", import.meta.url);
  const page = readFileSync(new URL("index.html", web), "utf8");
  const asked = [...page.matchAll(/(?:modulepreload" href|module" src)="app\/([^"]+)"/g)].map(([, name]) => name);
  assert.deepEqual(asked.sort(), readdirSync(new URL("dist/", web)).sort());
});

test("the name of the app stands in one place", () => {
  const web = fileURLToPath(new URL("..", import.meta.url));
  const name = readFileSync(join(web, "name.txt"), "utf8").trim();
  const files = ["index.html", "style.css", ...["src", "tests"].flatMap((folder) =>
    readdirSync(join(web, folder)).map((file) => join(folder, file)))];
  assert.deepEqual(files.filter((file) => readFileSync(join(web, file), "utf8").includes(name)), []);
});
