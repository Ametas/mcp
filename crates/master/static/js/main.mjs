import {
  $, state, initCore, onRefresh, onRender, scanTimes,
} from "./core.mjs";
import { mount as mountOverview, render as renderOverview, renderSummary } from "./overview.mjs";
import { mount as mountTasks, renderTasks, renderEvents } from "./tasks.mjs";
import { mount as mountTask, openDrawer, closeDrawer, loadDrawer } from "./task.mjs";
import { mount as mountUsage, render as renderUsage } from "./usage.mjs";
import { mount as mountWorkers, render as renderWorkers } from "./workers.mjs";
import { mount as mountSandboxes, render as renderSandboxes } from "./sandboxes.mjs";
import { mount as mountKeys, render as renderKeys } from "./keys.mjs";
import { mount as mountSettings, render as renderSettings } from "./settings.mjs";
import { VIEWS, parseHash, formatHash, shortcut } from "./route.mjs";
import { initMotion, withTransition } from "./motion.mjs";
import { openDialog, initMenus } from "./ui.mjs";

const SHEET_VIEWS = new Set(["workers", "sandboxes", "keys", "settings"]);
const ACTIVE_STATUSES = ["queued", "running", "pre_review", "review", "needs_input"];

/* ---------- mobile nav ---------- */
function syncKeyboard() {
  const vv = window.visualViewport;
  const open = !!vv && window.innerHeight - vv.height > 120;
  document.body.classList.toggle("keyboard-open", open);
}

function initMobileNav() {
  const sheet = $("more-sheet");
  const more = $("more-btn");
  if (more && sheet) {
    more.addEventListener("click", () => openDialog(sheet));
    $("more-close")?.addEventListener("click", () => sheet.close());
    sheet.querySelectorAll("a[href]").forEach(a => a.addEventListener("click", () => sheet.close()));
  }
  if (window.visualViewport) {
    window.visualViewport.addEventListener("resize", syncKeyboard);
    window.visualViewport.addEventListener("scroll", syncKeyboard);
  }
  window.addEventListener("resize", syncKeyboard);
  syncKeyboard();
  const skip = document.querySelector(".skip-link");
  if (skip) skip.addEventListener("click", e => {
    e.preventDefault();
    const main = $("main-content");
    if (main) { main.focus({ preventScroll: true }); main.scrollIntoView(); }
  });
}

/* ---------- views ---------- */
const VIEW_MOUNTS = {
  overview: mountOverview,
  tasks: mountTasks,
  usage: mountUsage,
  workers: mountWorkers,
  sandboxes: mountSandboxes,
  keys: mountKeys,
  settings: mountSettings,
};
const mounted = new Set();
const shown = new Set();
const scrollPositions = {};
let currentView = null;
let firstRoute = true;
let pendingSearchFocus = false;

function mountView(view) {
  if (mounted.has(view)) return;
  const root = $("view-" + view);
  if (!root) return;
  const fn = VIEW_MOUNTS[view];
  if (fn) fn(root);
  mounted.add(view);
}

function updateNav(view) {
  document.querySelectorAll("[data-nav]").forEach(a => {
    const active = a.dataset.nav === view;
    a.classList.toggle("active", active);
    if (active) a.setAttribute("aria-current", "page");
    else a.removeAttribute("aria-current");
  });
  const pill = $("nav-pill");
  const activeLink = document.querySelector('.nav a[data-nav="' + view + '"]');
  if (pill && activeLink && pill.parentElement !== activeLink) activeLink.prepend(pill);
  const more = $("more-btn");
  if (more) {
    const active = SHEET_VIEWS.has(view);
    more.classList.toggle("active", active);
    if (active) more.setAttribute("aria-current", "page");
    else more.removeAttribute("aria-current");
  }
}

function setView(view, focus) {
  const prev = currentView;
  if (prev === view) return;
  if (prev) {
    scrollPositions[prev] = window.scrollY;
    $("view-" + prev).hidden = true;
  }
  currentView = view;
  const root = $("view-" + view);
  root.hidden = false;
  mountView(view);
  const meta = VIEWS.find(v => v.id === view) || VIEWS[0];
  const h1 = document.querySelector(".top h1");
  h1.textContent = meta.title;
  document.title = meta.title + " · AI Cluster";
  const actions = $("view-actions");
  if (actions) actions.replaceChildren();
  updateNav(view);
  if (state.lastOverview) render(state.lastOverview);
  if (focus) h1.focus({ preventScroll: true });
  window.scrollTo(0, scrollPositions[view] || 0);
}

/* ---------- render ---------- */
const rendered = {};
function renderPart(name, inputs, fn) {
  const k = JSON.stringify(inputs);
  if (rendered[name] === k) return;
  rendered[name] = k;
  fn();
}

function updateState(d) {
  state.keys = d.keys;
  state.sandboxes = d.sandboxes;
  state.currency = d.currency;
  state.review = d.review;
  state.spec_check = d.spec_check;
  state.models = d.models;
  state.builds = d.builds;
  state.lastOverview = d;
  state.tasks = d.tasks;
  state.counts = d.counts || {};
  state.workers = d.workers;
  state.events = d.events;
  state.usage = d.usage;
  state.github = d.github;
  state.telegram = d.telegram_login;
}

function renderShell(d) {
  renderPart("summary", [d.workers, d.usage, d.currency], () => renderSummary(d));
  renderPart("nav-tasks", [d.counts, d.tasks.length], () => {
    const counts = d.counts || {};
    const hasCounts = ACTIVE_STATUSES.some(s => s in counts);
    const n = hasCounts
      ? ACTIVE_STATUSES.reduce((sum, s) => sum + (Number(counts[s]) || 0), 0)
      : d.tasks.filter(t => ACTIVE_STATUSES.includes(t.status)).length;
    $("nav-tasks").textContent = String(n);
  });
  renderPart("nav-keys", [d.keys.length], () => { $("nav-keys").textContent = String(d.keys.length); });
  renderPart("nav-sandboxes", [d.sandboxes.length], () => { $("nav-sandboxes").textContent = String(d.sandboxes.length); });
  document.querySelectorAll(".logout-form").forEach(f => { f.hidden = !d.telegram_login; });
}

function renderView(view, d) {
  const cur = d.currency;
  if (!shown.has(view)) {
    shown.add(view);
    const root = $("view-" + view);
    root.classList.add("is-first");
    setTimeout(() => root.classList.remove("is-first"), 700);
  }
  if (view === "overview") {
    renderPart("overview", [d], () => renderOverview(d));
  } else if (view === "tasks") {
    renderPart("tasks", [d.tasks, d.counts, cur, state.taskFilter, state.taskSearch, state.showActivity, state.selectedTaskId], () => renderTasks(d));
    renderPart("events", [d.events, state.eventsLimit], () => renderEvents(d));
  } else if (view === "usage") {
    renderPart("usage", [d.usage, cur], () => renderUsage(d));
  } else if (view === "workers") {
    renderPart("workers", [d.workers, d.sandboxes, d.review], () => renderWorkers(d));
  } else if (view === "sandboxes") {
    renderPart("sandboxes", [d.sandboxes, d.models, d.builds, d.workers, cur, d.builds.some(b => b.state === "building") ? Math.floor(Date.now() / 1000) : 0], () => renderSandboxes(d));
  } else if (view === "keys") {
    renderPart("keys", [d.keys, cur], () => renderKeys(d));
  } else if (view === "settings") {
    renderSettings(d);
  }
}

function render(d) {
  if (!d) return;
  updateState(d);
  renderShell(d);
  if (currentView) renderView(currentView, d);
  scanTimes();
}

/* ---------- connection ---------- */
let lastGoodAt = null;

function clock(date) {
  return date.toLocaleTimeString("ru-RU", { hour: "2-digit", minute: "2-digit" });
}

function setOnline() {
  const now = new Date();
  lastGoodAt = now;
  const pulse = $("pulse");
  if (pulse) { pulse.classList.remove("bad"); pulse.classList.add("ok"); }
  const text = $("pulse-text");
  if (text) text.textContent = "на связи";
  const timeEl = $("pulse-time");
  if (timeEl) timeEl.textContent = clock(now);
  const strip = $("conn-strip");
  if (strip) { strip.hidden = true; strip.textContent = ""; }
  const liveDot = $("live-dot");
  const liveText = $("live-text");
  if (liveDot) liveDot.classList.remove("off");
  if (liveText) liveText.textContent = "онлайн";
}

function setOffline() {
  const pulse = $("pulse");
  if (pulse) { pulse.classList.remove("ok"); pulse.classList.add("bad"); }
  const text = $("pulse-text");
  if (text) text.textContent = "нет связи";
  const timeEl = $("pulse-time");
  if (timeEl) timeEl.textContent = lastGoodAt ? clock(lastGoodAt) : "";
  const strip = $("conn-strip");
  if (strip) {
    strip.textContent = "Нет связи с мастером, показаны данные на " + clock(lastGoodAt || new Date());
    strip.hidden = false;
  }
  const liveDot = $("live-dot");
  const liveText = $("live-text");
  if (liveDot) liveDot.classList.add("off");
  if (liveText) liveText.textContent = "нет связи";
}

async function tick() {
  try {
    const r = await fetch("api/overview", { cache: "no-store" });
    if (r.status === 401) { location.href = "login"; return; }
    if (!r.ok) throw new Error(r.status + " " + r.statusText);
    const d = await r.json();
    render(d);
    setOnline();
    if (state.selectedTaskId != null) loadDrawer(state.selectedTaskId, true);
  } catch (e) {
    setOffline();
  }
}

async function refreshAll() {
  await tick();
  if (state.selectedTaskId != null) loadDrawer(state.selectedTaskId, true);
}

/* ---------- interactions ---------- */
function focusTaskSearch() {
  const search = $("task-search");
  if (search) { search.focus(); search.select(); }
}
function goTaskSearch() {
  if (currentView === "tasks") { focusTaskSearch(); return; }
  pendingSearchFocus = true;
  location.hash = formatHash({ view: "tasks" });
}

function spinRefresh() {
  const svg = $("refresh-btn")?.querySelector("svg");
  if (!svg || typeof svg.animate !== "function") return;
  if (document.documentElement.dataset.motion !== "on") return;
  if (svg._refreshSpin) svg._refreshSpin.cancel();
  svg._refreshSpin = svg.animate(
    [{ transform: "rotate(0deg)" }, { transform: "rotate(360deg)" }],
    { duration: 600, easing: "linear" },
  );
}

function manualRefresh() {
  spinRefresh();
  refreshAll();
}

function openShortcuts() {
  const dlg = $("shortcuts-dialog");
  if (dlg) openDialog(dlg);
}

function overlayOpen() {
  return !!document.querySelector("dialog[open]") || !!$("drawer")?.classList.contains("open");
}

function initShortcuts() {
  $("refresh-btn").addEventListener("click", manualRefresh);
  $("shortcuts-close")?.addEventListener("click", () => $("shortcuts-dialog")?.close());

  let pendingG = null;
  document.addEventListener("keydown", e => {
    if (e.key === "Escape") {
      pendingG = null;
      if (document.querySelector("dialog[open]")) return;
      if ($("drawer")?.classList.contains("open")) {
        e.preventDefault();
        closeDrawer();
      }
      return;
    }
    if (overlayOpen()) { pendingG = null; return; }
    const action = shortcut(pendingG, e);
    if (action === "pending") { pendingG = e.timeStamp; return; }
    pendingG = null;
    if (!action) return;
    if (action === "search") {
      e.preventDefault();
      goTaskSearch();
    } else if (action === "refresh") {
      e.preventDefault();
      manualRefresh();
    } else if (action === "help") {
      e.preventDefault();
      openShortcuts();
    } else if (action.startsWith("view:")) {
      e.preventDefault();
      const view = action.slice(5);
      const hash = formatHash({ view });
      if (location.hash !== hash) location.hash = hash;
    }
  });
}

/* open task from hash (initial load, links, back/forward) */
function openFromHash(route) {
  if (route.task != null) {
    if (state.selectedTaskId !== route.task) openDrawer(route.task, true);
  } else if (state.selectedTaskId != null && $("drawer").classList.contains("open")) {
    closeDrawer(true);
  }
}
function applyRoute() {
  const route = parseHash(location.hash);
  const initial = firstRoute;
  const focus = !firstRoute;
  firstRoute = false;
  const viewChanged = currentView !== route.view;
  const update = () => {
    if (viewChanged) setView(route.view, focus);
    openFromHash(route);
    if (pendingSearchFocus && route.view === "tasks") {
      pendingSearchFocus = false;
      focusTaskSearch();
    }
  };
  if (viewChanged && !initial) withTransition(update);
  else update();
}
function initHash() {
  window.addEventListener("hashchange", applyRoute);
}

/* boot */
initCore();
onRefresh(refreshAll);
onRender(render);
initMobileNav();
initShortcuts();
mountTask();
initHash();
applyRoute();
initMotion();
initMenus();
tick();
setInterval(tick, 5000);
