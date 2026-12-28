// Dragging: files and folders into another folder, and files of the computer into the window.

import type { Entry } from "./api.ts";
import { enter } from "./motion.ts";
import { create, element } from "./page.ts";
import { words } from "./words.ts";

/** So that nothing else on the computer takes it for a file. */
const DRAGGED = "text/x-entry";

let dragged: Entry | undefined;

/** Only with a mouse. A finger that stays opens the menu. */
export function letDrag(row: HTMLElement, entry: Entry): void {
  row.draggable = !matchMedia("(pointer: coarse)").matches;
  row.addEventListener("dragstart", (event) => {
    if (!event.dataTransfer) return;
    event.dataTransfer.setData(DRAGGED, entry.id);
    event.dataTransfer.effectAllowed = "move";
    dragged = entry;
    // The picture under the mouse is made of the row as it is now.
    setTimeout(() => row.classList.add("drag"));
  });
  row.addEventListener("dragend", () => {
    dragged = undefined;
    row.classList.remove("drag");
  });
}

/** `folder` may have another name by the time something is dropped on it. */
export function letDrop<T extends { id: string }>(place: HTMLElement, folder: T, drop: (entry: Entry, folder: T) => void): void {
  place.addEventListener("dragover", (event) => {
    if (!event.dataTransfer?.types.includes(DRAGGED) || !dragged || dragged.id === folder.id) return;
    event.preventDefault();
    place.classList.add("drop");
  });
  place.addEventListener("dragleave", (event) => {
    const { relatedTarget } = event;
    if (!(relatedTarget instanceof Node && place.contains(relatedTarget))) place.classList.remove("drop");
  });
  place.addEventListener("drop", (event) => {
    place.classList.remove("drop");
    const entry = dragged;
    if (!entry || entry.id !== event.dataTransfer?.getData(DRAGGED) || entry.id === folder.id) return;
    event.preventDefault();
    drop(entry, folder);
  });
}

/** `isPossible` says whether they have a place now. Without that, nothing happens to them. */
export function letDropFiles(isPossible: () => boolean, drop: (files: File[]) => void): void {
  const sign = create("div", { className: "dz", textContent: words.drop });
  let leaving: ReturnType<typeof setTimeout> | undefined;
  const hasFiles = (event: DragEvent) => event.dataTransfer?.types.includes("Files") === true;
  // Without this, the browser would open a file that misses its place, and the app would be gone.
  document.addEventListener("dragover", (event) => {
    if (!event.dataTransfer || !hasFiles(event)) return;
    event.preventDefault();
    const isHere = isPossible();
    event.dataTransfer.dropEffect = isHere ? "copy" : "none";
    if (!isHere) sign.remove();
    else if (!sign.isConnected) {
      element("stage", HTMLElement).append(sign);
      enter(sign, { opacity: 0, transform: "scale(.98)" }, { time: 300 });
    }
    // There is no event for all the ways in which it can end.
    clearTimeout(leaving);
    leaving = setTimeout(() => sign.remove(), 300);
  });
  document.addEventListener("drop", (event) => {
    if (!event.dataTransfer || !hasFiles(event)) return;
    event.preventDefault();
    sign.remove();
    if (isPossible()) drop([...event.dataTransfer.files]);
  });
}
