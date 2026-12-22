import {
  $, esc, statusLabel, statusClass, state, money, tok, gb, secs, ago, dateTime, idleSec, time, ICON, eventKeys,
} from "./core.mjs";
import { formatHash } from "./route.mjs";
import { morph } from "./morph.mjs";
import { countTo } from "./motion.mjs";

const DAY_MS = 24 * 60 * 60 * 1000;

function parseNow(value) {
  if (typeof value === "number" && Number.isFinite(value)) return value < 1e12 ? value * 1000 : value;
  if (typeof value === "string" && value) {
    const ms = Date.parse(value);
    if (Number.isFinite(ms)) return ms;
  }
  return Date.now();
}

function taskHref(id) {
  const n = Number(id);
  return formatHash({ view: "overview", task: Number.isSafeInteger(n) && n > 0 ? n : undefined });
}

export function attentionItems(d = {}) {
  const items = [];
  const tasks = Array.isArray(d.tasks) ? d.tasks : [];
  const now = parseNow(d.now);

  for (const t of tasks) {
    if (t.status !== "needs_input") continue;
    items.push({
      key: `task-${t.id}`,
      kind: "needs_input",
      text: "Агент задал вопрос",
      detail: t.title || "",
      at: t.updated_at || null,
      href: taskHref(t.id),
    });
  }

  for (const t of tasks) {
    if (t.status !== "failed") continue;
    const at = t.updated_at || null;
    const ms = at ? Date.parse(at) : NaN;
    if (Number.isFinite(ms) && now - ms > DAY_MS) continue;
    items.push({
      key: `task-${t.id}`,
      kind: "failed",
      text: t.title || "",
      detail: t.failure_reason || "",
      at,
      href: taskHref(t.id),
    });
  }

  for (const t of tasks) {
    if (t.status !== "review") continue;
    items.push({
      key: `task-${t.id}`,
      kind: "review",
      text: "Готово к ревью",
      detail: t.title || "",
      at: t.updated_at || null,
      href: taskHref(t.id),
    });
  }

  for (const t of tasks) {
    if (!t.activity || !t.activity.stalled) continue;
    items.push({
      key: `task-${t.id}`,
      kind: "stalled",
      text: "Агент молчит",
      detail: t.title || "",
      at: t.updated_at || null,
      href: taskHref(t.id),
    });
  }

  const workers = Array.isArray(d.workers) ? d.workers : [];
  for (const w of workers) {
    if (w.online !== false) continue;
    items.push({
      key: `worker-offline-${w.name}`,
      kind: "worker_offline",
      text: `Воркер ${w.name} офлайн`,
      detail: w.last_seen_sec != null ? `последний раз ${secs(w.last_seen_sec)} назад` : "",
      at: null,
      href: formatHash({ view: "workers" }),
    });
  }
  for (const w of workers) {
    if (!w.conflict) continue;
    items.push({
      key: `worker-conflict-${w.name}`,
      kind: "worker_conflict",
      text: `Воркер ${w.name}: конфликт имён`,
      detail: "два процесса с одним именем",
      at: null,
      href: formatHash({ view: "workers" }),
    });
  }

  const sandboxes = Array.isArray(d.sandboxes) ? d.sandboxes : [];
  const models = d.models && typeof d.models === "object" ? d.models : {};
  for (const s of sandboxes) {
    if (!s || !s.enabled) continue;
    const seen = new Set();
    for (const m of Array.isArray(s.models) ? s.models : []) {
      if (seen.has(m)) continue;
      seen.add(m);
      const keys = models[m] && typeof models[m] === "object" ? models[m].keys : undefined;
      if ((keys ?? 0) !== 0) continue;
      items.push({
        key: `model-${s.name}-${m}`,
        kind: "model_no_key",
        text: `Модель ${m} без ключа`,
        detail: `Песочница ${s.name}`,
        at: null,
        href: formatHash({ view: "sandboxes" }),
      });
    }
  }

  if (d.github && d.github.connected === false) {
    items.push({
      key: "github",
      kind: "github",
      text: "GitHub не подключён",
      detail: "",
      at: null,
      href: formatHash({ view: "settings" }),
    });
  }

  return items;
}

export function renderSummary(d) {
  const u = d.usage || {};
  const workers = Array.isArray(d.workers) ? d.workers : [];
  const online = workers.filter(w => w.online);
  const busy = online.reduce((a, w) => a + (Number(w.slots_busy) || 0), 0);
  const total = online.reduce((a, w) => a + (Number(w.slots_total) || 0), 0);
  const today = u.today ? Number(u.today.cost_usd) || 0 : 0;
  $("summary").textContent =
    `${online.length}/${workers.length} воркеров онлайн · агентов занято ${busy}/${total} · сегодня ${money(today, d.currency || "$")}`;
  $("nav-workers").textContent = `${online.length}/${workers.length}`;
}

function onlineStats(d) {
  const workers = Array.isArray(d.workers) ? d.workers : [];
  const online = workers.filter(w => w.online);
  const busy = online.reduce((a, w) => a + (Number(w.slots_busy) || 0), 0);
  const total = online.reduce((a, w) => a + (Number(w.slots_total) || 0), 0);
  return { busy, total, ready: Math.max(0, total - busy) };
}

function attentionIcon(kind) {
  if (kind === "review") return ICON.check;
  if (kind === "worker_offline") return ICON.clock;
  return ICON.alert;
}

function eventIcon(kind) {
  if (kind === "merged" || kind === "resolved") return ICON.check;
  if (kind === "cancelled" || kind === "error" || kind === "lease_expired" || kind === "failed") return ICON.x;
  if (kind === "needs_input" || kind === "review") return ICON.alert;
  return ICON.clock;
}

let expanded = false;

function attentionRow(item) {
  const at = item.at
    ? `<time class="att-time" data-ago="${esc(item.at)}" title="${esc(dateTime(item.at))}">${esc(ago(item.at))}</time>`
    : `<span class="att-time"></span>`;
  const detail = item.detail ? `<span class="att-detail">${esc(item.detail)}</span>` : "";
  return `<div class="card att-row" data-key="${esc(item.key)}">
    <span class="att-icon" aria-hidden="true">${attentionIcon(item.kind)}</span>
    <div class="att-text"><b>${esc(item.text)}</b>${detail}</div>
    ${at}
    <a class="btn-ghost sm att-action" href="${esc(item.href)}">Открыть</a>
  </div>`;
}

function attentionHtml(d) {
  const items = attentionItems(d);
  if (!items.length) return "";
  const shown = expanded ? items : items.slice(0, 5);
  const more = items.length > 5
    ? `<button class="btn-ghost sm ov-more" type="button" data-ov-more>${expanded ? "Свернуть" : `Ещё ${items.length - 5}`}</button>`
    : "";
  return `<section class="ov-sec" data-sec="attention" data-key="sec-attention">
    <div class="sec-head"><h2>Требует внимания</h2></div>
    <div class="ov-attention">${shown.map(attentionRow).join("")}${more}</div>
  </section>`;
}

function runningCard(t, d) {
  const a = t.activity || {};
  const hasActivity = !!t.activity;
  const worker = t.status === "pre_review" && t.review_worker ? t.review_worker : t.worker;
  const model = t.model || "";
  const badge = `<span class="badge ${esc(statusClass(t))}" data-status="${esc(t.status)}">${esc(statusLabel(t))}</span>`;

  const parts = [];
  if (a.phase) parts.push(esc(a.phase));
  if (a.steps != null && a.steps !== "") parts.push("шаг " + esc(a.steps));
  if (a.last_line) parts.push(`<span class="run-cmd" title="${esc(a.last_line)}">${esc(a.last_line)}</span>`);
  const actLine = parts.length
    ? `<div class="run-act mono">${parts.join(" · ")}</div>`
    : `<div class="run-act mono muted">—</div>`;

  const idle = idleSec(t.activity, d.now);
  const idleEl = idle != null
    ? `<span class="run-idle act-idle" data-idle="${esc(idle)}" data-idle-at="${esc(parseNow(d.now))}">${esc(secs(idle))} назад</span>`
    : "";

  const used = hasActivity ? a.memory_used_mb : null;
  const totalMem = t.memory_mb;
  let memEl = "";
  if (used != null && totalMem != null) {
    const ratio = totalMem > 0 ? used / totalMem * 100 : 0;
    const pct = Number.isFinite(ratio) ? Math.max(0, Math.min(100, Math.round(ratio))) : 0;
    memEl = `<span class="run-mem" title="${esc(used)} / ${esc(totalMem)} МБ">
      <span>${esc(gb(used))} / ${esc(gb(totalMem))}</span>
      <span class="ov-meter" aria-hidden="true"><i style="width:${pct}%"></i></span>
    </span>`;
  }

  const cost = t.cost_usd != null ? esc(money(t.cost_usd, d.currency || "$")) : "—";
  const runLine = hasActivity && !a.stalled ? '<span class="run-line" aria-hidden="true"></span>' : "";

  return `<a class="card clickable run-card" data-key="task-${esc(t.id)}" href="${esc(taskHref(t.id))}">
    <div class="run-top">
      <div class="run-heading">
        <div class="run-id">#${esc(t.id)}</div>
        <div class="run-title">${esc(t.title || "")}</div>
      </div>
      ${badge}
    </div>
    <div class="run-meta">
      <span class="run-worker">${worker ? esc(worker) : "—"}</span>
      <span class="run-model">${model ? esc(model) : "—"}</span>
    </div>
    ${actLine}
    <div class="run-bottom">${idleEl}${memEl}<span class="run-cost">${cost}</span></div>
    ${runLine}
  </a>`;
}

function runningHtml(d) {
  const tasks = (Array.isArray(d.tasks) ? d.tasks : []).filter(t => t.status === "running" || t.status === "pre_review");
  if (!tasks.length) {
    const { ready } = onlineStats(d);
    return `<section class="ov-sec" data-sec="running" data-key="sec-running">
      <div class="sec-head"><h2>Сейчас в работе</h2></div>
      <div class="card empty-state" data-key="run-empty">
        ${ICON.check}
        <p>Агенты свободны</p>
        <p class="muted">готово слотов: ${esc(ready)}</p>
      </div>
    </section>`;
  }
  return `<section class="ov-sec" data-sec="running" data-key="sec-running">
    <div class="sec-head"><h2>Сейчас в работе</h2></div>
    <div class="ov-running">${tasks.map(t => runningCard(t, d)).join("")}</div>
  </section>`;
}

function tileValues(d) {
  const usage = d.usage || {};
  const today = usage.today || {};
  const week = usage.week || {};
  const counts = d.counts || {};
  const stats = onlineStats(d);
  const n = v => {
    const x = Number(v);
    return Number.isFinite(x) ? x : 0;
  };
  return {
    cur: d.currency || "$",
    todayCost: n(today.cost_usd),
    todayTokens: n(today.tokens),
    weekCost: n(week.cost_usd),
    busy: stats.busy,
    total: stats.total,
    merged: d.merged_total != null ? n(d.merged_total) : n(counts.merged) + n(counts.integrated),
    manual: n(d.integrated_manual),
    failed: n(counts.failed),
  };
}

function manualHtml(manual) {
  return manual > 0
    ? `<span data-key="merged-manual-wrap">из них вручную: <span data-count-key="merged-manual" data-morph-skip>${esc(manual)}</span></span> · `
    : "";
}

function tilesHtml(d) {
  const v = tileValues(d);
  const cur = v.cur;
  return `<section class="ov-sec" data-sec="numbers" data-key="sec-numbers">
    <div class="sec-head"><h2>Показатели</h2></div>
    <div class="ov-tiles">
      <a class="card clickable ov-tile" data-key="tile-today" href="${esc(formatHash({ view: "usage" }))}">
        <span class="ov-label">Сегодня</span>
        <span class="ov-value" data-count-key="today-cost" data-morph-skip>${esc(money(v.todayCost, cur))}</span>
        <span class="ov-sub"><span data-count-key="today-tokens" data-morph-skip>${esc(tok(v.todayTokens))}</span> ток.</span>
      </a>
      <a class="card clickable ov-tile" data-key="tile-week" href="${esc(formatHash({ view: "usage" }))}">
        <span class="ov-label">За 7 дней</span>
        <span class="ov-value" data-count-key="week-cost" data-morph-skip>${esc(money(v.weekCost, cur))}</span>
      </a>
      <a class="card clickable ov-tile" data-key="tile-agents" href="${esc(formatHash({ view: "workers" }))}">
        <span class="ov-label">Агенты</span>
        <span class="ov-value" data-count-key="agents" data-morph-skip>${esc(v.busy)}/${esc(v.total)}</span>
        <span class="ov-sub">слотов на онлайн-воркерах</span>
      </a>
      <a class="card clickable ov-tile" data-key="tile-merged" href="${esc(formatHash({ view: "tasks" }))}" data-ov-filter="merged">
        <span class="ov-label">Смержено</span>
        <span class="ov-value" data-count-key="merged" data-morph-skip>${esc(v.merged)}</span>
        <span class="ov-sub">${manualHtml(v.manual)}<span>ошибок: <span data-count-key="failed" data-morph-skip>${esc(v.failed)}</span></span></span>
      </a>
    </div>
  </section>`;
}

function eventsHtml(d) {
  const events = (Array.isArray(d.events) ? d.events : []).slice(0, 12);
  const keys = eventKeys(events);
  const body = events.length
    ? events.map((e, i) => {
      const key = keys[i];
      return `<a class="ov-ev" data-key="${esc(key)}" href="${esc(taskHref(e.task_id))}">
        <span class="ov-ev-time" title="${esc(e.at ? dateTime(e.at) : "")}">${esc(e.at ? time(e.at) : "")}</span>
        <span class="ov-ev-icon kind-${esc(e.kind || "")}" aria-hidden="true">${eventIcon(e.kind)}</span>
        <span class="ov-ev-id">#${esc(e.task_id)}</span>
        <span class="ov-ev-msg">${esc(e.message || "")}</span>
      </a>`;
    }).join("")
    : `<div class="empty-state" data-key="ev-empty">${ICON.clock}<p>Событий пока нет</p></div>`;
  return `<section class="ov-sec" data-sec="events" data-key="sec-events">
    <div class="sec-head"><h2>Последние события</h2></div>
    <div class="card ov-events">${body}</div>
  </section>`;
}

function overviewHtml(d) {
  return attentionHtml(d) + runningHtml(d) + tilesHtml(d) + eventsHtml(d);
}

export function overviewKey(d) {
  const tasks = (Array.isArray(d.tasks) ? d.tasks : []).map(t => ({
    ...t,
    activity: t.activity ? { ...t.activity, idle_sec: idleSec(t.activity, d.now) } : null,
  }));
  const attention = attentionItems(d).map(i => [i.key, i.kind, i.text, i.detail, i.at, i.href]);
  const workers = (Array.isArray(d.workers) ? d.workers : []).map(w => ({
    ...w, last_seen_sec: typeof w.last_seen_sec === "number" ? secs(w.last_seen_sec) : w.last_seen_sec,
  }));
  return JSON.stringify([
    tasks, d.counts, workers, d.sandboxes, d.models, d.usage,
    d.events, d.github, d.currency, attention, expanded,
  ]);
}

let viewRoot = null;
let lastD = null;
let lastKey = null;
const countState = new Map();

const SKELETON_HTML = `
  <section class="ov-sec" data-sec="attention" data-key="sec-attention">
    <div class="sec-head"><h2>Требует внимания</h2></div>
    <div class="ov-attention">
      <div class="card att-row"><span class="skeleton avatar"></span><span class="skeleton text"></span><span class="skeleton badge"></span></div>
      <div class="card att-row"><span class="skeleton avatar"></span><span class="skeleton text"></span><span class="skeleton badge"></span></div>
    </div>
  </section>
  <section class="ov-sec" data-sec="running" data-key="sec-running">
    <div class="sec-head"><h2>Сейчас в работе</h2></div>
    <div class="ov-running">
      <div class="card run-card"><span class="skeleton title"></span><span class="skeleton text"></span><span class="skeleton text"></span></div>
      <div class="card run-card"><span class="skeleton title"></span><span class="skeleton text"></span><span class="skeleton text"></span></div>
    </div>
  </section>
  <section class="ov-sec" data-sec="numbers" data-key="sec-numbers">
    <div class="sec-head"><h2>Показатели</h2></div>
    <div class="ov-tiles">
      <div class="card ov-tile"><span class="skeleton text"></span><span class="skeleton title"></span></div>
      <div class="card ov-tile"><span class="skeleton text"></span><span class="skeleton title"></span></div>
      <div class="card ov-tile"><span class="skeleton text"></span><span class="skeleton title"></span></div>
      <div class="card ov-tile"><span class="skeleton text"></span><span class="skeleton title"></span></div>
    </div>
  </section>
  <section class="ov-sec" data-sec="events" data-key="sec-events">
    <div class="sec-head"><h2>Последние события</h2></div>
    <div class="card ov-events">
      <div class="ov-ev"><span class="skeleton text"></span></div>
      <div class="ov-ev"><span class="skeleton text"></span></div>
      <div class="ov-ev"><span class="skeleton text"></span></div>
    </div>
  </section>`;

function syncCounts(d) {
  if (!viewRoot) return;
  const v = tileValues(d);
  const cur = v.cur;
  const specs = [
    ["today-cost", v.todayCost, x => money(x, cur), cur],
    ["today-tokens", v.todayTokens, x => tok(Math.round(x)), null],
    ["week-cost", v.weekCost, x => money(x, cur), cur],
    ["agents", `${v.busy}/${v.total}`, null, null],
    ["merged", v.merged, x => String(Math.round(x)), null],
    ["failed", v.failed, x => String(Math.round(x)), null],
  ];
  for (const [key, value, fmt, id] of specs) {
    const el = viewRoot.querySelector(`[data-count-key="${key}"]`);
    if (!el) continue;
    const prev = countState.get(key);
    const same = prev && prev.el === el && prev.value === value && prev.id === id;
    if (!same) {
      if (fmt) countTo(el, value, fmt);
      else el.textContent = String(value);
      countState.set(key, { el, value, id });
    }
  }
}

function paint(d) {
  if (!viewRoot) return;
  morph(viewRoot, overviewHtml(d));
  syncCounts(d);
}

function toggleMore() {
  expanded = !expanded;
  if (!lastD) return;
  const html = attentionHtml(lastD);
  if (viewRoot && typeof viewRoot.querySelector === "function") {
    const sec = viewRoot.querySelector('[data-key="sec-attention"]');
    if (sec) morph(sec, html);
  }
}

export function mount(root) {
  viewRoot = root;
  root.innerHTML = SKELETON_HTML;
  root.addEventListener("click", e => {
    const more = e.target.closest && e.target.closest("[data-ov-more]");
    if (more) {
      toggleMore();
      return;
    }
    const filter = e.target.closest && e.target.closest("[data-ov-filter]");
    if (filter) {
      const f = filter.dataset.ovFilter;
      state.taskFilter = f;
      try { localStorage.setItem("ac-filter", f); } catch (_) {}
    }
  });
}

export function render(d) {
  if (!d) return;
  lastD = d;
  const key = overviewKey(d);
  if (key === lastKey) return;
  lastKey = key;
  paint(d);
}
