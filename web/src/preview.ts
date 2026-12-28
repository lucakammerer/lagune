// What of a file can be shown. Its bytes decide that, and only these kinds become more than text. An
// SVG and a page of HTML are text here: opened as what they are, they could run scripts.

import * as api from "./api.ts";

export type Preview =
  /** The type is one of ours, so nothing else can be made out of the bytes. */
  | { kind: "image" | "pdf"; blob: Blob }
  /** Of a long one, only the beginning. */
  | { kind: "text"; text: string; whole: boolean }
  /** Would take too much memory, because of its bytes or its pixels. */
  | { kind: "large" }
  /** A PDF, and whoever asked cannot show one. Then it is not loaded. */
  | { kind: "no viewer" }
  | { kind: "none" };

const MEBIBYTE = 1024 * 1024;
const TEXT_LIMIT = MEBIBYTE;
const LIMITS = { image: 32 * MEBIBYTE, pdf: 64 * MEBIBYTE };
/**
 * Of an image, each of which takes four bytes in the memory. A small file can have very many of them. Photos
 * of a phone with more than these have more bytes than the limit above, too.
 */
const PIXELS = { window: 120_000_000, thumb: 50_000_000 };

/** Never has the whole of a large file in the memory. A small picture is only made of an image. */
export async function load(
  file: { id: string; name: string; size: number | null; version?: number },
  signal: AbortSignal,
  use: "window" | "thumb" = "window",
): Promise<Preview> {
  const canShowPdf = use === "window" && navigator.pdfViewerEnabled;
  let hasNoViewer = false;
  const limitOf = (head: Uint8Array) => {
    const type = typeOf(head, file.name);
    if (!type) return TEXT_LIMIT;
    hasNoViewer = type.kind === "pdf" && !canShowPdf;
    if (hasNoViewer) return 0;
    // Not a single megabyte of an image that will not be shown.
    const limit = LIMITS[type.kind];
    return file.size !== null && file.size > limit ? 0 : limit;
  };
  const { bytes, whole } = await api.start(api.fileUrl(file.id, file.version), limitOf, signal);
  if (hasNoViewer) return { kind: "no viewer" };
  if (bytes.length === 0 && !whole) return { kind: "large" };
  return look(bytes, whole, file.name, use);
}

export function look(bytes: Uint8Array<ArrayBuffer>, whole: boolean, name: string, use: keyof typeof PIXELS = "window"): Preview {
  const type = typeOf(bytes, name);
  if (type) {
    if (!whole) return { kind: "large" };
    if (type.kind === "image") {
      const pixels = pixelsOf(bytes, type.mime);
      // Whoever opens an image wants to see it. A small picture that nobody has asked for can be missing.
      if (pixels > PIXELS[use] || (pixels === 0 && use === "thumb")) return { kind: "large" };
    }
    return { kind: type.kind, blob: new Blob([bytes], { type: type.mime }) };
  }
  // Many PDFs are plain ASCII, but nobody wants to read that, damaged or not.
  const text = isPdf(name) ? undefined : decode(bytes, whole);
  return text === undefined ? { kind: "none" } : { kind: "text", text, whole };
}

export function isPdf(name: string): boolean {
  return /\.pdf$/i.test(name);
}

/** By the first bytes, each as one character. The name only helps with a PDF that begins late. */
function typeOf(
  bytes: Uint8Array,
  name: string,
): { kind: "image" | "pdf"; mime: string } | undefined {
  const head = String.fromCharCode(...bytes.subarray(0, api.HEAD));
  for (const [pattern, mime] of [
    [/^\x89PNG\r\n\x1a\n/, "image/png"],
    [/^\xff\xd8\xff/, "image/jpeg"],
    [/^GIF8[79]a/, "image/gif"],
    [/^RIFF[^]{4}WEBP/, "image/webp"],
    [/^[^]{4}ftyp(avif|avis)/, "image/avif"],
  ] as const) {
    if (pattern.test(head)) return { kind: "image", mime };
  }
  // All programs that show PDFs allow something before the beginning.
  const at = head.indexOf("%PDF-");
  return at === 0 || (at > 0 && isPdf(name)) ? { kind: "pdf", mime: "application/pdf" } : undefined;
}

/** How many an image says that it has, before the browser makes them. None if it does not say so. */
export function pixelsOf(bytes: Uint8Array, mime: string): number {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  try {
    switch (mime) {
      case "image/png":
        return view.getUint32(16) * view.getUint32(20);
      case "image/gif":
        return view.getUint16(6, true) * view.getUint16(8, true);
      case "image/webp":
        return ofWebp(view);
      case "image/jpeg":
        return ofJpeg(view);
      default:
        return ofAvif(view);
    }
  } catch (error) {
    // It ends before it says that, so it is damaged.
    if (error instanceof RangeError) return 0;
    throw error;
  }
}

/** One of three kinds: lossy, lossless, or with more than an image in it. */
function ofWebp(view: DataView): number {
  const kind = view.getUint8(15);
  if (kind === 0x20) return (view.getUint16(26, true) & 0x3fff) * (view.getUint16(28, true) & 0x3fff);
  if (kind === 0x4c) {
    const both = view.getUint32(21, true);
    return ((both & 0x3fff) + 1) * (((both >>> 14) & 0x3fff) + 1);
  }
  return ((view.getUint32(24, true) & 0xffffff) + 1) * ((view.getUint32(26, true) >>> 8) + 1);
}

/** Its parts follow each other, each with its length. The one with the size is after the small picture. */
function ofJpeg(view: DataView): number {
  for (let at = 2; ; ) {
    const mark = view.getUint8(at + 1);
    // Browsers look for the next part too if there is something strange before it.
    if (view.getUint8(at) !== 0xff || mark === 0xff || mark === 0) {
      at += 1;
      continue;
    }
    if (mark >= 0xc0 && mark <= 0xcf && ![0xc4, 0xc8, 0xcc].includes(mark)) {
      return view.getUint16(at + 5) * view.getUint16(at + 7);
    }
    at += 2 + view.getUint16(at + 2);
  }
}

/** Every image in it, and the tiles that it is made of, has a size of its own. They are all at the beginning. */
function ofAvif(view: DataView): number {
  let most = 0;
  const end = Math.min(view.byteLength, 64 * 1024) - 16;
  for (let at = 0; at <= end; at += 1) {
    if (view.getUint32(at) !== 0x69737065) continue;
    most = Math.max(most, view.getUint32(at + 8) * view.getUint32(at + 12));
  }
  return most;
}

/** Nothing if it is not text. The last character may be cut in half if the file goes on. */
function decode(bytes: Uint8Array, whole: boolean): string | undefined {
  const [first, second] = bytes;
  const mark = first === 0xff && second === 0xfe ? "le" : first === 0xfe && second === 0xff && "be";
  // The third one is what Excel writes into a CSV. It has a character for nearly every byte.
  for (const encoding of mark ? [`utf-16${mark}`] : ["utf-8", "windows-1252"]) {
    try {
      const text = new TextDecoder(encoding, { fatal: true }).decode(bytes, { stream: !whole });
      // No text has these, but nearly everything else has them.
      if (!/[\0-\x08\x0e-\x1a\x1c-\x1f]/.test(text)) return text;
    } catch {
      // Then it is another one, or none.
    }
  }
  return undefined;
}
