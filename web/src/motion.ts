// Everything that moves. Motion shows where something comes from, and never holds anybody up: what is
// on the screen is already there for the next press, and whatever still moves goes on from where it is.

const still = matchMedia("(prefers-reduced-motion: reduce)");

/** The springs of style.css: `sp` goes a little over its end, `sm` does not. */
type Easing = "sp" | "sm" | "ease-out" | "ease-in-out";

const springs = new Map<string, string>();

function easing(name: Easing): string {
  if (name !== "sp" && name !== "sm") return name;
  let spring = springs.get(name);
  if (!spring) {
    spring = getComputedStyle(document.documentElement).getPropertyValue(`--${name}`).trim();
    springs.set(name, spring);
  }
  return spring;
}

export interface Look {
  opacity?: number;
  transform?: string;
}

/** How something looks when it is where it belongs. */
const THERE: Required<Look> = { opacity: 1, transform: "none" };

interface Options {
  /** In milliseconds. */
  time?: number;
  easing?: Easing;
  delay?: number;
  /** How long it is seen through, if that is shorter: what is below must not be read in it. */
  fade?: number;
  /** Where it ends, if that is not where it belongs, but on whole pixels. */
  to?: string;
}

/** From `from` to how it is. For whoever wants less motion, it only fades, or does nothing. */
export function enter(element: Element, from: Look, options: Options = {}): Animation | undefined {
  const { time = 440, easing: name = "sp", delay = 0, fade, to: end = THERE.transform } = options;
  if (still.matches) {
    if (from.opacity === undefined) return undefined;
    return element.animate([{ opacity: from.opacity }, { opacity: 1 }], { duration: 120, fill: "backwards" });
  }
  if (fade !== undefined && from.opacity !== undefined && from.transform !== undefined) {
    enter(element, { opacity: from.opacity }, { time: fade, easing: "ease-out", delay });
    return enter(element, { transform: from.transform }, { time, easing: name, delay });
  }
  const keys = Object.keys(from) as (keyof Look)[];
  const there: Required<Look> = { ...THERE, transform: end };
  const to = Object.fromEntries(keys.map((key) => [key, there[key]]));
  return element.animate([{ ...from }, to], { duration: time, delay, easing: easing(name), fill: "backwards" });
}

/** How it is at this moment, also in the middle of something else. */
export function lookOf(element: Element): { opacity: string; transform: string } {
  const { opacity, transform } = getComputedStyle(element);
  return { opacity, transform };
}

/**
 * From how it is at this moment to `to`. Then it is taken away. Whoever lets several go asks for the `look` of all
 * of them before, or the browser arranges the page again for each one.
 * With `isSolid` it is only seen through on the last part of its way.
 */
export function leave(
  element: HTMLElement, to: Look, time = 170, gone = () => element.remove(), isSolid = false, look = lookOf(element),
): void {
  const { opacity, transform } = look;
  element.classList.add("gone");
  element.inert = true;
  // Nobody would see it, and the browser does not say when it is over.
  if (document.hidden) return gone();
  const end = still.matches ? { opacity: to.opacity ?? 0 } : { ...to };
  const from: Keyframe = still.matches ? { opacity } : { opacity, transform };
  const middle = isSolid && !still.matches ? [{ opacity, offset: 0.6 }] : [];
  const old = element.getAnimations();
  const options = { duration: still.matches ? 120 : time, easing: "ease-in-out", fill: "forwards" } as const;
  const leaving = element.animate([from, ...middle, end], options);
  for (const one of old) one.cancel();
  leaving.finished.then(gone, () => {});
}

const FLIP = "flip";

/** Where these are now, also while they move. Those that nobody sees are left out. */
export function places(elements: Iterable<HTMLElement>): Map<HTMLElement, DOMRect> {
  const found = new Map<HTMLElement, DOMRect>();
  let hasBegun = false;
  for (const element of elements) {
    const place = element.getBoundingClientRect();
    const isSeen = place.bottom > 0 && place.top < innerHeight && place.width > 0;
    if (isSeen) found.set(element, place);
    // They are in order, so the rest is below the window. Few of them are looked at in a long list.
    else if (hasBegun && place.top >= innerHeight) break;
    hasBegun ||= isSeen;
  }
  return found;
}

/** Moves `element` from where it, or what it takes the place of, was before. */
export function flip(element: HTMLElement, before: DOMRect): void {
  for (const old of element.getAnimations()) if (old.id === FLIP) old.cancel();
  const now = element.getBoundingClientRect();
  const [x, y] = [before.left - now.left, before.top - now.top];
  if (Math.abs(x) + Math.abs(y) < 1 || still.matches) return;
  const moving = enter(element, { transform: `translate(${x}px, ${y}px)` }, { time: 420, easing: "sm", to: toPixels(now) });
  if (!moving) return;
  moving.id = FLIP;
  element.classList.add("moving");
  const end = () => {
    if (!element.getAnimations().some(({ id }) => id === FLIP)) element.classList.remove("moving");
  };
  moving.finished.then(end, end);
}

/** Something that is moved at once, but seen to go there. Several at the same time add up. */
export function glide(element: HTMLElement, by: number): void {
  if (Math.abs(by) < 1 || still.matches) return;
  const from = { transform: `translateY(${by}px)` };
  element.animate([from, { transform: "translateY(0)" }], { duration: 450, easing: easing("sm"), composite: "add" });
}

/** A list that comes in the place of another one: its first rows one after the other, the rest with the last. */
export function rise(elements: Iterable<HTMLElement>): void {
  [...places(elements).keys()].forEach((element, index) => {
    const delay = Math.min(index, 10) * 12;
    enter(element, { opacity: 0, transform: "translateY(10px)" }, { time: 380, easing: "sm", delay });
  });
}

/** The way from `place` to the next whole pixel, where the browser draws it as soon as nothing moves any more. */
export function toPixels({ left, top }: DOMRect): string {
  const [x, y] = [left, top].map((at) => Math.round(at * devicePixelRatio) / devicePixelRatio - at);
  return `translate(${x}px, ${y}px)`;
}

/** Changes the whole page at once, for example its colours, which then blend. */
export function blend(act: () => void): void {
  if (still.matches || !("startViewTransition" in document)) return act();
  // As one picture. Else the app would be a layer of its own, and above the window that is open in it.
  const page = document.documentElement.classList;
  page.add("blend");
  const end = () => page.remove("blend");
  const { ready, finished } = document.startViewTransition(act);
  // It is left out when the next one is asked for already, or the window is not seen.
  ready.catch(() => {});
  finished.then(end, end);
}
