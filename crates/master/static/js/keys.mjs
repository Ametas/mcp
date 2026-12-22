import { $, esc, tok, money, ICON, state, toast, send, numOrNull } from "./core.mjs";
import { morph } from "./morph.mjs";
import { openDialog, confirmDialog } from "./ui.mjs";
import { chipInput } from "./chips.mjs";

/* ---------- pure logic ---------- */
const has = (obj, key) => obj != null && Object.prototype.hasOwnProperty.call(obj, key);

function toPrice(v, fallback) {
  if (v == null) return fallback;
  const s = String(v).trim();
  if (s === "") return fallback;
  const n = Number(s);
  return Number.isFinite(n) ? n : fallback;
}

function setOwn(obj, key, value) {
  Object.defineProperty(obj, key, { value, enumerable: true, writable: true, configurable: true });
}

/* Per-model prices for a key body: a row with both fields empty is left out,
   so the model uses the key's default prices; a single filled field takes the
   other value from the defaults. */
export function priceBody(models, draft, defaults = {}) {
  const out = Object.create(null);
  const seen = new Set();
  for (const m of models || []) {
    if (m == null) continue;
    const name = String(m);
    if (!name || seen.has(name)) continue;
    seen.add(name);
    const row = draft && (typeof draft.get === "function" ? draft.get(name) : draft[name]);
    if (!row) continue;
    const input = row.input == null ? "" : String(row.input).trim();
    const output = row.output == null ? "" : String(row.output).trim();
    if (input === "" && output === "") continue;
    setOwn(out, name, {
      input: toPrice(input, toPrice(defaults.input, 0)),
      output: toPrice(output, toPrice(defaults.output, 0)),
    });
  }
  return out;
}

/* A check is one switch plus a model: on without a model is never valid, and
   choosing a model while the switch is off turns the switch on. */
export function checkDraft(saved, edits, kind = "review") {
  const base = saved || {};
  const patch = edits || {};
  const hasSwitch = has(patch, "enabled");
  const hasModel = has(patch, "model");
  const model = (hasModel ? patch.model : base.model) || null;
  let enabled = hasSwitch ? !!patch.enabled : !!base.enabled;
  if (hasModel && patch.model && !hasSwitch) enabled = true;
  const valid = !enabled || !!model;
  const limits = kind === "review" ? ["max_rounds", "timeout_min", "memory_mb", "cpus", "max_steps"] : [];
  const texts = kind === "review" ? ["engine", "effort"] : [];
  const body = { enabled: enabled && !!model, model };
  for (const key of limits) {
    const v = has(patch, key) ? patch[key] : base[key];
    body[key] = v == null || v === "" ? null : Number(v);
  }
  const text = (src, key) => {
    const v = src[key];
    return v == null || v === "" ? null : String(v);
  };
  for (const key of texts) body[key] = text(has(patch, key) ? patch : base, key);
  const dirty = !saved || enabled !== !!base.enabled || model !== (base.model || null) ||
    limits.some(key => {
      const v = body[key];
      return v == null ? base[key] != null : v !== Number(base[key]);
    }) || texts.some(key => text(has(patch, key) ? patch : base, key) !== text(base, key));
  return { dirty, valid, body };
}

/* ---------- keys ---------- */
let editingKey = null;
let keyFormChips = null;
const modelPricesDraft = new Map();
const keyChecks = new Map();
const keyChecking = new Set();
const renderedInputs = {};

function renderModelPrices() {
  const f = $("keyForm");
  const el = $("modelPrices");
  const models = [...new Set(keyFormChips ? keyFormChips.value : [])];
  const cur = state.currency;
  const defIn = f.price_input.value || "0";
  const defOut = f.price_output.value || "0";
  const rows = models.map(m => {
    const p = modelPricesDraft.get(m) || { input: "", output: "" };
    return `<tr data-key="model-${esc(m)}" data-model="${esc(m)}"><td class="mono">${esc(m)}</td>
      <td><input class="mp-input" type="number" step="any" min="0" placeholder="${esc(defIn)}" value="${esc(p.input)}" aria-label="Вход за 1M, ${esc(m)}"></td>
      <td><input class="mp-output" type="number" step="any" min="0" placeholder="${esc(defOut)}" value="${esc(p.output)}" aria-label="Выход за 1M, ${esc(m)}"></td></tr>`;
  }).join("");
  const html = models.length
    ? `<div class="table-wrap model-prices"><table>
        <thead><tr><th>Модель</th><th>Вход за 1M, ${esc(cur)}</th><th>Выход за 1M, ${esc(cur)}</th></tr></thead>
        <tbody>${rows}</tbody></table></div>
        <div class="field-hint">Оба поля пусты — модель использует цены ключа по умолчанию. Если заполнено только одно поле, второе при сохранении берётся из текущих цен ключа.</div>`
    : `<div class="field-hint">Укажи модели, чтобы задать им отдельные цены.</div>`;
  morph(el, html);
}

function editKey(id) {
  const k = state.keys.find(x => x.id === id);
  editingKey = k ? k.id : null;
  const f = $("keyForm");
  f.reset();
  $("keyErr").textContent = "";
  $("keyTitle").textContent = k ? "Ключ " + k.name : "Новый ключ";
  f.api_key.placeholder = k ? "пусто: оставить " + k.api_key_masked : "sk-…";
  modelPricesDraft.clear();
  if (k) {
    f.name.value = k.name; f.base_url.value = k.base_url; f.api_format.value = k.api_format;
    f.max_concurrent.value = k.max_concurrent; f.price_input.value = k.price_input; f.price_output.value = k.price_output;
    f.context_limit.value = k.context_limit ?? ""; f.output_limit.value = k.output_limit ?? ""; f.enabled.checked = k.enabled;
    for (const [m, p] of Object.entries(k.model_prices || {})) modelPricesDraft.set(m, { input: String(p.input), output: String(p.output) });
  }
  if (keyFormChips) keyFormChips.value = k ? k.models : [];
  renderModelPrices();
  openDialog($("keyDialog"));
}

async function removeKey(id, name) {
  if (await confirmDialog({ title: `Удалить ключ ${name}?`, action: "Удалить ключ", danger: true })) {
    const ok = await send("DELETE", "api/keys/" + id, null, null, "Ключ удалён");
    if (ok) {
      keyChecks.delete(id);
      if (state.lastOverview) renderKeys(state.lastOverview);
    }
  }
}

async function checkKey(id) {
  if (keyChecking.has(id)) return;
  keyChecking.add(id);
  if (state.lastOverview) renderKeys(state.lastOverview);
  let data;
  try {
    const r = await fetch("api/keys/" + id + "/check", { method: "POST" });
    if (r.status === 401) { location.href = "login"; return; }
    if (!r.ok) {
      let msg = r.status + " " + r.statusText;
      try { msg = (await r.json()).error || msg; } catch (_) {}
      data = { ok: false, status: r.status, latency_ms: 0, message: msg, models_missing: [] };
    } else {
      data = await r.json();
    }
  } catch (e) {
    data = { ok: false, status: 0, latency_ms: 0, message: "нет связи: " + e.message, models_missing: [] };
  } finally {
    keyChecking.delete(id);
  }
  keyChecks.set(id, data);
  const text = data.ok ? `работает · ${Math.round(data.latency_ms)} мс` : (data.message || "ошибка");
  toast(`Ключ: ${text}`, data.ok ? "ok" : "bad");
  if (state.lastOverview) renderKeys(state.lastOverview);
}

function keyCheckHtml(k) {
  if (keyChecking.has(k.id)) return `<div class="key-check muted">проверяю…</div>`;
  const c = keyChecks.get(k.id);
  if (!c) return "";
  if (c.ok) return `<div class="key-check ok">${ICON.check}<span>работает · ${esc(Math.round(c.latency_ms))} мс</span></div>`;
  const missing = (c.models_missing || []);
  const missingHtml = missing.length
    ? `<div class="key-check-sub">нет моделей: ${missing.map(m => `<span class="chip bad">${esc(m)}</span>`).join(" ")}</div>`
    : "";
  return `<div class="key-check bad">${ICON.x}<span>${esc(c.message || "ошибка")}</span></div>${missingHtml}`;
}

const price = (v, cur) => esc(money(v, cur).replace(/[.,]00(?=\D|$)/, ""));

function keyCardHtml(k, cur) {
  const prices = k.model_prices || {};
  const models = (k.models || []).map(m => {
    const p = has(prices, m) ? prices[m] : null;
    const cost = p ? `${price(p.input, cur)} / ${price(p.output, cur)}` : '<span class="muted">цены ключа</span>';
    return `<tr data-key="model-${esc(k.id)}-${esc(m)}"><td class="mono">${esc(m)}</td><td class="num">${cost}</td></tr>`;
  }).join("");
  const slots = Array.from({ length: Math.min(k.max_concurrent, 16) }, (_, i) =>
    `<i class="${i < k.busy ? "on" : ""}"></i>`).join("");
  const defPrices = k.price_input || k.price_output
    ? `${price(k.price_input, cur)} / ${price(k.price_output, cur)}`
    : '<span class="muted">—</span>';
  const limits = [
    k.context_limit ? `контекст ${esc(tok(k.context_limit))}` : "",
    k.output_limit ? `ответ ${esc(tok(k.output_limit))}` : "",
  ].filter(Boolean).join(" · ");
  const checking = keyChecking.has(k.id);
  return `<article class="card key-card${k.enabled ? "" : " off"}" data-key="key-${k.id}">
    <div class="key-head">
      <div class="key-title">
        <h3>${esc(k.name)}</h3>
        <span class="badge ${k.enabled ? "s-merged" : "s-cancelled"}">${k.enabled ? "включён" : "выключен"}</span>
      </div>
      <div class="key-actions">
        <button class="btn-ghost sm" type="button" data-key-check="${k.id}"${checking ? ' aria-busy="true"' : ""}${checking ? " disabled" : ""}>${checking ? "Проверка…" : "Проверить"}</button>
        <button class="btn-ghost sm" type="button" data-key-edit="${k.id}">Изменить</button>
        <button class="icon-btn menu-btn" type="button" data-key-menu="${k.id}" popovertarget="key-menu-${k.id}" aria-haspopup="menu" aria-label="Действия с ключом ${esc(k.name)}">⋯</button>
      </div>
    </div>
    <div class="key-meta">
      <div class="key-line"><span class="muted">Адрес</span><span class="mono">${esc(k.base_url)}</span></div>
      <div class="key-line"><span class="muted">Формат</span><span>${esc(k.api_format)}</span></div>
      <div class="key-line"><span class="muted">Ключ</span><span class="mono">${esc(k.api_key_masked)}</span></div>
    </div>
    <div class="key-stats">
      <div class="key-stat"><span class="muted">Занято</span><b class="num">${esc(k.busy)}/${esc(k.max_concurrent)}</b><div class="bar" aria-hidden="true">${slots}</div></div>
      <div class="key-stat"><span class="muted">Потрачено</span><b class="num">${esc(money(k.cost_used, cur))}</b><span class="cell-sub">${esc(tok(k.tokens_used))} ток.</span></div>
      <div class="key-stat"><span class="muted">Цена за 1M</span><b class="num">${defPrices}</b>${limits ? `<span class="cell-sub">${limits}</span>` : ""}</div>
    </div>
    ${keyCheckHtml(k)}
    <div class="key-models">
      ${models ? `<div class="table-wrap"><div class="table-scroll"><table class="key-model-table">
        <thead><tr><th>Модель</th><th class="num">Вход / выход за 1M</th></tr></thead>
        <tbody>${models}</tbody></table></div></div>` : '<span class="muted">Модели не указаны</span>'}
    </div>
    <div popover id="key-menu-${k.id}" class="menu" role="menu">
      <button type="button" class="danger" role="menuitem" data-key-del="${k.id}" data-key-name="${esc(k.name)}">Удалить ключ</button>
    </div>
  </article>`;
}

export function renderKeys(d) {
  const cur = d.currency;
  document.querySelectorAll(".cur").forEach(e => { e.textContent = cur; });
  $("keys-hint").textContent = d.keys.length ? `${d.keys.length} шт.` : "";
  const el = $("keys-box");
  const html = d.keys.length
    ? `<div class="key-grid">${d.keys.map(k => keyCardHtml(k, cur)).join("")}</div>`
    : `<div class="card empty-state">${ICON.hammer}<p>Ключей нет. Без них задачи идут на агента из конфига воркера.</p></div>`;
  morph(el, html);
}

function keysSignature(d) {
  const checks = [...keyChecks].sort((a, b) => a[0] - b[0]);
  const checking = [...keyChecking].sort((a, b) => a - b);
  return JSON.stringify([d.keys, d.currency, checks, checking]);
}

export function mount(root) {
  root.innerHTML = `
    <section class="sec" id="keys">
      <div class="sec-head">
        <h2>Ключи моделей</h2>
        <span class="hint" id="keys-hint"></span>
        <span class="grow"></span>
        <button class="btn sm" type="button" id="add-key-btn">+ ключ</button>
      </div>
      <div class="sec-body">
        <div id="keys-box"></div>
      </div>
    </section>
    <dialog id="keyDialog">
      <div class="dlg-head"><h3 id="keyTitle">Ключ</h3><button class="icon-btn" type="button" data-close-key-dialog aria-label="Закрыть">${ICON.x}</button></div>
      <form id="keyForm" autocomplete="off">
        <label>Имя<input name="name" required placeholder="ahub-1"></label>
        <label>Одновременных запросов<input name="max_concurrent" type="number" min="1" max="64" value="4" required></label>
        <label class="wide">Base URL<input name="base_url" required placeholder="https://aethel-store.com/v1"></label>
        <label class="wide">Формат API<select name="api_format">
          <option value="openai-chat">OpenAI chat completions (…/v1/chat/completions) — большинство реселлеров</option>
          <option value="anthropic">Anthropic messages (/v1/messages) — Base URL как для Claude Code, без /v1</option>
          <option value="openai-responses">OpenAI responses (…/v1/responses)</option>
        </select></label>
        <label class="wide">Ключ<input name="api_key" type="password" autocomplete="new-password" placeholder="sk-…"></label>
        <div class="wide field">
          <span class="label">Модели</span>
          <div id="keyModels"></div>
          <span class="hint">Введи название и нажми Enter или запятую.</span>
        </div>
        <div class="wide" id="modelPrices"></div>
        <label><span>Цена входа за 1M, <span class="cur"></span></span><input name="price_input" type="number" step="any" min="0" value="0"></label>
        <label><span>Цена выхода за 1M, <span class="cur"></span></span><input name="price_output" type="number" step="any" min="0" value="0"></label>
        <label>Контекст, токенов<input name="context_limit" type="number" min="1" placeholder="128000"></label>
        <label>Макс. ответ, токенов<input name="output_limit" type="number" min="1" placeholder="65536"></label>
        <label class="check wide"><input class="switch" name="enabled" type="checkbox" role="switch" checked> Включён</label>
        <div class="buttons"><span class="err" id="keyErr"></span>
          <button class="btn-ghost" type="button" data-close-key-dialog>Отмена</button><button class="btn" type="submit">Сохранить</button></div>
      </form>
    </dialog>`;
  const modelSuggestions = () => {
    const set = new Set();
    for (const k of state.keys || []) for (const m of k.models || []) set.add(m);
    for (const m of Object.keys(state.models || {})) set.add(m);
    return [...set].sort();
  };
  keyFormChips = chipInput($("keyModels"), { value: [], suggestions: modelSuggestions, placeholder: "deepseek-v4.1-flash-1214", label: "Модели" });
  keyFormChips.onChange(() => renderModelPrices());
  $("add-key-btn").addEventListener("click", () => editKey());
  $("keyForm").price_input.addEventListener("input", renderModelPrices);
  $("keyForm").price_output.addEventListener("input", renderModelPrices);
  $("modelPrices").addEventListener("input", e => {
    if (!e.target || typeof e.target.closest !== "function") return;
    const tr = e.target.closest("tr[data-model]");
    if (!tr) return;
    modelPricesDraft.set(tr.dataset.model, {
      input: tr.querySelector(".mp-input").value,
      output: tr.querySelector(".mp-output").value,
    });
  });
  $("keyDialog").addEventListener("click", e => {
    if (e.target && typeof e.target.closest === "function" && e.target.closest("[data-close-key-dialog]")) $("keyDialog").close();
  });
  $("keyForm").addEventListener("submit", async e => {
    e.preventDefault();
    const f = e.target;
    const defaultIn = Number(f.price_input.value || 0);
    const defaultOut = Number(f.price_output.value || 0);
    const models = keyFormChips ? keyFormChips.value : [];
    const model_prices = priceBody(models, modelPricesDraft, { input: defaultIn, output: defaultOut });
    const body = {
      name: f.name.value, base_url: f.base_url.value, api_format: f.api_format.value, api_key: f.api_key.value, models,
      max_concurrent: Number(f.max_concurrent.value), price_input: defaultIn,
      price_output: defaultOut, model_prices, context_limit: numOrNull(f.context_limit.value),
      output_limit: numOrNull(f.output_limit.value), enabled: f.enabled.checked,
    };
    const ok = editingKey === null ? await send("POST", "api/keys", body, $("keyErr"), "Ключ создан")
                                   : await send("PUT", "api/keys/" + editingKey, body, $("keyErr"), "Ключ сохранён");
    if (ok) {
      $("keyDialog").close();
      if (editingKey !== null) {
        keyChecks.delete(editingKey);
        if (state.lastOverview) renderKeys(state.lastOverview);
      }
    }
  });
  document.addEventListener("click", e => {
    if (!e.target || typeof e.target.closest !== "function") return;
    const keyCheck = e.target.closest("[data-key-check]");
    if (keyCheck) { checkKey(Number(keyCheck.dataset.keyCheck)); return; }
    const keyEdit = e.target.closest("[data-key-edit]");
    if (keyEdit) { editKey(Number(keyEdit.dataset.keyEdit)); return; }
    const keyDel = e.target.closest("[data-key-del]");
    if (keyDel) {
      const menu = keyDel.closest(".menu");
      if (menu && menu.hidePopover) menu.hidePopover();
      removeKey(Number(keyDel.dataset.keyDel), keyDel.dataset.keyName);
      return;
    }
  });
}

export function render(d) {
  const key = keysSignature(d);
  if (renderedInputs.keys === key) return;
  renderedInputs.keys = key;
  renderKeys(d);
}
