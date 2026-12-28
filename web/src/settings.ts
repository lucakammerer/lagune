// The settings, and the question for a new password.

import * as api from "./api.ts";
import { failure } from "./folder.ts";
import { ago } from "./names.ts";
import { ask, button, create, newName, openDialog, say, segments, shown, shut, topOf, warn, windowOf } from "./page.ts";
import { chosenTheme, chooseTheme, type Theme } from "./theme.ts";
import { language, words } from "./words.ts";

/** A new password has at least so many characters. The server counts them too. */
const SHORTEST = 12;

const isApple = /Mac|iPhone|iPad/.test(navigator.platform);
/** As the keyboard in front of its user says it. */
export const keyName = (key: string) => (isApple ? `⌘${key}` : `Ctrl ${key}`);

/** `ago` has no good words for that. */
export const isNow = (seconds: number) => Date.now() / 1000 - seconds < 60;

const seenText = (seen: number | null) =>
  seen === null ? words.neverSeen : isNow(seen) ? words.seenNow : words.seen(ago(seen, language));

/** One line for each device: only what the server knows, and never more. */
export function deviceLines(devices: api.Device[]): [string, string][] {
  return devices.map(({ name, seen, current }) => {
    const state = current === true ? words.isCurrent : current === false ? words.behind : undefined;
    const isLate = current === false && seen !== null && !isNow(seen);
    return [shown(name), isLate ? seenText(seen) : (state ?? seenText(seen))];
  });
}

function rowOf(label: Node | string, ...rest: (Node | string)[]): HTMLElement {
  return create("div", { className: "sr-row" }, create("div", {}, label), ...rest);
}

export function settings(options: { isDemo: boolean; devices: api.Device[]; signOut: () => void }): void {
  const { isDemo, devices } = options;
  const closing = new AbortController();
  const { top, title } = topOf(words.settings, () => shut(dialog));
  const themes: { value: Theme; text: string }[] = [
    { value: "light", text: words.light },
    { value: "dark", text: words.dark },
    { value: "system", text: words.system },
  ];
  const languages: { value: "de" | "en"; text: string }[] = [
    { value: "de", text: "Deutsch" },
    { value: "en", text: "English" },
  ];
  const theme = segments(words.appearance, themes, chosenTheme(), chooseTheme);
  const spoken = segments(words.language, languages, language, (value) => {
    localStorage.setItem("language", value);
    // All texts are there from the beginning. The address and the files stay.
    location.reload();
  });
  const heading = (textContent: string) => create("h3", { textContent });
  const parts: HTMLElement[] = [
    create("div", {}, rowOf(words.appearance, theme.element), rowOf(words.language, spoken.element)),
  ];
  if (!isDemo) {
    const browsers = create("div");
    const known = deviceLines(devices).map(([name, state]) => rowOf(name, create("span", { className: "m", textContent: state })));
    if (known.length === 0) known.push(rowOf(create("span", { className: "m", textContent: words.noDevices })));
    parts.push(
      heading(words.account),
      create(
        "div",
        {},
        rowOf(
          words.signedInAs(shown(api.account ?? "")),
          button("link", words.signOut, () => {
            shut(dialog);
            options.signOut();
          }),
        ),
        rowOf(words.password, button("link", words.changePassword, () => changePassword(() => void showBrowsers(browsers, closing.signal)))),
      ),
      heading(words.browsers),
      browsers,
      heading(words.devices),
      create("div", {}, ...known),
    );
    void showBrowsers(browsers, closing.signal);
  }
  const keys: [string, string][] = [
    [words.search, keyName("K")],
    [words.sidebar, keyName(".")],
    [words.takeBack, keyName("Z")],
    [words.openFile, words.enterKey],
    [words.previousAndNext, "← →"],
  ];
  const shortcuts = keys.map(([text, key]) => rowOf(text, create("kbd", { textContent: key })));
  parts.push(create("div", { className: "keys" }, heading(words.shortcuts), ...shortcuts));
  const dialog = windowOf("win set", top, ...parts);
  dialog.setAttribute("aria-labelledby", title.id);
  dialog.addEventListener("close", () => closing.abort());
  openDialog(dialog);
}

async function showBrowsers(place: HTMLElement, signal: AbortSignal): Promise<void> {
  let found: api.Browser[] = [];
  const why = await failure(async () => (found = await api.browsers(signal))).catch(() => {});
  if (signal.aborted) return;
  if (why) {
    place.replaceChildren(rowOf(create("span", { className: "m", textContent: words.why[why] })));
    return;
  }
  const out = async (which: Parameters<typeof api.signOutBrowser>[0], done: string) => {
    const why = await failure(() => api.signOutBrowser(which));
    if (api.isOut(why)) return;
    // Somebody else may have been faster, and then it is what they wanted.
    if (why && why !== "gone") return warn(words.why[why]);
    say(done);
    if (signal.aborted) return;
    await showBrowsers(place, signal);
    // The button is gone with its line.
    if (document.activeElement === document.body || document.activeElement?.matches("dialog")) {
      place.closest("dialog")?.querySelector<HTMLElement>(".top button")?.focus();
    }
  };
  const lines = found.map(({ id, name, seen, current }) => {
    // Its time is the one of the sign-in, and only there to tell two of the same kind from each other.
    const label = shown(name.replace(/^Web browser, /, "").replace(/, \d{4}-\d\d-\d\d \d\d:\d\d$/, ""));
    const text = create("span", { className: "m s", textContent: current ? words.thisBrowser : seenText(seen) });
    const name_ = create("div", {}, label, text);
    if (current) return rowOf(name_);
    const act = button("link", words.signOut, () => out({ id }, words.browserOut(label)));
    act.ariaLabel = words.signOutThis(label);
    return rowOf(name_, act);
  });
  const others = found.filter(({ current }) => !current);
  if (others.length > 1) {
    lines.push(rowOf(button("link", words.signOutOthers, () => out({ others: true }, words.othersOut))));
  }
  place.replaceChildren(...lines);
}

function changePassword(done: () => void): void {
  const field = (label: string, autocomplete: AutoFill) => {
    const input = create("input", { type: "password", id: newName(), autocomplete, required: true });
    return { input, label: create("label", { className: "field" }, label, input) };
  };
  const old = field(words.oldPassword, "current-password");
  const fresh = field(words.newPassword, "new-password");
  const rule = create("p", { className: "s", id: newName(), textContent: words.newPasswordRule });
  // So that a password manager knows whose it is.
  const user = create("input", { type: "text", autocomplete: "username", value: api.account ?? "", hidden: true });
  fresh.input.setAttribute("aria-describedby", rule.id);
  const { wrong } = ask({
    title: words.changePassword,
    text: words.changePasswordText,
    content: [user, old.label, fresh.label, rule],
    action: words.changePassword,
    act: async () => {
      const bad = (input: HTMLInputElement, why: "password" | "short") => {
        input.ariaInvalid = "true";
        input.focus();
        input.select();
        return words.why[why];
      };
      if (!old.input.value) return bad(old.input, "password");
      if ([...fresh.input.value].length < SHORTEST) return bad(fresh.input, "short");
      const why = await failure(() => api.changePassword(old.input.value, fresh.input.value));
      if (api.isOut(why)) return undefined;
      if (why === "password") return bad(old.input, why);
      if (why === "short") return bad(fresh.input, why);
      if (why) return words.why[why];
      say(words.passwordChanged);
      done();
      return undefined;
    },
  });
  for (const { input } of [old, fresh]) {
    input.setAttribute("aria-errormessage", wrong.id);
    input.addEventListener("input", () => (input.ariaInvalid = null));
  }
  old.input.focus();
}
