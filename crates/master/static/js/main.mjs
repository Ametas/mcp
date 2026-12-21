import {
  $, state, STATUSES, initCore, onRefresh, onRender, scanTimes, toast,
} from "./core.mjs";
import { mount as mountOverview, renderCounts, renderSummary } from "./overview.mjs";
import { mount as mountTasks, renderTasks, renderEvents } from "./tasks.mjs";
import { mount as mountTask, openDrawer, closeDrawer, loadDrawer } from "./task.mjs";
import { mount as mountUsage, render as renderUsage } from "./usage.mjs";
import { mount as mountWorkers, render as renderWorkers } from "./workers.mjs";
import { mount as mountSandboxes, render as renderSandboxes } from "./sandboxes.mjs";
import { mount as mountKeys, render as renderKeys } from "./keys.mjs";
import { mount as mountSettings, renderGithub, renderChecks, renderCurrency } from "./settings.mjs";
import { VIEWS, parseHash, formatHash } from "./route.mjs";
import { initMotion } from "./motion.mjs";

/* ---------- mobile nav ---------- */
function toggleSide(open) {
  $("side").classList.toggle("open", open);
  $("side-backdrop").classList.toggle("open", open);
}
function initMobileNav() {
  $("menu-btn").addEventListener("click", () => toggleSide(!$("side").classList.contains("open")));
  $("side-backdrop").addEventListener("click", () => toggleSide(false));
  document.querySelectorAll(".nav a").forEach(a => a.addEventListener("click", () => toggleSide(false)));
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
  document.querySelectorAll(".nav a").forEach(a => {
    const active = a.dataset.nav === view;
    a.classList.toggle("active", active);
    if (active) a.setAttribute("aria-current", "page");
    else a.removeAttribute("aria-current");
  });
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
  renderPart("nav-tasks", [d.tasks.length], () => { $("nav-tasks").textContent = String(d.tasks.length); });
  renderPart("nav-keys", [d.keys.length], () => { $("nav-keys").textContent = String(d.keys.length); });
  renderPart("nav-sandboxes", [d.sandboxes.length], () => { $("nav-sandboxes").textContent = String(d.sandboxes.length); });
  $("logout").hidden = !d.telegram_login;
}

function renderView(view, d) {
  const cur = d.currency;
  if (view === "overview") {
    renderPart("counts", [d.counts, d.tasks.length, state.taskFilter, cur], () => renderCounts(d));
  } else if (view === "tasks") {
    renderPart("tasks", [d.tasks, d.counts, cur, state.taskFilter, state.taskSearch, state.showActivity, state.selectedTaskId], () => renderTasks(d));
    renderPart("events", [d.events, state.eventsLimit], () => renderEvents(d));
  } else if (view === "usage") {
    renderPart("usage", [d.usage, cur], () => renderUsage(d));
  } else if (view === "workers") {
    renderPart("workers", [d.workers, d.sandboxes, d.review], () => renderWorkers(d));
  } else if (view === "sandboxes") {
    renderPart("sandboxes", [d.sandboxes, d.models, d.builds, cur, d.builds.some(b => b.state === "building") ? Math.floor(Date.now() / 1000) : 0], () => renderSandboxes(d));
  } else if (view === "keys") {
    renderPart("keys", [d.keys, cur], () => renderKeys(d));
  } else if (view === "settings") {
    renderPart("github", [d.github], () => renderGithub(d.github));
    renderPart("checks", [d.review, d.spec_check, d.models], () => renderChecks(d));
    renderPart("currency", [cur], () => renderCurrency(d));
  }
}

function render(d) {
  if (!d) return;
  updateState(d);
  renderShell(d);
  if (currentView) renderView(currentView, d);
  scanTimes();
}

async function tick() {
  const upd = $("upd");
  try {
    const r = await fetch("api/overview", { cache: "no-store" });
    if (r.status === 401) { location.href = "login"; return; }
    if (!r.ok) throw new Error(r.status + " " + r.statusText);
    const d = await r.json();
    render(d);
    upd.textContent = "обновлено " + new Date().toLocaleTimeString("ru-RU");
    upd.className = "upd";
    const liveDot = $("live-dot");
    const liveText = $("live-text");
    if (liveDot) liveDot.classList.remove("off");
    if (liveText) liveText.textContent = "онлайн";
    $("pulse").classList.remove("bad");
    $("pulse-dot").style.background = "var(--ok)";
    $("pulse-text").textContent = "связь есть · " + new Date().toLocaleTimeString("ru-RU", { hour: "2-digit", minute: "2-digit", second: "2-digit" });
    // live refresh of the open drawer
    if (state.selectedTaskId != null) loadDrawer(state.selectedTaskId, true);
  } catch (e) {
    upd.textContent = "нет связи: " + e.message;
    upd.className = "upd err";
    const liveDot = $("live-dot");
    const liveText = $("live-text");
    if (liveDot) liveDot.classList.add("off");
    if (liveText) liveText.textContent = "нет связи";
    $("pulse").classList.add("bad");
    $("pulse-dot").style.background = "var(--bad)";
    $("pulse-text").textContent = "нет связи с мастером";
  }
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

function initShortcuts() {
  $("refresh-btn").addEventListener("click", () => { $("refresh-btn").querySelector("svg").classList.add("spin"); tick().finally(() => setTimeout(() => $("refresh-btn").querySelector("svg").classList.remove("spin"), 500)); });

  document.addEventListener("keydown", e => {
    const tag = (e.target.tagName || "").toLowerCase();
    const typing = tag === "input" || tag === "textarea" || tag === "select" || e.target.isContentEditable;
    if (e.key === "Escape") {
      if ($("drawer").classList.contains("open")) closeDrawer();
      if ($("side").classList.contains("open")) toggleSide(false);
      return;
    }
    if (e.key === "/" && !typing) { e.preventDefault(); goTaskSearch(); return; }
    if (e.key === "r" && !typing && !e.metaKey && !e.ctrlKey) { e.preventDefault(); $("refresh-btn").click(); return; }
    if (e.key === "?" && !typing) { e.preventDefault(); toast("Горячие клавиши: / — поиск · r — обновить · Esc — закрыть · 1–6 — фильтр статуса"); return; }
    if (!typing && /^[1-6]$/.test(e.key) && !e.metaKey && !e.ctrlKey) {
      const s = STATUSES[Number(e.key) - 1];
      if (s) { state.taskFilter = state.taskFilter === s[0] ? "all" : s[0]; localStorage.setItem("ac-filter", state.taskFilter); if (state.lastOverview) render(state.lastOverview); }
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
  const focus = !firstRoute;
  firstRoute = false;
  if (currentView !== route.view) setView(route.view, focus);
  openFromHash(route);
  if (pendingSearchFocus && route.view === "tasks") {
    pendingSearchFocus = false;
    focusTaskSearch();
  }
}
function initHash() {
  window.addEventListener("hashchange", applyRoute);
}

/* boot */
initCore();
onRefresh(async () => {
  await tick();
  if (state.selectedTaskId != null) loadDrawer(state.selectedTaskId, true);
});
onRender(render);
initMobileNav();
initShortcuts();
mountTask();
initHash();
applyRoute();
initMotion();
tick();
setInterval(tick, 5000);
