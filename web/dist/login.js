// The sign-in.
import * as api from "./api.js";
import { failure } from "./folder.js";
import { create, element, newName } from "./page.js";
import { codeField } from "./second-factor.js";
import { words } from "./words.js";
const place = element("login", HTMLElement);
export const isSigningIn = () => !place.hidden;
export function hideLogin() {
    place.hidden = true;
    place.replaceChildren();
}
/** `enter` shows the app to whoever has signed in, and says whether that has worked. */
export function showLogin(brand, message, enter) {
    const field = (label, type, autocomplete) => {
        const input = create("input", { id: newName(), type, autocomplete, required: true, autocapitalize: "none" });
        return { input, label: create("label", { className: "field" }, label, input) };
    };
    const user = field(words.user, "text", "username");
    const password = field(words.password, "password", "current-password");
    // Only for whoever knows the password, or anybody could learn who has a second factor.
    const code = codeField();
    code.place.hidden = true;
    const wrong = create("p", { className: "wrong bad", id: newName(), role: "alert" });
    password.input.setAttribute("aria-describedby", wrong.id);
    const submit = create("button", { className: "btn", textContent: words.signIn });
    const title = create("h1", { textContent: words.signIn });
    const form = create("form", {}, title, user.label, password.label, code.place, wrong, submit);
    let isRunning = false;
    form.addEventListener("submit", async (event) => {
        event.preventDefault();
        // Every sign-in is kept by the server, so pressing Enter twice must not make two.
        if (isRunning)
            return;
        isRunning = true;
        submit.ariaDisabled = "true";
        wrong.textContent = "";
        password.input.ariaInvalid = null;
        code.input.ariaInvalid = null;
        const name = user.input.value;
        const why = await failure(() => api.login(name, password.input.value, code.input.value));
        if (!why) {
            const hasEntered = await enter(name);
            if (!hasEntered)
                wrong.textContent = words.notKept;
        }
        isRunning = false;
        submit.ariaDisabled = null;
        if (!why)
            return;
        if (why === "code needed" && code.place.hidden) {
            code.place.hidden = false;
            code.input.focus();
            return;
        }
        if (why === "code" || why === "code needed") {
            wrong.textContent = words.why[why];
            code.input.ariaInvalid = "true";
            code.input.focus();
            code.input.select();
            return;
        }
        const isWrong = why === "signed out";
        const reason = why === "too often" ? words.why[why] : `${words.notSignedIn} ${words.why[why]}`;
        wrong.textContent = isWrong ? words.wrongPassword : reason;
        if (!isWrong)
            return;
        password.input.ariaInvalid = "true";
        password.input.focus();
        password.input.select();
    });
    place.replaceChildren(create("div", { className: "card" }, brand, form));
    place.hidden = false;
    wrong.textContent = message;
    user.input.focus();
}
