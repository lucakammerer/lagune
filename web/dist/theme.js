// Light or dark. style.css only knows `data-theme`, which is also there if the system decides.
import { blend } from "./motion.js";
const isDark = matchMedia("(prefers-color-scheme: dark)");
export function chosenTheme() {
    const theme = localStorage.getItem("theme");
    return theme === "light" || theme === "dark" ? theme : "system";
}
function apply() {
    const chosen = chosenTheme();
    const theme = chosen === "system" ? (isDark.matches ? "dark" : "light") : chosen;
    if (document.documentElement.dataset["theme"] === theme)
        return;
    document.documentElement.dataset["theme"] = theme;
    // The bar of the browser on a phone.
    const { backgroundColor } = getComputedStyle(document.body);
    for (const meta of document.querySelectorAll('meta[name="theme-color"]')) {
        meta.content = backgroundColor;
    }
}
export function chooseTheme(theme) {
    localStorage.setItem("theme", theme);
    blend(apply);
}
/** Follows the system and other windows, for example the one in which the settings are open. */
export function followTheme() {
    apply();
    isDark.addEventListener("change", apply);
    addEventListener("storage", ({ key }) => {
        if (key === "theme" || key === null)
            apply();
    });
}
