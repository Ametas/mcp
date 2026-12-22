/* AI Cluster admin. Vanilla JS, no external resources.
   Every dynamic value goes through esc() or textContent. */

export const STATUSES = [
  ["queued", "в очереди"], ["running", "в работе"], ["pre_review", "пред-ревью"], ["review", "на ревью"],
  ["merged", "смержено"], ["failed", "ошибка"], ["needs_input", "вопрос"], ["cancelled", "отменено"],
  ["resolved", "закрыта"],
];
export const LABEL = Object.fromEntries(STATUSES);
export const RESOLUTION_LABEL = {
  integrated: "использовано",
  superseded: "заменено",
  rejected: "отклонено",
};
export const RESOLUTION_CLASS = {
  integrated: "s-merged",
  superseded: "s-cancelled",
  rejected: "s-cancelled",
};
export function statusLabel(t) {
  if (t && t.status === "resolved" && t.resolution && RESOLUTION_LABEL[t.resolution]) {
    return RESOLUTION_LABEL[t.resolution];
  }
  return LABEL[t?.status] || t?.status || "";
}
/* What a resolved task came to: the commit and the note, "" when there is neither. */
export function resolutionText(t) {
  if (!t || t.status !== "resolved") return "";
  return [t.resolution_commit ? `коммит ${t.resolution_commit}` : "", t.resolution_note || ""].filter(Boolean).join(" — ");
}
export function statusClass(t) {
  if (t && t.status === "resolved" && t.resolution && RESOLUTION_CLASS[t.resolution]) {
    return RESOLUTION_CLASS[t.resolution];
  }
  return "s-" + (t?.status || "");
}

/* ---------- helpers ---------- */
export const esc = s => String(s ?? "").replace(/[&<>"']/g, c => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
export const $ = id => document.getElementById(id);
export const secs = s => {
  s = Math.max(0, Math.round(s));
  if (s < 60) return s + " с";
  if (s < 3600) return Math.round(s / 60) + " мин";
  if (s < 86400) return Math.round(s / 3600) + " ч";
  return Math.round(s / 86400) + " д";
};
export const agoSec = iso => Math.max(0, Math.round((Date.now() - new Date(iso).getTime()) / 1000));
export const ago = iso => secs(agoSec(iso));
export const gb = mb => (mb / 1024).toFixed(mb % 1024 ? 1 : 0) + " ГБ";
export const tok = n => n == null ? "—" : n >= 1e6 ? (n / 1e6).toFixed(1) + "M" : n >= 1e4 ? Math.round(n / 1e3) + "k"
  : n >= 1e3 ? (n / 1e3).toFixed(1) + "k" : String(n);
// Кэш-хит = из кэша / (вход + из кэша + запись в кэш), even if cache is billed as input.
export const cacheHit = u => {
  if (!u) return "—";
  if (u.cache_hit_percent != null) return Math.round(u.cache_hit_percent) + "%";
  const context = (u.input_tokens || 0) + (u.cache_read_tokens || 0) + (u.cache_write_tokens || 0);
  return context ? Math.round((u.cache_read_tokens || 0) * 100 / context) + "%" : "—";
};
export const usageSplit = u => {
  if (!u) return "";
  const reasoning = u.reasoning_tokens || 0;
  return `вход ${tok(u.input_tokens)} · из кэша ${tok(u.cache_read_tokens)} (${cacheHit(u)}) · запись в кэш ${tok(u.cache_write_tokens)} · выход ${tok((u.output_tokens || 0) + reasoning)}${reasoning ? ` (reasoning ${tok(reasoning)})` : ""}`;
};
export const liveUsage = a => {
  if (!a || !a.usage) return "";
  let text = usageSplit(a.usage);
  const step = a.last_step;
  if (step) {
    const context = (step.input_tokens || 0) + (step.cache_read_tokens || 0) + (step.cache_write_tokens || 0);
    const reasoning = step.reasoning_tokens || 0;
    text += ` · последний шаг: контекст ${tok(context)} · выход ${tok((step.output_tokens || 0) + reasoning)}${reasoning ? ` (reasoning ${tok(reasoning)})` : ""}`;
  }
  return text;
};
export const time = iso => new Date(iso).toLocaleTimeString("ru-RU", { hour: "2-digit", minute: "2-digit" });
export const dateTime = iso => new Date(iso).toLocaleString("ru-RU", { day: "2-digit", month: "2-digit", hour: "2-digit", minute: "2-digit" });
export const money = (v, cur) => {
  const n = v !== 0 && Math.abs(v) < 0.01 ? v.toFixed(4) : v.toFixed(2);
  return cur === "$" ? "$" + n : n + " " + cur;
};
export const listOf = text => text.split(/[,\n]/).map(x => x.trim()).filter(Boolean);
export const numOrNull = v => v === "" ? null : Number(v);
const icon = (path, extra = "") => `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" ${extra}>${path}</svg>`;
export const ICON = {
  copy: icon('<rect x="9" y="9" width="11" height="11" rx="2"/><path d="M5 15V5a2 2 0 0 1 2-2h8"/>'),
  check: icon('<path d="m5 12 5 5 9-10"/>'),
  x: icon('<path d="M6 6l12 12M18 6 6 18"/>'),
  clock: icon('<circle cx="12" cy="12" r="9"/><path d="M12 8v4l3 2"/>'),
  hammer: icon('<path d="M14 4 20 10M10 8l6 6-7 7-6-6Z"/>'),
  external: icon('<path d="M14 4h6v6M20 4 10 14M18 14v4a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h4"/>'),
  alert: icon('<path d="M12 4 2.5 20h19Z"/><path d="M12 10v4M12 17h.01"/>'),
  refresh: icon('<path d="M21 12a9 9 0 1 1-2.6-6.4"/><path d="M21 3v6h-6"/>'),
};

/* Seconds since the last agent event, or null when unknown (never NaN).
   The API gives idle_sec and last_event_unix in unix seconds; t.now may be
   ISO or unix seconds depending on the endpoint, so normalise both. */
export function idleSec(a, now) {
  if (!a) return null;
  if (typeof a.idle_sec === "number" && Number.isFinite(a.idle_sec)) return Math.max(0, a.idle_sec);
  if (typeof a.last_event_unix === "number" && Number.isFinite(a.last_event_unix)) {
    const nowSec = typeof now === "number" ? now : Date.parse(now) / 1000;
    if (Number.isFinite(nowSec)) return Math.max(0, Math.round(nowSec - a.last_event_unix));
  }
  return null;
}

/* ---------- state ---------- */
export const state = {
  keys: [], sandboxes: [], currency: "$", tasks: [], counts: {}, workers: [], events: [],
  usage: null, github: null, models: {}, builds: [], telegram: false,
  review: null, spec_check: null,
  taskFilter: "all", taskSearch: "", showActivity: true, eventsLimit: false,
  lastOverview: null, selectedTaskId: null,
};

/* ---------- toasts ---------- */
export function toast(msg, kind = "") {
  const box = $("toasts");
  if (!box) return;
  while (box.children.length >= 3) box.firstElementChild.remove();
  const el = document.createElement("div");
  el.className = "toast " + kind;
  el.style.pointerEvents = "auto";
  const text = document.createElement("span");
  text.textContent = msg;
  el.appendChild(text);
  el.title = msg;
  let timer = null;
  let fade = null;
  const remove = () => { clearTimeout(timer); clearTimeout(fade); el.remove(); };
  const schedule = () => {
    timer = setTimeout(() => {
      el.style.opacity = "0"; el.style.transition = "opacity .25s";
      fade = setTimeout(remove, 400);
    }, kind === "bad" ? 6000 : 3000);
  };
  el.addEventListener("mouseenter", () => { clearTimeout(timer); clearTimeout(fade); el.style.opacity = ""; });
  el.addEventListener("mouseleave", schedule);
  if (kind === "bad") {
    const close = document.createElement("button");
    close.type = "button";
    close.className = "icon-btn";
    close.setAttribute("aria-label", "Закрыть");
    close.textContent = "×";
    close.addEventListener("click", remove);
    el.appendChild(close);
  }
  box.appendChild(el);
  schedule();
}

/* ---------- relative time ticking ---------- */
const liveTimes = new Set();
function renderAgo(el) {
  const iso = el.dataset.ago;
  if (!iso) return;
  const s = agoSec(iso);
  el.textContent = secs(s);
  el.title = new Date(iso).toLocaleString("ru-RU");
}
export function scanTimes(root = document) {
  root.querySelectorAll("[data-ago]").forEach(el => { liveTimes.add(el); renderAgo(el); });
  // drop detached
  for (const el of liveTimes) if (!el.isConnected) liveTimes.delete(el);
}

/* ---------- copy ---------- */
export async function copyText(text, btn) {
  try {
    await navigator.clipboard.writeText(text);
  } catch (_) {
    const ta = document.createElement("textarea");
    ta.value = text; document.body.appendChild(ta); ta.select();
    try { document.execCommand("copy"); } catch (_) {}
    ta.remove();
  }
  if (btn) {
    const old = btn.innerHTML;
    btn.innerHTML = ICON.check + " скопировано";
    setTimeout(() => { btn.innerHTML = old; }, 1200);
  } else toast("Скопировано", "ok");
}

/* ---------- API ---------- */
let refreshHandler = null;
let renderHandler = null;
export function onRefresh(fn) { refreshHandler = fn; }
export function onRender(fn) { renderHandler = fn; }
export function requestRender() {
  if (renderHandler && state.lastOverview) renderHandler(state.lastOverview);
}
export function errorText(status, statusText, body) {
  const text = body == null ? "" : String(body).trim();
  if (text) {
    try {
      const data = JSON.parse(text);
      if (data && typeof data === "object" && typeof data.error === "string" && data.error) return data.error;
    } catch (_) {}
    if (!text.startsWith("<")) return text.slice(0, 300);
  }
  return status + " " + statusText;
}
export async function refreshNow() {
  state.lastOverview = null;
  if (refreshHandler) await refreshHandler();
}
export async function send(method, url, body, errEl, okMsg) {
  if (errEl) errEl.textContent = "";
  const r = await fetch(url, {
    method, headers: { "Content-Type": "application/json" },
    body: body ? JSON.stringify(body) : undefined,
  });
  if (r.ok) {
    if (okMsg) toast(okMsg, "ok");
    await refreshNow();
    return true;
  }
  const raw = await r.text().catch(() => "");
  const msg = errorText(r.status, r.statusText, raw);
  if (errEl) errEl.textContent = msg; else toast(msg, "bad");
  return false;
}

export function initCore() {
  try { state.taskFilter = localStorage.getItem("ac-filter") || "all"; } catch (_) {}
  setInterval(() => { for (const el of liveTimes) if (el.isConnected) renderAgo(el); else liveTimes.delete(el); }, 1000);
  setInterval(() => {
    document.querySelectorAll("[data-bstart]").forEach(el => {
      const start = Number(el.dataset.bstart);
      if (Number.isFinite(start)) el.textContent = secs(Math.max(0, Math.floor(Date.now() / 1000) - start));
    });
  }, 1000);
  setInterval(() => {
    document.querySelectorAll("[data-idle]").forEach(el => {
      const base = Number(el.dataset.idle), at = Number(el.dataset.idleAt);
      if (Number.isFinite(base) && Number.isFinite(at)) {
        const txt = secs(base + Math.max(0, (Date.now() - at) / 1000));
        el.textContent = el.classList.contains("act-idle") ? txt + " назад" : "событие " + txt + " назад";
      }
    });
  }, 1000);
  document.addEventListener("click", e => {
    const b = e.target.closest("[data-copy]");
    if (b) { e.stopPropagation(); copyText(b.dataset.copy, b); }
  });
}

/* Keys for event rows: they do not depend on the position, so a new event does not re-create the old rows. */
export function eventKeys(events = []) {
  const seen = new Map();
  return events.map(e => {
    const base = `ev-${e.task_id ?? ""}-${e.at ?? ""}-${e.kind ?? ""}-${e.message ?? ""}`;
    const n = (seen.get(base) || 0) + 1;
    seen.set(base, n);
    return n === 1 ? base : `${base}~${n}`;
  });
}
