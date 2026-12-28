import assert from "node:assert/strict";
import { test } from "node:test";
import { look, pixelsOf } from "../src/preview.ts";
import { HEADS, PDF, PNG } from "./samples.ts";

const bytes = (text: string) => new TextEncoder().encode(text);
const latin = (text: string) => Uint8Array.from(text, (letter) => letter.charCodeAt(0));

test("a PDF is never text, also if all of it is ASCII", () => {
  assert.ok(PDF.every((byte) => byte < 0x80), "this one proves nothing");
  for (const name of ["a.pdf", "a", "a.txt"]) assert.equal(look(PDF, true, name).kind, "pdf", name);
  // Some programs write something before it.
  const late = new Uint8Array([...bytes("\r\n\r\n"), ...PDF]);
  assert.equal(look(late, true, "a.PDF").kind, "pdf");
  assert.equal(look(bytes("This is not one."), true, "a.pdf").kind, "none");
  assert.equal(look(PDF, false, "a.pdf").kind, "large");
  // Only text about one.
  assert.equal(look(bytes("It starts with %PDF-1.4"), true, "a.txt").kind, "text");
});

test("the bytes say what a file is, not its name", async () => {
  const image = look(PNG, true, "page.html");
  assert.ok(image.kind === "image");
  assert.equal(image.blob.type, "image/png");
  assert.deepEqual(new Uint8Array(await image.blob.arrayBuffer()), PNG);
  for (const [start, type] of [
    ["\xff\xd8\xff\xe0", "image/jpeg"],
    ["GIF89a", "image/gif"],
    ["RIFF\x10\0\0\0WEBPVP8 ", "image/webp"],
    ["\0\0\0\x1cftypavif", "image/avif"],
  ] as const) {
    const image = look(latin(start), true, "a.txt");
    assert.ok(image.kind === "image");
    assert.equal(image.blob.type, type);
  }
  assert.equal(look(PNG, false, "a.png").kind, "large");
});

test("what could run scripts is only text", () => {
  for (const text of [
    `<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>`,
    "<!doctype html><script>alert(1)</script>",
  ]) {
    for (const name of ["a.png", "a.svg", "a.html"]) {
      assert.deepEqual(look(bytes(text), true, name), { kind: "text", text, whole: true });
    }
  }
});

test("text in the ways in which programs write it", () => {
  const text = (bytes: Uint8Array<ArrayBuffer>, whole = true) => {
    const found = look(bytes, whole, "a.csv");
    return found.kind === "text" ? found.text : found.kind;
  };
  assert.equal(text(bytes("\ufeffName;Größe")), "Name;Größe");
  assert.equal(text(latin("Name;Gr\xf6\xdfe\t5 \x80\r\n")), "Name;Größe\t5 €\r\n");
  assert.equal(text(latin("\xff\xfeG\0\xf6\0")), "Gö");
  assert.equal(text(latin("\xfe\xff\0G\0\xf6")), "Gö");
  assert.equal(text(new Uint8Array()), "");
  assert.equal(text(latin("\x7fELF\x02\x01\x01\0\0\0")), "none");
  assert.equal(text(bytes("a\0b")), "none");
  // The end of what was loaded may be in the middle of a character.
  assert.equal(text(bytes("Größe 😀").subarray(0, -2), false), "Größe ");
});

test("an image says how many pixels it has, and too many of them are not shown", () => {
  for (const [type, head] of HEADS) {
    const start = new Uint8Array(Buffer.from(head, "base64"));
    assert.equal(pixelsOf(start, type), 40 * 30, `${type}, ${start.length} bytes`);
    // One that ends too soon is damaged, which is for the browser to say.
    assert.equal(pixelsOf(start.subarray(0, 9), type), 0);
  }
  const huge = new Uint8Array(PNG);
  new DataView(huge.buffer).setUint32(16, 14_000);
  new DataView(huge.buffer).setUint32(20, 14_000);
  assert.equal(look(huge, true, "a.png").kind, "large");
  assert.equal(look(PNG, true, "a.png").kind, "image");
  assert.equal(look(PNG, true, "a.png", "thumb").kind, "image");
  // Enough for its window, but nobody has asked for a small picture.
  new DataView(huge.buffer).setUint32(16, 9000);
  new DataView(huge.buffer).setUint32(20, 9000);
  assert.equal(look(huge, true, "a.png").kind, "image");
  assert.equal(look(huge, true, "a.png", "thumb").kind, "large");
});

test("a photo that does not say how large it is gets no small picture", () => {
  const [, head] = HEADS.find(([type]) => type === "image/jpeg") ?? [];
  const photo = new Uint8Array(Buffer.from(head ?? "", "base64"));
  // Browsers look past what does not belong between two parts of it.
  const strange = new Uint8Array([...photo.subarray(0, 2), 0, 7, 0xff, 0, 0xff, ...photo.subarray(2)]);
  assert.equal(pixelsOf(strange, "image/jpeg"), 40 * 30);
  const cut = photo.subarray(0, 9);
  assert.equal(look(cut, true, "a.jpg", "thumb").kind, "large");
  assert.equal(look(cut, true, "a.jpg").kind, "image");
});
