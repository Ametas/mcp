import {
  $, esc, ago, money, tok, secs, gb, time, dateTime, cacheHit, liveUsage, idleSec,
  STATUSES, LABEL, state, scanTimes, requestRender,
} from "./core.mjs";

export function filteredTasks(tasks = state.tasks) {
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

export function renderTaskFilters(d) {
  const c = d.counts || {};
  const total = d.tasks.length;
  const items = [["all", "все", total], ...STATUSES.map(([k, l]) => [k, l, c[k] || 0])];
  $("task-filters").innerHTML = items.map(([k, l, n]) =>
    `<button class="filter ${state.taskFilter === k ? "on" : ""}" type="button" data-filter="${k}">${esc(l)}<span class="cnt">${n}</span></button>`).join("");
}

/* Live activity block of a task row; also used for a pre_review row whose
   activity comes from the running review. */
export function renderTaskActivity(t) {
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

export function renderTasks(d) {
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
    return `<tr class="clickable ${state.selectedTaskId === t.id ? "selected" : ""}" data-task="${t.id}">
      <td class="num">#${t.id}</td>
      <td><div class="cell-title">${esc(t.title)}${it}</div>${meta}${act}${reason}</td>
      <td class="status-cell"><span class="badge s-${esc(t.status)}">${esc(LABEL[t.status] || t.status)}</span></td>
      <td class="hide-sm worker-cell">${worker ? esc(worker) : '<span class="muted">—</span>'}</td>
      <td class="hide-sm">${v}</td><td>${cost}</td><td class="hide-sm">${pr}</td>
      <td class="num" data-ago="${esc(t.updated_at)}">${ago(t.updated_at)}</td></tr>`;
  }).join("");
  scanTimes(el);
}

export function renderEvents(d) {
  const ev = d.events || [];
  const list = state.eventsLimit ? ev : ev.slice(0, 12);
  $("events-clear").hidden = ev.length <= 12;
  $("events-clear").textContent = state.eventsLimit ? "Свернуть" : `Показать все (${ev.length})`;
  const el = $("events-box");
  if (!ev.length) { el.innerHTML = `<div class="empty">Пусто</div>`; return; }
  el.innerHTML = list.map(e =>
    `<div class="ev kind-${esc(e.kind)}">
      <span class="t" title="${esc(dateTime(e.at))}">${time(e.at)}</span>
      <span class="id" data-task="${e.task_id}">#${e.task_id}</span>
      <span class="m">${esc(e.message)}</span></div>`).join("");
}

export function mount(root) {
  root.innerHTML = `
    <div class="cols">
      <section class="sec" id="recent">
        <div class="sec-head">
          <h2>Последние задачи</h2>
          <span class="hint" id="recent-hint"></span>
          <span class="grow"></span>
          <span class="muted" style="font-size:12px;display:flex;align-items:center;gap:6px"><span class="live-dot" id="live-dot"></span><span id="live-text">онлайн</span></span>
        </div>
        <div class="sec-body">
          <div class="toolbar">
            <div class="search-box">
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><circle cx="11" cy="11" r="7"/><path d="m20 20-3.5-3.5"/></svg>
              <input type="search" id="task-search" placeholder="Поиск по задачам: номер, название, репо, воркер… (/)" autocomplete="off">
            </div>
            <div class="filters" id="task-filters"></div>
            <span class="grow"></span>
            <button class="btn-ghost sm" id="toggle-activity" type="button" title="Показывать живую активность">Живая активность</button>
          </div>
          <div class="table-wrap">
            <div class="table-scroll">
              <table>
                <thead><tr><th>#</th><th>Задача</th><th>Статус</th><th class="hide-sm">Воркер</th><th class="hide-sm">Проверка</th><th>Затраты</th><th class="hide-sm">PR</th><th>Обновлено</th></tr></thead>
                <tbody id="tasks-body"></tbody>
              </table>
            </div>
          </div>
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
  $("task-search").addEventListener("input", e => {
    state.taskSearch = e.target.value;
    if (state.lastOverview) { renderTasks(state.lastOverview); }
  });
  $("task-search").value = state.taskSearch;
  $("toggle-activity").style.borderColor = state.showActivity ? "var(--info)" : "";
  $("toggle-activity").addEventListener("click", () => {
    state.showActivity = !state.showActivity;
    $("toggle-activity").style.borderColor = state.showActivity ? "var(--info)" : "";
    if (state.lastOverview) renderTasks(state.lastOverview);
  });
  $("events-clear").addEventListener("click", () => {
    state.eventsLimit = !state.eventsLimit;
    if (state.lastOverview) renderEvents(state.lastOverview);
  });
  root.addEventListener("click", e => {
    if (e.target.closest("[data-stop]")) return;
    const filter = e.target.closest("[data-filter]");
    if (filter) {
      state.taskFilter = filter.dataset.filter;
      localStorage.setItem("ac-filter", state.taskFilter);
      requestRender();
      if (filter.dataset.filter !== "all") document.getElementById("recent").scrollIntoView({ behavior: "smooth", block: "start" });
    }
  });
  root.addEventListener("keydown", e => {
    const row = e.target.closest && e.target.closest("[data-filter]");
    if (row && (e.key === "Enter" || e.key === " ")) { e.preventDefault(); row.click(); }
  });
}

export function render(d) {
  renderTasks(d);
  renderEvents(d);
}
