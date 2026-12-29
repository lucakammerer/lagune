import assert from "node:assert/strict";
import { test } from "node:test";
import { ROOT, type Entry } from "../src/api.ts";
import { ago, date, freeName, key, problem, size, sorted, visible } from "../src/names.ts";

const folder = "1".repeat(32);

test("a name that the server would refuse is noticed before it is sent", () => {
  for (const [name, why] of [
    ["", "empty"],
    ["a/b", "sign"],
    ["a\0b", "sign"],
    // Half an emoji, which no JSON can have.
    ["\ud83d", "sign"],
    [".", "dots"],
    ["..", "dots"],
    ["ä".repeat(128), "long"],
    // Every one of these opens `.git` on some disk.
    [".git", "reserved"],
    [".GIT", "reserved"],
    [".git. .", "reserved"],
    [".gi\u200ct", "reserved"],
    [".git::$INDEX_ALLOCATION", "reserved"],
    [".git\\config", "reserved"],
    ["GIT~1", "reserved"],
  ] as const) {
    assert.equal(problem(name, folder), why, JSON.stringify(name));
  }
  for (const name of ["ä".repeat(127), "...", " ", ".gitignore", ".git2", "git~10", "a\\b", "😀", "a:b"]) {
    assert.equal(problem(name, folder), undefined, name);
  }
  assert.equal(problem(".cloud-unfinished", ROOT), "reserved");
  assert.equal(problem(".cloud-unfinished", folder), undefined);
});

test("a file that is kept beside another one gets a free name that fits on a disk", () => {
  const free = (name: string, ...taken: string[]) => freeName(name, (name) => taken.includes(name));
  assert.equal(free("a.txt", "a.txt"), "a (2).txt");
  assert.equal(free("a.txt", "a.txt", "a (2).txt", "a (3).txt"), "a (4).txt");
  assert.equal(free("README"), "README (2)");
  assert.equal(free(".env"), ".env (2)");
  const bytes = (name: string) => new TextEncoder().encode(name).length;
  for (const name of [`${"ä".repeat(125)}.jpeg`, `${"😀".repeat(63)}a`, `a.${"ä".repeat(126)}`]) {
    const long = free(name);
    assert.ok(bytes(long) <= 255 && bytes(long) > 245, long);
    assert.ok(long.isWellFormed() && long.includes(" (2)") && problem(long, folder) === undefined);
  }
  assert.ok(free(`${"ä".repeat(125)}.jpeg`).endsWith("ä (2).jpeg"));
});

test("two ways to write the same letter are the same name", () => {
  assert.equal(key("a\u0308.txt"), key("ä.txt"));
  assert.notEqual(key("A.txt"), key("a.txt"));
});

test("no name looks like something else", () => {
  assert.equal(visible("invoice\u202egnp.exe"), "invoice\ufffdgnp.exe");
  assert.equal(visible("line\nbreak"), "line\ufffdbreak");
  assert.equal(visible("\u200d \u3164"), undefined);
  assert.equal(visible("👩\u200d💻 שלום"), "👩\u200d💻 שלום");
  const long = visible(`${"long ".repeat(200)}.exe`) ?? "";
  assert.ok(long.length < 260 && long.includes(" … ") && long.endsWith("long .exe"));
});

const entry = (name: string, size: number | null, changed: number | null = null): Entry => {
  return { id: folder, name, folder: size === null, size, changed };
};

test("rows are in the order that people expect", () => {
  const names = (...all: Entry[]) => all.map(({ name }) => name);
  const all = [
    entry("Zebra", null, 5),
    entry("file 10", 3, 1),
    entry("file 9", 100, 3),
    entry("ähnlich", 20, null),
    entry("Bär", null, null),
    entry("zuletzt", 100, 2),
    entry("B", 0, 9),
  ];
  const by = (...how: ["name" | "size" | "changed", "up" | "down"]) =>
    names(...sorted(all, ...how, "de"));
  assert.deepEqual(by("name", "up"), ["Bär", "Zebra", "ähnlich", "B", "file 9", "file 10", "zuletzt"]);
  assert.deepEqual(by("name", "down"), ["Zebra", "Bär", "zuletzt", "file 10", "file 9", "B", "ähnlich"]);
  assert.deepEqual(by("size", "up"), ["Bär", "Zebra", "B", "file 10", "ähnlich", "file 9", "zuletzt"]);
  assert.deepEqual(by("size", "down"), ["Bär", "Zebra", "file 9", "zuletzt", "ähnlich", "file 10", "B"]);
  // Nobody knows how old one of them is, so it is neither the newest nor the oldest.
  assert.deepEqual(by("changed", "down"), ["Zebra", "Bär", "B", "file 9", "zuletzt", "file 10", "ähnlich"]);
  assert.deepEqual(by("changed", "up"), ["Zebra", "Bär", "file 10", "zuletzt", "file 9", "B", "ähnlich"]);
  // As in the sentence above, but Swedish has the letter at the end.
  assert.equal(names(...sorted(all, "name", "up", "sv")).at(-1), "ähnlich");
  assert.equal(all[0]?.name, "Zebra", "the list of the caller is another one");
});

test("10,000 rows are sorted at once", () => {
  const many = Array.from({ length: 10_000 }, (_, index) =>
    entry(`Übung ${(index * 7919) % 10_000}.pdf`, (index * 31) % 997, index),
  );
  const start = performance.now();
  const rows = sorted(many, "name", "up", "de");
  const time = performance.now() - start;
  assert.equal(rows[9999]?.name, "Übung 9999.pdf");
  assert.ok(time < 500, `${time} ms`);
});

test("sizes and dates in both languages", () => {
  const plain = (text: string) => text.replace(/\s/gu, " ");
  for (const [bytes, english, german] of [
    [0, "0 bytes", "0 Byte"],
    [1, "1 byte", "1 Byte"],
    [999, "999 bytes", "999 Byte"],
    [1000, "1 KB", "1 KB"],
    [1_250_000, "1.3 MB", "1,3 MB"],
    [999_949, "999.9 KB", "999,9 KB"],
    [999_960, "1 MB", "1 MB"],
    [5e18, "5,000 PB", "5.000 PB"],
  ] as const) {
    assert.equal(plain(size(bytes, "en")), english);
    assert.equal(plain(size(bytes, "de")), german);
  }
  assert.doesNotMatch(size(69, "de"), / /, "the number and its unit stay on one line");
  const at = (...time: [number, number, number, number, number]) => new Date(...time).getTime() / 1000;
  const now = new Date(2026, 11, 27, 0, 5);
  for (const [seconds, german, english, exact] of [
    [at(2026, 11, 27, 0, 1), "Heute, 00:01", "Today, 12:01 AM", "Heute, 00:01"],
    [at(2026, 11, 26, 23, 59), "Gestern, 23:59", "Yesterday, 11:59 PM", "Gestern, 23:59"],
    [at(2026, 11, 23, 9, 5), "23. Dezember", "December 23", "23. Dezember, 09:05"],
    [at(2025, 11, 31, 9, 5), "31. Dezember 2025", "December 31, 2025", "31. Dezember 2025, 09:05"],
  ] as const) {
    assert.equal(date(seconds, "de", false, now), german);
    assert.equal(plain(date(seconds, "en", false, now)), english);
    assert.equal(date(seconds, "de", true, now), exact);
  }
  assert.equal(ago(at(2026, 11, 24, 0, 5), "de", now), "vor 3 Tagen");
  assert.equal(ago(at(2026, 11, 26, 22, 0), "en", now), "2 hours ago");
  // A clock that is a little ahead.
  assert.equal(ago(at(2026, 11, 27, 0, 6), "de", now), "jetzt");
});

test("the formats are made once, and again after a journey", (t) => {
  const zone = process.env["TZ"];
  const { DateTimeFormat } = Intl;
  t.after(() => {
    Object.assign(Intl, { DateTimeFormat });
    if (zone === undefined) delete process.env["TZ"];
    else process.env["TZ"] = zone;
  });
  let made = 0;
  const count = (...options: ConstructorParameters<typeof DateTimeFormat>) => {
    made += 1;
    return new DateTimeFormat(...options);
  };
  Object.assign(Intl, { DateTimeFormat: function (...options: Parameters<typeof count>) { return count(...options); } });
  const now = Date.UTC(2026, 11, 27, 12) / 1000;
  for (const [place, time] of [["Europe/Berlin", "Heute, 13:00"], ["Asia/Tokyo", "Heute, 21:00"]] as const) {
    process.env["TZ"] = place;
    for (let rows = 0; rows < 100; rows += 1) assert.equal(date(now, "de", false, new Date(now * 1000)), time);
  }
  assert.ok(made <= 2, `${made} formats`);
});
