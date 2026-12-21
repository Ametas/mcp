import { $, esc, tok, money, ICON } from "./core.mjs";
import { morph } from "./morph.mjs";
import { countTo, withTransition } from "./motion.mjs";

export const PERIODS = [
  ["today", "Сегодня"],
  ["week", "7 дней"],
  ["total", "Всего"],
];
const PERIOD_KEYS = new Set(PERIODS.map(([k]) => k));
const PERIOD_STORE = "ac-usage-period";
const METRIC_STORE = "ac-usage-metric";

export function readPeriod() {
  try {
    const v = localStorage.getItem(PERIOD_STORE);
    if (PERIOD_KEYS.has(v)) return v;
  } catch (_) {}
  return "week";
}

export function readMetric() {
  try {
    return localStorage.getItem(METRIC_STORE) === "tokens" ? "tokens" : "money";
  } catch (_) {
    return "money";
  }
}

/* ---------- pure helpers ---------- */

const round1 = n => Math.round(n * 1e6) / 1e6;

/* Three round ticks from zero: [0, step, 2*step]. When step is not round on
   its own, it is the three values 0, mid and max that are round. */
export function niceTicks(max) {
  const m = Number(max) > 0 ? Number(max) : 0;
  if (m === 0) return [0, 1, 2];
  const raw = m / 2;
  const pow = Math.pow(10, Math.floor(Math.log10(raw)));
  const frac = raw / pow;
  const nice = frac <= 1 ? 1 : frac <= 2 ? 2 : frac <= 2.5 ? 2.5 : frac <= 5 ? 5 : 10;
  const step = round1(nice * pow);
  return [0, round1(step), round1(step * 2)];
}

function roleOf(model) {
  return typeof model === "string" && model.startsWith("cluster/") ? "агент" : "ревьюер";
}

function sumTokens(g) {
  return (Number(g.input_tokens) || 0) + (Number(g.cache_read_tokens) || 0)
    + (Number(g.cache_write_tokens) || 0) + (Number(g.output_tokens) || 0)
    + (Number(g.reasoning_tokens) || 0);
}

function hitPercent(g) {
  const context = (Number(g.input_tokens) || 0) + (Number(g.cache_read_tokens) || 0)
    + (Number(g.cache_write_tokens) || 0);
  return context > 0 ? (Number(g.cache_read_tokens) || 0) * 100 / context : null;
}

function hitText(pct) {
  return pct == null ? "—" : Math.round(pct) + "%";
}

/* Rows of the model table: the `cluster/` prefix is dropped and becomes the
   "агент" role tag; anything else is a "ревьюер". Sorted by cost, then by
   tokens. `share` is a fraction of the period total (0 when nothing was spent). */
export function modelRows(groups, total = 0) {
  const list = Array.isArray(groups) ? groups : [];
  const totalCost = Number(total) > 0
    ? Number(total)
    : list.reduce((a, g) => a + (Number(g && g.cost_usd) || 0), 0);
  return list
    .filter(g => g && typeof g === "object")
    .map(g => {
      const cost = Number(g.cost_usd) || 0;
      const tokens = sumTokens(g);
      const raw = typeof g.model === "string" ? g.model : "";
      const model = raw.replace(/^cluster\//, "") || "модель не указана";
      const hit = g.cache_hit_percent;
      return {
        key: `${g.key_name || ""}\u0000${g.model || ""}`,
        keyName: g.key_name || "без ключа",
        model,
        role: roleOf(raw),
        runs: Number(g.runs) || 0,
        input_tokens: Number(g.input_tokens) || 0,
        cache_read_tokens: Number(g.cache_read_tokens) || 0,
        cache_write_tokens: Number(g.cache_write_tokens) || 0,
        output_tokens: Number(g.output_tokens) || 0,
        reasoning_tokens: Number(g.reasoning_tokens) || 0,
        tokens,
        cost_usd: cost,
        share: totalCost > 0 ? cost / totalCost : 0,
        cache_hit_percent: typeof hit === "number" && Number.isFinite(hit) ? hit : hitPercent(g),
      };
    })
    .sort((a, b) => b.cost_usd - a.cost_usd || b.tokens - a.tokens
      || a.keyName.localeCompare(b.keyName) || a.model.localeCompare(b.model));
}

/* ---------- chart ---------- */

const CHART = { h: 220, left: 52, right: 4, top: 10, bottom: 26 };
const WEEKDAY = ["вс", "пн", "вт", "ср", "чт", "пт", "сб"];

export function dayValue(day, metric) {
  return metric === "tokens" ? Number(day.tokens) || 0 : Number(day.cost_usd) || 0;
}

function weekday(iso) {
  const d = new Date(String(iso || "") + "T00:00:00Z");
  return Number.isNaN(d.getTime()) ? "" : WEEKDAY[d.getUTCDay()];
}

/* Coordinates are real pixels for a chart `width` px wide, so text keeps its size. */
export function chartModel(days, metric, width = 640) {
  const values = days.map(day => dayValue(day, metric));
  const max = values.reduce((a, v) => Math.max(a, v), 0);
  const ticks = niceTicks(max);
  const top = ticks[ticks.length - 1];
  const plot = {
    x: CHART.left,
    y: CHART.top,
    w: Math.max(120, width - CHART.left - CHART.right),
    h: CHART.h - CHART.top - CHART.bottom,
  };
  const count = Math.max(1, days.length);
  const slot = plot.w / count;
  const barW = Math.max(6, Math.min(44, slot * 0.6));
  const bars = days.map((day, i) => {
    const v = values[i];
    const h = top > 0 ? Math.max(0, Math.min(1, v / top)) * plot.h : 0;
    const cx = plot.x + slot * i + slot / 2;
    return {
      day: day.day,
      label: String(day.day || "").slice(8, 10) + "." + String(day.day || "").slice(5, 7),
      weekday: weekday(day.day),
      value: v,
      cost: Number(day.cost_usd) || 0,
      tokens: Number(day.tokens) || 0,
      runs: Number(day.runs) || 0,
      cx,
      y: plot.y + plot.h - h,
      w: barW,
      h,
      today: i === days.length - 1,
    };
  });
  return { max, hasData: max > 0, ticks, top, plot, slot, bars };
}

/* Day labels thin out on narrow screens: every bar from 560 px, every 2nd from
   400 px, every 4th below. The last bar always has a label. */
export function labelEvery(width) {
  if (width >= 560) return 1;
  if (width >= 400) return 2;
  return 4;
}

function tickLabel(v, metric, currency) {
  return metric === "tokens" ? tok(Math.round(v)).replace(/\.0(?=\D|$)/, "") : money(v, currency).replace(/[.,]00(?=\D|$)/, "");
}

function barPath(b, base, r) {
  const rr = Math.max(0, Math.min(r, b.w / 2, b.h));
  const x = b.cx - b.w / 2;
  const y = base - b.h;
  return `M${x.toFixed(1)},${base.toFixed(1)} V${(y + rr).toFixed(1)} Q${x.toFixed(1)},${y.toFixed(1)} ${(x + rr).toFixed(1)},${y.toFixed(1)} ` +
    `H${(x + b.w - rr).toFixed(1)} Q${(x + b.w).toFixed(1)},${y.toFixed(1)} ${(x + b.w).toFixed(1)},${(y + rr).toFixed(1)} V${base.toFixed(1)} Z`;
}

export function tooltipText(b, currency) {
  return `${b.day} (${b.weekday}) · ${money(b.cost, currency)} · ${tok(b.tokens)} ток. · прогонов ${b.runs}`;
}

function chartSvg(days, metric, currency, width) {
  const cm = chartModel(days, metric, width);
  if (!cm.hasData) return "";
  const { plot, top, bars, ticks, slot } = cm;
  const base = plot.y + plot.h;
  const step = labelEvery(width);
  const grid = ticks.map((t, i) => {
    const y = top > 0 ? base - (t / top) * plot.h : base;
    return `<g class="chart-grid" data-key="tick-${i}">
      <line x1="${plot.x}" y1="${y.toFixed(1)}" x2="${(plot.x + plot.w).toFixed(1)}" y2="${y.toFixed(1)}"></line>
      <text class="chart-tick" x="${plot.x - 6}" y="${(y + 4).toFixed(1)}" text-anchor="end">${esc(tickLabel(t, metric, currency))}</text>
    </g>`;
  }).join("");
  const cols = bars.map((b, i) => {
    const showLabel = (bars.length - 1 - i) % step === 0;
    const tip = tooltipText(b, currency);
    const d = b.h > 0 ? barPath(b, base, 5) : "";
    return `<g class="chart-col${b.today ? " today" : ""}" data-key="${esc("day-" + b.day)}" tabindex="0" role="img"
        aria-label="${esc(tip)}" data-tip="${esc(tip)}">
      <rect class="chart-hit" x="${(b.cx - slot / 2).toFixed(1)}" y="${plot.y}" width="${slot.toFixed(1)}" height="${plot.h}"></rect>
      ${d ? `<path class="chart-bar" d="${d}"></path>` : ""}
      ${showLabel ? `<text class="chart-label" x="${b.cx.toFixed(1)}" y="${CHART.h - 8}" text-anchor="middle">${esc(b.label)}</text>` : ""}
    </g>`;
  }).join("");
  return `<svg class="chart-svg" width="${width}" height="${CHART.h}" viewBox="0 0 ${width} ${CHART.h}" role="group" aria-label="Расход по дням за 14 дней">
    ${grid}
    <line class="chart-base" x1="${plot.x}" y1="${base}" x2="${plot.x + plot.w}" y2="${base}"></line>
    ${cols}
  </svg>`;
}

function daysTable(days, currency) {
  const rows = days.map(d => `<tr data-key="${esc("day-" + d.day)}">
    <td>${esc(d.day)}</td>
    <td class="num">${esc(money(Number(d.cost_usd) || 0, currency))}</td>
    <td class="num">${esc(tok(Number(d.tokens) || 0))}</td>
    <td class="num">${esc(Number(d.runs) || 0)}</td></tr>`).join("");
  return `<table class="table days-table">
    <caption>Расход по дням за 14 дней (UTC)</caption>
    <thead><tr><th>День</th><th class="num">Стоимость</th><th class="num">Токены</th><th class="num">Прогоны</th></tr></thead>
    <tbody>${rows}</tbody></table>`;
}

function chartBlockHtml(u, currency, metric, width) {
  const days = Array.isArray(u && u.days) ? u.days : [];
  const cm = chartModel(days, metric);
  if (!cm.hasData) {
    return `<div class="empty-state" data-key="chart-empty">${ICON.clock}
        <p>За последние 14 дней прогонов не было. Расход появится здесь, когда агенты начнут работу.</p></div>
      <div class="sr-only" data-key="days-table">${daysTable(days, currency)}</div>`;
  }
  return `<div class="chart-wrap" data-key="chart-wrap">
      ${chartSvg(days, metric, currency, width)}
      <div class="chart-tip" role="tooltip" hidden></div>
    </div>
    <div class="sr-only" data-key="days-table">${daysTable(days, currency)}</div>`;
}

/* ---------- model table ---------- */

function shareBar(row) {
  const pct = Math.max(0, Math.min(100, row.share * 100));
  return `<div class="share">
    <span class="share-track"><i style="transform:scaleX(${(pct / 100).toFixed(4)})"></i></span>
    <span class="share-num">${esc(pct.toFixed(pct >= 10 ? 0 : 1))}%</span>
  </div>`;
}

function modelBlockHtml(u, currency, period) {
  const p = (u && u[period]) || { cost_usd: 0, tokens: 0, runs: 0, groups: [] };
  const rows = modelRows(p.groups || [], Number(p.cost_usd) || 0);
  if (!rows.length) {
    return `<div class="empty-state" data-key="models-empty">${ICON.hammer}
      <p>За выбранный период прогонов не было.</p></div>`;
  }
  const body = rows.map(r => `<tr class="model-row" data-key="${esc("model-" + r.key)}" tabindex="0" aria-expanded="false">
      <td data-label="Модель и ключ">
        <div><div class="model-name"><span class="model-text">${esc(r.model)}</span> <span class="tag">${esc(r.role)}</span></div>
          <div class="cell-sub">${esc(r.keyName)}</div></div></td>
      <td data-label="Доля" class="share-cell">${shareBar(r)}</td>
      <td data-label="Прогоны" class="num">${esc(r.runs)}</td>
      <td data-label="Вход" class="num">${esc(tok(r.input_tokens))}</td>
      <td data-label="Из кэша" class="num"><span>${esc(tok(r.cache_read_tokens))} <span class="muted">(${esc(hitText(r.cache_hit_percent))})</span></span></td>
      <td data-label="Выход" class="num">${esc(tok(r.output_tokens + r.reasoning_tokens))}</td>
      <td data-label="Стоимость" class="num">${esc(money(r.cost_usd, currency))}</td>
    </tr>
    <tr class="model-detail" data-key="${esc("model-detail-" + r.key)}" hidden>
      <td colspan="7">
        <div class="model-detail-grid">
          <span><b>Запись в кэш:</b> ${esc(tok(r.cache_write_tokens))}</span>
          <span><b>Reasoning:</b> ${esc(tok(r.reasoning_tokens))}</span>
          <span><b>Токенов всего:</b> ${esc(tok(r.tokens))}</span>
          <span><b>Кэш-хит:</b> ${esc(hitText(r.cache_hit_percent))}</span>
        </div>
      </td>
    </tr>`).join("");
  const totalCost = Number(p.cost_usd) || 0;
  const totalTokens = Number(p.tokens) || 0;
  return `<table class="table model-table">
    <thead><tr><th>Модель и ключ</th><th>Доля</th><th class="num">Прогоны</th><th class="num">Вход</th>
      <th class="num">Из кэша</th><th class="num">Выход</th><th class="num">Стоимость</th></tr></thead>
    <tbody>${body}
      <tr class="usage-total" data-key="model-total">
        <td data-label="Итого"><b>Итого</b><div class="cell-sub">${esc(tok(totalTokens))} ток.</div></td>
        <td data-label="Доля"></td>
        <td data-label="Прогоны" class="num">${esc(Number(p.runs) || 0)}</td>
        <td data-label="Вход" class="num">${esc(tok(p.input_tokens || 0))}</td>
        <td data-label="Из кэша" class="num"><span>${esc(tok(p.cache_read_tokens || 0))} <span class="muted">(${esc(hitText(hitPercent(p)))})</span></span></td>
        <td data-label="Выход" class="num">${esc(tok((p.output_tokens || 0) + (p.reasoning_tokens || 0)))}</td>
        <td data-label="Стоимость" class="num">${esc(money(totalCost, currency))}</td>
      </tr>
    </tbody>
  </table>`;
}

/* ---------- view ---------- */

function periodOf(u, key) {
  return (u && u[key]) || { cost_usd: 0, tokens: 0, runs: 0, groups: [] };
}

function tilesHtml(u, currency, period) {
  return `<div class="segmented usage-period" role="radiogroup" aria-label="Период">${PERIODS.map(([k, label]) => {
    const p = periodOf(u, k);
    return `<label data-key="${esc(k)}">
      <input type="radio" name="usage-period" value="${esc(k)}" ${k === period ? "checked" : ""}>
      <span class="tile-label">${esc(label)}</span>
      <span class="tile-cost" data-cost="${esc(Number(p.cost_usd) || 0)}">${esc(money(Number(p.cost_usd) || 0, currency))}</span>
      <span class="tile-sub">${esc(tok(Number(p.tokens) || 0))} ток. · прогонов ${esc(Number(p.runs) || 0)}</span>
    </label>`;
  }).join("")}</div>`;
}

function metricToggleHtml(metric) {
  return `<div class="segmented chart-metric" role="radiogroup" aria-label="Показатель">
    <label data-key="money"><input type="radio" name="usage-metric" value="money" ${metric === "money" ? "checked" : ""}>Деньги</label>
    <label data-key="tokens"><input type="radio" name="usage-metric" value="tokens" ${metric === "tokens" ? "checked" : ""}>Токены</label>
  </div>`;
}

function viewHtml(d) {
  const u = d.usage || {};
  const cur = d.currency || "$";
  const period = metrics.period;
  const periodLabel = (PERIODS.find(([k]) => k === period) || PERIODS[1])[1].toLowerCase();
  return `
    <section class="sec" id="usage-period-sec">
      <div class="sec-head">
        <h2>Период</h2>
        <span class="hint">плитка выбирает период таблицы</span>
      </div>
      ${tilesHtml(u, cur, period)}
    </section>
    <section class="sec" id="usage-chart-sec">
      <div class="sec-head">
        <h2>По дням</h2>
        <span class="hint">14 дней, UTC</span>
        <span class="grow"></span>
        ${metricToggleHtml(metrics.metric)}
      </div>
      <div class="card usage-chart" id="usage-chart">
        ${chartBlockHtml(u, cur, metrics.metric, metrics.width)}
      </div>
    </section>
    <section class="sec" id="usage-models-sec">
      <div class="sec-head">
        <h2>По моделям</h2>
        <span class="hint">${esc((period === "total" ? "за всё время" : "за " + periodLabel) + " (UTC)")}</span>
      </div>
      <div class="table-wrap usage-models" id="usage-models">
        ${modelBlockHtml(u, cur, period)}
      </div>
    </section>`;
}

const metrics = { period: readPeriod(), metric: readMetric(), width: 640, data: null };
const openRows = new Set();

function modelKeyOfRow(tr) {
  return (tr.getAttribute("data-key") || "").replace(/^model-/, "");
}

function syncModels(root) {
  root.querySelectorAll(".model-table tr.model-row").forEach(tr => {
    const expanded = openRows.has(modelKeyOfRow(tr));
    tr.setAttribute("aria-expanded", expanded ? "true" : "false");
    tr.classList.toggle("open", expanded);
    const detail = tr.nextElementSibling;
    if (detail && detail.classList.contains("model-detail")) detail.hidden = !expanded;
  });
}

function toggleRow(tr) {
  const key = modelKeyOfRow(tr);
  if (openRows.has(key)) openRows.delete(key); else openRows.add(key);
}

function showTip(root, col) {
  const tip = root.querySelector(".chart-tip");
  const wrap = root.querySelector(".chart-wrap");
  if (!tip || !wrap) return;
  if (!col) { tip.hidden = true; return; }
  tip.textContent = col.getAttribute("data-tip") || "";
  tip.hidden = false;
  const vr = wrap.getBoundingClientRect();
  const er = col.getBoundingClientRect();
  const half = tip.offsetWidth / 2;
  const x = Math.max(half, Math.min(Math.max(half, vr.width - half), er.left + er.width / 2 - vr.left));
  tip.style.left = x + "px";
  tip.style.top = Math.max(0, er.top - vr.top - tip.offsetHeight - 6) + "px";
}

export function render(d) {
  if (!d || !d.usage) return;
  const root = $("view-usage");
  if (!root) return;
  metrics.data = d;
  const cur = d.currency || "$";
  morph(root, viewHtml(d));
  root.querySelectorAll(".tile-cost").forEach(el => {
    const value = Number(el.getAttribute("data-cost")) || 0;
    countTo(el, value, v => money(v, cur));
  });
  syncModels(root);
}

function rerender(animate) {
  const apply = () => {
    document.querySelectorAll('input[name="usage-period"], input[name="usage-metric"]').forEach(el => {
      // morph skips checked on a focused radio; force the stored state here.
      el.checked = el.name === "usage-period"
        ? el.value === metrics.period
        : el.value === metrics.metric;
    });
    if (metrics.data) render(metrics.data);
  };
  if (animate) withTransition(apply); else apply();
}

export function mount(root) {
  root.innerHTML = viewHtml({ usage: {}, currency: "$" });
  root.addEventListener("change", e => {
    const t = e.target;
    if (!t || !t.name) return;
    if (t.name === "usage-period" && PERIOD_KEYS.has(t.value)) {
      metrics.period = t.value;
      try { localStorage.setItem(PERIOD_STORE, t.value); } catch (_) {}
      rerender(true);
    } else if (t.name === "usage-metric") {
      metrics.metric = t.value === "tokens" ? "tokens" : "money";
      try { localStorage.setItem(METRIC_STORE, metrics.metric); } catch (_) {}
      rerender(false);
    }
  });
  root.addEventListener("click", e => {
    const row = e.target.closest && e.target.closest(".model-table tr.model-row");
    if (!row) return;
    toggleRow(row);
    syncModels(root);
  });
  root.addEventListener("keydown", e => {
    const row = e.target.closest && e.target.closest(".model-table tr.model-row");
    if (row && (e.key === "Enter" || e.key === " ")) {
      e.preventDefault();
      toggleRow(row);
      syncModels(root);
    }
  });
  root.addEventListener("pointerover", e => {
    const col = e.target.closest && e.target.closest(".chart-col");
    if (col) showTip(root, col);
  });
  root.addEventListener("pointerout", e => {
    const col = e.target.closest && e.target.closest(".chart-col");
    if (col && !(e.relatedTarget && col.contains(e.relatedTarget))) showTip(root, null);
  });
  root.addEventListener("focusin", e => {
    const col = e.target.closest && e.target.closest(".chart-col");
    if (col) showTip(root, col);
  });
  root.addEventListener("focusout", e => {
    const col = e.target.closest && e.target.closest(".chart-col");
    if (col) showTip(root, null);
  });
  // The chart is drawn in pixels: redraw it when its card changes width.
  const measure = () => {
    const card = $("usage-chart");
    const w = card ? Math.round(card.clientWidth - 2 * parseFloat(getComputedStyle(card).paddingLeft)) : 0;
    if (!(w > 0) || w === metrics.width) return;
    metrics.width = w;
    if (metrics.data) render(metrics.data);
  };
  measure();
  if (typeof ResizeObserver !== "undefined") new ResizeObserver(measure).observe(root);
}
