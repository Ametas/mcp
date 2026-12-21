"use strict";
/* AI Cluster admin. Vanilla JS, no external resources.
   Every dynamic value goes through esc() or textContent. */

const STATUSES = [
  ["queued", "в очереди"], ["running", "в работе"], ["pre_review", "пред-ревью"], ["review", "на ревью"],
  ["merged", "смержено"], ["failed", "ошибка"], ["needs_input", "вопрос"], ["cancelled", "отменено"],
];
const LABEL = Object.fromEntries(STATUSES);

/* ---------- helpers ---------- */
const esc = s => String(s ?? "").replace(/[&<>"']/g, c => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
const $ = id => document.getElementById(id);
const secs = s => {
  s = Math.max(0, Math.round(s));
  if (s < 60) return s + " с";
  if (s < 3600) return Math.round(s / 60) + " мин";
  if (s < 86400) return Math.round(s / 3600) + " ч";
  return Math.round(s / 86400) + " д";
};
const agoSec = iso => Math.max(0, Math.round((Date.now() - new Date(iso).getTime()) / 1000));
const ago = iso => secs(agoSec(iso));
const gb = mb => (mb / 1024).toFixed(mb % 1024 ? 1 : 0) + " ГБ";
const tok = n => n == null ? "—" : n >= 1e6 ? (n / 1e6).toFixed(1) + "M" : n >= 1e4 ? Math.round(n / 1e3) + "k"
  : n >= 1e3 ? (n / 1e3).toFixed(1) + "k" : String(n);
// Кэш-хит = из кэша / (вход + из кэша + запись в кэш), even if cache is billed as input.
const cacheHit = u => {
  if (!u) return "—";
  if (u.cache_hit_percent != null) return Math.round(u.cache_hit_percent) + "%";
  const context = (u.input_tokens || 0) + (u.cache_read_tokens || 0) + (u.cache_write_tokens || 0);
  return context ? Math.round((u.cache_read_tokens || 0) * 100 / context) + "%" : "—";
};
const usageSplit = u => {
  if (!u) return "";
  const reasoning = u.reasoning_tokens || 0;
  return `вход ${tok(u.input_tokens)} · из кэша ${tok(u.cache_read_tokens)} (${cacheHit(u)}) · запись в кэш ${tok(u.cache_write_tokens)} · выход ${tok((u.output_tokens || 0) + reasoning)}${reasoning ? ` (reasoning ${tok(reasoning)})` : ""}`;
};
const liveUsage = a => {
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
const time = iso => new Date(iso).toLocaleTimeString("ru-RU", { hour: "2-digit", minute: "2-digit" });
const dateTime = iso => new Date(iso).toLocaleString("ru-RU", { day: "2-digit", month: "2-digit", hour: "2-digit", minute: "2-digit" });
const money = (v, cur) => {
  const n = v !== 0 && Math.abs(v) < 0.01 ? v.toFixed(4) : v.toFixed(2);
  return cur === "$" ? "$" + n : n + " " + cur;
};
const listOf = text => text.split(/[,\n]/).map(x => x.trim()).filter(Boolean);
const numOrNull = v => v === "" ? null : Number(v);
const icon = (path, extra = "") => `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" ${extra}>${path}</svg>`;
const ICON = {
  copy: icon('<rect x="9" y="9" width="11" height="11" rx="2"/><path d="M5 15V5a2 2 0 0 1 2-2h8"/>'),
  check: icon('<path d="m5 12 5 5 9-10"/>'),
  x: icon('<path d="M6 6l12 12M18 6 6 18"/>'),
  clock: icon('<circle cx="12" cy="12" r="9"/><path d="M12 8v4l3 2"/>'),
  hammer: icon('<path d="M14 4 20 10M10 8l6 6-7 7-6-6Z"/>'),
  external: icon('<path d="M14 4h6v6M20 4 10 14M18 14v4a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h4"/>'),
  alert: icon('<path d="M12 4 2.5 20h19Z"/><path d="M12 10v4M12 17h.01"/>'),
  refresh: icon('<path d="M21 12a9 9 0 1 1-2.6-6.4"/><path d="M21 3v6h-6"/>'),
};

/* ---------- state ---------- */
let state = {
  keys: [], sandboxes: [], currency: "$", tasks: [], counts: {}, workers: [], events: [],
  usage: null, github: null, models: {}, builds: [], telegram: false,
  taskFilter: "all", taskSearch: "", showActivity: true,
};
let lastOverview = null;
let selectedTaskId = null;
let drawerData = null;
let drawerSeq = 0;
let eventsLimit = false;
const collapsed = new Set(JSON.parse(localStorage.getItem("ac-collapsed") || "[]"));
try { state.taskFilter = localStorage.getItem("ac-filter") || "all"; } catch (_) {}

/* ---------- toasts ---------- */
function toast(msg, kind = "") {
  const el = document.createElement("div");
  el.className = "toast " + kind;
  el.textContent = msg;
  $("toasts").appendChild(el);
  setTimeout(() => { el.style.opacity = "0"; el.style.transition = "opacity .25s"; }, 2600);
  setTimeout(() => el.remove(), 3000);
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
function scanTimes(root = document) {
  root.querySelectorAll("[data-ago]").forEach(el => { liveTimes.add(el); renderAgo(el); });
  // drop detached
  for (const el of liveTimes) if (!el.isConnected) liveTimes.delete(el);
}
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

/* ---------- collapse ---------- */
function applyCollapse() {
  document.querySelectorAll(".sec").forEach(s => s.classList.toggle("collapsed", collapsed.has(s.id)));
  localStorage.setItem("ac-collapsed", JSON.stringify([...collapsed]));
}
document.addEventListener("click", e => {
  const t = e.target.closest("[data-collapse]");
  if (!t) return;
  const id = t.dataset.collapse;
  if (collapsed.has(id)) collapsed.delete(id); else collapsed.add(id);
  applyCollapse();
});
applyCollapse();

/* ---------- mobile nav ---------- */
function toggleSide(open) {
  $("side").classList.toggle("open", open);
  $("side-backdrop").classList.toggle("open", open);
}
$("menu-btn").addEventListener("click", () => toggleSide(!$("side").classList.contains("open")));
$("side-backdrop").addEventListener("click", () => toggleSide(false));
document.querySelectorAll(".nav a").forEach(a => a.addEventListener("click", () => {
  toggleSide(false);
  document.querySelectorAll(".nav a").forEach(x => x.classList.toggle("active", x === a));
}));

/* ---------- copy ---------- */
async function copyText(text, btn) {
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
document.addEventListener("click", e => {
  const b = e.target.closest("[data-copy]");
  if (b) { e.stopPropagation(); copyText(b.dataset.copy, b); return; }
  if (e.target.closest("[data-copy-verify]")) {
    const v = drawerData && drawerData.report && drawerData.report.verify;
    if (v) copyText(v.output_tail || "", e.target.closest("[data-copy-verify]"));
  }
});

/* ---------- API ---------- */
async function send(method, url, body, errEl, okMsg) {
  if (errEl) errEl.textContent = "";
  const r = await fetch(url, {
    method, headers: { "Content-Type": "application/json" },
    body: body ? JSON.stringify(body) : undefined,
  });
  if (r.ok) {
    lastOverview = null;
    if (okMsg) toast(okMsg, "ok");
    await tick();
    if (selectedTaskId != null) loadDrawer(selectedTaskId, true);
    return true;
  }
  let msg = r.status + " " + r.statusText;
  try { msg = (await r.json()).error || msg; } catch (_) {}
  if (errEl) errEl.textContent = msg; else toast(msg, "bad");
  return false;
}

/* ---------- keys ---------- */
let editingKey = null;
let modelPricesDraft = new Map();
const keyChecks = new Map();
const keyChecking = new Set();
function renderModelPrices() {
  const f = $("keyForm");
  const el = $("modelPrices");
  const models = [...new Set(listOf(f.models.value))];
  if (!models.length) {
    el.innerHTML = '<div class="field-hint">Укажи модели, чтобы задать им отдельные цены.</div>';
    return;
  }
  const cur = esc(state.currency);
  const defIn = esc(f.price_input.value || "0");
  const defOut = esc(f.price_output.value || "0");
  el.innerHTML = `<div class="table-wrap model-prices"><table>
    <thead><tr><th>Модель</th><th>Вход за 1M, ${cur}</th><th>Выход за 1M, ${cur}</th></tr></thead>
    <tbody>${models.map(m => {
      const p = modelPricesDraft.get(m) || { input: "", output: "" };
      return `<tr data-model="${esc(m)}"><td class="mono">${esc(m)}</td>
        <td><input class="mp-input" type="number" step="any" min="0" placeholder="${defIn}" value="${esc(p.input)}"></td>
        <td><input class="mp-output" type="number" step="any" min="0" placeholder="${defOut}" value="${esc(p.output)}"></td></tr>`;
    }).join("")}</tbody></table></div>
    <div class="field-hint">Оба поля пусты — модель использует цены ключа по умолчанию. Если заполнено только одно поле, второе при сохранении берётся из текущих цен ключа.</div>`;
}
function editKey(id) {
  const k = state.keys.find(x => x.id === id);
  editingKey = k ? k.id : null;
  const f = $("keyForm");
  f.reset();
  $("keyErr").textContent = "";
  $("keyTitle").textContent = k ? "Ключ " + k.name : "Новый ключ";
  f.api_key.placeholder = k ? "пусто: оставить " + k.api_key_masked : "sk-…";
  modelPricesDraft = new Map();
  if (k) {
    f.name.value = k.name; f.base_url.value = k.base_url; f.api_format.value = k.api_format; f.models.value = k.models.join("\n");
    f.max_concurrent.value = k.max_concurrent; f.price_input.value = k.price_input; f.price_output.value = k.price_output;
    f.context_limit.value = k.context_limit ?? ""; f.output_limit.value = k.output_limit ?? ""; f.enabled.checked = k.enabled;
    modelPricesDraft = new Map(Object.entries(k.model_prices || {}).map(([m, p]) => [m, { input: String(p.input), output: String(p.output) }]));
  }
  renderModelPrices();
  $("keyDialog").showModal();
}
$("add-key-btn").addEventListener("click", () => editKey());
$("keyForm").models.addEventListener("input", renderModelPrices);
$("modelPrices").addEventListener("input", e => {
  const tr = e.target.closest("tr[data-model]");
  if (!tr) return;
  modelPricesDraft.set(tr.dataset.model, {
    input: tr.querySelector(".mp-input").value,
    output: tr.querySelector(".mp-output").value,
  });
});
$("keyForm").addEventListener("submit", async e => {
  e.preventDefault();
  const f = e.target;
  const defaultIn = Number(f.price_input.value || 0);
  const defaultOut = Number(f.price_output.value || 0);
  const model_prices = Object.create(null);
  f.querySelectorAll("#modelPrices tr[data-model]").forEach(tr => {
    const input = tr.querySelector(".mp-input").value.trim();
    const output = tr.querySelector(".mp-output").value.trim();
    if (input === "" && output === "") return;
    model_prices[tr.dataset.model] = {
      input: input === "" ? defaultIn : Number(input),
      output: output === "" ? defaultOut : Number(output),
    };
  });
  const body = {
    name: f.name.value, base_url: f.base_url.value, api_format: f.api_format.value, api_key: f.api_key.value, models: listOf(f.models.value),
    max_concurrent: Number(f.max_concurrent.value), price_input: defaultIn,
    price_output: defaultOut, model_prices, context_limit: numOrNull(f.context_limit.value),
    output_limit: numOrNull(f.output_limit.value), enabled: f.enabled.checked,
  };
  const ok = editingKey === null ? await send("POST", "api/keys", body, $("keyErr"), "Ключ создан")
                                 : await send("PUT", "api/keys/" + editingKey, body, $("keyErr"), "Ключ сохранён");
  if (ok) {
    $("keyDialog").close();
    if (editingKey !== null) {
      keyChecks.delete(editingKey);
      if (lastOverview) renderKeys(lastOverview);
    }
  }
});
async function removeKey(id, name) {
  if (confirm(`Удалить ключ ${name}?`)) {
    const ok = await send("DELETE", "api/keys/" + id, null, null, "Ключ удалён");
    if (ok) {
      keyChecks.delete(id);
      if (lastOverview) renderKeys(lastOverview);
    }
  }
}
async function checkKey(id) {
  if (keyChecking.has(id)) return;
  keyChecking.add(id);
  if (lastOverview) renderKeys(lastOverview);
  let data;
  try {
    const r = await fetch("api/keys/" + id + "/check", { method: "POST" });
    if (r.status === 401) { location.href = "login"; return; }
    if (!r.ok) {
      let msg = r.status + " " + r.statusText;
      try { msg = (await r.json()).error || msg; } catch (_) {}
      data = { ok: false, status: r.status, latency_ms: 0, message: msg, models_missing: [] };
    } else {
      data = await r.json();
    }
  } catch (e) {
    data = { ok: false, status: 0, latency_ms: 0, message: "нет связи: " + e.message, models_missing: [] };
  } finally {
    keyChecking.delete(id);
  }
  keyChecks.set(id, data);
  const text = data.ok ? `работает · ${Math.round(data.latency_ms)} мс` : (data.message || "ошибка");
  toast(`Ключ: ${text}`, data.ok ? "ok" : "bad");
  if (lastOverview) renderKeys(lastOverview);
}
function keyCheckHtml(id) {
  const c = keyChecks.get(id);
  if (!c) return "";
  if (c.ok) return `<div class="key-check ok">работает · ${esc(Math.round(c.latency_ms))} мс</div>`;
  const missing = (c.models_missing || []).length ? ` · нет моделей: ${c.models_missing.join(", ")}` : "";
  return `<div class="key-check bad">${esc(c.message || "ошибка")}${esc(missing)}</div>`;
}

/* ---------- sandboxes ---------- */
let editingSandbox = null;
function editSandbox(name) {
  const s = state.sandboxes.find(x => x.name === name);
  editingSandbox = s ? s.name : null;
  const f = $("sbForm");
  f.reset();
  $("sbErr").textContent = "";
  $("sbTitle").textContent = s ? "Песочница " + s.name : "Новая песочница";
  if (s) {
    f.name.value = s.name; f.image.value = s.image; f.description.value = s.description;
    f.setup_script.value = s.setup_script; f.instructions.value = s.instructions;
    f.review_checklist.value = s.review_checklist;
    f.memory_mb.value = s.memory_mb; f.cpus.value = s.cpus;
    f.models.value = s.models.join("\n"); f.default_model.value = s.default_model; f.enabled.checked = s.enabled;
  }
  $("sbDialog").showModal();
}
$("add-sb-btn").addEventListener("click", () => editSandbox());
$("sbForm").addEventListener("submit", async e => {
  e.preventDefault();
  const f = e.target;
  const body = {
    name: f.name.value, image: f.image.value, description: f.description.value,
    setup_script: f.setup_script.value, instructions: f.instructions.value, review_checklist: f.review_checklist.value,
    memory_mb: Number(f.memory_mb.value), cpus: Number(f.cpus.value),
    models: listOf(f.models.value), default_model: f.default_model.value || null, enabled: f.enabled.checked,
  };
  const ok = editingSandbox === null ? await send("POST", "api/sandboxes", body, $("sbErr"), "Песочница создана")
                                     : await send("PUT", "api/sandboxes/" + encodeURIComponent(editingSandbox), body, $("sbErr"), "Песочница сохранена");
  if (ok) $("sbDialog").close();
});
async function removeSandbox(name) {
  if (confirm(`Удалить песочницу ${name}?`)) await send("DELETE", "api/sandboxes/" + encodeURIComponent(name), null, null, "Песочница удалена");
}
async function rebuildSandbox(name) {
  await send("POST", "api/sandboxes/" + encodeURIComponent(name) + "/rebuild", null, null, "Пересборка запрошена");
}

// One control for "off" and "which model", so a chosen model is never saved as off.
function fillCheckModels(select, cfg) {
  const models = new Set(state.keys.filter(k => k.enabled).flatMap(k => k.models));
  if (cfg.enabled && cfg.model) models.add(cfg.model);
  select.replaceChildren(new Option("Выключено", ""), ...[...models].sort().map(m => new Option(m, m)));
  select.value = cfg.enabled && cfg.model ? cfg.model : "";
}
$("review-settings-btn").addEventListener("click", () => {
  const r = state.review;
  if (!r) return;
  const f = $("reviewForm").elements;
  fillCheckModels(f.model, r);
  for (const key of ["max_rounds", "timeout_min", "memory_mb", "cpus"]) f[key].value = r[key];
  $("reviewErr").textContent = "";
  $("reviewDialog").showModal();
});
$("review-close").addEventListener("click", () => $("reviewDialog").close());
$("currencyForm").addEventListener("submit", async e => {
  e.preventDefault();
  const f = e.target.elements;
  const value = f.currency.value;
  // Saved: let the next refresh show the server's (trimmed) value.
  if (await send("POST", "api/currency", { currency: value }, $("currencyErr"), "Валюта сохранена")) f.currency.defaultValue = value;
});
$("reviewForm").addEventListener("submit", async e => {
  e.preventDefault();
  const f = e.target.elements;
  const body = { enabled: !!f.model.value, model: f.model.value || null };
  for (const key of ["max_rounds", "timeout_min", "memory_mb", "cpus"]) body[key] = Number(f[key].value);
  if (await send("PUT", "api/review-settings", body, $("reviewErr"), "Настройки сохранены")) $("reviewDialog").close();
});

$("spec-check-settings-btn").addEventListener("click", () => {
  const s = state.spec_check;
  if (!s) return;
  fillCheckModels($("specCheckForm").elements.model, s);
  $("specCheckErr").textContent = "";
  $("specCheckDialog").showModal();
});
$("spec-check-close").addEventListener("click", () => $("specCheckDialog").close());
$("specCheckForm").addEventListener("submit", async e => {
  e.preventDefault();
  const f = e.target.elements;
  const body = { enabled: !!f.model.value, model: f.model.value || null };
  if (await send("POST", "api/spec-check", body, $("specCheckErr"), "Настройки сохранены")) $("specCheckDialog").close();
});

/* ---------- rendering: small functions per section ---------- */
function renderCounts(d) {
  const c = d.counts || {};
  const el = $("counts");
  el.innerHTML = STATUSES.map(([k, l]) =>
    `<div class="stat clickable ${state.taskFilter === k ? "on" : ""}" data-filter="${k}" role="button" tabindex="0">
      <div class="bar-top s-${k}" style="background:currentColor"></div>
      <div class="n s-${k}">${c[k] || 0}</div><div class="l">${esc(l)}</div></div>`).join("");
  $("nav-tasks").textContent = String(d.tasks.length);
  $("counts-hint").textContent = "нажми на статус, чтобы отфильтровать список";
}

function renderUsage(d) {
  const u = d.usage;
  if (!u) return;
  const periods = [["today", "сегодня (UTC)"], ["week", "за 7 дней"], ["total", "всего"]];
  $("usage").innerHTML = periods
    .map(([k, l]) => `<div class="stat"><div class="n">${esc(money(u[k].cost_usd, d.currency))}</div>
      <div class="l">${l}</div><div class="sub">${tok(u[k].tokens)} ток. · прогонов ${u[k].runs}</div></div>`).join("");
  const row = (v, label, total = false) => `<tr${total ? ' class="usage-total"' : ""}>
    <td>${esc(label)}</td><td>${esc(total ? "" : (v.model || "модель не указана"))}</td><td class="num">${esc(v.runs)}</td>
    <td class="num">${esc(tok(v.input_tokens))}</td><td class="num">${esc(tok(v.cache_read_tokens))}</td>
    <td class="num">${esc(tok(v.cache_write_tokens))}</td><td class="num">${esc(tok((v.output_tokens || 0) + (v.reasoning_tokens || 0)))}</td>
    <td class="num">${esc(tok(v.reasoning_tokens))}</td><td class="num">${esc(cacheHit(v))}</td>
    <td class="num">${esc(money(v.cost_usd, d.currency))}</td></tr>`;
  $("usage-details").innerHTML = periods.map(([key, label]) => {
    const period = u[key];
    if (!period.runs) return `<h3>${esc(label)}</h3><div class="muted">прогонов не было</div>`;
    const groups = period.groups || [];
    const rows = groups.map(g => row(g, g.key_name || "без ключа")).join("") + row(period, "Итого", true);
    return `<h3>${esc(label)}</h3><div class="table-wrap usage-breakdown"><div class="table-scroll"><table>
      <thead><tr><th>Ключ</th><th>Модель</th><th>Прогоны</th><th>Вход</th><th>Из кэша</th><th>Запись в кэш</th><th>Выход</th><th>reasoning</th><th>Кэш-хит</th><th>Стоимость</th></tr></thead>
      <tbody>${rows}</tbody></table></div></div>`;
  }).join("");
}

function renderSummary(d) {
  const u = d.usage;
  const online = d.workers.filter(w => w.online);
  const busy = online.reduce((a, w) => a + w.slots_busy, 0);
  const total = online.reduce((a, w) => a + w.slots_total, 0);
  $("summary").textContent =
    `${online.length}/${d.workers.length} воркеров онлайн · агентов занято ${busy}/${total} · сегодня ${money(u.today.cost_usd, d.currency)}`;
  $("nav-workers").textContent = `${online.length}/${d.workers.length}`;
}

function renderWorkers(d) {
  const el = $("worker-list");
  if (!d.workers.length) {
    el.innerHTML = `<div class="card pad muted">Ни один воркер ещё не подключился</div>`;
    $("workers-hint").textContent = "";
    return;
  }
  const online = d.workers.filter(w => w.online).length;
  $("workers-hint").textContent = `${online} из ${d.workers.length} онлайн`;
  el.innerHTML = d.workers.map(w => {
    const slots = Array.from({ length: w.slots_total }, (_, i) =>
      `<div class="slot ${i < w.slots_busy ? "busy" : ""}"></div>`).join("");
    let mem = "";
    const cap = w.memory_capacity_mb;
    if (cap != null && cap > 0) {
      const reserved = w.memory_reserved_mb || 0;
      const used = w.memory_used_mb;
      const pct = Math.min(100, Math.round(reserved / cap * 100));
      const cls = pct >= 90 ? "full" : pct >= 70 ? "high" : "";
      const usedTxt = used != null ? `используется ${gb(used)} / зарезервировано ${gb(reserved)}` : `зарезервировано ${gb(reserved)} (потребление не измеряется)`;
      mem = `<div class="mem" title="Общий бюджет воркера на всех агентов: RAM минус reserve_mb"><span>резерв ${gb(reserved)} / ${gb(cap)}</span><div class="meter ${cls}"><i style="width:${pct}%"></i></div></div>
        <div class="mem-sub">${usedTxt}</div>`;
      // A reviewer runs reviews only: its limit comes from the pre-review settings, not the sandboxes.
      const sizes = w.role === "reviewer"
        ? (d.review && d.review.memory_mb ? [{ name: "пред-ревью", memory_mb: d.review.memory_mb, unit: "на ревью" }] : [])
        : (d.sandboxes || []).filter(s => s.enabled);
      const sbx = sizes.map(s => {
        const per = s.memory_mb;
        const fits = per > 0 ? Math.min(Math.floor(cap / per), w.slots_total) : 0;
        return `<span class="mem-sb" title="жёсткий лимит контейнера на задачу; влезает ${fits} из ${w.slots_total} слотов">${esc(s.name)}: ${gb(per)} ${s.unit || "на задачу"}${fits ? `, влезает ${fits}` : " (не помещается)"}</span>`;
      }).join(" · ");
      if (sbx) mem += `<div class="mem-sbs">${sbx}</div>`;
    }
    return `<div class="card worker">
      <div class="whead">
        <span class="dot ${w.online ? "pulsing" : ""}" style="background:var(${w.online ? "--ok" : "--bad"})"></span>
        <span class="name" title="${esc(w.name)}">${esc(w.name)}${w.role === "reviewer" ? " · ревьюер" : ""}</span>
        <span class="wbadges">
          <span class="tag">v${esc(w.version)}</span>
          ${w.conflict ? '<span class="badge s-failed" title="Два процесса сердебитятся с этим именем">конфликт имён</span>' : ""}
          <span class="badge ${w.online ? "s-merged" : "s-failed"}">${w.online ? "online" : "offline"}</span>
        </span>
      </div>
      <div class="meta">heartbeat ${secs(w.last_seen_sec)} назад · слотов занято <b>${w.slots_busy}/${w.slots_total}</b></div>
      ${mem}
      <div class="slots">${slots}</div>
    </div>`;
  }).join("");
}

function renderGithub(g) {
  const el = $("github-box");
  if (!g || !g.connected) {
    // Keep the connect form (and anything typed into it) across refreshes.
    if (el.querySelector("form")) {
      const warn = el.querySelector(".gh-public-warn");
      if (warn) warn.hidden = !!g.public_url_set;
      return;
    }
    el.innerHTML = `
      <div>GitHub не подключён. Создай GitHub App, и GitHub сразу предложит выбрать репозитории для агентов.</div>
      <div class="err gh-public-warn" ${g && g.public_url_set ? "hidden" : ""}>Сначала впиши public_url в master.toml и перезапусти мастер.</div>
      <form action="github/connect" method="get">
        <label class="field">Название приложения (уникальное на GitHub)<input name="name" placeholder="ai-cluster-…"></label>
        <label class="field">Организация<input name="org" placeholder="пусто: личный аккаунт"></label>
        <button class="btn" type="submit">Подключить GitHub</button>
      </form>`;
    return;
  }
  const insts = (g.installations || []).map(i =>
    `<span class="inst"><b>${esc(i.account)}</b><span class="muted">${i.repository_selection === "all" ? "все репозитории" : "выбранные"}</span>
     <a href="${esc(i.settings_url)}" target="_blank" rel="noopener">настроить</a></span>`).join("");
  const repos = (g.repos || []).map(r => `<span class="chip">${esc(r.full_name)}</span>`).join("");
  el.innerHTML = `
    <div class="line">
      <span>Приложение <a href="${esc(g.app.html_url)}" target="_blank" rel="noopener"><b>${esc(g.app.name)}</b></a></span>
      <div class="gh-inst">${insts || '<span class="muted">ещё не установлено</span>'}</div>
      <a class="btn sm" href="${esc(g.install_url)}">Выбрать репозитории</a>
    </div>
    ${g.error ? `<div class="err">${esc(g.error)}</div>` : ""}
    <div class="chips">${repos || '<span class="muted">Нет доступных репозиториев</span>'}</div>`;
}

function renderKeys(d) {
  const cur = d.currency;
  document.querySelectorAll(".cur").forEach(e => e.textContent = cur);
  $("nav-keys").textContent = String(d.keys.length);
  $("keys-hint").textContent = d.keys.length ? `${d.keys.length} шт.` : "";
  const el = $("keys-box");
  if (!d.keys.length) {
    el.innerHTML = `<div class="card empty">Ключей нет. Без них задачи идут на агента из конфига воркера.</div>`;
    return;
  }
  el.innerHTML = `<div class="table-wrap"><div class="table-scroll"><table>
    <thead><tr><th>Ключ</th><th>Модели</th><th>Занято</th><th class="hide-sm">Цена за 1M</th><th class="hide-sm">Потрачено</th><th></th></tr></thead>
    <tbody>${d.keys.map(k => `<tr>
      <td><b>${esc(k.name)}</b>${k.enabled ? "" : ' <span class="badge s-cancelled">выкл</span>'}
        <div class="cell-sub mono">${esc(k.base_url)}</div>
        <div class="cell-sub">${esc(k.api_format)} · <span class="mono">${esc(k.api_key_masked)}</span></div>
        ${keyCheckHtml(k.id)}</td>
      <td>${k.models.map(m => {
        const prices = k.model_prices || {};
        const p = Object.prototype.hasOwnProperty.call(prices, m) ? prices[m] : null;
        return `<div>${esc(m)}${p ? `<div class="cell-sub">${esc(money(p.input, cur))} / ${esc(money(p.output, cur))}</div>` : ""}</div>`;
      }).join("")}</td>
      <td>${k.busy}/${k.max_concurrent}<div class="bar">${Array.from({ length: Math.min(k.max_concurrent, 16) }, (_, i) =>
        `<i class="${i < k.busy ? "on" : ""}"></i>`).join("")}</div></td>
      <td class="hide-sm">${k.price_input || k.price_output ? `${esc(money(k.price_input, cur))} / ${esc(money(k.price_output, cur))}` : '<span class="muted">—</span>'}</td>
      <td class="hide-sm">${tok(k.tokens_used)} ток.<div class="cell-sub">${esc(money(k.cost_used, cur))}</div></td>
      <td><div class="actions"><button class="btn-ghost sm" data-key-check="${k.id}"${keyChecking.has(k.id) ? " disabled" : ""}>${keyChecking.has(k.id) ? '<span class="key-spin"></span> Проверка…' : "Проверить"}</button>
        <button class="btn-ghost sm" data-key-edit="${k.id}">Изменить</button>
        <button class="btn-ghost sm danger" data-key-del="${k.id}" data-key-name="${esc(k.name)}">Удалить</button></div></td>
    </tr>`).join("")}</tbody></table></div></div>`;
}

function buildCell(bs) {
  if (!bs.length) return '<span class="muted">—</span>';
  const now = Math.floor(Date.now() / 1000);
  return bs.map(b => {
    const [cls, mark] = b.state === "ready" ? ["s-merged", ICON.check] : b.state === "building" ? ["s-running", ICON.hammer] : ["s-failed", ICON.x];
    let text = "";
    let title = "";
    if (b.state === "building") {
      if (b.started_at_unix != null) {
        const elapsed = Math.max(0, now - b.started_at_unix);
        text = ` · <span data-bstart="${esc(b.started_at_unix)}">${esc(secs(elapsed))}</span>`;
      }
      title = b.last_line || "";
    } else if (b.state === "failed") {
      title = [b.duration_sec != null ? "сборка " + secs(b.duration_sec) : "", b.error || ""].filter(Boolean).join(" · ");
    } else {
      title = [b.tools || "", b.duration_sec != null ? "сборка " + secs(b.duration_sec) : ""].filter(Boolean).join(" · ");
    }
    return `<div class="build ${cls}" title="${esc(title)}">${mark}<span>${esc(b.worker)}${text}</span></div>`;
  }).join("");
}

function renderSandboxes(d) {
  $("nav-sandboxes").textContent = String(d.sandboxes.length);
  $("sandboxes-hint").textContent = d.sandboxes.length ? `${d.sandboxes.length} шт.` : "";
  const el = $("sandboxes-box");
  if (!d.sandboxes.length) {
    el.innerHTML = `<div class="card empty">Песочниц нет. Добавь хотя бы одну: образ агента и модели, которые в нём доступны.</div>`;
    return;
  }
  el.innerHTML = `<div class="table-wrap"><div class="table-scroll"><table>
    <thead><tr><th>Песочница</th><th class="hide-sm">Образ</th><th>Модели</th><th>Сборка</th><th></th></tr></thead>
    <tbody>${d.sandboxes.map(s => `<tr>
      <td><b>${esc(s.name)}</b>${s.enabled ? "" : ' <span class="badge s-cancelled">выкл</span>'}
        ${s.description ? `<div class="cell-sub">${esc(s.description)}</div>` : ""}
        <div class="cell-sub show-sm">${gb(s.memory_mb)} · ${s.cpus} CPU</div></td>
      <td class="hide-sm">${s.image ? `<code>${esc(s.image)}</code>` : `<span class="muted">из скрипта${s.setup_script ? "" : " (базовый)"}</span>`}
        <div class="cell-sub">${gb(s.memory_mb)} · ${s.cpus} CPU</div></td>
      <td><div class="chips">${s.models.map(m => {
        const c = d.models[m] || { keys: 0, slots: 0, busy: 0, queued: 0 };
        const cls = c.keys === 0 ? "nokey" : m === s.default_model ? "def" : "";
        const info = c.keys === 0 ? "нет ключа" : `${c.busy}/${c.slots}${c.queued ? " · ждут " + c.queued : ""}`;
        return `<span class="chip ${cls}" title="${esc(m === s.default_model ? "по умолчанию" : "")}">${esc(m)}<span class="c-meta">· ${info}</span></span>`;
      }).join("")}</div></td>
      <td>${buildCell((d.builds || []).filter(b => b.sandbox === s.name))}</td>
      <td><div class="actions"><button class="btn-ghost sm" data-sb-edit="${esc(s.name)}">Изменить</button>
        <button class="btn-ghost sm" data-sb-rebuild="${esc(s.name)}">Пересобрать</button>
        <button class="btn-ghost sm danger" data-sb-del="${esc(s.name)}">Удалить</button></div></td>
    </tr>`).join("")}</tbody></table></div></div>`;
}

function checkState(cfg, models, details) {
  if (!cfg?.enabled || !cfg.model) return `<span class="badge s-cancelled">выключено</span>`;
  const noKey = !(models?.[cfg.model]?.keys > 0);
  return `<span class="badge s-merged">включено</span>
    <span class="chip ${noKey ? "nokey" : ""}">${esc(cfg.model)}${noKey ? '<span class="c-meta">· нет ключа</span>' : ""}</span>
    ${details ? `<span class="cell-sub">${esc(details)}</span>` : ""}`;
}
function renderChecks(d) {
  const r = d.review;
  $("spec-check-state").innerHTML = checkState(d.spec_check, d.models, "");
  $("review-state").innerHTML = checkState(r, d.models,
    r ? `доработок: до ${r.max_rounds} · ${r.timeout_min} мин · ${gb(r.memory_mb)}` : "");
}

function filteredTasks(tasks = state.tasks) {
  const q = state.taskSearch.trim().toLowerCase();
  return tasks.filter(t => {
    if (state.taskFilter !== "all" && t.status !== state.taskFilter) return false;
    if (!q) return true;
    return String(t.id).includes(q.replace(/^#/, "")) ||
      (t.title || "").toLowerCase().includes(q) ||
      (t.repo || "").toLowerCase().includes(q) ||
      (t.worker || "").toLowerCase().includes(q) ||
      (t.review_worker || "").toLowerCase().includes(q);
  });
}

function renderTaskFilters(d) {
  const c = d.counts || {};
  const total = d.tasks.length;
  const items = [["all", "все", total], ...STATUSES.map(([k, l]) => [k, l, c[k] || 0])];
  $("task-filters").innerHTML = items.map(([k, l, n]) =>
    `<button class="filter ${state.taskFilter === k ? "on" : ""}" type="button" data-filter="${k}">${esc(l)}<span class="cnt">${n}</span></button>`).join("");
}

/* Live activity block of a task row; also used for a pre_review row whose
   activity comes from the running review. */
function renderTaskActivity(t) {
  const actParts = [];
  const a = t.activity || {};
  const showAct = state.showActivity && t.activity;
  if (showAct) {
    const stall = a.stalled ? `<span class="stall">⚠ ${esc(a.stalled)}</span>` : "";
    const step = a.steps ? `<span class="act-step">шаг ${esc(a.steps)}</span>` : "";
    const idle = idleSec(a, t.now);
    const idleEl = idle != null && idle > 0
      ? `<span class="act-idle muted" data-idle="${esc(idle)}" data-idle-at="${Date.now()}">${esc(secs(idle))} назад</span>` : "";
    const cmd = a.last_line ? `<span class="act-text" title="${esc(a.last_line)}">${esc(a.last_line)}</span>` : "";
    const prefix = t.status === "pre_review" ? '<span class="act-phase">пред-ревью</span>' : "";
    const lineParts = [
      prefix,
      a.phase ? `<span class="act-phase">${esc(a.phase)}</span>` : "",
      step, idleEl, stall, cmd,
    ].filter(Boolean);
    if (lineParts.length) actParts.push(`<div class="act-line">${lineParts.join('<span class="act-sep">·</span>')}</div>`);
  }
  const chips = [];
  if (t.status === "running" && t.memory_mb != null) {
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
  if (showAct) {
    const u = a.usage;
    const lastStep = a.last_step;
    if (lastStep) {
      const context = (lastStep.input_tokens || 0) + (lastStep.cache_read_tokens || 0) + (lastStep.cache_write_tokens || 0);
      chips.push(`<span class="act-chip">контекст ${esc(tok(context))}</span>`);
    }
    if (u) {
      const hit = cacheHit(u);
      if (hit !== "—") chips.push(`<span class="act-chip">кэш ${esc(hit)}</span>`);
      const reasoning = u.reasoning_tokens || 0;
      const out = (u.output_tokens || 0) + reasoning;
      chips.push(`<span class="act-chip">выход ${esc(tok(out))}${reasoning ? ` (r ${esc(tok(reasoning))})` : ""}</span>`);
    }
  }
  if (chips.length) {
    actParts.push(`<div class="act-chips" title="${esc(liveUsage(a))}">${chips.join("")}</div>`);
  }
  return actParts.length ? `<div class="act">${actParts.join("")}</div>` : "";
}

function renderTasks(d) {
  renderTaskFilters(d);
  const list = filteredTasks(d.tasks);
  const el = $("tasks-body");
  $("recent-hint").textContent = `${list.length} из ${d.tasks.length}`;
  if (!list.length) {
    el.innerHTML = `<tr><td colspan="8" class="empty">${d.tasks.length ? "Ничего не найдено" : "Задач пока нет"}</td></tr>`;
    return;
  }
  el.innerHTML = list.map(t => {
    const v = t.verify_passed === null || t.verify_passed === undefined ? '<span class="muted">—</span>'
      : t.verify_passed ? '<span class="s-merged">✓</span>' : '<span class="s-failed">✗</span>';
    const cost = t.cost_usd == null ? '<span class="muted">—</span>'
      : `${esc(money(t.cost_usd, d.currency))}<div class="cell-sub">${tok(t.tokens)} ток.</div>`;
    const pr = t.pr_url ? `<a href="${esc(t.pr_url)}" target="_blank" rel="noopener" data-stop>#${t.pr_number}</a>` : '<span class="muted">—</span>';
    const it = t.iteration > 1 ? ` <span class="tag">итерация ${t.iteration}</span>` : "";
    const reason = t.failure_reason || t.review_note ? `<div class="cell-sub">${esc(t.failure_reason || t.review_note)}</div>` : "";
    const modelParts = [];
    if (t.model) {
      let m = `<span class="model-name" title="${esc(t.model)}">${esc(t.model)}</span>`;
      if (t.status !== "queued" && t.key_name) m += ` @ ${esc(t.key_name)}`;
      modelParts.push(m);
    } else if (t.status !== "queued" && t.key_name) {
      modelParts.push(`@ ${esc(t.key_name)}`);
    }
    if (t.effort) modelParts.push(esc(t.effort));
    const modelMeta = modelParts.length ? ` · ${modelParts.join(" · ")}` : "";
    const meta = t.files != null
      ? `<div class="cell-sub">${esc(t.repo)}${modelMeta} · файлов ${t.files}${t.duration_sec != null ? " · " + Math.round(t.duration_sec / 60) + " мин" : ""}</div>`
      : `<div class="cell-sub">${esc(t.repo)}${modelMeta}</div>`;
    const act = renderTaskActivity(t);
    const worker = t.status === "pre_review" && t.review_worker ? t.review_worker : t.worker;
    return `<tr class="clickable ${selectedTaskId === t.id ? "selected" : ""}" data-task="${t.id}">
      <td class="num">#${t.id}</td>
      <td><div class="cell-title">${esc(t.title)}${it}</div>${meta}${act}${reason}</td>
      <td class="status-cell"><span class="badge s-${esc(t.status)}">${esc(LABEL[t.status] || t.status)}</span></td>
      <td class="hide-sm worker-cell">${worker ? esc(worker) : '<span class="muted">—</span>'}</td>
      <td class="hide-sm">${v}</td><td>${cost}</td><td class="hide-sm">${pr}</td>
      <td class="num" data-ago="${esc(t.updated_at)}">${ago(t.updated_at)}</td></tr>`;
  }).join("");
  scanTimes(el);
}

function renderEvents(d) {
  const ev = d.events || [];
  const list = eventsLimit ? ev : ev.slice(0, 12);
  $("events-clear").hidden = ev.length <= 12;
  $("events-clear").textContent = eventsLimit ? "Свернуть" : `Показать все (${ev.length})`;
  const el = $("events-box");
  if (!ev.length) { el.innerHTML = `<div class="empty">Пусто</div>`; return; }
  el.innerHTML = list.map(e =>
    `<div class="ev kind-${esc(e.kind)}">
      <span class="t" title="${esc(dateTime(e.at))}">${time(e.at)}</span>
      <span class="id" data-task="${e.task_id}">#${e.task_id}</span>
      <span class="m">${esc(e.message)}</span></div>`).join("");
}

/* Seconds since the last agent event, or null when unknown (never NaN).
   The API gives idle_sec and last_event_unix in unix seconds; t.now may be
   ISO or unix seconds depending on the endpoint, so normalise both. */
function idleSec(a, now) {
  if (!a) return null;
  if (typeof a.idle_sec === "number" && Number.isFinite(a.idle_sec)) return Math.max(0, a.idle_sec);
  if (typeof a.last_event_unix === "number" && Number.isFinite(a.last_event_unix)) {
    const nowSec = typeof now === "number" ? now : Date.parse(now) / 1000;
    if (Number.isFinite(nowSec)) return Math.max(0, Math.round(nowSec - a.last_event_unix));
  }
  return null;
}

/* ---------- task drawer ---------- */
const drawer = $("drawer");
function openDrawer(id, fromHash) {
  selectedTaskId = id;
  document.querySelectorAll("#tasks-body tr").forEach(tr => tr.classList.toggle("selected", Number(tr.dataset.task) === id));
  drawer.classList.add("open");
  drawer.setAttribute("aria-hidden", "false");
  $("drawer-backdrop").classList.add("open");
  drawerData = null;
  $("drawer-id").textContent = "#" + id;
  $("drawer-title").textContent = "Загрузка…";
  $("drawer-badges").innerHTML = "";
  $("drawer-body").innerHTML = `<div class="muted">Загружаем детали…</div>`;
  loadDrawer(id, false);
  if (!fromHash) setHash("#task-" + id);
}
function closeDrawer(fromHash) {
  selectedTaskId = null;
  drawer.classList.remove("open");
  drawer.setAttribute("aria-hidden", "true");
  $("drawer-backdrop").classList.remove("open");
  document.querySelectorAll("#tasks-body tr.selected").forEach(tr => tr.classList.remove("selected"));
  if (!fromHash) setHash("");
}
async function loadDrawer(id, keepScroll) {
  const seq = ++drawerSeq;
  try {
    const r = await fetch("api/tasks/" + id, { cache: "no-store" });
    if (r.status === 401) { location.href = "login"; return; }
    if (r.status === 404) { if (seq === drawerSeq) { $("drawer-title").textContent = "Задача не найдена"; $("drawer-body").innerHTML = ""; } return; }
    if (!r.ok) throw new Error(r.status + " " + r.statusText);
    const data = await r.json();
    if (seq !== drawerSeq || selectedTaskId !== id) return;
    const prevBody = $("drawer-body");
    const scrollTop = keepScroll ? prevBody.scrollTop : 0;
    const key = JSON.stringify(data);
    if (keepScroll && drawerData && drawerData._key === key) return;
    data._key = key;
    drawerData = data;
    renderDrawer(data);
    $("drawer-body").scrollTop = scrollTop;
  } catch (e) {
    if (seq === drawerSeq) toast("Не удалось загрузить задачу: " + e.message, "bad");
  }
}
$("drawer-close").addEventListener("click", () => closeDrawer());
$("drawer-backdrop").addEventListener("click", () => closeDrawer());

/* Used vs reserved memory for a task: current usage from the live activity,
   peak from the activity or the report. */
function memDetail(t) {
  const a = t.activity || {};
  const r = t.report || {};
  const used = a.memory_used_mb;
  const peak = a.memory_peak_mb ?? t.memory_peak_mb ?? r.memory_peak_mb;
  const parts = [];
  if (used != null) parts.push(`используется ${gb(used)}`);
  parts.push(`зарезервировано ${gb(t.memory_mb)}`);
  if (peak != null) parts.push(`пик ${gb(peak)}`);
  return esc(parts.join(" · "));
}

function reviewActivity(r, now) {
  const a = r.activity;
  if (!a) return "";
  const idle = idleSec(a, now);
  const line = [
    a.phase ? `<span class="act-phase">${esc(a.phase)}</span>` : "",
    `<span class="act-step">шаг ${esc(a.steps)}</span>`,
    idle != null && idle > 0 ? `<span class="act-idle muted" data-idle="${esc(idle)}" data-idle-at="${Date.now()}">${esc(secs(idle))} назад</span>` : "",
    a.last_line ? `<span class="act-text" title="${esc(a.last_line)}">${esc(a.last_line)}</span>` : "",
  ].filter(Boolean);
  const chips = [];
  const u = a.usage;
  if (u) {
    const hit = cacheHit(u);
    if (hit !== "—") chips.push(`<span class="act-chip">кэш ${esc(hit)}</span>`);
    const reasoning = u.reasoning_tokens || 0;
    const out = (u.output_tokens || 0) + reasoning;
    chips.push(`<span class="act-chip">выход ${esc(tok(out))}${reasoning ? ` (r ${esc(tok(reasoning))})` : ""}</span>`);
  }
  const used = a.memory_used_mb;
  const peak = r.memory_peak_mb ?? a.memory_peak_mb;
  if (used != null) chips.push(`<span class="act-chip act-mem">используется ${esc(gb(used))}</span>`);
  if (peak != null) chips.push(`<span class="act-chip">пик ${esc(gb(peak))}</span>`);
  const usage = liveUsage(a);
  return `<div class="act">${line.length ? `<div class="act-line">${line.join('<span class="act-sep">·</span>')}</div>` : ""}
    ${usage ? `<div class="md">${esc(usage)}</div>` : ""}
    ${chips.length ? `<div class="act-chips">${chips.join("")}</div>` : ""}</div>`;
}

function ciHtml(ci) {
  const labels = { success: "✓ успешно", failure: "✗ упало", pending: "… идёт", none: "нет проверок", unknown: "неизвестно" };
  let html = esc(labels[ci.overall] || ci.overall);
  if (ci.overall === "unknown" && ci.hint) html += ` (${esc(ci.hint)})`;
  const shown = (ci.checks || []).filter(c => c.state === "failure" || c.state === "pending");
  if (shown.length) {
    html += `<div style="margin-top:4px;font-size:12px">` + shown.map(c => {
      const mark = c.state === "failure" ? "✗" : "…";
      const name = esc(c.name);
      const link = c.url ? `<a href="${esc(c.url)}" target="_blank" rel="noopener">${name}</a>` : name;
      return `<div>${mark} ${link}</div>`;
    }).join("") + `</div>`;
  }
  return html;
}

function renderDrawer(t) {
  $("drawer-id").textContent = `#${t.id} · ${t.repo}`;
  $("drawer-title").textContent = t.title;
  $("drawer-badges").innerHTML = `
    <span class="badge s-${esc(t.status)}">${esc(LABEL[t.status] || t.status)}</span>
    ${t.iteration > 1 ? `<span class="tag">итерация ${t.iteration}</span>` : ""}
    <span class="tag">попытка ${t.attempt}</span>
    ${t.pr_url ? `<a class="badge s-running" href="${esc(t.pr_url)}" target="_blank" rel="noopener">PR #${t.pr_number} ${ICON.external}</a>` : ""}`;

  const cur = state.currency;
  const u = t.usage || {};
  const r = t.report;
  const kv = (k, v) => `<div class="kv"><div class="k">${esc(k)}</div><div class="v">${v}</div></div>`;
  const modelBits = [];
  if (t.model) modelBits.push(esc(t.model));
  if (t.key_name) modelBits.push("@ " + esc(t.key_name));
  if (t.effort) modelBits.push(esc(t.effort));
  const modelValue = modelBits.length ? modelBits.join(" · ") : '<span class="muted">—</span>';
  let html = "";

  if (t.failure_reason) {
    html += `<div class="card pad err" style="border-color:rgba(255,69,58,.4)">${ICON.alert} ${esc(t.failure_reason)}</div>`;
  }
  if (t.review_note) html += `<div class="card pad">${esc(t.review_note)}</div>`;
  const qs = Array.isArray(t.questions) ? t.questions : [];
  const q = qs.length ? qs[qs.length - 1] : null;
  if (q) {
    html += `<div class="card pad"><div class="k muted" style="font-size:11px;text-transform:uppercase;letter-spacing:.07em">Вопрос агента (итерация ${esc(q.iteration)})</div>
      <div class="md" style="margin-top:6px">${esc(q.question)}</div>
      ${q.answer ? `<div style="margin-top:8px"><strong>Ответ${q.answered_by ? ` (${esc(q.answered_by)})` : ""}:</strong> ${esc(q.answer)}</div>` : ""}</div>`;
  }

  html += `<div class="d-actions">
    ${t.pr_url ? `<a class="btn sm" href="${esc(t.pr_url)}" target="_blank" rel="noopener">Открыть PR #${t.pr_number}</a>` : ""}
    ${["queued", "running", "pre_review", "review", "failed", "needs_input"].includes(t.status) ? `<button class="btn-danger sm" id="cancel-task" type="button">Отменить задачу</button>` : ""}
  </div>`;

  html += `<div class="d-meta">
    ${kv("Репозиторий", esc(t.repo))}
    ${kv("Ветка", `<span class="mono">${esc(t.branch)}</span> → <span class="mono">${esc(t.base_branch)}</span>`)}
    ${kv("Воркер", t.worker ? esc(t.worker) : '<span class="muted">—</span>')}
    ${kv("Песочница", t.sandbox ? esc(t.sandbox) : '<span class="muted">—</span>')}
    ${kv("Модель", modelValue)}
    ${kv("Затраты", u.runs ? `${esc(money(u.cost_usd, cur))} · ${esc(usageSplit(u))} · прогонов ${esc(u.runs)}` : '<span class="muted">—</span>')}
    ${t.memory_mb != null ? kv("Память", memDetail(t)) : ""}
    ${kv("Создана", `<span data-ago="${esc(t.created_at)}"></span>`)}
    ${kv("Обновлена", `<span data-ago="${esc(t.updated_at)}"></span>`)}
    ${t.started_at ? kv("Начата", esc(dateTime(t.started_at))) : ""}
    ${t.finished_at ? kv("Завершена", esc(dateTime(t.finished_at))) : ""}
    ${t.head_sha ? kv("Head", `<span class="mono">${esc(t.head_sha.slice(0, 12))}</span>`) : ""}
    ${t.ci ? kv("CI", ciHtml(t.ci)) : ""}
    ${t.merge_sha ? kv("Merge", `<span class="mono">${esc(t.merge_sha.slice(0, 12))}</span>`) : ""}
  </div>`;

  if (t.activity) {
    const a = t.activity;
    html += `<div class="d-block">
      <div class="d-bhead"><span class="live-dot pulsing"></span>Живая активность<span class="grow"></span>
        <span class="muted">шаг ${esc(a.steps)} · ${esc(tok(a.tokens))} ток.</span></div>
      <div class="d-bbody d-live">
        ${liveUsage(a) ? `<div class="md">${esc(liveUsage(a))}</div>` : ""}
        <div class="phase"><span class="badge s-running">${esc(a.phase)}</span>
          ${idleSec(a, t.now) != null ? `<span class="muted" data-idle="${esc(idleSec(a, t.now))}" data-idle-at="${Date.now()}">событие ${esc(secs(idleSec(a, t.now)))} назад</span>` : ""}
          ${a.stalled ? `<span class="warn">⚠ ${esc(a.stalled)}</span>` : ""}</div>
        ${a.last_line ? `<div class="md">${esc(a.last_line)}</div>` : ""}
        ${(a.tail && a.tail.length) ? `<pre class="tail">${esc(a.tail.join("\n"))}</pre>` : '<div class="muted">Лог пока пуст</div>'}
      </div></div>`;
  }

  if (r) {
    const v = r.verify;
    html += `<div class="d-block">
      <div class="d-bhead">Отчёт агента${r.worker ? ` · ${esc(r.worker)}` : ""}<span class="grow"></span>
        ${r.memory_peak_mb != null ? `<span class="tag" title="пик памяти контейнера агента">пик ${gb(r.memory_peak_mb)}</span>` : ""}
        ${r.outcome ? `<span class="tag">${esc(r.outcome)}</span>` : ""}
        ${r.duration_sec != null ? `<span class="muted">${Math.round(r.duration_sec)} с</span>` : ""}</div>
      <div class="d-bbody">
        ${r.agent_summary && r.agent_summary.trim()
          ? `<div class="md">${esc(r.agent_summary.trim())}</div>`
          : '<div class="muted">Агент не оставил отчёт</div>'}
        ${r.error ? `<div class="err" style="margin-top:8px">${esc(r.error)}</div>` : ""}
        ${r.agent_log_tail && r.agent_log_tail.trim() ? `<details style="margin-top:10px"><summary class="muted" style="cursor:pointer;font-size:12px">Хвост лога агента</summary><pre class="tail" style="margin-top:6px">${esc(r.agent_log_tail)}</pre></details>` : ""}
      </div></div>`;
    if (r.token_stats) {
      const ts = r.token_stats;
      const kt = n => { n = n || 0; return n >= 1e6 ? (n / 1e6).toFixed(1) + "M" : n >= 1e4 ? Math.round(n / 1e3) + "k" : n >= 1e3 ? (n / 1e3).toFixed(1) + "k" : String(n); };
      const calls = (ts.top_calls || []).slice(0, 5).map(c => `<li><code>${esc(c.label ? c.tool + " " + c.label : c.tool)}</code> — ${esc(kt(c.est_tokens))} ток. × ${esc(c.carried_steps)} шагов ≈ ${esc(kt(c.est_paid_tokens))} ток.</li>`).join("");
      const tools = (ts.by_tool || []).map(t => `${esc(t.tool)}: ${esc(t.calls)} выз., ${esc(kt(t.chars))} симв., ≈ ${esc(kt(t.est_paid_tokens))} ток.`).join("; ");
      const rereads = (ts.rereads || []).map(f => `<code>${esc(f.path)}</code> ×${esc(f.count)}${f.partial ? " (частями)" : ""}`).join(", ");
      html += `<div class="d-block"><div class="d-bbody">
        <details><summary class="muted" style="cursor:pointer;font-size:12px">Куда ушли токены</summary>
          <div style="margin-top:6px;font-size:12px">Шагов ${esc(ts.steps)} · база ${esc(kt(ts.base_context))} · в среднем ${esc(kt(ts.avg_context))} · макс ${esc(kt(ts.max_context))}</div>
          ${calls ? `<ul style="margin:6px 0;padding-left:18px">${calls}</ul>` : ""}
          ${tools ? `<div class="muted" style="margin-top:4px">По инструментам: ${tools}</div>` : ""}
          ${rereads ? `<div class="muted" style="margin-top:4px">Перечитывания: ${rereads}</div>` : ""}
        </details></div></div>`;
    }
    if (v) {
      const mark = v.passed ? '<span class="badge s-merged">✓ пройдена</span>' : v.timed_out ? '<span class="badge s-review">⏱ таймаут</span>' : '<span class="badge s-failed">✗ не пройдена</span>';
      html += `<div class="d-block">
        <div class="d-bhead">Проверка<span class="grow"></span>${mark}</div>
        <div class="d-bbody">
          <div class="verify-head"><code class="verify-cmd">${esc(v.command)}</code>
            ${v.exit_code != null ? `<span class="tag">код ${v.exit_code}</span>` : ""}
            <button class="copy-btn" type="button" data-copy-verify>${ICON.copy} копировать</button></div>
          ${v.output_tail && v.output_tail.trim() ? `<pre>${esc(v.output_tail)}</pre>` : '<div class="muted">Вывода нет</div>'}
        </div></div>`;
    }
    if (r.files && r.files.length) {
      html += `<div class="d-block">
        <div class="d-bhead">Изменённые файлы · ${r.files.length}<span class="grow"></span>
          ${r.diff_truncated ? '<span class="tag">дифф обрезан</span>' : ""}</div>
        <div class="d-bbody file-list">${r.files.map(f => `<div class="file-row">
          <span class="p">${esc(f.path)}</span>
          ${f.added != null ? `<span class="add">+${f.added}</span>` : ""}${f.removed != null ? `<span class="del">−${f.removed}</span>` : ""}
          ${f.added == null && f.removed == null ? '<span class="muted">binary</span>' : ""}</div>`).join("")}</div></div>`;
    }
  }

  if (t.spec && (t.iteration === 1 || !r)) {
    html += `<div class="d-block"><div class="d-bhead">Постановка</div>
      <div class="d-bbody"><div class="md">${esc(t.spec.trim())}</div>
      ${(t.acceptance && t.acceptance.length) ? `<div style="margin-top:10px"><div class="k muted" style="font-size:11px;text-transform:uppercase;letter-spacing:.07em">Критерии приёмки</div>
        <ul style="margin:6px 0 0;padding-left:18px">${t.acceptance.map(a => `<li>${esc(a)}</li>`).join("")}</ul></div>` : ""}
      ${t.verify_cmd ? `<div class="cell-sub" style="margin-top:8px">Проверка: <code>${esc(t.verify_cmd)}</code></div>` : ""}
      </div></div>`;
  }

  if (t.reviews?.length) {
    html += `<div class="d-block"><div class="d-bhead">Пред-ревью</div><div class="d-bbody">${t.reviews.map(r => {
      const isAnswer = r.kind === "answer";
      const label = isAnswer ? "ответ на вопрос" : (r.verdict || r.status);
      const text = isAnswer
        ? (r.answer ? (r.answer.answered ? r.answer.answer : r.answer.reason) : (r.summary || ""))
        : (r.summary || "");
      const findings = isAnswer ? "" : r.findings.map(f => `<div class="md">
        <strong>${esc(f.severity)} · ${esc(f.file)}:${esc(f.line)}</strong> — ${esc(f.issue)}<br>Исправление: ${esc(f.fix)}</div>`).join("");
      return `<div class="fb-item">
      <strong>Итерация ${esc(r.iteration)} · ${esc(label)}${r.worker ? ` · ${esc(r.worker)}` : ""}${r.model ? ` · ${esc(r.model)}` : ""}${r.key_name ? `${r.model ? " @" : " · ключ"} ${esc(r.key_name)}` : ""}</strong>
      ${reviewActivity(r, t.now)}
      <div class="md">${esc(text)}</div>${findings}
      </div>`;
    }).join("")}</div></div>`;
  }
  if (t.feedback && t.feedback.length) {
    html += `<div class="d-block"><div class="d-bhead">Замечания ревью · ${t.feedback.length}</div>
      <div class="d-bbody">${t.feedback.map(f => `<div class="fb-item">
        <div class="fb-iter">после итерации ${f.iteration} · ${esc(dateTime(f.created_at))}</div>
        <div class="md">${esc(f.feedback.trim())}</div></div>`).join("")}</div></div>`;
  }

  if (t.events && t.events.length) {
    html += `<div class="d-block"><div class="d-bhead">События · ${t.events.length}</div>
      <div class="d-bbody d-events">${t.events.map(e => `<div class="d-ev k-${esc(e.kind)}">
        <span class="t" title="${esc(dateTime(e.at))}">${time(e.at)}</span><span class="d"></span>
        <span class="m">${esc(e.message)}</span></div>`).join("")}</div></div>`;
  }

  $("drawer-body").innerHTML = html;
  scanTimes($("drawer-body"));
  const cancel = $("cancel-task");
  if (cancel) cancel.addEventListener("click", async () => {
    if (!confirm(`Отменить задачу #${t.id} «${t.title}»? Агент будет остановлен, PR закроется.`)) return;
    const ok = await send("POST", `api/tasks/${t.id}/cancel`, null, null, `Задача #${t.id} отменена`);
    if (ok) loadDrawer(t.id, true);
  });
}

/* ---------- overview ---------- */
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
    tasks: [d.tasks, cur, state.taskFilter, state.taskSearch, state.showActivity, selectedTaskId],
    events: [d.events, eventsLimit],
    summary: [d.workers, d.usage, cur],
  };
  for (const [name, val] of Object.entries(sections)) {
    const k = JSON.stringify(val);
    if (render._k[name] === k) continue;
    render._k[name] = k;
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
  lastOverview = d;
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
    lastOverview = d;
    render(d);
    upd.textContent = "обновлено " + new Date().toLocaleTimeString("ru-RU");
    upd.className = "upd";
    liveDot.classList.remove("off");
    $("live-text").textContent = "онлайн";
    $("pulse").classList.remove("bad");
    $("pulse-dot").style.background = "var(--ok)";
    $("pulse-text").textContent = "связь есть · " + new Date().toLocaleTimeString("ru-RU", { hour: "2-digit", minute: "2-digit", second: "2-digit" });
    // live refresh of the open drawer
    if (selectedTaskId != null) loadDrawer(selectedTaskId, true);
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

/* ---------- interactions (delegated) ---------- */
document.addEventListener("click", e => {
  if (e.target.closest("[data-stop]")) return;
  const filter = e.target.closest("[data-filter]");
  if (filter) {
    state.taskFilter = filter.dataset.filter;
    localStorage.setItem("ac-filter", state.taskFilter);
    if (lastOverview) render(lastOverview);
    if (filter.dataset.filter !== "all") document.getElementById("recent").scrollIntoView({ behavior: "smooth", block: "start" });
    return;
  }
  const keyCheck = e.target.closest("[data-key-check]");
  if (keyCheck) { checkKey(Number(keyCheck.dataset.keyCheck)); return; }
  const keyEdit = e.target.closest("[data-key-edit]");
  if (keyEdit) { editKey(Number(keyEdit.dataset.keyEdit)); return; }
  const keyDel = e.target.closest("[data-key-del]");
  if (keyDel) { removeKey(Number(keyDel.dataset.keyDel), keyDel.dataset.keyName); return; }
  const sbEdit = e.target.closest("[data-sb-edit]");
  if (sbEdit) { editSandbox(sbEdit.dataset.sbEdit); return; }
  const sbRebuild = e.target.closest("[data-sb-rebuild]");
  if (sbRebuild) { rebuildSandbox(sbRebuild.dataset.sbRebuild); return; }
  const sbDel = e.target.closest("[data-sb-del]");
  if (sbDel) { removeSandbox(sbDel.dataset.sbDel); return; }
  const row = e.target.closest("tr[data-task], .ev .id[data-task]");
  if (row) { openDrawer(Number(row.dataset.task)); return; }
});
document.addEventListener("keydown", e => {
  const row = e.target.closest && e.target.closest("tr[data-task], [data-filter]");
  if (row && (e.key === "Enter" || e.key === " ")) { e.preventDefault(); row.click(); }
});
$("task-search").addEventListener("input", e => {
  state.taskSearch = e.target.value;
  if (lastOverview) { renderTasks(lastOverview); }
});
$("task-search").value = state.taskSearch;
$("toggle-activity").addEventListener("click", () => {
  state.showActivity = !state.showActivity;
  $("toggle-activity").style.borderColor = state.showActivity ? "var(--info)" : "";
  if (lastOverview) renderTasks(lastOverview);
});
$("events-clear").addEventListener("click", () => {
  eventsLimit = !eventsLimit;
  if (lastOverview) renderEvents(lastOverview);
});
$("refresh-btn").addEventListener("click", () => { $("refresh-btn").querySelector("svg").classList.add("spin"); tick().finally(() => setTimeout(() => $("refresh-btn").querySelector("svg").classList.remove("spin"), 500)); });

/* keyboard shortcuts */
document.addEventListener("keydown", e => {
  const tag = (e.target.tagName || "").toLowerCase();
  const typing = tag === "input" || tag === "textarea" || tag === "select" || e.target.isContentEditable;
  if (e.key === "Escape") {
    if (drawer.classList.contains("open")) closeDrawer();
    if ($("side").classList.contains("open")) toggleSide(false);
    return;
  }
  if (e.key === "/" && !typing) { e.preventDefault(); $("task-search").focus(); $("task-search").select(); return; }
  if (e.key === "r" && !typing && !e.metaKey && !e.ctrlKey) { e.preventDefault(); $("refresh-btn").click(); return; }
  if (e.key === "?" && !typing) { e.preventDefault(); toast("Горячие клавиши: / — поиск · r — обновить · Esc — закрыть · 1–6 — фильтр статуса"); return; }
  if (!typing && /^[1-6]$/.test(e.key) && !e.metaKey && !e.ctrlKey) {
    const s = STATUSES[Number(e.key) - 1];
    if (s) { state.taskFilter = state.taskFilter === s[0] ? "all" : s[0]; localStorage.setItem("ac-filter", state.taskFilter); if (lastOverview) render(lastOverview); }
  }
});

/* open task from hash (initial load, links, back/forward) */
let syncingHash = false;
function setHash(hash) {
  syncingHash = true;
  history.replaceState(null, "", hash ? hash : location.pathname + location.search);
  setTimeout(() => { syncingHash = false; }, 0);
}
function openFromHash() {
  const m = location.hash.match(/^#task-(\d+)$/);
  if (m) {
    const id = Number(m[1]);
    if (selectedTaskId !== id) openDrawer(id, true);
  } else if (selectedTaskId != null && drawer.classList.contains("open")) {
    closeDrawer(true);
  }
}
window.addEventListener("hashchange", () => { if (!syncingHash) openFromHash(); });

/* boot */
$("toggle-activity").style.borderColor = state.showActivity ? "var(--info)" : "";
render._k = {};
tick();
setInterval(tick, 5000);
openFromHash();
