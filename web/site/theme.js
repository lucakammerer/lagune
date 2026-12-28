// Runs in the head, so that no page is ever seen in the wrong colours.
"use strict";

const root = document.documentElement;
root.classList.add("script");

/** What the visitor has chosen in the app, otherwise what the system says. */
function theme() {
  let chosen;
  try {
    chosen = localStorage.getItem("theme");
  } catch {
    // The browser keeps nothing for us.
  }
  if (chosen === "light" || chosen === "dark") root.dataset.theme = chosen;
  else delete root.dataset.theme;
}
theme();
// Also while it is being changed in the window on this page.
addEventListener("storage", theme);
