// What stands in a row: names, sizes and dates, and the order of the rows. Names can be from somebody
// who wants to attack whoever reads them, so everything here is text and never HTML.

import type { Entry } from "./api.ts";
import { ROOT } from "./api.ts";

/** In bytes. Linux allows no longer ones, so a device there could never have the file. */
const LONGEST = 255;

/** Not the two joiners (U+200C and U+200D), which some languages and emojis need. */
const HIDDEN =
  /[\p{Cc}\p{Zl}\p{Zp}\u00ad\u061c\u180e\u200b\u200e\u200f\u202a-\u202e\u2060-\u206f\ufeff]/gu;

const EMPTY = /^[\p{Z}\p{M}\u115f\u1160\u200c\u200d\u2800\u3164\uffa0]*$/u;

/**
 * What a name looks like in the app. Some characters change the order of the others, so a program
 * could look like `exe.png`. Others cannot be seen, so two names could look the same, or a name could
 * look like several lines. Both ends of a very long one stay, because the last one says what it is.
 * Nothing if there is nothing to see in it.
 */
export function visible(name: string): string | undefined {
  if (EMPTY.test(name)) return undefined;
  const characters = Array.from(name.replace(HIDDEN, "\ufffd"));
  if (characters.length <= LONGEST) return characters.join("");
  return [...characters.slice(0, 200), " … ", ...characters.slice(-50)].join("");
}

/**
 * Why the server would refuse this name, so that nobody has to wait for that. It has the last word.
 * - `reserved`: some disk takes it for `.git`, or the devices need it themselves. The rule is
 *   `is_never_synced` in crates/engine.
 */
export function problem(
  name: string,
  parent: string,
): "empty" | "sign" | "dots" | "long" | "reserved" | undefined {
  if (name === "") return "empty";
  if (/[/\0]/.test(name) || !name.isWellFormed()) return "sign";
  if (name === "." || name === "..") return "dots";
  if (length(name) > LONGEST) return "long";
  const seen = name.replace(/\p{Default_Ignorable_Code_Point}/gu, "");
  if (/^(\.git|git~1)[. ]*([:\\]|$)/i.test(seen)) return "reserved";
  if (parent === ROOT && name === ".cloud-unfinished") return "reserved";
  return undefined;
}

/** Two names that nobody can tell apart. Some programs write `ä` as one character, others as two. */
export function key(name: string): string {
  return name.normalize();
}

/** A name for a file that is kept beside another one: `a.txt` becomes `a (2).txt`. */
export function freeName(name: string, isTaken: (name: string) => boolean): string {
  const dot = name.lastIndexOf(".");
  const [stem, extension] = dot > 0 ? [name.slice(0, dot), name.slice(dot)] : [name, ""];
  for (let number = 2; ; number += 1) {
    const remark = ` (${number})`;
    const end = cut(extension, LONGEST - length(remark));
    const free = cut(stem, LONGEST - length(remark + end)) + remark + end;
    if (!isTaken(free)) return free;
  }
}

function length(text: string): number {
  return new TextEncoder().encode(text).length;
}

/** The longest beginning with at most so many bytes, and without half a character. */
function cut(text: string, bytes: number): string {
  const { read } = new TextEncoder().encodeInto(text, new Uint8Array(bytes));
  return text.slice(0, read);
}

export type By = "name" | "size" | "changed";

/** Folders first, as in most programs. What nobody knows comes last, whichever way it is sorted. */
export function sorted<T extends Entry>(
  entries: readonly T[],
  by: By,
  direction: "up" | "down",
  language: string,
): T[] {
  const { compare } = new Intl.Collator(language, { numeric: true });
  const sign = direction === "up" ? 1 : -1;
  const order = (a: Entry, b: Entry) => {
    if (a.folder !== b.folder) return a.folder ? -1 : 1;
    if (by !== "name") {
      const [first, second] = [a[by], b[by]];
      if (first === null || second === null) {
        if (first !== second) return first === null ? 1 : -1;
      } else if (first !== second) {
        return sign * (first - second);
      }
    }
    // Always the same order, whatever the server begins with.
    const names = compare(a.name, b.name) || (a.name < b.name ? -1 : Number(a.name > b.name));
    return by === "name" ? sign * names : names;
  };
  return entries.toSorted(order);
}

/**
 * To make a format takes longer than everything else about a row. It keeps its time zone, so after a journey there
 * is another one.
 */
function kept<Options, Format>(make: (language: string, options: Options) => Format) {
  const formats = new Map<string, Format>();
  return (language: string, options: Options, offset = 0): Format => {
    const key = `${language} ${offset} ${JSON.stringify(options)}`;
    const format = formats.get(key) ?? make(language, options);
    formats.set(key, format);
    return format;
  };
}

const ofNumbers = kept((language, options: Intl.NumberFormatOptions) => new Intl.NumberFormat(language, options));
const ofDates = kept((language, options: Intl.DateTimeFormatOptions) => new Intl.DateTimeFormat(language, options));
const ofDays = kept((language, options: Intl.RelativeTimeFormatOptions) => new Intl.RelativeTimeFormat(language, options));

/** As the Finder counts, with 1,000 bytes in a kilobyte. */
export function size(bytes: number, language: string): string {
  const units = ["byte", "kilobyte", "megabyte", "gigabyte", "terabyte", "petabyte"];
  let value = bytes;
  let unit = 0;
  // Not `1,000 KB`, which is what 999,960 would be with one digit after the point.
  while (value >= (unit === 0 ? 1000 : 999.95) && unit < units.length - 1) {
    value /= 1000;
    unit += 1;
  }
  const format = ofNumbers(language, {
    style: "unit",
    unit: units[unit],
    unitDisplay: unit === 0 ? "long" : "short",
    maximumFractionDigits: 1,
  });
  // On one line with its number.
  return format.format(value).replace("kB", "KB").replaceAll(" ", "\u00a0");
}

/** `Today, 18:20`, `Yesterday, 17:12` and `23 December`. With `always`, every one has a time. */
export function date(seconds: number, language: string, always = false, now = new Date()): string {
  const date = new Date(seconds * 1000);
  const day = (date: Date) => Date.UTC(date.getFullYear(), date.getMonth(), date.getDate());
  const days = (day(date) - day(now)) / 86_400_000;
  const format = (options: Intl.DateTimeFormatOptions) =>
    ofDates(language, options, date.getTimezoneOffset()).format(date);
  const time = format({ timeStyle: "short" });
  const isNear = days === 0 || days === -1;
  const words = ofDays(language, { numeric: "auto" }).format(days, "day");
  const isThisYear = date.getFullYear() === now.getFullYear();
  const text = isNear
    ? words.charAt(0).toUpperCase() + words.slice(1)
    : format({ day: "numeric", month: "long", ...(isThisYear ? {} : { year: "numeric" }) });
  return always || isNear ? `${text}, ${time}` : text;
}

/** `3 days ago` */
export function ago(seconds: number, language: string, now = new Date()): string {
  const minutes = Math.max(0, now.getTime() / 1000 - seconds) / 60;
  const format = new Intl.RelativeTimeFormat(language, { numeric: "auto" });
  if (minutes < 1) return format.format(0, "second");
  if (minutes < 60) return format.format(-Math.floor(minutes), "minute");
  if (minutes < 24 * 60) return format.format(-Math.floor(minutes / 60), "hour");
  return format.format(-Math.floor(minutes / 60 / 24), "day");
}
