// Everything here is an extra: without it the page can still be read. It runs at the end of the page, but
// before the first paint, which waits for what comes after it. theme.js has come before.
"use strict";

const calm = matchMedia("(prefers-reduced-motion: reduce)");
/** Where a small frame would be a trap for the finger that scrolls the page. The same is in site.css. */
const small = matchMedia("(max-width: 820px), (pointer: coarse)");

demo(document.querySelector(".window"));
versions(document.querySelector("#versions"));
conflict(document.querySelector("#conflict"));
copy(document.querySelector("[data-copy]"));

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

  // Whoever comes back from the app sees in the window what they have just left.
  const before = window.navigation?.activation?.from?.url;
  const isDemo = before?.startsWith(`${location.origin}/demo/`);
  app.src = isDemo ? before : "/demo/";

  for (const link of document.querySelectorAll("[data-open]")) {
    // Before the browser follows it, also into a new tab. The window can be somewhere in the app by now.
    link.addEventListener("click", () => {
      try {
        const { href, pathname } = app.contentWindow.location;
        if (pathname.startsWith("/demo/")) link.href = href;
      } catch {
        // It shows an error page of the browser. Then the link stays as it is.
      }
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
