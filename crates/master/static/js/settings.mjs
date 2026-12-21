import { $, esc, gb, state, send } from "./core.mjs";
import { openDialog } from "./ui.mjs";

export function renderGithub(g) {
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

// One control for "off" and "which model", so a chosen model is never saved as off.
function fillCheckModels(select, cfg) {
  const models = new Set(state.keys.filter(k => k.enabled).flatMap(k => k.models));
  if (cfg.enabled && cfg.model) models.add(cfg.model);
  select.replaceChildren(new Option("Выключено", ""), ...[...models].sort().map(m => new Option(m, m)));
  select.value = cfg.enabled && cfg.model ? cfg.model : "";
}

function checkState(cfg, models, details) {
  if (!cfg?.enabled || !cfg.model) return `<span class="badge s-cancelled">выключено</span>`;
  const noKey = !(models?.[cfg.model]?.keys > 0);
  return `<span class="badge s-merged">включено</span>
    <span class="chip ${noKey ? "nokey" : ""}">${esc(cfg.model)}${noKey ? '<span class="c-meta">· нет ключа</span>' : ""}</span>
    ${details ? `<span class="cell-sub">${esc(details)}</span>` : ""}`;
}

export function renderChecks(d) {
  const r = d.review;
  $("spec-check-state").innerHTML = checkState(d.spec_check, d.models, "");
  $("review-state").innerHTML = checkState(r, d.models,
    r ? `доработок: до ${r.max_rounds} · ${r.timeout_min} мин · ${gb(r.memory_mb)}` : "");
}

export function renderCurrency(d) {
  const cur = d.currency;
  const curInput = $("currency-input");
  // Keep an unsaved edit: refresh the field only while it holds the saved value.
  if (curInput && document.activeElement !== curInput && curInput.value === curInput.defaultValue) curInput.value = cur;
  if (curInput) curInput.defaultValue = cur;
}

export function mount(root) {
  root.innerHTML = `
    <section class="sec" id="github">
      <div class="sec-head">
        <h2>GitHub</h2>
      </div>
      <div class="sec-body">
        <div class="card gh" id="github-box"></div>
      </div>
    </section>

    <section class="sec" id="checks">
      <div class="sec-head">
        <h2>Проверки задач</h2>
        <span class="hint">для всех репозиториев</span>
      </div>
      <div class="sec-body">
        <div class="card checks">
          <div class="check-row">
            <div class="check-text"><b>Проверка постановки</b>
              <div class="cell-sub">До создания задачи дешёвая модель читает ТЗ и возвращает оркестратору замечания, если оно плохое.</div></div>
            <div class="check-state" id="spec-check-state"></div>
            <button class="btn-ghost sm" type="button" id="spec-check-settings-btn">Настроить</button>
          </div>
          <div class="check-row">
            <div class="check-text"><b>Пред-ревью</b>
              <div class="cell-sub">После работы агента вторая модель проверяет изменения и сама возвращает их на доработку.</div></div>
            <div class="check-state" id="review-state"></div>
            <button class="btn-ghost sm" type="button" id="review-settings-btn">Настроить</button>
          </div>
        </div>
      </div>
    </section>

    <section class="sec" id="display">
      <div class="sec-head">
        <h2>Отображение</h2>
        <span class="grow"></span>
        <form id="currencyForm" class="currency-form">
          <label class="hint" for="currency-input">Валюта</label>
          <input id="currency-input" name="currency" type="text" maxlength="16" required autocomplete="off">
          <button class="btn-ghost sm" type="submit">Сохранить</button>
          <span class="err" id="currencyErr"></span>
        </form>
      </div>
    </section>

    <dialog id="reviewDialog">
      <div class="dlg-head"><h3>Пред-ревью</h3></div>
      <form id="reviewForm">
        <label class="wide">Кто проверяет<select name="model"></select></label>
        <label>Максимум раундов<input name="max_rounds" type="number" min="0" max="20" required></label>
        <label>Тайм-аут, мин<input name="timeout_min" type="number" min="1" max="1440" required></label>
        <label>Память, МБ<input name="memory_mb" type="number" min="64" required></label>
        <label>CPU, ядер<input name="cpus" type="number" min="0.01" step="any" required></label>
        <div class="buttons"><span class="err" id="reviewErr"></span>
          <button class="btn-ghost" type="button" id="review-close">Отмена</button><button class="btn" type="submit">Сохранить</button></div>
      </form>
    </dialog>

    <dialog id="specCheckDialog">
      <div class="dlg-head"><h3>Проверка постановки</h3></div>
      <form id="specCheckForm">
        <label class="wide">Кто проверяет<select name="model"></select></label>
        <div class="buttons"><span class="err" id="specCheckErr"></span>
          <button class="btn-ghost" type="button" id="spec-check-close">Отмена</button><button class="btn" type="submit">Сохранить</button></div>
      </form>
    </dialog>`;
  $("review-settings-btn").addEventListener("click", () => {
    const r = state.review;
    if (!r) return;
    const f = $("reviewForm").elements;
    fillCheckModels(f.model, r);
    for (const key of ["max_rounds", "timeout_min", "memory_mb", "cpus"]) f[key].value = r[key];
    $("reviewErr").textContent = "";
    openDialog($("reviewDialog"));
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
    openDialog($("specCheckDialog"));
  });
  $("spec-check-close").addEventListener("click", () => $("specCheckDialog").close());
  $("specCheckForm").addEventListener("submit", async e => {
    e.preventDefault();
    const f = e.target.elements;
    const body = { enabled: !!f.model.value, model: f.model.value || null };
    if (await send("POST", "api/spec-check", body, $("specCheckErr"), "Настройки сохранены")) $("specCheckDialog").close();
  });
}

export function render(d) {
  renderGithub(d.github);
  renderChecks(d);
  renderCurrency(d);
}
