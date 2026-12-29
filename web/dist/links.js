// A new link to a file or a folder, for people without an account. Those that there are stand in the settings.
import * as api from "./api.js";
import { failure } from "./folder.js";
import { afterwards, ask, copyable, create, newName, openDialog, rowOf, segments, shown, shut, topOf, windowOf } from "./page.js";
import { language, words } from "./words.js";
/** For how many days it can work. */
const LASTS = ["7", "30", "365"];
export function share({ id, name, folder }) {
    let days = "30";
    const choices = LASTS.map((value) => ({ value, text: words.days(Number(value)) }));
    const lasts = segments(words.linkLasts, choices, days, (value) => (days = value));
    // It has to be passed on, so it can be read.
    const password = create("input", { type: "text", id: newName(), autocomplete: "off", autocapitalize: "none" });
    password.spellcheck = false;
    const rule = create("p", { className: "s", id: newName(), textContent: words.newPasswordRule });
    password.setAttribute("aria-describedby", rule.id);
    const { dialog, wrong } = ask({
        title: words.makeLinkTitle(shown(name)),
        text: folder ? words.folderLinkText : words.linkText,
        content: [
            rowOf(words.linkLasts, lasts.element),
            create("label", { className: "field" }, words.linkPassword, password),
            rule,
        ],
        action: words.makeLink,
        act: async () => {
            let link = { id: "", token: "" };
            const why = await failure(async () => (link = await api.makeLink(id, Number(days), password.value)));
            if (api.isOut(why))
                return undefined;
            if (why === "short") {
                // What went wrong says it already.
                rule.hidden = true;
                password.ariaInvalid = "true";
                password.focus();
            }
            if (why)
                return words.why[why];
            afterwards(dialog, () => showLink(addressOf(link)));
            return undefined;
        },
    });
    password.setAttribute("aria-errormessage", wrong.id);
    password.addEventListener("input", () => {
        password.ariaInvalid = null;
        rule.hidden = false;
    });
}
/** No browser sends what is behind the `#`. Whoever gets the link has not chosen a language yet. */
function addressOf({ id, token }) {
    return new URL(`share/${id}/${language === "en" ? "?lang=en" : ""}#${token}`, location.href).href;
}
/** The only time that anybody sees it. */
function showLink(link) {
    const { top, title } = topOf(words.linkIsMade, () => shut(dialog));
    const text = create("p", { className: "m", textContent: words.linkIsMadeText });
    const dialog = windowOf("win set", top, text, ...copyable(words.link, link, words.copyLink));
    dialog.setAttribute("aria-labelledby", title.id);
    openDialog(dialog);
}
