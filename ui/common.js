"use strict";
// Shared helpers for the ScrobbleRPC webviews.
// Rust -> JS: window.app.receive(message). JS -> Rust: send({ cmd, ... }).

const $ = (sel, root = document) => root.querySelector(sel);
const $$ = (sel, root = document) => [...root.querySelectorAll(sel)];

function icon(name, cls = "") {
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("viewBox", "0 -960 960 960");
  svg.setAttribute("class", ("icon " + cls).trim());
  svg.setAttribute("aria-hidden", "true");
  const path = document.createElementNS("http://www.w3.org/2000/svg", "path");
  path.setAttribute("d", ICONS[name] || "");
  svg.appendChild(path);
  return svg;
}

/** Replaces every <i data-icon="name" class="..."> with its SVG. */
function renderIcons(root = document) {
  for (const el of $$("i[data-icon]", root)) {
    el.replaceWith(icon(el.dataset.icon, el.className));
  }
}

function setIcon(el, name) {
  const path = el.querySelector("path");
  if (path) path.setAttribute("d", ICONS[name] || "");
}

function send(msg) {
  if (window.ipc && window.ipc.postMessage) {
    window.ipc.postMessage(JSON.stringify(msg));
  } else if (window.__preview) {
    window.__preview(msg); // browser preview harness
  } else {
    console.log("ipc", msg);
  }
}

/** Only allow web links and images from the network. */
function safeUrl(url) {
  return typeof url === "string" && /^https?:\/\//i.test(url) ? url : null;
}

function openUrl(url) {
  if (safeUrl(url)) send({ cmd: "openUrl", url });
}

/** Turns an element into a link if a URL is given, otherwise plain text. */
function setLinkText(el, text, url) {
  el.textContent = text || "";
  el.title = text || "";
  const href = safeUrl(url);
  el.classList.toggle("link", !!href);
  el.onclick = href ? (e) => { e.preventDefault(); openUrl(href); } : null;
}

function setArt(container, url, fallbackIcon = "album") {
  container.textContent = "";
  const src = safeUrl(url);
  if (src) {
    const img = document.createElement("img");
    img.alt = "";
    img.referrerPolicy = "no-referrer";
    img.onerror = () => { container.textContent = ""; container.appendChild(icon(fallbackIcon, "lg")); };
    img.src = src;
    container.appendChild(img);
  } else {
    container.appendChild(icon(fallbackIcon, "lg"));
  }
}

function setSwitch(el, on) {
  el.setAttribute("aria-checked", on ? "true" : "false");
}

function isOn(el) {
  return el.getAttribute("aria-checked") === "true";
}

/** Make .switch buttons toggle themselves and fire a "change" event. */
function wireSwitches(root = document) {
  for (const el of $$(".switch", root)) {
    el.addEventListener("click", () => {
      setSwitch(el, !isOn(el));
      el.dispatchEvent(new Event("change", { bubbles: true }));
    });
  }
  // Clicking the row text toggles too
  for (const row of $$(".toggle-row[data-for]", root)) {
    row.addEventListener("click", (e) => {
      if (e.target.closest(".switch, a, button")) return;
      $("#" + row.dataset.for).click();
    });
  }
}

const STATUS_TONE = {
  playing: "ok",
  idle: "idle",
  paused: "warn",
  hidden: "warn",
  discord: "warn",
  setup: "warn",
  error: "err",
};

function toneClass(status) {
  return "tone-" + (STATUS_TONE[status] || "idle");
}

let toastTimer;
function toast(text, tone = "ok") {
  let el = $("#toast");
  if (!el) {
    el = document.createElement("div");
    el.id = "toast";
    el.className = "toast";
    el.setAttribute("role", "status");
    el.innerHTML = '<span class="dot"></span><span class="toast-text"></span>';
    document.body.appendChild(el);
  }
  el.className = "toast show tone-" + tone;
  $(".toast-text", el).textContent = text;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => el.classList.remove("show"), 3500);
}

// Swallow the webview's default context menu and reload shortcuts.
document.addEventListener("contextmenu", (e) => {
  if (!e.target.closest("input")) e.preventDefault();
});
document.addEventListener("keydown", (e) => {
  if (e.key === "F5" || (e.ctrlKey && (e.key === "r" || e.key === "R"))) e.preventDefault();
});
