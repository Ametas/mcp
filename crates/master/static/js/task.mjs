import { confirmDialog } from "./ui.mjs";
import {
  $, esc, tok, money, secs, gb, time, dateTime, cacheHit, usageSplit, liveUsage, idleSec,
  LABEL, ICON, state, toast, send, scanTimes, copyText,
} from "./core.mjs";
import { md } from "./md.mjs";
import { formatHash, parseHash } from "./route.mjs";

/* ---------- task drawer ---------- */
const drawer = $("drawer");
let drawerData = null;
let drawerSeq = 0;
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
function syncTaskCards(id) {
  const cards = Array.from(document.querySelectorAll("#tasks-body .task-card"));
  if (!cards.length) return;
  const target = id == null ? null : cards.find(c => Number(c.dataset.task) === id) || null;
  cards.forEach(c => {
    const on = c === target;
    c.classList.toggle("selected", on);
    c.tabIndex = on ? 0 : -1;
  });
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
  state.selectedTaskId = id;
  syncTaskCards(id);
  drawer.classList.add("open");
  drawer.setAttribute("aria-hidden", "false");
  $("drawer-backdrop").classList.add("open");
  drawerData = null;
  $("drawer-id").textContent = "#" + id;
  $("drawer-title").textContent = "Загрузка…";
  $("drawer-badges").innerHTML = "";
  $("drawer-body").innerHTML = `<div class="muted">Загружаем детали…</div>`;
  loadDrawer(id, false);
}
export function closeDrawer(fromHash) {
  state.selectedTaskId = null;
  drawer.classList.remove("open");
  drawer.setAttribute("aria-hidden", "true");
  $("drawer-backdrop").classList.remove("open");
  syncTaskCards(null);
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
    if (r.status === 404) { if (seq === drawerSeq) { $("drawer-title").textContent = "Задача не найдена"; $("drawer-body").innerHTML = ""; } return; }
    if (!r.ok) throw new Error(r.status + " " + r.statusText);
    const data = await r.json();
    if (seq !== drawerSeq || state.selectedTaskId !== id) return;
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
    ${usage ? `<div class="md">${md(usage)}</div>` : ""}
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

export function renderDrawer(t) {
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
      <div class="md" style="margin-top:6px">${md(q.question)}</div>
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
        ${liveUsage(a) ? `<div class="md">${md(liveUsage(a))}</div>` : ""}
        <div class="phase"><span class="badge s-running">${esc(a.phase)}</span>
          ${idleSec(a, t.now) != null ? `<span class="muted" data-idle="${esc(idleSec(a, t.now))}" data-idle-at="${Date.now()}">событие ${esc(secs(idleSec(a, t.now)))} назад</span>` : ""}
          ${a.stalled ? `<span class="warn">⚠ ${esc(a.stalled)}</span>` : ""}</div>
        ${a.last_line ? `<div class="md">${md(a.last_line)}</div>` : ""}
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
          ? `<div class="md">${md(r.agent_summary.trim())}</div>`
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
      <div class="d-bbody"><div class="md">${md(t.spec.trim())}</div>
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
        <strong>${esc(f.severity)} · ${esc(f.file)}:${esc(f.line)}</strong> — ${md(f.issue)}<br>Исправление: ${md(f.fix)}</div>`).join("");
      return `<div class="fb-item">
      <strong>Итерация ${esc(r.iteration)} · ${esc(label)}${r.worker ? ` · ${esc(r.worker)}` : ""}${r.model ? ` · ${esc(r.model)}` : ""}${r.key_name ? `${r.model ? " @" : " · ключ"} ${esc(r.key_name)}` : ""}</strong>
      ${reviewActivity(r, t.now)}
      <div class="md">${md(text)}</div>${findings}
      </div>`;
    }).join("")}</div></div>`;
  }
  if (t.feedback && t.feedback.length) {
    html += `<div class="d-block"><div class="d-bhead">Замечания ревью · ${t.feedback.length}</div>
      <div class="d-bbody">${t.feedback.map(f => `<div class="fb-item">
        <div class="fb-iter">после итерации ${f.iteration} · ${esc(dateTime(f.created_at))}</div>
        <div class="md">${md(f.feedback.trim())}</div></div>`).join("")}</div></div>`;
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
    const okConfirm = await confirmDialog({
      title: `Отменить задачу #${t.id}?`,
      text: `«${t.title}». Агент будет остановлен, PR закроется.`,
      action: "Отменить задачу",
      danger: true,
    });
    if (!okConfirm) return;
    const ok = await send("POST", `api/tasks/${t.id}/cancel`, null, null, `Задача #${t.id} отменена`);
    if (ok) loadDrawer(t.id, true);
  });
}

export function mount() {
  $("drawer-close").addEventListener("click", () => closeDrawer());
  $("drawer-backdrop").addEventListener("click", () => closeDrawer());
  document.addEventListener("click", e => {
    const copyVerify = e.target.closest("[data-copy-verify]");
    if (copyVerify) {
      const v = drawerData && drawerData.report && drawerData.report.verify;
      if (v) copyText(v.output_tail || "", copyVerify);
      return;
    }
    if (e.target.closest("[data-stop]")) return;
    const row = e.target.closest("tr[data-task], .ev .id[data-task]");
    if (row) { openDrawer(Number(row.dataset.task)); return; }
  });
  document.addEventListener("keydown", e => {
    const row = e.target.closest && e.target.closest("tr[data-task]");
    if (row && (e.key === "Enter" || e.key === " ")) { e.preventDefault(); row.click(); }
    const card = e.target.closest && e.target.closest("#tasks-body .task-card");
    if (card && e.target === card && e.key === "Enter") { e.preventDefault(); openDrawer(Number(card.dataset.task)); }
  });
}

export function render() {}
