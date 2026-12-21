import { $, esc, tok, money, cacheHit } from "./core.mjs";

export function renderUsage(d) {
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

export function mount(root) {
  root.innerHTML = `
    <section class="sec" id="usage-sec">
      <div class="sec-head">
        <h2>Расход</h2>
        <span class="grow"></span>
      </div>
      <div class="sec-body">
        <div class="stat-grid usage" id="usage"></div>
        <div id="usage-details"></div>
      </div>
    </section>`;
}

export function render(d) {
  renderUsage(d);
}
