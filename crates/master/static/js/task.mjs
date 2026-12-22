import { bindDialogDismiss, confirmDialog } from "./ui.mjs";
import {
  $, esc, tok, money, secs, gb, time, dateTime, cacheHit, liveUsage, idleSec,
  statusLabel, statusClass, resolutionText, ICON, state, toast, send, scanTimes, copyText,
  errorText, refreshNow,
} from "./core.mjs";
import { md } from "./md.mjs";
import { formatHash, parseHash } from "./route.mjs";
import { morph } from "./morph.mjs";
import { taskSteps, taskTabs } from "./taskview.mjs";
export { taskSteps, taskTabs };

/* ---------- task drawer ---------- */
const drawer = typeof document !== "undefined" ? $("drawer") : null;
let drawerData = null;
let drawerSeq = 0;
let drawerOpener = null;
let selectedTab = "overview";
let selectedTaskForTab = null;
let loadError = null;
const APP_TASK_KEY = "taskOpenedByApp";

function historyState() {
  const s = history.state;
  return s && typeof s === "object" ? s : {};
}
function isAppTaskEntry() {
  return historyState()[APP_TASK_KEY] === true;
}
function markAppTaskEntry() {
  history.replaceState({ ...historyState(), [APP_TASK_KEY]: true }, "", location.href);
}

function ensureActions() {
  let el = document.getElementById("drawer-actions");
  if (el) return el;
  const head = drawer && drawer.querySelector(".drawer-head");
  if (!head) return null;
  el = document.createElement("div");
  el.id = "drawer-actions";
  el.className = "task-head-actions";
  const close = $("drawer-close");
  if (close && close.parentNode === head) head.insertBefore(el, close);
  else head.appendChild(el);
  return el;
}

function skeletonHtml() {
  return `<div class="task-panel task-skeleton" data-key="task-panel" aria-busy="true">
    <div class="skeleton line task-sk-steps" data-key="sk-steps"></div>
    <div class="skeleton card" data-key="sk-important"></div>
    <div class="skeleton line task-sk-tabs" data-key="sk-tabs"></div>
    <div class="skeleton card" data-key="sk-block-1"></div>
    <div class="skeleton card" data-key="sk-block-2"></div>
  </div>`;
}

function renderSkeleton() {
  $("drawer-title").textContent = "";
  morph($("drawer-badges"), `<span class="skeleton badge" data-key="sk-badge-1"></span><span class="skeleton badge" data-key="sk-badge-2"></span>`);
  const actions = ensureActions();
  if (actions) morph(actions, "");
  morph($("drawer-body"), skeletonHtml());
}

function renderNotFound() {
  $("drawer-title").textContent = "Задача не найдена";
  morph($("drawer-badges"), "");
  const actions = ensureActions();
  if (actions) morph(actions, "");
  morph($("drawer-body"), `<div class="task-panel" data-key="task-panel">
    <div class="empty-state" data-key="not-found">${ICON.alert}<p>Задача не найдена</p></div>
  </div>`);
}

function retryHtml() {
  if (!loadError) return "";
  return `<div class="task-load-error" data-key="load-error" role="alert">
    <span>Не удалось загрузить задачу: ${esc(loadError)}</span>
    <button class="btn-ghost sm" type="button" data-retry>Повторить</button>
  </div>`;
}

function renderLoadError() {
  $("drawer-title").textContent = "Не удалось загрузить задачу";
  morph($("drawer-badges"), "");
  const actions = ensureActions();
  if (actions) morph(actions, "");
  morph($("drawer-body"), `<div class="task-panel" data-key="task-panel">${retryHtml()}</div>`);
}

export function openDrawer(id, fromHash) {
  if (!fromHash) {
    const view = parseHash(location.hash).view;
    const hash = formatHash({ view, task: id });
    if (location.hash !== hash) {
      location.hash = hash;
      markAppTaskEntry();
    }
  }
  const active = document.activeElement;
  const row = document.querySelector(`#tasks-body [data-task="${id}"]`);
  drawerOpener = active && active !== document.body ? active : row;
  state.selectedTaskId = id;
  drawer.classList.add("open");
  drawer.setAttribute("aria-hidden", "false");
  $("drawer-backdrop").classList.add("open");
  drawerData = null;
  loadError = null;
  selectedTab = "overview";
  selectedTaskForTab = id;
  $("drawer-id").textContent = "#" + id;
  renderSkeleton();
  const close = $("drawer-close");
  if (close) close.focus({ preventScroll: true });
  loadDrawer(id, false);
}

export function closeDrawer(fromHash) {
  state.selectedTaskId = null;
  drawer.classList.remove("open");
  drawer.setAttribute("aria-hidden", "true");
  $("drawer-backdrop").classList.remove("open");
  const opener = drawerOpener;
  drawerOpener = null;
  if (opener && opener.isConnected) {
    try { opener.focus({ preventScroll: true }); } catch (_) { opener.focus(); }
  }
  if (fromHash) return;
  if (isAppTaskEntry()) {
    history.back();
    return;
  }
  const view = parseHash(location.hash).view;
  const hash = formatHash({ view });
  if (location.hash !== hash) history.replaceState({ ...historyState(), [APP_TASK_KEY]: false }, "", hash);
}

export async function loadDrawer(id, keepScroll) {
  const seq = ++drawerSeq;
  try {
    const r = await fetch("api/tasks/" + id, { cache: "no-store" });
    if (r.status === 401) { location.href = "login"; return; }
    if (r.status === 404) {
      if (seq === drawerSeq && state.selectedTaskId === id) {
        drawerData = null;
        loadError = null;
        renderNotFound();
      }
      return;
    }
    if (!r.ok) throw new Error(r.status + " " + r.statusText);
    const data = await r.json();
    if (seq !== drawerSeq || state.selectedTaskId !== id) return;
    const key = JSON.stringify(data);
    if (keepScroll && drawerData && drawerData._key === key && !loadError) return;
    data._key = key;
    loadError = null;
    drawerData = data;
    if (selectedTaskForTab !== id) {
      selectedTaskForTab = id;
      selectedTab = "overview";
    }
    renderDrawer(data, keepScroll);
  } catch (e) {
    if (seq !== drawerSeq || state.selectedTaskId !== id) return;
    loadError = e && e.message ? e.message : String(e);
    if (drawerData && drawerData.id === id) renderDrawer(drawerData, true);
    else renderLoadError();
  }
}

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

function decorateMd(html) {
  return html
    .replace(/<pre><code([^>]*)>/g,
      '<div class="md-code"><button class="copy-btn md-copy" type="button" data-copy-code aria-label="Копировать код">' + ICON.copy + ' копировать</button><pre><code$1>')
    .replace(/<\/code><\/pre>/g, "</code></pre></div>");
}

function mdHtml(text) {
  return `<div class="md">${decorateMd(md(text))}</div>`;
}

function logHtml(text, key) {
  return `<div class="log-scroll" data-log="${esc(key)}" tabindex="0"><pre>${esc(text)}</pre></div>`;
}

function kv(k, v) {
  return `<div class="kv" data-key="${esc(k)}"><div class="k">${esc(k)}</div><div class="v">${v}</div></div>`;
}

function reviewActivity(r, now) {
  const a = r.activity;
  if (!a) return "";
  const idle = idleSec(a, now);
  const line = [
    a.phase ? `<span class="act-phase">${esc(a.phase)}</span>` : "",
    a.steps != null ? `<span class="act-step">шаг ${esc(a.steps)}</span>` : "",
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
    ${usage ? mdHtml(usage) : ""}
    ${chips.length ? `<div class="act-chips">${chips.join("")}</div>` : ""}</div>`;
}

function ciHtml(ci) {
  const labels = { success: "успешно", failure: "упало", pending: "идёт", none: "нет проверок", unknown: "неизвестно" };
  let html = esc(labels[ci.overall] || ci.overall);
  if (ci.overall === "unknown" && ci.hint) html += ` (${esc(ci.hint)})`;
  const shown = (ci.checks || []).filter(c => c.state === "failure" || c.state === "pending");
  if (shown.length) {
    html += `<div class="ci-checks">` + shown.map(c => {
      const mark = c.state === "failure" ? "✗" : "…";
      const name = esc(c.name);
      const link = c.url ? `<a href="${esc(c.url)}" target="_blank" rel="noopener noreferrer">${name}</a>` : name;
      return `<div>${mark} ${link}</div>`;
    }).join("") + `</div>`;
  }
  return html;
}

/* ---------- panel parts ---------- */
function stepsHtml(t) {
  const steps = taskSteps(t);
  const mark = s => {
    if (s.state === "done") return ICON.check;
    if (s.state === "failed" || s.state === "stopped") return ICON.x;
    if (s.state === "question") return "?";
    if (s.state === "skipped") return "—";
    return '<span class="step-dot pulse-dot"></span>';
  };
  return `<ol class="task-steps" aria-label="Путь задачи">${steps.map(s =>
    `<li class="task-step st-${s.state}" data-key="${s.id}">
      <span class="step-mark">${mark(s)}</span>
      <span class="step-label">${esc(s.label)}</span>
    </li>`).join("")}</ol>`;
}

export function importantHtml(t) {
  const parts = [];
  // A resolved task is settled: its result replaces the old error.
  if (t.status === "resolved") {
    const text = resolutionText(t);
    if (text) parts.push(`<div class="task-important-item" data-key="resolution">
      <div><div class="ti-title">Итог: ${esc(statusLabel(t))}</div><div class="ti-body">${esc(text)}</div></div>
    </div>`);
  } else if (t.failure_reason) {
    parts.push(`<div class="task-important-item bad" data-key="failure">
      <span class="ti-icon">${ICON.alert}</span>
      <div><div class="ti-title">Причина ошибки</div><div class="ti-body">${esc(t.failure_reason)}</div></div>
    </div>`);
  }
  if (t.review_note) {
    parts.push(`<div class="task-important-item" data-key="review-note">
      <div><div class="ti-title">Замечание ревью</div>${mdHtml(t.review_note)}</div>
    </div>`);
  }
  const qs = Array.isArray(t.questions) ? t.questions : [];
  const q = qs.length ? qs[qs.length - 1] : null;
  if (q) {
    parts.push(`<div class="task-important-item ask" data-key="question-${q.id ?? qs.length}">
      <div>
        <div class="ti-title">Вопрос агента${q.iteration != null ? ` · итерация ${esc(q.iteration)}` : ""}</div>
        ${mdHtml(q.question)}
        ${q.answer ? `<div class="ti-answer"><div class="ti-sub">Ответ${q.answered_by ? ` · ${esc(q.answered_by)}` : ""}</div>${mdHtml(q.answer)}</div>` : ""}
      </div>
    </div>`);
  }
  return parts.length ? `<section class="task-important" data-key="important">${parts.join("")}</section>` : "";
}

/* Parameters of the task panel: [label, html value] pairs. */
export function taskDetailRows(t, modelValue) {
  return [
    ["Репозиторий", esc(t.repo)],
    t.batch_id ? ["Группа", esc(t.batch_id)] : null,
    ["Ветка", `<span class="mono">${esc(t.branch)}</span> → <span class="mono">${esc(t.base_branch)}</span>`],
    ["Воркер", t.worker ? esc(t.worker) : '<span class="muted">—</span>'],
    ["Песочница", t.sandbox ? esc(t.sandbox) : '<span class="muted">—</span>'],
    ["Модель", modelValue],
    t.memory_mb != null ? ["Память", memDetail(t)] : null,
    ["Создана", `<span data-ago="${esc(t.created_at)}"></span>`],
    ["Обновлена", `<span data-ago="${esc(t.updated_at)}"></span>`],
    t.started_at ? ["Начата", esc(dateTime(t.started_at))] : null,
    t.finished_at ? ["Завершена", esc(dateTime(t.finished_at))] : null,
    t.head_sha ? ["Head", `<span class="mono">${esc(t.head_sha.slice(0, 12))}</span>`] : null,
    t.merge_sha ? ["Merge", `<span class="mono">${esc(t.merge_sha.slice(0, 12))}</span>`] : null,
    t.ci ? ["CI", ciHtml(t.ci)] : null,
  ].filter(Boolean);
}

function overviewHtml(t) {
  let html = "";
  const a = t.activity;
  if (a) {
    const idle = idleSec(a, t.now);
    html += `<section class="task-block" data-key="live">
      <div class="task-block-head"><span class="live-dot pulsing"></span>Живая активность<span class="grow"></span>
        <span class="muted">шаг ${esc(a.steps)} · ${esc(tok(a.tokens))} ток.</span></div>
      <div class="task-block-body">
        ${liveUsage(a) ? `<div class="task-live-usage">${esc(liveUsage(a))}</div>` : ""}
        <div class="task-live-meta">
          ${a.phase ? `<span class="badge s-running">${esc(a.phase)}</span>` : ""}
          ${idle != null ? `<span class="muted" data-idle="${esc(idle)}" data-idle-at="${Date.now()}">событие ${esc(secs(idle))} назад</span>` : ""}
          ${a.stalled ? `<span class="warn">${ICON.alert} ${esc(a.stalled)}</span>` : ""}
        </div>
        ${a.last_line ? `<div class="task-live-line mono">${esc(a.last_line)}</div>` : ""}
        ${(a.tail && a.tail.length) ? logHtml(a.tail.join("\n"), "live-tail") : '<div class="muted">Лог пока пуст</div>'}
      </div>
    </section>`;
  }

  const cur = state.currency;
  const u = t.usage || {};
  const ts = t.report && t.report.token_stats;
  const costs = u.runs ? [
    kv("Потрачено", esc(money(u.cost_usd, cur))),
    kv("Прогонов", esc(u.runs)),
    kv("Вход", esc(tok(u.input_tokens))),
    kv("Из кэша", `${esc(tok(u.cache_read_tokens))} <span class="muted">(${esc(cacheHit(u))})</span>`),
    u.cache_write_tokens ? kv("Запись в кэш", esc(tok(u.cache_write_tokens))) : "",
    kv("Выход", `${esc(tok((u.output_tokens || 0) + (u.reasoning_tokens || 0)))}${u.reasoning_tokens ? ` <span class="muted">(reasoning ${esc(tok(u.reasoning_tokens))})</span>` : ""}`),
    ts ? kv("Шагов", esc(ts.steps)) : "",
    ts ? kv("Контекст", `${esc(tok(ts.avg_context))} <span class="muted">в среднем, до ${esc(tok(ts.max_context))}</span>`) : "",
  ].join("") : "";
  html += `<section class="task-block" data-key="costs">
    <div class="task-block-head">Затраты и токены</div>
    <div class="task-block-body">${costs ? `<div class="d-meta">${costs}</div>` : '<span class="muted">Прогонов ещё не было</span>'}</div>
  </section>`;

  const modelBits = [];
  if (t.model) modelBits.push(esc(t.model));
  if (t.key_name) modelBits.push("@ " + esc(t.key_name));
  if (t.effort) modelBits.push(esc(t.effort));
  const modelValue = modelBits.length ? modelBits.join(" · ") : '<span class="muted">—</span>';
  const details = taskDetailRows(t, modelValue).map(([k, v]) => kv(k, v));
  html += `<section class="task-block" data-key="details">
    <div class="task-block-head">Сведения</div>
    <div class="task-block-body"><div class="d-meta">${details.join("")}</div></div>
  </section>`;
  return html;
}

function tokenStatsHtml(ts) {
  const kt = n => {
    n = n || 0;
    return n >= 1e6 ? (n / 1e6).toFixed(1) + "M"
      : n >= 1e4 ? Math.round(n / 1e3) + "k"
      : n >= 1e3 ? (n / 1e3).toFixed(1) + "k"
      : String(n);
  };
  const calls = (ts.top_calls || []).slice(0, 5).map((c, i) =>
    `<li data-key="call-${i}"><code>${esc(c.label ? c.tool + " " + c.label : c.tool)}</code> — ${esc(kt(c.est_tokens))} ток. × ${esc(c.carried_steps)} шагов ≈ ${esc(kt(c.est_paid_tokens))} ток.</li>`).join("");
  const tools = (ts.by_tool || []).map(t =>
    `${esc(t.tool)}: ${esc(t.calls)} выз., ${esc(kt(t.chars))} симв., ≈ ${esc(kt(t.est_paid_tokens))} ток.`).join("; ");
  const rereads = (ts.rereads || []).map((f, i) =>
    `<code data-key="reread-${i}">${esc(f.path)}</code> ×${esc(f.count)}${f.partial ? " (частями)" : ""}`).join(", ");
  return `<div class="token-stats">
    <div>Шагов ${esc(ts.steps)} · база ${esc(kt(ts.base_context))} · в среднем ${esc(kt(ts.avg_context))} · макс ${esc(kt(ts.max_context))}</div>
    ${calls ? `<ul class="token-calls">${calls}</ul>` : ""}
    ${tools ? `<div class="muted">По инструментам: ${tools}</div>` : ""}
    ${rereads ? `<div class="muted">Перечитывания: ${rereads}</div>` : ""}
  </div>`;
}

function fileRow(f, i) {
  const path = String(f.path || "");
  const slash = path.lastIndexOf("/");
  const dir = slash >= 0 ? path.slice(0, slash + 1) : "";
  const name = slash >= 0 ? path.slice(slash + 1) : path;
  const hasCounts = f.added != null || f.removed != null;
  const added = Number(f.added) || 0;
  const removed = Number(f.removed) || 0;
  const total = added + removed;
  const bar = total
    ? `<span class="file-bar" aria-hidden="true"><i class="add" style="width:${(added * 100 / total).toFixed(1)}%"></i><i class="del" style="width:${(removed * 100 / total).toFixed(1)}%"></i></span>`
    : "";
  return `<div class="file-row" data-key="${esc(path)}-${i}">
    <span class="file-path">${dir ? `<span class="dir">${esc(dir)}</span>` : ""}<span class="name">${esc(name)}</span></span>
    ${hasCounts
      ? `<span class="file-nums"><span class="add">${f.added != null ? "+" + esc(f.added) : ""}</span><span class="del">${f.removed != null ? "−" + esc(f.removed) : ""}</span></span>${bar}`
      : '<span class="muted">binary</span>'}
  </div>`;
}

function reportHtml(t) {
  const r = t.report;
  if (!r) return "";
  let html = `<section class="task-block" data-key="report-main">
    <div class="task-block-head">Отчёт агента${r.worker ? ` · ${esc(r.worker)}` : ""}<span class="grow"></span>
      ${r.memory_peak_mb != null ? `<span class="tag" title="пик памяти контейнера агента">пик ${esc(gb(r.memory_peak_mb))}</span>` : ""}
      ${r.outcome ? `<span class="tag">${esc(r.outcome)}</span>` : ""}
      ${r.duration_sec != null ? `<span class="muted">${Math.round(r.duration_sec)} с</span>` : ""}</div>
    <div class="task-block-body">
      ${r.agent_summary && r.agent_summary.trim()
        ? mdHtml(r.agent_summary.trim())
        : '<div class="muted">Агент не оставил отчёт</div>'}
      ${r.error ? `<div class="err task-report-error">${esc(r.error)}</div>` : ""}
    </div>
  </section>`;

  const v = r.verify;
  if (v) {
    const failed = !v.passed;
    const badge = v.passed
      ? '<span class="badge s-merged">пройдена</span>'
      : v.timed_out
        ? '<span class="badge s-review">таймаут</span>'
        : '<span class="badge s-failed">не пройдена</span>';
    html += `<section class="task-block" data-key="verify">
      <details class="verify-details" data-key="verify-details"${failed ? " open" : ""}>
        <summary class="task-block-head">Проверка<span class="grow"></span>
          ${v.exit_code != null ? `<span class="tag">код ${esc(v.exit_code)}</span>` : ""}
          ${badge}</summary>
        <div class="task-block-body">
          <div class="verify-head">
            <code class="verify-cmd">${esc(v.command || "")}</code>
            <button class="copy-btn" type="button" data-copy-cmd="verify" aria-label="Копировать команду">${ICON.copy} копировать</button>
          </div>
          ${v.output_tail && v.output_tail.trim()
            ? logHtml(v.output_tail, "verify-output")
            : '<div class="muted">Вывода нет</div>'}
        </div>
      </details>
    </section>`;
  }

  if (r.files && r.files.length) {
    html += `<section class="task-block" data-key="files">
      <div class="task-block-head">Изменённые файлы · ${r.files.length}<span class="grow"></span>
        ${r.diff_truncated ? '<span class="tag">дифф обрезан</span>' : ""}</div>
      <div class="task-block-body file-list">${r.files.map(fileRow).join("")}</div>
    </section>`;
  }

  if (r.token_stats) {
    html += `<section class="task-block" data-key="tokens">
      <details data-key="tokens-details">
        <summary class="task-block-head">Куда ушли токены</summary>
        <div class="task-block-body">${tokenStatsHtml(r.token_stats)}</div>
      </details>
    </section>`;
  }

  if (r.agent_log_tail && r.agent_log_tail.trim()) {
    html += `<section class="task-block" data-key="agent-log">
      <details data-key="agent-log-details">
        <summary class="task-block-head">Хвост лога агента</summary>
        <div class="task-block-body">${logHtml(r.agent_log_tail, "agent-log")}</div>
      </details>
    </section>`;
  }
  return html;
}

function verdictLabel(r) {
  if (r.kind === "answer") return "ответ на вопрос";
  if (r.verdict === "approve") return "одобрено";
  if (r.verdict === "changes") return "нужны правки";
  return r.verdict || r.status || "ревью";
}

function reviewCard(r, i, t) {
  const isAnswer = r.kind === "answer";
  const verdictClass = r.verdict === "approve" ? "s-merged" : r.verdict === "changes" ? "s-failed" : "s-review";
  const text = isAnswer
    ? (r.answer ? (r.answer.answered ? r.answer.answer : r.answer.reason) : (r.summary || ""))
    : (r.summary || "");
  const meta = [
    `итерация ${esc(r.iteration)}`,
    r.model ? esc(r.model) : "",
    r.key_name ? `@ ${esc(r.key_name)}` : "",
    r.worker ? esc(r.worker) : "",
  ].filter(Boolean).join(" · ");
  const findings = !isAnswer && Array.isArray(r.findings)
    ? r.findings.map((f, j) => `<div class="finding sev-${esc(f.severity)}" data-key="finding-${i}-${j}">
        <div class="finding-head">
          <span class="badge sev-${esc(f.severity)}">${esc(f.severity)}</span>
          <span class="finding-loc">${esc(f.file)}${f.line != null ? ":" + esc(f.line) : ""}</span>
        </div>
        ${f.issue ? mdHtml(f.issue) : ""}
        ${f.fix ? `<div class="finding-fix"><span class="muted">Исправление:</span>${mdHtml(f.fix)}</div>` : ""}
      </div>`).join("")
    : "";
  return `<article class="review-card${isAnswer ? " is-answer" : ""}" data-key="review-${r.id ?? i}">
    <div class="review-head">
      <span class="badge ${verdictClass}">${esc(verdictLabel(r))}</span>
      <span class="muted">${meta}</span>
    </div>
    ${reviewActivity(r, t.now)}
    ${text ? mdHtml(text) : ""}
    ${findings ? `<div class="findings">${findings}</div>` : ""}
  </article>`;
}

function reviewsHtml(t) {
  const reviews = Array.isArray(t.reviews) ? t.reviews : [];
  const questions = Array.isArray(t.questions) ? t.questions : [];
  const feedback = Array.isArray(t.feedback) ? t.feedback : [];
  let html = "";
  if (reviews.length) {
    html += `<section class="task-block" data-key="reviews">
      <div class="task-block-head">Пред-ревью и ответы · ${reviews.length}</div>
      <div class="task-block-body review-list">${reviews.map((r, i) => reviewCard(r, i, t)).join("")}</div>
    </section>`;
  }
  if (questions.length) {
    html += `<section class="task-block" data-key="questions">
      <div class="task-block-head">Вопросы агента · ${questions.length}</div>
      <div class="task-block-body qa-list">${questions.map((q, i) => `<div class="qa-item" data-key="question-${q.id ?? i}">
        <div class="ti-title">Вопрос · итерация ${esc(q.iteration)}${q.created_at ? ` · ${esc(dateTime(q.created_at))}` : ""}</div>
        ${mdHtml(q.question)}
        ${q.answer
          ? `<div class="qa-answer"><div class="ti-sub">Ответ${q.answered_by ? ` · ${esc(q.answered_by)}` : ""}${q.answered_at ? ` · ${esc(dateTime(q.answered_at))}` : ""}</div>${mdHtml(q.answer)}</div>`
          : '<div class="muted">Без ответа</div>'}
      </div>`).join("")}</div>
    </section>`;
  }
  if (feedback.length) {
    html += `<section class="task-block" data-key="feedback">
      <div class="task-block-head">Замечания оркестратора · ${feedback.length}</div>
      <div class="task-block-body feedback-list">${feedback.map((f, i) => `<div class="fb-item" data-key="fb-${f.iteration ?? i}-${i}">
        <div class="fb-iter">после итерации ${esc(f.iteration)} · ${esc(dateTime(f.created_at))}</div>
        ${mdHtml((f.feedback || "").trim())}
      </div>`).join("")}</div>
    </section>`;
  }
  return html;
}

function specHtml(t) {
  const spec = (t.spec || "").trim();
  const acceptance = Array.isArray(t.acceptance) ? t.acceptance : [];
  return `<section class="task-block" data-key="spec-block">
    <div class="task-block-head">Постановка</div>
    <div class="task-block-body">
      ${spec ? mdHtml(spec) : '<div class="muted">Постановка не заполнена</div>'}
      ${acceptance.length ? `<div class="acceptance">
        <div class="ti-title">Критерии приёмки</div>
        <ul>${acceptance.map((a, i) => `<li data-key="acc-${i}">${esc(a)}</li>`).join("")}</ul>
      </div>` : ""}
      ${t.verify_cmd ? `<div class="verify-head">
        <span class="muted">Проверка:</span>
        <code class="verify-cmd">${esc(t.verify_cmd)}</code>
        <button class="copy-btn" type="button" data-copy-cmd="spec" aria-label="Копировать команду">${ICON.copy} копировать</button>
      </div>` : ""}
    </div>
  </section>`;
}

function eventsHtml(t) {
  const events = Array.isArray(t.events) ? t.events : [];
  return `<section class="task-block" data-key="events-block">
    <div class="task-block-head">События · ${events.length}</div>
    <div class="task-block-body d-events">${events.map((e, i) => `<div class="d-ev k-${esc(e.kind)}" data-key="ev-${i}-${esc(e.at || "")}">
      <span class="t" title="${esc(e.at ? dateTime(e.at) : "")}">${esc(e.at ? time(e.at) : "")}</span>
      <span class="d"></span>
      <span class="m">${esc(e.message)}</span>
    </div>`).join("")}</div>
  </section>`;
}

export function menuHtml(t) {
  const cancellable = ["queued", "running", "pre_review", "review", "failed", "needs_input"].includes(t.status);
  const resolvable = ["review", "failed", "needs_input", "cancelled"].includes(t.status);
  return `<div class="menu" id="task-menu" popover data-key="task-menu">
    <button type="button" data-menu-action="copy-id">Копировать номер</button>
    ${t.branch ? `<button type="button" data-menu-action="copy-branch">Копировать ветку</button>` : ""}
    ${resolvable || cancellable ? `<hr>` : ""}
    ${resolvable ? `<button type="button" data-menu-action="resolve">Закрыть с итогом…</button>` : ""}
    ${cancellable ? `<button type="button" class="danger" data-menu-action="cancel">Отменить задачу</button>` : ""}
  </div>`;
}

export function resolvePayload({ resolution, commit = null, note = null } = {}) {
  const c = resolution === "integrated" && commit != null ? String(commit).trim() : "";
  const n = note != null ? String(note).trim() : "";
  return { resolution, commit: c || null, note: n || null };
}

function ensureResolveDialog() {
  let dialog = document.getElementById("resolveDialog");
  if (dialog) return dialog;
  dialog = document.createElement("dialog");
  dialog.id = "resolveDialog";
  dialog.className = "resolve";
  dialog.innerHTML = `<div class="dlg-head"><h3 id="resolveTitle"></h3></div>
    <form>
      <div class="field wide" role="radiogroup" aria-labelledby="resolveOutcomeLabel">
        <div class="label" id="resolveOutcomeLabel">Итог</div>
        <label class="check"><input type="radio" name="resolution" value="integrated">Использовано — результат взят в свой коммит</label>
        <label class="check"><input type="radio" name="resolution" value="superseded">Заменено другим решением</label>
        <label class="check"><input type="radio" name="resolution" value="rejected">Отклонено — результат не годится</label>
      </div>
      <label class="field wide" data-resolve-commit>Коммит
        <input type="text" name="commit" pattern="[0-9a-fA-F]{7,40}" autocomplete="off" spellcheck="false">
        <span class="hint">7–40 символов, необязательно</span>
      </label>
      <label class="field wide">Комментарий
        <input type="text" name="note" maxlength="1000" autocomplete="off">
      </label>
      <p class="hint wide" data-resolve-pr hidden>Открытый PR будет закрыт с комментарием.</p>
      <div class="buttons">
        <span class="err" data-resolve-error role="alert"></span>
        <button type="button" class="btn-ghost" data-resolve-cancel>Отмена</button>
        <button type="submit" class="btn" data-resolve-submit>Закрыть задачу</button>
      </div>
    </form>`;
  document.body.appendChild(dialog);
  return dialog;
}

async function resolveTask(t) {
  const dialog = ensureResolveDialog();
  if (dialog._finish) dialog._finish(null);
  const form = dialog.querySelector("form");
  const title = dialog.querySelector("#resolveTitle");
  const radios = Array.from(form.querySelectorAll('input[name="resolution"]'));
  const commitField = form.querySelector("[data-resolve-commit]");
  const commitInput = form.elements.commit;
  const noteInput = form.elements.note;
  const prLine = form.querySelector("[data-resolve-pr]");
  const error = form.querySelector("[data-resolve-error]");
  const cancelBtn = form.querySelector("[data-resolve-cancel]");
  const submitBtn = form.querySelector("[data-resolve-submit]");

  const initial = t.status === "failed" || t.status === "cancelled" ? "superseded" : "integrated";
  const syncCommit = () => {
    const integrated = radios.some(r => r.checked && r.value === "integrated");
    commitField.hidden = !integrated;
    commitInput.disabled = !integrated;
  };

  title.textContent = `Закрыть задачу #${t.id}`;
  for (const r of radios) r.checked = r.value === initial;
  commitInput.value = "";
  noteInput.value = "";
  error.textContent = "";
  submitBtn.disabled = false;
  const hasPr = t.pr_number != null || !!t.pr_url;
  prLine.hidden = !(hasPr && t.status !== "cancelled");
  syncCommit();

  await new Promise(resolve => {
    let done = false;
    let busy = false;
    let detach = () => {};
    const finish = result => {
      if (done) return;
      done = true;
      detach();
      if (dialog._finish === finish) dialog._finish = null;
      if (dialog.open) dialog.close();
      resolve(result);
    };
    detach = bindDialogDismiss(dialog, () => finish(null));
    const onSubmit = async e => {
      e.preventDefault();
      if (busy) return;
      busy = true;
      error.textContent = "";
      submitBtn.disabled = true;
      const payload = resolvePayload({
        resolution: radios.find(r => r.checked)?.value || "integrated",
        commit: commitInput.value,
        note: noteInput.value,
      });
      try {
        const r = await fetch(`api/tasks/${t.id}/resolve`, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(payload),
        });
        if (!r.ok) {
          const raw = await r.text().catch(() => "");
          error.textContent = errorText(r.status, r.statusText, raw);
          return;
        }
        const data = await r.json().catch(() => null);
        const warning = data && typeof data.warning === "string" && data.warning ? data.warning : null;
        finish({ warning });
      } catch (err) {
        error.textContent = err && err.message ? err.message : String(err);
      } finally {
        busy = false;
        if (!done) submitBtn.disabled = false;
      }
    };
    const onCancel = () => finish(null);
    const onChange = e => { if (e.target && e.target.name === "resolution") syncCommit(); };
    form.addEventListener("submit", onSubmit);
    cancelBtn.addEventListener("click", onCancel);
    form.addEventListener("change", onChange);
    const dismiss = detach;
    detach = () => {
      dismiss();
      form.removeEventListener("submit", onSubmit);
      cancelBtn.removeEventListener("click", onCancel);
      form.removeEventListener("change", onChange);
    };
    dialog._finish = finish;
    dialog.showModal();
    const checked = radios.find(r => r.checked);
    if (checked) checked.focus();
  }).then(async result => {
    if (!result) return;
    toast(result.warning || `Задача #${t.id} закрыта`, result.warning ? "bad" : "ok");
    await refreshNow();
    if (state.selectedTaskId === t.id) loadDrawer(t.id, true);
  });
}

/* ---------- scroll, log pinning and tab underline ---------- */
function captureLogs(root) {
  const map = new Map();
  root.querySelectorAll("[data-log]").forEach(el => {
    const key = el.dataset.log;
    const atEnd = el.scrollHeight - el.scrollTop - el.clientHeight < 8;
    map.set(key, { atEnd, top: el.scrollTop });
  });
  return map;
}

function restoreLogs(root, map) {
  root.querySelectorAll("[data-log]").forEach(el => {
    const key = el.dataset.log;
    const prev = map.get(key);
    if (!prev || prev.atEnd) el.scrollTop = el.scrollHeight;
    else el.scrollTop = prev.top;
  });
}

function positionTabUnderline() {
  const body = $("drawer-body");
  if (!body) return;
  const list = body.querySelector(".task-tablist");
  if (!list) return;
  const active = list.querySelector('[role="tab"][aria-selected="true"]');
  const underline = list.querySelector(".tab-underline");
  if (!active || !underline) return;
  const w = active.offsetWidth;
  if (!w) return;
  underline.style.width = w + "px";
  underline.style.transform = `translateX(${active.offsetLeft}px)`;
}

function renderHeader(t) {
  $("drawer-id").textContent = `#${t.id} · ${t.repo}`;
  $("drawer-title").textContent = t.title || "";
  morph($("drawer-badges"), `
    <span class="badge ${esc(statusClass(t))}" data-status="${esc(t.status)}" data-key="badge">${esc(statusLabel(t))}</span>
    ${t.iteration != null ? `<span class="tag" data-key="iter">итерация ${esc(t.iteration)}</span>` : ""}
    ${t.attempt != null ? `<span class="tag" data-key="attempt">попытка ${esc(t.attempt)}</span>` : ""}
  `);
  const actions = ensureActions();
  if (actions) {
    morph(actions, `
      ${t.pr_url ? `<a class="btn sm" href="${esc(t.pr_url)}" target="_blank" rel="noopener noreferrer" data-key="pr-link">Открыть PR #${esc(t.pr_number)}</a>` : ""}
      <button class="icon-btn menu-btn" type="button" popovertarget="task-menu" aria-label="Действия задачи" title="Действия" data-key="menu-btn">⋯</button>
    `);
  }
}

export function renderDrawer(t, keepScroll = false) {
  renderHeader(t);
  const body = $("drawer-body");
  const prevScroll = keepScroll ? body.scrollTop : 0;
  const logs = captureLogs(body);

  const tabInfo = taskTabs(t, selectedTab);
  selectedTab = tabInfo.selected;
  let content = "";
  if (selectedTab === "overview") content = overviewHtml(t);
  else if (selectedTab === "report") content = reportHtml(t);
  else if (selectedTab === "review") content = reviewsHtml(t);
  else if (selectedTab === "spec") content = specHtml(t);
  else if (selectedTab === "events") content = eventsHtml(t);

  const tabs = tabInfo.tabs.map(tab => `<button class="task-tab" type="button" role="tab"
      id="task-tab-${esc(tab.id)}" data-tab="${esc(tab.id)}" data-key="tab-${esc(tab.id)}"
      aria-selected="${tabInfo.selected === tab.id}" aria-controls="task-panel-${esc(tab.id)}"
      tabindex="${tabInfo.selected === tab.id ? "0" : "-1"}">${esc(tab.label)}${tab.count > 0 ? ` · <span class="tab-count">${esc(tab.count)}</span>` : ""}</button>`).join("");

  const html = `<div class="task-panel" data-key="task-panel">
    ${retryHtml()}
    ${stepsHtml(t)}
    ${importantHtml(t)}
    <div class="task-tabs">
      <div class="task-tablist" role="tablist" aria-label="Разделы задачи">
        ${tabs}
        <span class="tab-underline" aria-hidden="true"></span>
      </div>
      <div class="tab-panel" role="tabpanel" id="task-panel-${esc(selectedTab)}"
        aria-labelledby="task-tab-${esc(selectedTab)}" data-key="panel-${esc(selectedTab)}" tabindex="0">
        ${content}
      </div>
    </div>
    ${menuHtml(t)}
  </div>`;

  morph(body, html);
  body.scrollTop = prevScroll;
  restoreLogs(body, logs);
  scanTimes(body);
  positionTabUnderline();
}

async function cancelTask(t) {
  const okConfirm = await confirmDialog({
    title: `Отменить задачу #${t.id}?`,
    text: `«${t.title}». Агент будет остановлен, PR закроется.`,
    action: "Отменить задачу",
    danger: true,
  });
  if (!okConfirm) return;
  const ok = await send("POST", `api/tasks/${t.id}/cancel`, null, null, `Задача #${t.id} отменена`);
  if (ok) loadDrawer(t.id, true);
}

function trapFocus(e) {
  const focusables = Array.from(drawer.querySelectorAll(
    'a[href], button:not([disabled]), textarea:not([disabled]), input:not([disabled]), select:not([disabled]), [tabindex]:not([tabindex="-1"])',
  )).filter(el => el.offsetParent !== null || el === document.activeElement);
  if (!focusables.length) {
    e.preventDefault();
    return;
  }
  const first = focusables[0];
  const last = focusables[focusables.length - 1];
  const active = document.activeElement;
  if (e.shiftKey) {
    if (active === first || !drawer.contains(active)) {
      e.preventDefault();
      last.focus();
    }
  } else if (active === last || !drawer.contains(active)) {
    e.preventDefault();
    first.focus();
  }
}

export function mount() {
  if (!drawer) return;
  drawer.setAttribute("role", "dialog");
  drawer.setAttribute("aria-modal", "true");
  ensureActions();
  $("drawer-close").addEventListener("click", () => closeDrawer());
  $("drawer-backdrop").addEventListener("click", () => closeDrawer());

  document.addEventListener("click", e => {
    const copyCode = e.target.closest("[data-copy-code]");
    if (copyCode) {
      const code = copyCode.closest(".md-code") && copyCode.closest(".md-code").querySelector("pre code");
      if (code) copyText(code.textContent || "", copyCode);
      return;
    }
    const copyCmd = e.target.closest("[data-copy-cmd]");
    if (copyCmd) {
      const which = copyCmd.dataset.copyCmd;
      const v = which === "spec" ? (drawerData && drawerData.verify_cmd) : (drawerData && drawerData.report && drawerData.report.verify && drawerData.report.verify.command);
      if (v) copyText(v, copyCmd);
      return;
    }
    const retry = e.target.closest("[data-retry]");
    if (retry) {
      if (state.selectedTaskId != null) loadDrawer(state.selectedTaskId, true);
      return;
    }
    const tabBtn = e.target.closest("[data-tab]");
    if (tabBtn && drawerData) {
      const id = tabBtn.dataset.tab;
      if (id && id !== selectedTab) {
        selectedTab = id;
        renderDrawer(drawerData, true);
        const next = document.getElementById("task-tab-" + id);
        if (next) next.focus({ preventScroll: true });
      }
      return;
    }
    const menuAct = e.target.closest("[data-menu-action]");
    if (menuAct) {
      const menu = menuAct.closest(".menu");
      if (menu && typeof menu.hidePopover === "function") menu.hidePopover();
      const t = drawerData;
      if (!t) return;
      const act = menuAct.dataset.menuAction;
      if (act === "copy-id") copyText("#" + t.id);
      else if (act === "copy-branch") { if (t.branch) copyText(t.branch); }
      else if (act === "resolve") resolveTask(t);
      else if (act === "cancel") cancelTask(t);
      return;
    }
    if (e.target.closest("[data-stop]")) return;
    const row = e.target.closest(".ev .id[data-task]");
    if (row) { openDrawer(Number(row.dataset.task)); return; }
  });

  document.addEventListener("keydown", e => {
    if (drawer.classList.contains("open") && e.key === "Tab" && !document.querySelector("dialog[open]")) {
      trapFocus(e);
      return;
    }
    const tablist = e.target.closest && e.target.closest('#drawer [role="tablist"]');
    if (tablist && drawerData && ["ArrowLeft", "ArrowRight", "Home", "End"].includes(e.key)) {
      e.preventDefault();
      const ids = taskTabs(drawerData, selectedTab).tabs.map(x => x.id);
      let idx = ids.indexOf(selectedTab);
      if (e.key === "ArrowLeft") idx = (idx - 1 + ids.length) % ids.length;
      else if (e.key === "ArrowRight") idx = (idx + 1) % ids.length;
      else if (e.key === "Home") idx = 0;
      else if (e.key === "End") idx = ids.length - 1;
      const nextId = ids[idx];
      selectedTab = nextId;
      renderDrawer(drawerData, true);
      const next = document.getElementById("task-tab-" + nextId);
      if (next) next.focus();
      return;
    }
  });

  window.addEventListener("resize", positionTabUnderline);
}

export function render() {}
