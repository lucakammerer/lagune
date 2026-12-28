// Writes the two languages of the website from page.html: node web/site/make.ts

import { readFileSync, writeFileSync } from "node:fs";
import { argv } from "node:process";
import { fileURLToPath } from "node:url";

const at = (name: string) => new URL(name, import.meta.url);

/** The names of the pages, and what is in them. */
export function pages(): [string, string][] {
  const both = readFileSync(at("page.html"), "utf8").replace(
    /<!-- .*? -->/,
    "<!-- From page.html, see make.ts. Change it there. -->",
  );
  return ["index.html", "en.html"].map((name, language) => [
    name,
    both.replace(/\[\[(.*?)\|\|(.*?)\]\]/g, (_, ...words: string[]) => words[language] ?? ""),
  ]);
}

if (argv[1] === fileURLToPath(import.meta.url)) {
  for (const [name, content] of pages()) writeFileSync(at(name), content);
}
