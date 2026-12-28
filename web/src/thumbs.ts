// Small pictures of images, made here out of the files themselves. Only of what is on the screen, two at
// a time, and only so many that a folder full of photos does not fill the memory.

import { type Entry, isId } from "./api.ts";
import { enter } from "./motion.ts";
import { create } from "./page.ts";
import { load } from "./preview.ts";

const IMAGE = /\.(avif|gif|jpe?g|png|webp)$/i;
/** In bytes. Nobody wants to load more of it for a picture of the size of a stamp. */
const LARGEST = 8 * 1000 * 1000;
/** Twice as large as the largest one in style.css. */
const WIDTH = 168;
const HEIGHT = 132;
const KEPT = 200;
const AT_ONCE = 2;

export const isImage = ({ name }: Pick<Entry, "name">) => IMAGE.test(name);

export interface Source {
  id: string;
  name: string;
  size: number | null;
  changed: number | null;
  /** Of a deleted file, which has no id any more. */
  version?: number;
}

/** The ones that were used last are at the end. Nothing for a file that is no image after all. */
const made = new Map<string, HTMLCanvasElement | undefined>();
const wanted = new Map<HTMLElement, Source>();
let running = 0;
let ending = new AbortController();

const nameOf = ({ id, version, changed, size }: Source) => `${id} ${version ?? ""} ${changed} ${size}`;

const seen = new IntersectionObserver(
  (entries) => {
    for (const { target, isIntersecting } of entries) {
      if (!(target instanceof HTMLElement)) continue;
      const source = sources.get(target);
      if (isIntersecting && source) wanted.set(target, source);
      // Whoever scrolls past it does not wait for it.
      else wanted.delete(target);
    }
    next();
  },
  { rootMargin: "120px" },
);
const sources = new WeakMap<HTMLElement, Source>();

/** Puts it into `place`: at once if it is known, or when somebody sees the place. */
export function showThumb(place: HTMLElement, source: Source): void {
  const key = nameOf(source);
  if (made.has(key)) return void put(place, key);
  // One that is not on the server yet has no picture either.
  if (!isId(source.id) || source.size === null || source.size > LARGEST || source.size === 0) return;
  sources.set(place, source);
  seen.observe(place);
}

function put(place: HTMLElement, key: string): HTMLElement | undefined {
  const picture = made.get(key);
  made.delete(key);
  made.set(key, picture);
  if (!picture) return undefined;
  // One canvas is only in one place, but the same file can be in two lists.
  const canvas = create("canvas", { width: WIDTH, height: HEIGHT });
  canvas.getContext("2d")?.drawImage(picture, 0, 0);
  place.replaceChildren(canvas);
  return canvas;
}

function next(): void {
  for (const [place, source] of wanted) {
    if (running >= AT_ONCE) return;
    wanted.delete(place);
    seen.unobserve(place);
    if (place.isConnected) void make(place, source);
  }
}

async function make(place: HTMLElement, source: Source): Promise<void> {
  const { signal } = ending;
  const key = nameOf(source);
  running += 1;
  try {
    if (!made.has(key)) keep(key, await paint(source, signal));
    if (signal.aborted) return;
    const canvas = put(place, key);
    if (canvas) enter(canvas, { opacity: 0 }, { time: 240, easing: "ease-out" });
  } catch {
    // Then its row has the sign for an image, and opening it says what is wrong.
  } finally {
    if (!signal.aborted) {
      running -= 1;
      next();
    }
  }
}

async function paint(source: Source, signal: AbortSignal): Promise<HTMLCanvasElement | undefined> {
  const preview = await load(source, signal, "thumb");
  if (preview.kind !== "image") return undefined;
  const image = await createImageBitmap(preview.blob, { resizeWidth: 2 * WIDTH, resizeQuality: "medium" });
  const canvas = create("canvas", { width: WIDTH, height: HEIGHT });
  const scale = Math.max(WIDTH / image.width, HEIGHT / image.height);
  const [width, height] = [image.width * scale, image.height * scale];
  const context = canvas.getContext("2d");
  context?.drawImage(image, (WIDTH - width) / 2, (HEIGHT - height) / 2, width, height);
  image.close();
  return canvas;
}

function keep(key: string, picture: HTMLCanvasElement | undefined): void {
  made.set(key, picture);
  const [oldest] = made.keys();
  if (made.size > KEPT && oldest !== undefined) made.delete(oldest);
}

/** For signing out: the next one here may be somebody else. */
export function forgetThumbs(): void {
  ending.abort();
  ending = new AbortController();
  running = 0;
  made.clear();
  wanted.clear();
  seen.disconnect();
}

/** The last ones as text, so that the next page has them at once. */
export function saveThumbs(most: number): [string, string][] {
  return [...made].slice(-most).flatMap(([key, picture]) => {
    const pixels = picture?.getContext("2d")?.getImageData(0, 0, WIDTH, HEIGHT).data;
    if (!pixels) return [];
    // Without what an image never has here, a quarter less.
    let text = "";
    for (let at = 0; at < pixels.length; at += 4) {
      text += String.fromCharCode(pixels[at] ?? 0, pixels[at + 1] ?? 0, pixels[at + 2] ?? 0);
    }
    return [[key, btoa(text)]];
  });
}

export function recallThumbs(saved: unknown): void {
  if (!Array.isArray(saved)) return;
  for (const [key, text] of saved.filter(Array.isArray)) {
    if (typeof key !== "string" || typeof text !== "string") continue;
    const pixels = atob(text);
    if (pixels.length !== WIDTH * HEIGHT * 3) continue;
    const image = new ImageData(WIDTH, HEIGHT);
    for (let at = 0; at < WIDTH * HEIGHT; at += 1) {
      for (const color of [0, 1, 2]) image.data[at * 4 + color] = pixels.charCodeAt(at * 3 + color);
      image.data[at * 4 + 3] = 255;
    }
    const canvas = create("canvas", { width: WIDTH, height: HEIGHT });
    canvas.getContext("2d")?.putImageData(image, 0, 0);
    keep(key, canvas);
  }
}
