// Everything here is an extra: without it the page can still be read. It runs at the end of the page, but
// before the first paint, which waits for what comes after it. theme.js has come before.
"use strict";

const calm = matchMedia("(prefers-reduced-motion: reduce)");
/** Where a small frame would be a trap for the finger that scrolls the page. The same is in site.css. */
const small = matchMedia("(max-width: 820px), (pointer: coarse)");

const HOMES = { de: "/", en: "/en" };

demo(document.querySelector(".window"));
versions(document.querySelector("#versions"));
conflict(document.querySelector("#conflict"));
copy(document.querySelector("[data-copy]"));
scenes(document.querySelectorAll("[data-play]"));
for (const link of document.querySelectorAll("a[lang]")) {
  // Then the app is in this one too.
  link.addEventListener("click", () => attempt(() => localStorage.setItem("language", link.lang)));
}

/** The browser may keep nothing for us, and a frame may show an error page of its own. */
function attempt(act) {
  try {
    return act();
  } catch {
    return undefined;
  }
}

/** For the next page of the website in this tab: how far this one was scrolled, and what the app showed. */
function keep(place) {
  attempt(() => sessionStorage.setItem("place", JSON.stringify(place)));
}

function takeKept() {
  return attempt(() => {
    const place = JSON.parse(sessionStorage.getItem("place"));
    sessionStorage.removeItem("place");
    return place;
  });
}

/** The window shows the app as large as it is in full screen, only scaled. So nothing jumps when it grows. */
function demo(frame) {
  const app = frame.querySelector("iframe");
  let width = 0;
  const fit = () => {
    // On a phone the height changes with every scroll, because the bar of the browser comes and goes.
    if (small.matches && width === innerWidth) return;
    width = innerWidth;
    root.style.setProperty("--wide", innerWidth);
    root.style.setProperty("--high", innerHeight);
    root.style.setProperty("--scale", frame.clientWidth / innerWidth);
  };
  fit();
  addEventListener("resize", fit);

  const reach = () => {
    app.inert = small.matches;
  };
  reach();
  small.addEventListener("change", reach);

  /** Where the app is that its visitor comes from, if they do. */
  const left = () => {
    const url = window.navigation?.activation?.from?.url;
    return url?.startsWith(`${location.origin}/demo/`) ? url : undefined;
  };
  const shown = () => attempt(() => app.contentWindow.location.href);
  /** The language can be chosen in the app too, and the page around it is in the same one. */
  const follow = (language, place) => {
    if (!(language in HOMES) || language === root.lang) return false;
    keep(place);
    location.replace(HOMES[language]);
    return true;
  };
  const chosen = () => attempt(() => localStorage.getItem("language"));
  addEventListener("storage", ({ key, newValue }) => {
    if (key === "language") follow(newValue, { top: scrollY, app: shown() });
  });

  const kept = takeKept();
  const from = left() ?? kept?.app;
  if (from && follow(chosen(), { top: kept?.top ?? 0, app: from })) return;
  // Whoever comes back from the app sees in the window what they have just left, at the place where it was.
  const start = new URL(from ?? "/demo/", location.href);
  start.search = root.lang === "en" ? "?lang=en" : "";
  app.src = start.href;
  if (kept && (from || !window.navigation?.activation)) scrollTo({ top: kept.top, behavior: "instant" });
  // The browser can also bring the page back as it was.
  addEventListener("pageshow", ({ persisted }) => {
    const from = persisted && left();
    if (!from) return;
    takeKept();
    if (follow(chosen(), { top: scrollY, app: from })) return;
    attempt(() => app.contentWindow.location.replace(new URL(from).hash));
  });

  for (const link of document.querySelectorAll("[data-open]")) {
    // Before the browser follows it, also into a new tab. The window can be somewhere in the app by now.
    link.addEventListener("click", (event) => {
      const href = shown();
      if (href?.startsWith(`${location.origin}/demo/`)) link.href = href;
      if (!event.metaKey && !event.ctrlKey && !event.shiftKey) keep({ top: scrollY });
    });
  }
}

/** From where it was, `x` and `y` pixels away. */
function glide(element, y, isNew = false) {
  const from = calm.matches ? {} : { transform: `translateY(${y}px)` };
  const to = calm.matches ? {} : { transform: "none" };
  if (isNew) {
    from.opacity = 0;
    to.opacity = 1;
  }
  const easing = getComputedStyle(root).getPropertyValue("--smooth");
  element.animate([from, to], { duration: calm.matches ? 150 : 460, easing });
}

/** As on the server: what comes back becomes a new version, and all the others stay. */
function versions(sheet) {
  const list = sheet.querySelector("ol");
  const again = sheet.querySelector(".again");
  const first = [...list.children];
  list.addEventListener("click", ({ target }) => {
    if (target.localName !== "button") return;
    const old = target.closest("li");
    const top = old.offsetTop;
    const now = first[0].cloneNode(true);
    now.querySelector("b").textContent = sheet.dataset.now;
    now.querySelector("span").textContent = old.querySelector("span").textContent;
    sheet.classList.add("back");
    list.prepend(now);
    again.hidden = false;
    again.focus({ preventScroll: true });
    glide(now, top - now.offsetTop, true);
    for (const row of first) glide(row, -now.offsetHeight);
  });
  again.addEventListener("click", () => {
    const height = list.firstElementChild.offsetHeight;
    sheet.classList.remove("back");
    list.replaceChildren(...first);
    again.hidden = true;
    first[1].querySelector("button").focus({ preventScroll: true });
    for (const row of first) glide(row, height);
  });
}

/** The PC was first, so its file keeps the name. That of the laptop is put beside it on both. */
function conflict(box) {
  const button = box.querySelector("button");
  const label = button.textContent;
  const own = box.querySelector("[data-before]");
  const { before } = own.dataset;
  const after = own.textContent;
  const late = [...box.querySelectorAll(".late")];
  const show = (isSynced) => {
    const mine = own.closest("li");
    const top = mine.offsetTop;
    box.classList.toggle("synced", isSynced);
    own.textContent = isSynced ? after : before;
    button.textContent = isSynced ? box.dataset.again : label;
    return top - mine.offsetTop;
  };
  show(false);
  button.addEventListener("click", () => {
    const isSynced = !box.classList.contains("synced");
    glide(own.closest("li"), show(isSynced));
    if (isSynced) for (const row of late) glide(row, -14, true);
  });
}

/** The small scenes play once, when they come into view, and again for whoever points at them. */
function scenes(cards) {
  const play = (card) => {
    if (calm.matches || card.getAnimations({ subtree: true }).length) return;
    card.classList.remove("run");
    // So that they begin again.
    void card.offsetWidth;
    card.classList.add("run");
  };
  const seen = new IntersectionObserver((entries) => {
    for (const { isIntersecting, target } of entries) {
      if (!isIntersecting) continue;
      seen.unobserve(target);
      play(target);
    }
  }, { threshold: 0.6 });
  for (const card of cards) {
    seen.observe(card);
    card.addEventListener("pointerenter", () => play(card));
  }
}

function copy(button) {
  const label = button.textContent;
  button.addEventListener("click", async () => {
    try {
      await navigator.clipboard.writeText(button.parentNode.querySelector("pre").textContent);
      button.textContent = button.dataset.copy;
    } catch {
      button.textContent = button.dataset.failed;
    }
    setTimeout(() => {
      button.textContent = label;
    }, 1600);
  });
}
