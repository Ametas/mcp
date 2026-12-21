import { $, esc, secs, gb } from "./core.mjs";

export function renderWorkers(d) {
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

export function mount(root) {
  root.innerHTML = `
    <section class="sec" id="workers">
      <div class="sec-head">
        <h2>Воркеры</h2>
        <span class="hint" id="workers-hint"></span>
      </div>
      <div class="sec-body">
        <div class="worker-grid" id="worker-list"></div>
      </div>
    </section>`;
}

export function render(d) {
  renderWorkers(d);
}
