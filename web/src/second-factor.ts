// The second factor of the account: a code from an app on a phone, or one for an emergency.

import * as api from "./api.ts";
import { failure } from "./folder.ts";
import { afterwards, ask, button, copyable, create, drawing, newName, openDialog, rowOf, say, shut, topOf, windowOf } from "./page.ts";
import { words } from "./words.ts";

/** `place` has the field in it, and what else counts there. */
export function codeField(hint: string = words.codeHint): { input: HTMLInputElement; place: HTMLElement } {
  const input = create("input", { id: newName(), type: "text", autocomplete: "one-time-code", autocapitalize: "none", spellcheck: false });
  const text = create("p", { className: "m s", id: newName(), textContent: hint });
  input.setAttribute("aria-describedby", text.id);
  return { input, place: create("div", { className: "code" }, create("label", { className: "field" }, words.code, input), text) };
}

/** For whoever has just typed the password, which is sent again with every change. */
export function secondFactor(password: string, factor: api.Factor): void {
  if ("codes" in factor) manage(password, factor.codes);
  else turnOn(password, factor);
}

function turnOn(password: string, { key, size, path }: api.NewFactor): void {
  let codes: string[] = [];
  // With the empty edge that a camera needs.
  const image = drawing(`-4 -4 ${size + 8} ${size + 8}`, "", ["path", { d: path }]);
  askForCode({
    title: words.turnOnFactor,
    text: words.turnOnText,
    content: [create("div", { className: "qr" }, image), ...copyable(words.key, key.replace(/.{4}(?=.)/g, "$& "), words.copyKey)],
    hint: words.newCodeHint,
    action: words.turnOn,
    act: async (code) => void (codes = await api.turnOnSecondFactor(password, key, code)),
    done: () => {
      say(words.factorIsOn);
      showCodes(codes);
    },
  });
}

function manage(password: string, left: number): void {
  const { top, title } = topOf(words.secondFactor, () => shut(dialog));
  const renew = button("link", words.renewCodes, () => {
    let codes: string[] = [];
    askForCode({
      title: words.newCodes,
      text: words.newCodesText,
      action: words.renewCodes,
      act: async (code) => void (codes = await api.renewCodes(password, code)),
      done: () => {
        shut(dialog);
        showCodes(codes);
      },
    });
  });
  const turnOff = button("link", words.turnOff, () => {
    askForCode({
      title: words.turnOffFactor,
      text: words.turnOffText,
      action: words.turnOff,
      act: (code) => api.turnOffSecondFactor(password, code),
      done: () => {
        shut(dialog);
        say(words.factorIsOff);
      },
    });
  });
  const codes = create("div", {}, words.emergencyCodes, create("span", { className: "m s", textContent: words.codesLeft(left) }));
  const dialog = windowOf("win set", top, create("div", {}, rowOf(words.factorIsOn, turnOff), rowOf(codes, renew)));
  dialog.setAttribute("aria-labelledby", title.id);
  openDialog(dialog);
}

function askForCode(question: {
  title: string;
  text: string;
  content?: HTMLElement[];
  hint?: string;
  action: string;
  act: (code: string) => Promise<void>;
  done: () => void;
}): void {
  const { input, place } = codeField(question.hint);
  const { dialog, wrong } = ask({
    title: question.title,
    text: question.text,
    content: [...(question.content ?? []), place],
    action: question.action,
    act: async () => {
      const why = input.value.trim() ? await failure(() => question.act(input.value)) : "code needed";
      if (api.isOut(why)) return undefined;
      if (why === "code" || why === "code needed") {
        input.ariaInvalid = "true";
        input.focus();
        input.select();
      }
      if (why) return words.why[why];
      afterwards(dialog, question.done);
      return undefined;
    },
  });
  input.setAttribute("aria-errormessage", wrong.id);
  input.addEventListener("input", () => (input.ariaInvalid = null));
  input.focus();
}

/** Nobody can see them again, so a press beside the window does not close it. */
function showCodes(codes: string[]): void {
  const { top, title } = topOf(words.emergencyCodes, () => shut(dialog));
  const dialog = windowOf(
    "win set ask",
    top,
    create("p", { textContent: words.emergencyText }),
    ...copyable(words.eachOnce, codes.join("\n"), words.copyCodes),
    create("div", { className: "acts" }, button("btn", words.done, () => shut(dialog))),
  );
  dialog.setAttribute("aria-labelledby", title.id);
  openDialog(dialog);
}
