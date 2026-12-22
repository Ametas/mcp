import { $, esc, gb, state, send, ICON } from "./core.mjs";
import { morph } from "./morph.mjs";
import { motionMode, setMotionMode } from "./motion.mjs";
import { checkDraft } from "./keys.mjs";

/* ---------- pure logic ---------- */
export function filterRepos(repos, query) {
  const q = String(query || "").trim().toLowerCase();
  if (!q) return repos || [];
  return (repos || []).filter(r => String(r.full_name || "").toLowerCase().includes(q));
}

export const REPO_SEARCH_MIN = 10;

function modelOptions(models) {
  return [...new Set(models)].sort();
}

function checkTitle(kind) {
  return kind === "review" ? "Пред-ревью" : "Проверка постановки";
}

/* ---------- github ---------- */
const GH_CONNECT_FORM = `
  <div>GitHub не подключён. Создай GitHub App, и GitHub сразу предложит выбрать репозитории для агентов.</div>
  <div class="err gh-public-warn">Сначала впиши public_url в master.toml и перезапусти мастер.</div>
  <form action="github/connect" method="get">
    <label class="field">Название приложения (уникальное на GitHub)<input name="name" placeholder="ai-cluster-…"></label>
    <label class="field">Организация<input name="org" placeholder="пусто: личный аккаунт"></label>
    <button class="btn" type="submit">Подключить GitHub</button>
  </form>`;

const rendered = {};
const ghConnectDraft = { name: "", org: "" };

function captureConnectForm(el) {
  const form = el.querySelector("form");
  if (!form) return;
  const name = form.elements?.name, org = form.elements?.org;
  if (name) ghConnectDraft.name = name.value;
  if (org) ghConnectDraft.org = org.value;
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
    captureConnectForm(el);
    morph(el, GH_CONNECT_FORM);
    const form = el.querySelector("form");
    const name = form?.elements?.name, org = form?.elements?.org;
    if (name) name.value = ghConnectDraft.name;
    if (org) org.value = ghConnectDraft.org;
    const warn = el.querySelector(".gh-public-warn");
    if (warn) warn.hidden = !!(g && g.public_url_set);
    return;
  }
  const insts = (g.installations || []).map(i =>
    `<span class="inst"><b>${esc(i.account)}</b><span class="muted">${i.repository_selection === "all" ? "все репозитории" : "выбранные"}</span>
     <a href="${esc(i.settings_url)}" target="_blank" rel="noopener">настроить</a></span>`).join("");
  const repos = g.repos || [];
  const query = el.querySelector("[data-gh-repos-search]")?.value || "";
  const visible = filterRepos(repos, query);
  const repoChips = visible.length
    ? visible.map(r => `<span class="chip" data-key="repo-${esc(r.full_name)}">${esc(r.full_name)}</span>`).join("")
    : `<span class="muted">${repos.length ? "ничего не найдено" : "Нет доступных репозиториев"}</span>`;
  const search = repos.length > REPO_SEARCH_MIN
    ? `<label class="gh-search"><span class="sr-only">Поиск по репозиториям</span>
        <input type="search" data-gh-repos-search placeholder="Найти репозиторий" aria-label="Найти репозиторий" value="${esc(query)}"></label>`
    : "";
  morph(el, `
    <div class="line">
      <span>Приложение <a href="${esc(g.app.html_url)}" target="_blank" rel="noopener"><b>${esc(g.app.name)}</b></a></span>
      <div class="gh-inst">${insts || '<span class="muted">ещё не установлено</span>'}</div>
      <a class="btn sm" href="${esc(g.install_url)}">Выбрать репозитории</a>
    </div>
    ${g.error ? `<div class="err">${esc(g.error)}</div>` : ""}
    ${repos.length ? `<div class="gh-repos-head">${search}<span class="muted" data-gh-repos-count>${visible.length} из ${repos.length}</span></div>
      <div class="chips" data-gh-repos>${repoChips}</div>` : `<div class="chips"><span class="muted">Нет доступных репозиториев</span></div>`}`);
}

function filterGithubRepos() {
  const el = $("github-box");
  const g = state.github;
  if (!el || !g || !g.connected) return;
  const input = el.querySelector("[data-gh-repos-search]");
  const box = el.querySelector("[data-gh-repos]");
  const count = el.querySelector("[data-gh-repos-count]");
  if (!input || !box) return;
  const repos = g.repos || [];
  const visible = filterRepos(repos, input.value);
  morph(box, visible.length
    ? visible.map(r => `<span class="chip" data-key="repo-${esc(r.full_name)}">${esc(r.full_name)}</span>`).join("")
    : '<span class="muted">ничего не найдено</span>');
  if (count) count.textContent = `${visible.length} из ${repos.length}`;
}

/* ---------- task checks ---------- */
const checkEdits = { review: null, spec_check: null };
const checkError = { review: "", spec_check: "" };

function currentCheck(kind, savedIn, editsIn) {
  const saved = savedIn !== undefined ? savedIn : (kind === "review" ? state.review : state.spec_check);
  const edits = editsIn !== undefined ? editsIn : checkEdits[kind];
  const draft = checkDraft(saved, edits || {}, kind === "review" ? "review" : "spec");
  const pick = (key, fallback) => edits && Object.prototype.hasOwnProperty.call(edits, key) ? edits[key] : fallback;
  const enabled = edits && Object.prototype.hasOwnProperty.call(edits, "enabled")
    ? !!edits.enabled
    : !!saved?.enabled || !!(edits && edits.model);
  const model = pick("model", saved?.model || null) || null;
  return { saved, edits, draft, enabled, model };
}

export function checkCardHtml(kind, capacity, names, savedIn, editsIn) {
  const { saved, edits, draft, enabled, model } = currentCheck(kind, savedIn, editsIn);
  const title = checkTitle(kind);
  const editing = edits != null;
  const engine = draft.body.engine === "opencode" ? "opencode" : "builtin";
  const builtin = engine !== "opencode";
  const mode = kind === "review"
    ? `<div class="check-mode">
        <label class="field"><span class="label">Режим</span>
          <select data-check-engine="review">
            <option value="builtin"${builtin ? " selected" : ""}>Встроенный</option>
            <option value="opencode"${!builtin ? " selected" : ""}>OpenCode в контейнере</option>
          </select></label>
        <div class="field-hint">${builtin ? "Читает код без контейнера, почти не занимает память" : "Полный агент, занимает память ниже на каждое ревью"}</div>
      </div>`
    : "";
  const limits = kind === "review"
    ? `<div class="check-limits">
        <label class="field"><span class="label">Максимум раундов</span><input name="max_rounds" type="number" min="0" max="20" required value="${esc(draft.body.max_rounds ?? "")}"></label>
        <label class="field"><span class="label">Тайм-аут, мин</span><input name="timeout_min" type="number" min="1" max="1440" required value="${esc(draft.body.timeout_min ?? "")}"></label>
        <label class="field" data-builtin-only${builtin ? "" : " hidden"}><span class="label">Максимум шагов</span><input name="max_steps" type="number" min="5" max="100" required value="${esc(draft.body.max_steps ?? "")}"></label>
        <label class="field"><span class="label">Глубина размышлений</span>
          <select name="effort">${[["", "По умолчанию модели"], ["low", "low"], ["medium", "medium"], ["high", "high"], ["xhigh", "xhigh"]]
            .map(([v, l]) => `<option value="${v}"${(draft.body.effort || "") === v ? " selected" : ""}>${esc(l)}</option>`).join("")}</select></label>
        <label class="field" data-open-only${builtin ? " hidden" : ""}><span class="label">Память, МБ</span><input name="memory_mb" type="number" min="64" required value="${esc(draft.body.memory_mb ?? "")}"></label>
        <label class="field" data-open-only${builtin ? " hidden" : ""}><span class="label">CPU, ядер</span><input name="cpus" type="number" min="0.01" step="any" required value="${esc(draft.body.cpus ?? "")}"></label>
      </div>`
    : "";
  const list = modelOptions([...names, ...(saved?.model ? [saved.model] : []), ...(model ? [model] : [])]);
  const options = ['<option value="">Выбери модель</option>',
    ...list.map(m => `<option value="${esc(m)}"${m === model ? " selected" : ""}>${esc(m)}</option>`)].join("");
  const noModel = enabled && !model;
  const err = checkError[kind];
  const savedBadge = saved?.enabled && saved?.model
    ? '<span class="badge s-merged" data-saved-state>включено</span>'
    : '<span class="badge s-cancelled" data-saved-state>выключено</span>';
  const dirtyBadge = draft.dirty && editing ? '<span class="badge s-review" data-dirty-state>не сохранено</span>' : "";
  const noKey = model && !(capacity[model]?.keys > 0);
  const message = noModel
    ? `<span class="error" data-check-error>${esc(err || "Выбери модель, чтобы включить проверку")}</span>`
    : (noKey ? '<span class="hint">у модели нет ключа</span>' : "");
  const desc = kind === "review"
    ? "После работы агента вторая модель проверяет изменения и сама возвращает их на доработку."
    : "До создания задачи дешёвая модель читает ТЗ и возвращает оркестратору замечания, если оно плохое.";
  return `<article class="card check-card" data-key="check-${kind}" data-check-card="${kind}">
    <div class="check-head">
      <h3>${esc(title)}</h3>
      <span class="badges" data-check-badges>${savedBadge}${dirtyBadge}</span>
      <span class="grow"></span>
      <label class="check-switch"><span class="sr-only">Включено: ${esc(title)}</span>
        <input class="switch" type="checkbox" role="switch" data-check-enabled="${kind}"${enabled ? " checked" : ""}></label>
    </div>
    <p class="check-desc">${esc(desc)}</p>
    <div class="check-controls">
      <label class="field check-model"><span class="label">Модель</span>
        <select data-check-model="${kind}"${noModel ? ' aria-invalid="true" class="invalid"' : ""}>${options}</select>
        ${message}
      </label>
      ${mode}
      ${limits}
    </div>
    <div class="check-foot">
      <span class="err" data-check-save-err>${esc(err && !noModel ? err : "")}</span>
      <button class="btn-ghost sm" type="button" data-check-reset="${kind}"${draft.dirty ? "" : " hidden"}>Отменить</button>
      <button class="btn sm" type="button" data-check-save="${kind}"${draft.dirty ? "" : " hidden"}>Сохранить</button>
    </div>
  </article>`;
}

function renderChecks(d) {
  const el = $("checks-box");
  if (!el) return;
  const names = (state.keys || []).filter(k => k.enabled).flatMap(k => k.models || []);
  morph(el, `<div class="check-grid">${checkCardHtml("spec_check", d.models || {}, names)}${checkCardHtml("review", d.models || {}, names)}</div>`);
}

function refreshChecks() {
  renderChecks({ spec_check: state.spec_check, review: state.review, models: state.models });
}

function applyCheckEdit(kind, patch) {
  const saved = kind === "review" ? state.review : state.spec_check;
  if (!saved) return;
  const next = { ...(checkEdits[kind] || {}), ...patch };
  // An empty effort is the model's default: treat "" and null the same.
  if (Object.prototype.hasOwnProperty.call(patch, "effort") && !patch.effort) next.effort = null;
  if (Object.prototype.hasOwnProperty.call(patch, "model") && patch.model && !Object.prototype.hasOwnProperty.call(patch, "enabled")) {
    // Choosing a model while the switch is off turns the switch on.
    next.enabled = true;
  }
  const draft = checkDraft(saved, next, kind === "review" ? "review" : "spec");
  checkEdits[kind] = draft.dirty ? next : null;
  if (checkError[kind] === "Выбери модель, чтобы включить проверку") checkError[kind] = "";
  refreshChecks();
}

async function saveCheck(kind) {
  const { saved, draft } = currentCheck(kind);
  if (!saved) return;
  if (!draft.valid) {
    checkError[kind] = "Выбери модель, чтобы включить проверку";
    refreshChecks();
    $("checks-box")?.querySelector(`[data-check-model="${kind}"]`)?.focus();
    return;
  }
  // The limits are not in a <form>, so check them here.
  const controls = $("checks-box")?.querySelectorAll(`[data-check-card="${kind}"] input[name], [data-check-card="${kind}"] select[name]`) || [];
  if (![...controls].filter(el => !el.closest("[hidden]")).every(input => input.reportValidity())) return;
  const errEl = $("checks-box")?.querySelector(`[data-check-card="${kind}"] [data-check-save-err]`);
  const ok = kind === "review"
    ? await send("PUT", "api/review-settings", draft.body, errEl, "Настройки сохранены")
    : await send("POST", "api/spec-check", draft.body, errEl, "Настройки сохранены");
  if (ok) {
    checkEdits[kind] = null;
    checkError[kind] = "";
  }
}

/* ---------- display ---------- */
export function noticeTtlPayload(raw) {
  return { minutes: Number(raw) };
}

export function reminderDelayPayload(raw) {
  return { minutes: Number(raw) };
}

function renderCurrency(d) {
  const cur = d.currency;
  const curInput = $("currency-input");
  // Keep an unsaved edit: refresh the field only while it holds the saved value.
  if (curInput && document.activeElement !== curInput && curInput.value === curInput.defaultValue) curInput.value = cur;
  if (curInput) curInput.defaultValue = cur;
}

function renderNoticeTtl(d) {
  const form = $("noticeTtlForm");
  if (form) form.hidden = !d.tg_bot;
  const ttl = d.tg_notice_ttl_min;
  const input = $("notice-ttl-input");
  if (!input || ttl == null) return;
  const value = String(ttl);
  // Keep an unsaved edit: refresh the field only while it holds the saved value.
  if (document.activeElement !== input && input.value === input.defaultValue) input.value = value;
  input.defaultValue = value;
}

function renderReminderDelay(d) {
  const form = $("reminderDelayForm");
  if (form) form.hidden = !d.tg_bot;
  const delay = d.tg_reminder_min;
  const input = $("reminder-delay-input");
  if (!input || delay == null) return;
  const value = String(delay);
  // Keep an unsaved edit: refresh the field only while it holds the saved value.
  if (document.activeElement !== input && input.value === input.defaultValue) input.value = value;
  input.defaultValue = value;
}

function syncMotionControl() {
  const mode = motionMode();
  document.querySelectorAll("#motion-seg input[name=motion]").forEach(input => {
    input.checked = input.value === mode;
  });
}

function renderDisplay(d) {
  renderCurrency(d);
  renderNoticeTtl(d);
  renderReminderDelay(d);
  syncMotionControl();
}

export function render(d) {
  const githubKey = JSON.stringify([d.github]);
  if (rendered.github !== githubKey) {
    rendered.github = githubKey;
    renderGithub(d.github);
  }
  const checksKey = JSON.stringify([d.review, d.spec_check, d.models, checkEdits, checkError]);
  if (rendered.checks !== checksKey) {
    rendered.checks = checksKey;
    renderChecks(d);
  }
  const displayKey = JSON.stringify([d.currency, d.tg_notice_ttl_min, d.tg_reminder_min, d.tg_bot, motionMode()]);
  if (rendered.display !== displayKey) {
    rendered.display = displayKey;
    renderDisplay(d);
  }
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
        <div id="checks-box"></div>
      </div>
    </section>

    <section class="sec" id="display">
      <div class="sec-head">
        <h2>Отображение</h2>
      </div>
      <div class="sec-body">
        <div class="card display-card">
          <form id="currencyForm" class="display-row">
            <label class="field"><span class="label">Валюта</span>
              <input id="currency-input" name="currency" type="text" maxlength="16" required autocomplete="off"></label>
            <button class="btn-ghost sm" type="submit">Сохранить</button>
            <span class="err" id="currencyErr"></span>
          </form>
          <form id="noticeTtlForm" class="display-row" hidden>
            <label class="field"><span class="label">Удалять уведомления Telegram через, мин</span>
              <input id="notice-ttl-input" name="minutes" type="number" min="0" max="2820" step="1" required>
              <span class="hint">0 — не удалять</span></label>
            <button class="btn-ghost sm" type="submit">Сохранить</button>
            <span class="err" id="noticeTtlErr"></span>
          </form>
          <form id="reminderDelayForm" class="display-row" hidden>
            <label class="field"><span class="label">Напоминать о задачах без решения через, мин</span>
              <input id="reminder-delay-input" name="minutes" type="number" min="0" max="1440" step="1" required>
              <span class="hint">0 — не напоминать</span></label>
            <button class="btn-ghost sm" type="submit">Сохранить</button>
            <span class="err" id="reminderDelayErr"></span>
          </form>
          <div class="display-row">
            <div class="field"><span class="label" id="motion-label">Анимации</span>
              <span class="hint">Применяется сразу</span></div>
            <div class="segmented" id="motion-seg" role="radiogroup" aria-labelledby="motion-label">
              <label><input type="radio" name="motion" value="auto"> Как в системе</label>
              <label><input type="radio" name="motion" value="on"> Включены</label>
              <label><input type="radio" name="motion" value="off"> Выключены</label>
            </div>
          </div>
        </div>
      </div>
    </section>`;
  $("currencyForm").addEventListener("submit", async e => {
    e.preventDefault();
    const f = e.target.elements;
    const value = f.currency.value;
    // Saved: let the next refresh show the server's (trimmed) value.
    if (await send("POST", "api/currency", { currency: value }, $("currencyErr"), "Валюта сохранена")) f.currency.defaultValue = value;
  });
  $("noticeTtlForm").addEventListener("submit", async e => {
    e.preventDefault();
    const f = e.target.elements;
    const value = Number(f.minutes.value);
    if (await send("POST", "api/notice-ttl", noticeTtlPayload(f.minutes.value), $("noticeTtlErr"), "Настройки сохранены")) f.minutes.defaultValue = String(value);
  });
  $("reminderDelayForm").addEventListener("submit", async e => {
    e.preventDefault();
    const f = e.target.elements;
    const value = Number(f.minutes.value);
    if (await send("POST", "api/reminder-delay", reminderDelayPayload(f.minutes.value), $("reminderDelayErr"), "Настройки сохранены")) f.minutes.defaultValue = String(value);
  });
  $("motion-seg").addEventListener("change", e => {
    const input = e.target && typeof e.target.closest === "function" ? e.target.closest("input[name=motion]") : null;
    if (!input) return;
    setMotionMode(input.value);
    rendered.display = null;
  });
  const box = $("checks-box");
  box.addEventListener("change", e => {
    if (!e.target || typeof e.target.closest !== "function") return;
    const enabled = e.target.closest("[data-check-enabled]");
    if (enabled) {
      const kind = enabled.dataset.checkEnabled;
      const modelSel = box.querySelector(`[data-check-model="${kind}"]`);
      if (enabled.checked && !modelSel?.value) {
        enabled.checked = false;
        if (modelSel) {
          modelSel.classList.add("invalid");
          modelSel.setAttribute("aria-invalid", "true");
          modelSel.focus();
        }
        return;
      }
      applyCheckEdit(kind, { enabled: enabled.checked });
      return;
    }
    const model = e.target.closest("[data-check-model]");
    if (model) {
      const kind = model.dataset.checkModel;
      applyCheckEdit(kind, model.value ? { model: model.value, enabled: true } : { model: null, enabled: false });
      return;
    }
    const engine = e.target.closest("[data-check-engine]");
    if (engine) applyCheckEdit("review", { engine: engine.value });
    const effort = e.target.closest('[data-check-card="review"] select[name="effort"]');
    if (effort) applyCheckEdit("review", { effort: effort.value });
  });
  box.addEventListener("input", e => {
    if (!e.target || typeof e.target.closest !== "function") return;
    const input = e.target.closest("[data-check-card] input[name]");
    if (!input) return;
    const card = input.closest("[data-check-card]");
    const kind = card.dataset.checkCard;
    if (["max_rounds", "timeout_min", "memory_mb", "cpus", "max_steps"].includes(input.name)) {
      applyCheckEdit(kind, { [input.name]: input.value });
    }
  });
  box.addEventListener("click", e => {
    if (!e.target || typeof e.target.closest !== "function") return;
    const save = e.target.closest("[data-check-save]");
    if (save) { saveCheck(save.dataset.checkSave); return; }
    const reset = e.target.closest("[data-check-reset]");
    if (reset) {
      checkEdits[reset.dataset.checkReset] = null;
      checkError[reset.dataset.checkReset] = "";
      refreshChecks();
    }
  });
  $("github-box").addEventListener("input", e => {
    if (e.target && typeof e.target.closest === "function" && e.target.closest("[data-gh-repos-search]")) filterGithubRepos();
  });
  syncMotionControl();
}
