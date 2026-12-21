import { $, esc, tok, money, listOf, numOrNull, state, toast, send } from "./core.mjs";
import { openDialog, confirmDialog } from "./ui.mjs";

/* ---------- keys ---------- */
let editingKey = null;
let modelPricesDraft = new Map();
const keyChecks = new Map();
const keyChecking = new Set();
function renderModelPrices() {
  const f = $("keyForm");
  const el = $("modelPrices");
  const models = [...new Set(listOf(f.models.value))];
  if (!models.length) {
    el.innerHTML = '<div class="field-hint">Укажи модели, чтобы задать им отдельные цены.</div>';
    return;
  }
  const cur = esc(state.currency);
  const defIn = esc(f.price_input.value || "0");
  const defOut = esc(f.price_output.value || "0");
  el.innerHTML = `<div class="table-wrap model-prices"><table>
    <thead><tr><th>Модель</th><th>Вход за 1M, ${cur}</th><th>Выход за 1M, ${cur}</th></tr></thead>
    <tbody>${models.map(m => {
      const p = modelPricesDraft.get(m) || { input: "", output: "" };
      return `<tr data-model="${esc(m)}"><td class="mono">${esc(m)}</td>
        <td><input class="mp-input" type="number" step="any" min="0" placeholder="${defIn}" value="${esc(p.input)}"></td>
        <td><input class="mp-output" type="number" step="any" min="0" placeholder="${defOut}" value="${esc(p.output)}"></td></tr>`;
    }).join("")}</tbody></table></div>
    <div class="field-hint">Оба поля пусты — модель использует цены ключа по умолчанию. Если заполнено только одно поле, второе при сохранении берётся из текущих цен ключа.</div>`;
}
function editKey(id) {
  const k = state.keys.find(x => x.id === id);
  editingKey = k ? k.id : null;
  const f = $("keyForm");
  f.reset();
  $("keyErr").textContent = "";
  $("keyTitle").textContent = k ? "Ключ " + k.name : "Новый ключ";
  f.api_key.placeholder = k ? "пусто: оставить " + k.api_key_masked : "sk-…";
  modelPricesDraft = new Map();
  if (k) {
    f.name.value = k.name; f.base_url.value = k.base_url; f.api_format.value = k.api_format; f.models.value = k.models.join("\n");
    f.max_concurrent.value = k.max_concurrent; f.price_input.value = k.price_input; f.price_output.value = k.price_output;
    f.context_limit.value = k.context_limit ?? ""; f.output_limit.value = k.output_limit ?? ""; f.enabled.checked = k.enabled;
    modelPricesDraft = new Map(Object.entries(k.model_prices || {}).map(([m, p]) => [m, { input: String(p.input), output: String(p.output) }]));
  }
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
function keyCheckHtml(id) {
  const c = keyChecks.get(id);
  if (!c) return "";
  if (c.ok) return `<div class="key-check ok">работает · ${esc(Math.round(c.latency_ms))} мс</div>`;
  const missing = (c.models_missing || []).length ? ` · нет моделей: ${c.models_missing.join(", ")}` : "";
  return `<div class="key-check bad">${esc(c.message || "ошибка")}${esc(missing)}</div>`;
}

export function renderKeys(d) {
  const cur = d.currency;
  document.querySelectorAll(".cur").forEach(e => e.textContent = cur);
  $("keys-hint").textContent = d.keys.length ? `${d.keys.length} шт.` : "";
  const el = $("keys-box");
  if (!d.keys.length) {
    el.innerHTML = `<div class="card empty">Ключей нет. Без них задачи идут на агента из конфига воркера.</div>`;
    return;
  }
  el.innerHTML = `<div class="table-wrap"><div class="table-scroll"><table>
    <thead><tr><th>Ключ</th><th>Модели</th><th>Занято</th><th class="hide-sm">Цена за 1M</th><th class="hide-sm">Потрачено</th><th></th></tr></thead>
    <tbody>${d.keys.map(k => `<tr>
      <td><b>${esc(k.name)}</b>${k.enabled ? "" : ' <span class="badge s-cancelled">выкл</span>'}
        <div class="cell-sub mono">${esc(k.base_url)}</div>
        <div class="cell-sub">${esc(k.api_format)} · <span class="mono">${esc(k.api_key_masked)}</span></div>
        ${keyCheckHtml(k.id)}</td>
      <td>${k.models.map(m => {
        const prices = k.model_prices || {};
        const p = Object.prototype.hasOwnProperty.call(prices, m) ? prices[m] : null;
        return `<div>${esc(m)}${p ? `<div class="cell-sub">${esc(money(p.input, cur))} / ${esc(money(p.output, cur))}</div>` : ""}</div>`;
      }).join("")}</td>
      <td>${k.busy}/${k.max_concurrent}<div class="bar">${Array.from({ length: Math.min(k.max_concurrent, 16) }, (_, i) =>
        `<i class="${i < k.busy ? "on" : ""}"></i>`).join("")}</div></td>
      <td class="hide-sm">${k.price_input || k.price_output ? `${esc(money(k.price_input, cur))} / ${esc(money(k.price_output, cur))}` : '<span class="muted">—</span>'}</td>
      <td class="hide-sm">${tok(k.tokens_used)} ток.<div class="cell-sub">${esc(money(k.cost_used, cur))}</div></td>
      <td><div class="actions"><button class="btn-ghost sm" data-key-check="${k.id}"${keyChecking.has(k.id) ? " disabled" : ""}>${keyChecking.has(k.id) ? '<span class="key-spin"></span> Проверка…' : "Проверить"}</button>
        <button class="btn-ghost sm" data-key-edit="${k.id}">Изменить</button>
        <button class="btn-ghost sm danger" data-key-del="${k.id}" data-key-name="${esc(k.name)}">Удалить</button></div></td>
    </tr>`).join("")}</tbody></table></div></div>`;
}

export function mount(root) {
  root.innerHTML = `
    <section class="sec" id="keys">
      <div class="sec-head">
        <h2>Ключи моделей</h2>
        <span class="hint" id="keys-hint"></span>
        <span class="grow"></span>
        <button class="btn-ghost sm" type="button" id="add-key-btn">+ ключ</button>
      </div>
      <div class="sec-body">
        <div id="keys-box"></div>
      </div>
    </section>
    <dialog id="keyDialog">
      <div class="dlg-head"><h3 id="keyTitle">Ключ</h3><button class="icon-btn" type="button" onclick="keyDialog.close()" aria-label="Закрыть"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M6 6l12 12M18 6 6 18"/></svg></button></div>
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
        <label class="wide">Модели (через запятую или с новой строки)<textarea name="models" required placeholder="deepseek-v4.1-flash-1214-uncensored"></textarea></label>
        <div class="wide" id="modelPrices"></div>
        <label><span>Цена входа за 1M, <span class="cur"></span></span><input name="price_input" type="number" step="any" min="0" value="0"></label>
        <label><span>Цена выхода за 1M, <span class="cur"></span></span><input name="price_output" type="number" step="any" min="0" value="0"></label>
        <label>Контекст, токенов<input name="context_limit" type="number" min="1" placeholder="128000"></label>
        <label>Макс. ответ, токенов<input name="output_limit" type="number" min="1" placeholder="65536"></label>
        <label class="check wide"><input name="enabled" type="checkbox" checked> Включён</label>
        <div class="buttons"><span class="err" id="keyErr"></span>
          <button class="btn-ghost" type="button" onclick="keyDialog.close()">Отмена</button><button class="btn" type="submit">Сохранить</button></div>
      </form>
    </dialog>`;
  $("add-key-btn").addEventListener("click", () => editKey());
  $("keyForm").models.addEventListener("input", renderModelPrices);
  $("modelPrices").addEventListener("input", e => {
    const tr = e.target.closest("tr[data-model]");
    if (!tr) return;
    modelPricesDraft.set(tr.dataset.model, {
      input: tr.querySelector(".mp-input").value,
      output: tr.querySelector(".mp-output").value,
    });
  });
  $("keyForm").addEventListener("submit", async e => {
    e.preventDefault();
    const f = e.target;
    const defaultIn = Number(f.price_input.value || 0);
    const defaultOut = Number(f.price_output.value || 0);
    const model_prices = Object.create(null);
    f.querySelectorAll("#modelPrices tr[data-model]").forEach(tr => {
      const input = tr.querySelector(".mp-input").value.trim();
      const output = tr.querySelector(".mp-output").value.trim();
      if (input === "" && output === "") return;
      model_prices[tr.dataset.model] = {
        input: input === "" ? defaultIn : Number(input),
        output: output === "" ? defaultOut : Number(output),
      };
    });
    const body = {
      name: f.name.value, base_url: f.base_url.value, api_format: f.api_format.value, api_key: f.api_key.value, models: listOf(f.models.value),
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
    const keyCheck = e.target.closest("[data-key-check]");
    if (keyCheck) { checkKey(Number(keyCheck.dataset.keyCheck)); return; }
    const keyEdit = e.target.closest("[data-key-edit]");
    if (keyEdit) { editKey(Number(keyEdit.dataset.keyEdit)); return; }
    const keyDel = e.target.closest("[data-key-del]");
    if (keyDel) { removeKey(Number(keyDel.dataset.keyDel), keyDel.dataset.keyName); return; }
  });
}

export function render(d) {
  renderKeys(d);
}
