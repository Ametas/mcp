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
import { mount as mountSettings, renderGithub, renderChecks } from "./settings.mjs";
import { parseTaskHash } from "./route.mjs";
import { initMotion } from "./motion.mjs";

/* ---------- collapse ---------- */
let collapsed = new Set();
function applyCollapse() {
  document.querySelectorAll(".sec").forEach(s => s.classList.toggle("collapsed", collapsed.has(s.id)));
  localStorage.setItem("ac-collapsed", JSON.stringify([...collapsed]));
}
function initCollapse() {
  try { collapsed = new Set(JSON.parse(localStorage.getItem("ac-collapsed") || "[]")); } catch (_) {}
  document.addEventListener("click", e => {
    const t = e.target.closest("[data-collapse]");
    if (!t) return;
    const id = t.dataset.collapse;
    if (collapsed.has(id)) collapsed.delete(id); else collapsed.add(id);
    applyCollapse();
  });
  applyCollapse();
}

/* ---------- mobile nav ---------- */
function toggleSide(open) {
  $("side").classList.toggle("open", open);
  $("side-backdrop").classList.toggle("open", open);
}
function initMobileNav() {
  $("menu-btn").addEventListener("click", () => toggleSide(!$("side").classList.contains("open")));
  $("side-backdrop").addEventListener("click", () => toggleSide(false));
  document.querySelectorAll(".nav a").forEach(a => a.addEventListener("click", () => {
    toggleSide(false);
    document.querySelectorAll(".nav a").forEach(x => x.classList.toggle("active", x === a));
  }));
}

/* ---------- overview ---------- */
const rendered = {};
function render(d) {
  // each section compares its own inputs and only re-renders when they changed:
  // periodic refresh never touches an untouched DOM node (no flicker, form
  // inputs keep focus, scroll position stays put).
  const cur = d.currency;
  const curInput = $("currency-input");
  // Keep an unsaved edit: refresh the field only while it holds the saved value.
  if (curInput && document.activeElement !== curInput && curInput.value === curInput.defaultValue) curInput.value = cur;
  if (curInput) curInput.defaultValue = cur;
  const sections = {
    counts: [d.counts, d.tasks.length, state.taskFilter, cur],
    usage: [d.usage, cur],
    workers: [d.workers, d.sandboxes],
    github: [d.github],
    keys: [d.keys, cur],
    sandboxes: [d.sandboxes, d.models, d.builds, cur, d.builds.some(b => b.state === "building") ? Math.floor(Date.now() / 1000) : 0],
    checks: [d.review, d.spec_check, d.models],
    tasks: [d.tasks, cur, state.taskFilter, state.taskSearch, state.showActivity, state.selectedTaskId],
    events: [d.events, state.eventsLimit],
    summary: [d.workers, d.usage, cur],
  };
  for (const [name, val] of Object.entries(sections)) {
    const k = JSON.stringify(val);
    if (rendered[name] === k) continue;
    rendered[name] = k;
    if (name === "counts") renderCounts(d);
    else if (name === "usage") renderUsage(d);
    else if (name === "workers") renderWorkers(d);
    else if (name === "github") renderGithub(d.github);
    else if (name === "keys") renderKeys(d);
    else if (name === "sandboxes") renderSandboxes(d);
    else if (name === "checks") renderChecks(d);
    else if (name === "tasks") renderTasks(d);
    else if (name === "events") renderEvents(d);
    else if (name === "summary") renderSummary(d);
  }
  $("logout").hidden = !d.telegram_login;
  state.lastOverview = d;
  state.tasks = d.tasks;
  state.counts = d.counts || {};
  state.workers = d.workers;
  state.events = d.events;
  state.usage = d.usage;
  state.github = d.github;
  state.telegram = d.telegram_login;
  scanTimes();
}

async function tick() {
  const upd = $("upd");
  const liveDot = $("live-dot");
  try {
    const r = await fetch("api/overview", { cache: "no-store" });
    if (r.status === 401) { location.href = "login"; return; }
    if (!r.ok) throw new Error(r.status + " " + r.statusText);
    const d = await r.json();
    // keep catalog state fresh for dialogs
    state.keys = d.keys; state.sandboxes = d.sandboxes; state.currency = d.currency;
    state.review = d.review;
    state.spec_check = d.spec_check;
    state.models = d.models; state.builds = d.builds;
    state.lastOverview = d;
    render(d);
    upd.textContent = "обновлено " + new Date().toLocaleTimeString("ru-RU");
    upd.className = "upd";
    liveDot.classList.remove("off");
    $("live-text").textContent = "онлайн";
    $("pulse").classList.remove("bad");
    $("pulse-dot").style.background = "var(--ok)";
    $("pulse-text").textContent = "связь есть · " + new Date().toLocaleTimeString("ru-RU", { hour: "2-digit", minute: "2-digit", second: "2-digit" });
    // live refresh of the open drawer
    if (state.selectedTaskId != null) loadDrawer(state.selectedTaskId, true);
  } catch (e) {
    upd.textContent = "нет связи: " + e.message;
    upd.className = "upd err";
    liveDot.classList.add("off");
    $("live-text").textContent = "нет связи";
    $("pulse").classList.add("bad");
    $("pulse-dot").style.background = "var(--bad)";
    $("pulse-text").textContent = "нет связи с мастером";
  }
}

/* ---------- interactions ---------- */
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
    if (e.key === "/" && !typing) { e.preventDefault(); $("task-search").focus(); $("task-search").select(); return; }
    if (e.key === "r" && !typing && !e.metaKey && !e.ctrlKey) { e.preventDefault(); $("refresh-btn").click(); return; }
    if (e.key === "?" && !typing) { e.preventDefault(); toast("Горячие клавиши: / — поиск · r — обновить · Esc — закрыть · 1–6 — фильтр статуса"); return; }
    if (!typing && /^[1-6]$/.test(e.key) && !e.metaKey && !e.ctrlKey) {
      const s = STATUSES[Number(e.key) - 1];
      if (s) { state.taskFilter = state.taskFilter === s[0] ? "all" : s[0]; localStorage.setItem("ac-filter", state.taskFilter); if (state.lastOverview) render(state.lastOverview); }
    }
  });
}

/* open task from hash (initial load, links, back/forward) */
function openFromHash() {
  const id = parseTaskHash(location.hash);
  if (id != null) {
    if (state.selectedTaskId !== id) openDrawer(id, true);
  } else if (state.selectedTaskId != null && $("drawer").classList.contains("open")) {
    closeDrawer(true);
  }
}
function initHash() {
  window.addEventListener("hashchange", () => { openFromHash(); });
}

/* boot */
initCore();
onRefresh(async () => {
  await tick();
  if (state.selectedTaskId != null) loadDrawer(state.selectedTaskId, true);
});
onRender(render);
initCollapse();
initMobileNav();
initShortcuts();
mountOverview();
mountTasks();
mountTask();
mountUsage();
mountWorkers();
mountSandboxes();
mountKeys();
mountSettings();
$("toggle-activity").style.borderColor = state.showActivity ? "var(--info)" : "";
initMotion();
tick();
setInterval(tick, 5000);
initHash();
openFromHash();
