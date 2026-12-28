// Light or dark. style.css only knows `data-theme`, which is also there if the system decides.

import { blend } from "./motion.ts";

export type Theme = "light" | "dark" | "system";

const isDark = matchMedia("(prefers-color-scheme: dark)");

export function chosenTheme(): Theme {
  const theme = localStorage.getItem("theme");
  return theme === "light" || theme === "dark" ? theme : "system";
}

function apply(): void {
  const chosen = chosenTheme();
  const theme = chosen === "system" ? (isDark.matches ? "dark" : "light") : chosen;
  if (document.documentElement.dataset["theme"] === theme) return;
  document.documentElement.dataset["theme"] = theme;
  // The bar of the browser on a phone.
  const { backgroundColor } = getComputedStyle(document.body);
  for (const meta of document.querySelectorAll<HTMLMetaElement>('meta[name="theme-color"]')) {
    meta.content = backgroundColor;
  }
}

export function chooseTheme(theme: Theme): void {
  localStorage.setItem("theme", theme);
  blend(apply);
}

/** Follows the system and other windows, for example the one in which the settings are open. */
export function followTheme(): void {
  apply();
  isDark.addEventListener("change", apply);
  addEventListener("storage", ({ key }) => {
    if (key === "theme" || key === null) apply();
  });
}
