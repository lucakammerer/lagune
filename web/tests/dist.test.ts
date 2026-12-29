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

test("each page asks for all parts of its script at once, and for no others", () => {
  const web = new URL("..", import.meta.url);
  for (const [page, script] of [["index.html", "app.js"], ["share.html", "share.js"]] as const) {
    const needed = new Set<string>([script]);
    for (const part of needed) {
      const text = readFileSync(new URL(`dist/${part}`, web), "utf8");
      for (const [, name = ""] of text.matchAll(/^(?:import|\}) .*"\.\/(.+)";$/gm)) needed.add(name);
    }
    const text = readFileSync(new URL(page, web), "utf8");
    const asked = [...text.matchAll(/(?:modulepreload" href|module" src)="(?:\.\.\/\.\.\/)?app\/([^"]+)"/g)].map(([, name]) => name);
    assert.deepEqual(asked.sort(), [...needed].sort(), page);
  }
});

test("the name of the app stands in one place", () => {
  const web = fileURLToPath(new URL("..", import.meta.url));
  const name = readFileSync(join(web, "name.txt"), "utf8").trim();
  const files = ["index.html", "share.html", "style.css", ...["src", "tests"].flatMap((folder) =>
    readdirSync(join(web, folder)).map((file) => join(folder, file)))];
  assert.deepEqual(files.filter((file) => readFileSync(join(web, file), "utf8").includes(name)), []);
});

test("the mark is the same everywhere, and has the colours of its picture", () => {
  const read = (path: string) => readFileSync(new URL(`../${path}`, import.meta.url));
  const icon = String(read("icons/icon.svg"));
  const [, back = "", front = "", shape = ""] = /rx="10.8" fill="(#\w+)".*fill="(#\w+)" d="(.*?)"/.exec(icon) ?? [];
  // Another line begins where the second part does.
  assert.ok(String(read("src/page.ts")).replace(/" \+\s+"/g, "").includes(`"${shape}"`));
  for (const page of ["index", "en", "datenschutz"]) assert.ok(String(read(`site/${page}.html`)).includes(`d="${shape}"`));
  for (const style of ["style.css", "site/site.css"]) {
    assert.ok(String(read(style)).includes(`--mark: ${back};\n  --ink-mark: ${front};`), style);
  }
  for (const name of ["icon.svg", "icon-180.png", "favicon.ico"]) assert.ok(read(`icons/${name}`).equals(read(`site/${name}`)));

  const { icons } = JSON.parse(String(read("icons/app.webmanifest"))) as {
    icons: { src: string; sizes: string; purpose?: string }[];
  };
  for (const { src, sizes, purpose } of icons) {
    assert.equal(purpose === "maskable", src.includes("maskable"), src);
    if (src.endsWith(".png")) assert.equal(sizes, `${read(`icons/${src}`).readUInt32BE(16)}x${read(`icons/${src}`).readUInt32BE(20)}`);
  }
});
