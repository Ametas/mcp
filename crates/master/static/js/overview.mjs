import { $, esc, STATUSES, state, money } from "./core.mjs";

export function renderCounts(d) {
  const c = d.counts || {};
  const el = $("counts");
  el.innerHTML = STATUSES.map(([k, l]) =>
    `<div class="stat clickable ${state.taskFilter === k ? "on" : ""}" data-filter="${k}" role="button" tabindex="0">
      <div class="bar-top s-${k}" style="background:currentColor"></div>
      <div class="n s-${k}">${c[k] || 0}</div><div class="l">${esc(l)}</div></div>`).join("");
  $("nav-tasks").textContent = String(d.tasks.length);
  $("counts-hint").textContent = "нажми на статус, чтобы отфильтровать список";
}

export function renderSummary(d) {
  const u = d.usage;
  const online = d.workers.filter(w => w.online);
  const busy = online.reduce((a, w) => a + w.slots_busy, 0);
  const total = online.reduce((a, w) => a + w.slots_total, 0);
  $("summary").textContent =
    `${online.length}/${d.workers.length} воркеров онлайн · агентов занято ${busy}/${total} · сегодня ${money(u.today.cost_usd, d.currency)}`;
  $("nav-workers").textContent = `${online.length}/${d.workers.length}`;
}

export function mount() {}

export function render(d) {
  renderCounts(d);
  renderSummary(d);
}
