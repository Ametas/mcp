import {
  $, esc, ago, money, tok, secs, gb, time, dateTime, cacheHit, liveUsage, idleSec,
  STATUSES, LABEL, state, scanTimes, requestRender,
} from "./core.mjs";
import { morph } from "./morph.mjs";
import { countTo } from "./motion.mjs";
import { formatHash } from "./route.mjs";

/* ---------- pure logic ---------- */
export const ACTIVE_STATUSES = ["queued", "running", "pre_review", "review", "needs_input"];
export const FILTERS = ["active", "all", ...STATUSES.map(([k]) => k)];
export const FILTER_KEY = "ac-filter";
export const ACTIVITY_KEY = "ac-activity";
export const EVENTS_SHOWN = 12;

export function normalizeFilter(value) {
  if (value === "active" || value === "all") return value;
  if (STATUSES.some(([k]) => k === value)) return value;
  return "active";
}

export function filterTasks(tasks, { filter = "active", query = "" } = {}) {
  const list = Array.isArray(tasks) ? tasks : [];
  const mode = normalizeFilter(filter);
  const q = String(query ?? "").trim().toLowerCase();
  const num = q.startsWith("#") ? q.slice(1) : q;
  const hasHash = q.startsWith("#");
  return list.filter(t => {
    if (mode === "active") {
      if (!ACTIVE_STATUSES.includes(t.status)) return false;
    } else if (mode !== "all") {
      if (t.status !== mode) return false;
    }
    if (!q) return true;
    const id = String(t.id ?? "");
    if (/^\d+$/.test(num)) {
      if (hasHash) return id === num;
      if (id === num || id.startsWith(num)) return true;
    }
    if (!hasHash && id.includes(q)) return true;
    return String(t.title ?? "").toLowerCase().includes(q) ||
      String(t.repo ?? "").toLowerCase().includes(q) ||
      String(t.worker ?? "").toLowerCase().includes(q) ||
      String(t.review_worker ?? "").toLowerCase().includes(q) ||
      String(t.model ?? "").toLowerCase().includes(q);
  });
}

export function filterChips(counts = {}) {
  const c = counts || {};
  const activeCount = ACTIVE_STATUSES.reduce((sum, k) => sum + (Number(c[k]) || 0), 0);
  const allCount = STATUSES.reduce((sum, [k]) => sum + (Number(c[k]) || 0), 0);
  return [
    { key: "active", label: "Активные", count: activeCount },
    { key: "all", label: "Все", count: allCount },
    ...STATUSES.map(([k, label]) => ({ key: k, label, count: Number(c[k]) || 0 })),
  ];
}

/* Chips shown for a stored/current filter: zero-count statuses are hidden
   unless they are the selected one. */
export function visibleChips(counts = {}, filter = "active") {
  const current = normalizeFilter(filter);
  return filterChips(counts).filter(chip => chip.key === current || chip.count > 0);
}

function storedFilter() {
  try {
    return typeof localStorage !== "undefined" ? localStorage.getItem(FILTER_KEY) : null;
  } catch (_) {
    return null;
  }
}

function storedActivity() {
  try {
    return typeof localStorage !== "undefined" ? localStorage.getItem(ACTIVITY_KEY) : null;
  } catch (_) {
    return null;
  }
}

function initialFilter() {
  const value = storedFilter();
  return value == null ? "active" : normalizeFilter(value);
}

/* ---------- helpers ---------- */
function modelMeta(t) {
  const parts = [];
  if (t.model) {
    let m = `<span class="model-name" title="${esc(t.model)}">${esc(t.model)}</span>`;
    if (t.status !== "queued" && t.key_name) m += ` @ ${esc(t.key_name)}`;
    parts.push(m);
  } else if (t.status !== "queued" && t.key_name) {
    parts.push(`@ ${esc(t.key_name)}`);
  }
  if (t.effort) parts.push(esc(t.effort));
  return parts;
}

function activityHtml(t) {
  if (!t.activity || !state.showActivity) return "";
  const a = t.activity;
  const lineParts = [];
  const prefix = t.status === "pre_review" ? '<span class="act-phase">пред-ревью</span>' : "";
  if (prefix) lineParts.push(prefix);
  if (a.phase) lineParts.push(`<span class="act-phase">${esc(a.phase)}</span>`);
  if (a.steps != null) lineParts.push(`<span class="act-step">шаг ${esc(a.steps)}</span>`);
  const idle = idleSec(a, t.now);
  if (idle != null && idle > 0) {
    lineParts.push(`<span class="act-idle muted" data-idle="${esc(idle)}" data-idle-at="${Date.now()}">${esc(secs(idle))} назад</span>`);
  }
  if (a.stalled) lineParts.push(`<span class="stall">${esc(a.stalled)}</span>`);
  if (a.last_line) lineParts.push(`<span class="act-text" title="${esc(a.last_line)}">${esc(a.last_line)}</span>`);
  const chips = [];
  if (t.memory_mb != null) {
    const used = a.memory_used_mb;
    const peak = a.memory_peak_mb ?? t.memory_peak_mb;
    if (used != null) {
      const ratio = t.memory_mb > 0 ? used / t.memory_mb * 100 : 0;
      const pct = Number.isFinite(ratio) ? Math.max(0, Math.min(100, Math.round(ratio))) : 0;
      const high = ratio > 85 ? " high" : "";
      chips.push(`<span class="act-chip act-mem">${esc(gb(used))} / ${esc(gb(t.memory_mb))}<span class="meter${high}"><i style="width:${pct}%"></i></span></span>`);
      if (peak != null) chips.push(`<span class="act-chip">пик ${esc(gb(peak))}</span>`);
    } else {
      chips.push(`<span class="act-chip act-mem">резерв ${esc(gb(t.memory_mb))}</span>`);
    }
  }
  const u = a.usage;
  const lastStep = a.last_step;
  if (lastStep) {
    const context = (lastStep.input_tokens || 0) + (lastStep.cache_read_tokens || 0) + (lastStep.cache_write_tokens || 0);
    chips.push(`<span class="act-chip">контекст ${esc(tok(context))}</span>`);
  }
  if (u) {
    const hit = cacheHit(u);
    if (hit !== "—") chips.push(`<span class="act-chip">кэш ${esc(hit)}</span>`);
  }
  const parts = [];
  if (lineParts.length) parts.push(`<div class="act-line">${lineParts.join('<span class="act-sep">·</span>')}</div>`);
  if (chips.length) parts.push(`<div class="act-chips" title="${esc(liveUsage(a))}">${chips.join("")}</div>`);
  if (!parts.length) return "";
  return `<div class="act tap">${parts.join("")}</div>`;
}

/* Card markup: a separate link carries ?task=N so the card itself contains no
   nested interactive elements; the PR link stays a sibling. */
export function taskCardHtml(t, d = state, activeKey = null) {
  const key = `task-${t.id}`;
  const selected = activeKey != null ? activeKey === key : state.selectedTaskId === t.id;
  const href = formatHash({ view: "tasks", task: t.id });
  const it = t.iteration > 1 ? ` <span class="tag">итерация ${esc(t.iteration)}</span>` : "";
  const metaParts = [];
  if (t.repo) metaParts.push(`<span class="repo">${esc(t.repo)}</span>`);
  metaParts.push(...modelMeta(t));
  if (t.files != null) metaParts.push(`файлов ${esc(t.files)}`);
  if (t.duration_sec != null) metaParts.push(`${esc(Math.round(t.duration_sec / 60))} мин`);
  const verify = t.verify_passed === null || t.verify_passed === undefined
    ? '<span class="tc-verify muted">—</span>'
    : t.verify_passed ? '<span class="tc-verify ok">✓ проверка</span>' : '<span class="tc-verify err">✗ проверка</span>';
  const cost = t.cost_usd == null ? '<span class="tc-cost muted">—</span>'
    : `<span class="tc-cost" data-cost="${esc(t.cost_usd)}">${esc(money(t.cost_usd, d.currency))}</span>`;
  const pr = t.pr_url
    ? `<a class="tc-pr" href="${esc(t.pr_url)}" target="_blank" rel="noopener">PR #${esc(t.pr_number)}</a>` : "";
  const note = t.failure_reason
    ? `<div class="tc-note err clamp2" title="${esc(t.failure_reason)}">${esc(t.failure_reason)}</div>`
    : t.review_note
      ? `<div class="tc-note clamp2" title="${esc(t.review_note)}">${esc(t.review_note)}</div>` : "";
  const running = t.status === "running";
  return `<article class="card clickable task-card${selected ? " selected" : ""} ${esc(t.status)}" data-key="${esc(key)}" data-task="${esc(t.id)}" data-status="${esc(t.status)}" data-iteration="${esc(t.iteration || 1)}" tabindex="${selected ? "0" : "-1"}">
    <a class="tc-link" href="${esc(href)}" tabindex="-1" aria-label="#${esc(t.id)} ${esc(t.title)}"></a>
    ${running ? '<span class="run-line" aria-hidden="true"></span>' : ""}
    <span class="dot${running ? " pulse-dot" : ""} s-${esc(t.status)}" aria-hidden="true"></span>
    <span class="tc-main">
        <span class="tc-title"><span class="tc-num">#${esc(t.id)}</span> ${esc(t.title)}${it}</span>
        <span class="tc-meta muted">${metaParts.join(" · ")}</span>
        ${activityHtml(t)}
        ${note}
    </span>
    <div class="tc-side">
      <span class="badge s-${esc(t.status)}" data-status="${esc(t.status)}">${esc(LABEL[t.status] || t.status)}</span>
      <span class="tc-side-row">
        ${verify}
        ${cost}
        ${pr}
        <span class="tc-ago muted" data-ago="${esc(t.updated_at)}">${esc(ago(t.updated_at))}</span>
      </span>
    </div>
  </article>`;
}

/* ---------- rendering ---------- */
let lastList = { filter: null, query: null, keys: new Set() };
let pendingFocusKey = null;
let activeKey = null;
let known = new Map();

function ensureList() {
  const el = $("tasks-body");
  if (!el || el.classList.contains("task-list")) return el;
  const wrapper = document.createElement("div");
  wrapper.className = "task-list";
  wrapper.id = "tasks-body";
  wrapper.dataset.morphList = "1";
  el.replaceWith(wrapper);
  wrapper.append(...Array.from(el.children));
  return wrapper;
}

export function renderTaskFilters(d) {
  const el = $("task-filters");
  if (!el) return;
  const counts = d.counts || {};
  const filter = normalizeFilter(state.taskFilter);
  const chips = visibleChips(counts, filter);
  const html = chips.map(({ key, label, count }) =>
    `<button class="filter${filter === key ? " on" : ""}" type="button" data-filter="${esc(key)}" aria-pressed="${filter === key ? "true" : "false"}">${esc(label)}<span class="cnt">${esc(count)}</span></button>`).join("");
  morph(el, html);
}

export function renderTaskActivity(t) {
  return activityHtml(t);
}

export function renderTasks(d) {
  ensureList();
  renderTaskFilters(d);
  const el = $("tasks-body");
  if (!el) return;
  const tasks = d.tasks || [];
  const filter = normalizeFilter(state.taskFilter);
  const query = state.taskSearch;
  const list = filterTasks(tasks, { filter, query });
  const hint = $("recent-hint");
  if (hint) hint.textContent = `показаны последние 50 задач · ${list.length} из ${tasks.length}`;
  const visibleKeys = new Set(list.map(t => `task-${t.id}`));
  let preferred = activeKey && visibleKeys.has(activeKey) ? activeKey : null;
  if (!preferred && activeKey == null && state.selectedTaskId != null) {
    const selectedKey = `task-${state.selectedTaskId}`;
    if (visibleKeys.has(selectedKey)) preferred = selectedKey;
  }
  if (!preferred && list.length) preferred = `task-${list[0].id}`;
  activeKey = preferred;
  const html = list.length
    ? list.map(t => taskCardHtml(t, d, activeKey)).join("")
    : `<div class="empty-state"><div class="empty">${tasks.length ? "Ничего не найдено" : "Задач пока нет"}</div></div>`;
  const filterChanged = lastList.filter !== null && (lastList.filter !== filter || lastList.query !== query);
  const prevVisible = lastList.keys || new Set();
  const res = morph(el, html);
  for (const key of res.added) {
    const node = el.querySelector(`[data-key="${CSS.escape(key)}"]`);
    if (!node || !node.classList.contains("task-card")) continue;
    if (filterChanged && known.has(key)) node.classList.remove("is-enter");
  }
  el.querySelectorAll(".task-card").forEach(node => {
    const key = node.getAttribute("data-key");
    const task = tasks.find(t => String(t.id) === node.dataset.task);
    const prev = known.get(key);
    if (!task || !prev) return;
    if (prev.status !== task.status && prevVisible.has(key) && prev.iteration === (task.iteration || 1)) {
      const badge = node.querySelector(".badge");
      if (badge) {
        badge.classList.remove("is-pop");
        void badge.offsetWidth;
        badge.classList.add("is-pop");
      }
    }
    const cost = node.querySelector(".tc-cost");
    if (cost && prev.cost != null && prev.cost !== task.cost_usd && task.cost_usd != null) {
      countTo(cost, task.cost_usd, v => money(v, d.currency));
    }
  });
  reconcileActive(el, activeKey);
  if (pendingFocusKey) {
    const target = el.querySelector(`[data-key="${CSS.escape(pendingFocusKey)}"]`);
    pendingFocusKey = null;
    if (target) target.focus();
  }
  known = new Map(tasks.map(t => [`task-${t.id}`, { status: t.status, iteration: t.iteration || 1, cost: t.cost_usd }]));
  lastList = { filter, query, keys: visibleKeys };
  scanTimes(el);
}

export function renderEvents(d) {
  const ev = d.events || [];
  const list = state.eventsLimit ? ev : ev.slice(0, EVENTS_SHOWN);
  const clear = $("events-clear");
  if (clear) {
    clear.hidden = ev.length <= EVENTS_SHOWN;
    clear.textContent = state.eventsLimit ? "Свернуть" : `Показать все (${ev.length})`;
  }
  const el = $("events-box");
  if (!el) return;
  const html = ev.length
    ? list.map((e, i) =>
      `<div class="ev kind-${esc(e.kind)}" data-key="ev-${esc(e.task_id)}-${esc(e.at)}-${i}">
        <span class="t" title="${esc(dateTime(e.at))}">${esc(time(e.at))}</span>
        <span class="id" data-task="${esc(e.task_id)}">#${esc(e.task_id)}</span>
        <span class="m">${esc(e.message)}</span></div>`).join("")
    : `<div class="empty">Пусто</div>`;
  morph(el, html);
}

export function mount(root) {
  state.taskFilter = initialFilter();
  root.innerHTML = `
    <div class="tasks-grid">
      <section class="sec" id="recent">
        <div class="sec-body">
          <div class="toolbar">
            <div class="search-box">
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><circle cx="11" cy="11" r="7"/><path d="m20 20-3.5-3.5"/></svg>
              <input type="search" id="task-search" placeholder="Поиск по задачам: номер, название, репо, воркер, модель… (/)" autocomplete="off" aria-label="Поиск по задачам">
            </div>
            <div class="filters" id="task-filters" role="group" aria-label="Фильтр по статусу"></div>
            <span class="grow"></span>
            <button class="btn-ghost sm" id="toggle-activity" type="button" aria-pressed="false">Живая активность</button>
          </div>
          <div class="task-list" id="tasks-body" data-morph-list="1"></div>
          <div class="tasks-hint muted" id="recent-hint"></div>
        </div>
      </section>

      <section class="sec" id="events">
        <div class="sec-head">
          <h2>События</h2>
          <span class="grow"></span>
          <button class="btn-ghost sm" id="events-clear" type="button" hidden>Показать все</button>
        </div>
        <div class="sec-body">
          <div class="card feed" id="events-box"></div>
        </div>
      </section>
    </div>`;
  const search = $("task-search");
  if (search) {
    search.value = state.taskSearch;
    search.addEventListener("input", e => {
      state.taskSearch = e.target.value;
      if (state.lastOverview) renderTasks(state.lastOverview);
    });
  }
  const toggle = $("toggle-activity");
  const stored = storedActivity();
  state.showActivity = stored == null ? true : stored !== "0";
  if (toggle) {
    toggle.setAttribute("aria-pressed", state.showActivity ? "true" : "false");
    toggle.addEventListener("click", () => {
      state.showActivity = !state.showActivity;
      try { localStorage.setItem(ACTIVITY_KEY, state.showActivity ? "1" : "0"); } catch (_) {}
      toggle.setAttribute("aria-pressed", state.showActivity ? "true" : "false");
      if (state.lastOverview) renderTasks(state.lastOverview);
    });
  }
  $("events-clear").addEventListener("click", () => {
    state.eventsLimit = !state.eventsLimit;
    if (state.lastOverview) renderEvents(state.lastOverview);
  });
  root.addEventListener("click", e => {
    const filter = e.target.closest("[data-filter]");
    if (filter) {
      state.taskFilter = normalizeFilter(filter.dataset.filter);
      try { localStorage.setItem(FILTER_KEY, state.taskFilter); } catch (_) {}
      requestRender();
      return;
    }
    const card = e.target.closest(".task-card");
    if (card && !e.target.closest(".tc-link") && !e.target.closest(".tc-pr")) {
      const id = Number(card.dataset.task);
      if (Number.isFinite(id)) openTask(id);
    }
  });
  root.addEventListener("keydown", e => {
    const card = e.target.closest && e.target.closest(".task-card");
    if (card && e.target === card) {
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        e.stopPropagation();
        moveFocus(card, e.key === "ArrowDown" ? 1 : -1);
      } else if (e.key === "Enter") {
        e.preventDefault();
        e.stopPropagation();
        const id = Number(card.dataset.task);
        if (Number.isFinite(id)) openTask(id);
      }
      return;
    }
  });
  const drawer = $("drawer");
  if (drawer && typeof MutationObserver === "function") {
    new MutationObserver(() => {
      if (!drawer.classList.contains("open")) {
        const list = $("tasks-body");
        if (list) reconcileActive(list, activeKey);
      }
    }).observe(drawer, { attributes: true, attributeFilter: ["class"] });
  }
}

function reconcileActive(list = document, preferred = activeKey) {
  const cards = Array.from(list.querySelectorAll(".task-card"));
  if (!cards.length) { activeKey = null; return; }
  const target = (preferred && cards.find(c => c.getAttribute("data-key") === preferred)) || cards[0];
  activeKey = target.getAttribute("data-key");
  cards.forEach(c => {
    const on = c === target;
    c.classList.toggle("selected", on);
    c.tabIndex = on ? 0 : -1;
  });
}

async function openTask(id) {
  const hash = formatHash({ view: "tasks", task: id });
  if (location.hash !== hash) {
    if (typeof history !== "undefined" && typeof history.pushState === "function") {
      try { history.pushState({}, "", hash); } catch (_) {}
    } else location.hash = hash;
  }
  state.selectedTaskId = id;
  activeKey = `task-${id}`;
  pendingFocusKey = activeKey;
  try {
    const mod = await import("./task.mjs");
    mod.openDrawer(id, true);
  } catch (_) {}
}

function setRoving(card) {
  const list = card.closest("#tasks-body") || document;
  activeKey = card.getAttribute("data-key");
  list.querySelectorAll(".task-card").forEach(c => {
    const on = c === card;
    c.classList.toggle("selected", on);
    c.tabIndex = on ? 0 : -1;
  });
}

function moveFocus(card, delta) {
  const cards = Array.from((card.closest("#tasks-body") || document).querySelectorAll(".task-card"));
  if (!cards.length) return;
  const idx = cards.indexOf(card);
  const next = cards[Math.max(0, Math.min(cards.length - 1, idx + delta))];
  if (!next || next === card) return;
  setRoving(next);
  next.focus();
}

export function render(d) {
  renderTasks(d);
  renderEvents(d);
}
