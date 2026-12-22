import { $, esc, secs, gb, ICON } from "./core.mjs";
import { morph } from "./morph.mjs";

export function fits(capacityMb, perTaskMb, slots) {
  const cap = Number(capacityMb);
  const per = Number(perTaskMb);
  const n = Number(slots);
  if (!Number.isFinite(cap) || cap <= 0) return 0;
  if (!Number.isFinite(per) || per <= 0) return 0;
  if (!Number.isFinite(n) || n <= 0) return 0;
  return Math.min(Math.floor(cap / per), Math.floor(n));
}

function workerData(w, d) {
  const role = w.role === "reviewer" ? "reviewer" : "coder";
  const online = !!w.online;
  const capacity = w.memory_capacity_mb;
  const used = w.memory_used_mb;
  const reserved = Number.isFinite(w.memory_reserved_mb) ? w.memory_reserved_mb : 0;
  const hasCapacity = Number.isFinite(capacity) && capacity > 0;
  const measured = hasCapacity && Number.isFinite(used);
  const pct = value => hasCapacity ? Math.max(0, Math.min(100, Math.round(value / capacity * 100))) : 0;
  const slotsTotal = Math.max(0, Number(w.slots_total) || 0);
  const slotsBusy = Math.max(0, Math.min(slotsTotal, Number(w.slots_busy) || 0));

  // A reviewer runs reviews only: its limit comes from the pre-review settings, not the sandboxes.
  // The built-in reviewer reserves 128 MB per review, so slots are the only limit.
  const builtin = d && d.review && d.review.engine === "builtin";
  const reviewMb = builtin ? 128 : d && d.review && d.review.memory_mb;
  const sources = role === "reviewer"
    ? (reviewMb ? [{ name: "пред-ревью", memory_mb: reviewMb, unit: "на ревью" }] : [])
    : (((d && d.sandboxes) || []).filter(s => s.enabled).map(s => ({
      name: s.name, memory_mb: s.memory_mb, unit: s.unit || "на задачу",
    })));

  return {
    name: w.name,
    role,
    roleLabel: role === "reviewer" ? "ревьюер" : "кодер",
    version: w.version,
    online,
    offline: !online,
    conflict: !!w.conflict,
    statusText: online ? "на связи" : `нет связи ${secs(w.last_seen_sec)}`,
    heartbeatText: `heartbeat ${secs(w.last_seen_sec)} назад`,
    slotsTotal,
    slotsBusy,
    slots: Array.from({ length: slotsTotal }, (_, i) => i < slotsBusy),
    memory: {
      measured,
      capacityMb: hasCapacity ? capacity : null,
      usedMb: Number.isFinite(used) ? used : null,
      reservedMb: reserved,
      usedPct: pct(used),
      reservedPct: pct(reserved),
      text: measured ? `${gb(used)} из ${gb(capacity)}` : "память не измеряется",
      reservedText: `зарезервировано ${gb(reserved)}`,
    },
    sizes: sources.map(s => ({
      name: s.name,
      memoryMb: s.memory_mb,
      unit: s.unit || "на задачу",
      fits: hasCapacity ? fits(capacity, s.memory_mb, slotsTotal) : null,
    })),
  };
}

export function sortWorkers(workers) {
  const rank = w => !w.online ? 2 : w.role === "reviewer" ? 1 : 0;
  return [...(workers || [])].sort((a, b) =>
    rank(a) - rank(b) || String(a.name ?? "").localeCompare(String(b.name ?? "")));
}

function memoryHtml(memory) {
  if (!memory.measured && !memory.capacityMb) {
    return `<div class="w-mem-missing">${esc(memory.text)}</div>`;
  }
  const capacity = memory.capacityMb ? gb(memory.capacityMb) : "";
  const reservedText = memory.measured
    ? memory.reservedText
    : `${memory.reservedText} из ${capacity}`;
  const aria = memory.measured
    ? `используется ${memory.text}, ${memory.reservedText}`
    : `${memory.text}, ${reservedText}`;
  return `<div class="w-mem">
    <div class="w-mem-label">
      <span>${esc(memory.text)}</span>
      <span>${esc(reservedText)}</span>
    </div>
    <div class="w-mem-bar" role="img" aria-label="${esc(aria)}">
      <i class="w-mem-reserved" style="transform:scaleX(${memory.reservedPct / 100})"></i>
      ${memory.measured ? `<i class="w-mem-used" style="transform:scaleX(${memory.usedPct / 100})"></i>` : ""}
    </div>
  </div>`;
}

function sizesHtml(sizes) {
  if (!sizes.length) return "";
  return `<div class="w-fits">
    <div class="w-label">поместится</div>
    <ul class="w-fits-list">${sizes.map(s => `<li class="w-fit" data-key="fit-${esc(s.name)}">
      <span class="w-fit-name">${esc(s.name)}</span>
      <span class="w-fit-mem">${esc(gb(s.memoryMb))} ${esc(s.unit)}</span>
      <span class="w-fit-n">→ ${s.fits == null ? "—" : esc(s.fits)}</span>
    </li>`).join("")}</ul>
  </div>`;
}

function workerCard(v) {
  const slots = v.slots.map((busy, i) =>
    `<span class="w-slot${busy ? " busy" : ""}" title="${busy ? "занят" : "свободен"} ${i + 1}"></span>`).join("");
  return `<article class="card worker${v.online ? "" : " offline"}" data-key="worker-${esc(v.name)}">
    <div class="w-head">
      <span class="w-name" title="${esc(v.name)}">${esc(v.name)}</span>
      <span class="w-badges">
        <span class="tag">${esc(v.roleLabel)}</span>
        <span class="tag">v${esc(v.version)}</span>
        ${v.conflict ? '<span class="badge s-failed" title="Два процесса сердебитятся с этим именем">конфликт имён</span>' : ""}
        <span class="badge w-status ${v.online ? "online" : "offline"}">${esc(v.statusText)}</span>
      </span>
    </div>
    <div class="w-meta">${esc(v.heartbeatText)} · слотов занято <b>${esc(v.slotsBusy)}/${esc(v.slotsTotal)}</b></div>
    ${memoryHtml(v.memory)}
    <div class="w-slots" aria-label="слоты: занято ${v.slotsBusy} из ${v.slotsTotal}">${slots}</div>
    ${sizesHtml(v.sizes)}
  </article>`;
}

export function workerView(w, d) {
  return workerCard(workerData(w, d));
}

export function renderWorkers(d) {
  const el = $("worker-list");
  if (!el) return;
  const workers = sortWorkers(d.workers);
  const hint = $("workers-hint");
  if (hint) hint.textContent = workers.length ? `${workers.filter(w => w.online).length} из ${workers.length} на связи` : "";
  const html = workers.length
    ? workers.map(w => workerView(w, d)).join("")
    : `<div class="empty-state" data-key="workers-empty">${ICON.alert}<p>Ни один воркер ещё не подключился.</p></div>`;
  morph(el, html);
}

export function mount(root) {
  root.innerHTML = `
    <section class="sec" id="workers">
      <div class="sec-head">
        <h2>Воркеры</h2>
        <span class="hint" id="workers-hint"></span>
      </div>
      <div class="worker-grid" id="worker-list"></div>
    </section>`;
}

export function render(d) {
  renderWorkers(d);
}
