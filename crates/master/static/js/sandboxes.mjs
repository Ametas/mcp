import { $, esc, secs, gb, listOf, ICON, state, send } from "./core.mjs";
import { openDialog, confirmDialog } from "./ui.mjs";
import { chipInput } from "./chips.mjs";
import { morph } from "./morph.mjs";
import { fits } from "./workers.mjs";

/* ---------- sandbox form validation ---------- */
export function validateSandboxForm(input) {
  const form = input || {};
  const name = String(form.name ?? "").trim();
  if (!name) return { ok: false, tab: "basic", field: "name", message: "Укажи имя песочницы" };
  if (!/^[A-Za-z0-9._-]{1,40}$/.test(name)) {
    return { ok: false, tab: "basic", field: "name", message: "Имя: латиница, цифры, - _ . (до 40 символов)" };
  }

  const rawModels = Array.isArray(form.models) ? form.models : listOf(String(form.models ?? ""));
  const models = rawModels.map(m => String(m).trim()).filter(Boolean);
  if (!models.length) return { ok: false, tab: "basic", field: "models", message: "Добавь хотя бы одну модель" };

  const defaultModel = String(form.default_model ?? form.defaultModel ?? "").trim();
  if (!defaultModel || !models.includes(defaultModel)) {
    return { ok: false, tab: "basic", field: "default_model", message: "Выбери модель по умолчанию из списка моделей" };
  }

  const memory = Number(form.memory_mb ?? form.memoryMb);
  if (!Number.isFinite(memory) || memory < 256) {
    return { ok: false, tab: "resources", field: "memory_mb", message: "Память должна быть не меньше 256 МБ" };
  }

  const cpus = Number(form.cpus);
  if (!Number.isFinite(cpus) || cpus <= 0) {
    return { ok: false, tab: "resources", field: "cpus", message: "CPU должно быть больше нуля" };
  }

  return { ok: true };
}

export const validateSandbox = validateSandboxForm;

/* ---------- sandboxes ---------- */
let editingSandbox = null;
let modelsChip = null;
let lastData = null;

function modelSuggestions() {
  const seen = new Set();
  const out = [];
  for (const k of state.keys || []) {
    if (!k.enabled) continue;
    for (const m of k.models || []) {
      if (seen.has(m)) continue;
      seen.add(m);
      out.push(m);
    }
  }
  return out;
}

function syncModelsText() {
  const el = $("sbModelsText");
  if (el) el.value = modelsChip ? modelsChip.value.join("\n") : "";
}

function updateDefaultModels(preferred) {
  const sel = $("sbDefaultModel");
  if (!sel) return;
  const models = modelsChip ? modelsChip.value : [];
  const cur = preferred != null ? preferred : sel.value;
  sel.replaceChildren();
  if (!models.length) {
    const opt = document.createElement("option");
    opt.value = "";
    opt.textContent = "—";
    sel.appendChild(opt);
    sel.value = "";
    return;
  }
  for (const m of models) {
    const opt = document.createElement("option");
    opt.value = m;
    opt.textContent = m;
    sel.appendChild(opt);
  }
  sel.value = models.includes(cur) ? cur : models[0];
}

function updateImageMode() {
  const f = $("sbForm");
  if (!f) return;
  const checked = f.querySelector('input[name="image_mode"]:checked');
  const mode = checked ? checked.value : "script";
  f.querySelectorAll("[data-sb-image-panel]").forEach(el => {
    el.hidden = el.dataset.sbImagePanel !== mode;
  });
}

function updateFitsHint() {
  const el = $("sbFits");
  if (!el) return;
  const memEl = $("sbForm")?.elements.memory_mb;
  const mem = Number(memEl ? memEl.value : NaN);
  const d = state.lastOverview || lastData;
  const workers = ((d && d.workers) || []).filter(w => w.online && w.role !== "reviewer");
  if (!workers.length) {
    el.textContent = "Нет онлайн-кодеров, чтобы проверить размещение";
    return;
  }
  if (!Number.isFinite(mem) || mem < 256) {
    el.textContent = "Укажи память от 256 МБ, чтобы проверить размещение";
    return;
  }
  el.textContent = "поместится на " + workers.map(w => {
    const n = w.memory_capacity_mb != null && w.memory_capacity_mb > 0
      ? fits(w.memory_capacity_mb, mem, w.slots_total)
      : null;
    return `${w.name}: ${n == null ? "—" : n}`;
  }).join(" · ");
}

function clearErrors() {
  const f = $("sbForm");
  if (!f) return;
  f.querySelectorAll("[data-sb-error]").forEach(el => {
    el.className = "";
    el.textContent = "";
  });
}

function clearFieldError(field) {
  if (!field) return;
  const f = $("sbForm");
  const el = f && f.querySelector(`[data-sb-error="${field}"]`);
  if (!el) return;
  el.className = "";
  el.textContent = "";
}

function showFieldError(field, message) {
  const f = $("sbForm");
  const el = f && f.querySelector(`[data-sb-error="${field}"]`);
  if (!el) return;
  el.className = "error";
  el.textContent = message;
}

function focusField(field) {
  const f = $("sbForm");
  if (!f) return;
  if (field === "models") {
    const input = $("sbModels")?.querySelector("input");
    if (input) input.focus();
    return;
  }
  const el = f.elements.namedItem(field);
  if (el && typeof el.focus === "function") el.focus();
}

function selectTab(tab, focusTab = false) {
  const f = $("sbForm");
  if (!f) return;
  for (const btn of f.querySelectorAll("[data-sb-tab]")) {
    const on = btn.dataset.sbTab === tab;
    btn.setAttribute("aria-selected", on ? "true" : "false");
    btn.tabIndex = on ? 0 : -1;
    if (on && focusTab) btn.focus();
  }
  for (const panel of f.querySelectorAll("[data-sb-panel]")) {
    panel.hidden = panel.dataset.sbPanel !== tab;
  }
}

function tabForServerError(message) {
  const m = String(message || "").toLowerCase();
  if (/памят|cpu|ядр/.test(m)) return "resources";
  if (/образ|скрипт|инструкц|чек-лист|чеклист/.test(m)) return "image";
  return "basic";
}

function focusServerErrorField(tab, message) {
  const m = String(message || "").toLowerCase();
  if (tab === "resources") {
    focusField(/cpu|ядр/.test(m) ? "cpus" : "memory_mb");
    return;
  }
  if (tab === "image") {
    const f = $("sbForm");
    const mode = f?.querySelector('input[name="image_mode"]:checked')?.value;
    focusField(mode === "image" ? "image" : "setup_script");
    return;
  }
  if (/по умолчанию/.test(m)) focusField("default_model");
  else if (/модел/.test(m)) focusField("models");
  else if (/имя/.test(m)) focusField("name");
}

function editSandbox(name) {
  const s = name ? state.sandboxes.find(x => x.name === name) : null;
  editingSandbox = s ? s.name : null;
  const f = $("sbForm");
  f.reset();
  clearErrors();
  $("sbErr").textContent = "";
  $("sbTitle").textContent = s ? "Песочница " + s.name : "Новая песочница";

  modelsChip = chipInput($("sbModels"), {
    value: s ? s.models : [],
    suggestions: modelSuggestions(),
    placeholder: "модель или выбери из подсказок",
    label: "Модели",
  });
  modelsChip.onChange(() => {
    syncModelsText();
    updateDefaultModels();
  });

  const el = f.elements;
  if (s) {
    el.namedItem("name").value = s.name;
    el.namedItem("description").value = s.description || "";
    el.namedItem("setup_script").value = s.setup_script || "";
    el.namedItem("image").value = s.image || "";
    el.namedItem("instructions").value = s.instructions || "";
    el.namedItem("review_checklist").value = s.review_checklist || "";
    el.namedItem("memory_mb").value = s.memory_mb;
    el.namedItem("cpus").value = s.cpus;
    el.namedItem("enabled").checked = s.enabled;
    const mode = s.image ? "image" : "script";
    f.querySelector(`input[name="image_mode"][value="${mode}"]`).checked = true;
  } else {
    el.namedItem("name").value = "";
    el.namedItem("description").value = "";
    el.namedItem("setup_script").value = "";
    el.namedItem("image").value = "";
    el.namedItem("instructions").value = "";
    el.namedItem("review_checklist").value = "";
    el.namedItem("memory_mb").value = 2048;
    el.namedItem("cpus").value = 2;
    el.namedItem("enabled").checked = true;
    f.querySelector('input[name="image_mode"][value="script"]').checked = true;
  }
  syncModelsText();
  updateDefaultModels(s ? s.default_model : "");
  updateImageMode();
  updateFitsHint();
  selectTab("basic");
  openDialog($("sbDialog"));
}

async function submitSandbox(e) {
  e.preventDefault();
  const f = e.target;
  clearErrors();
  $("sbErr").textContent = "";

  const mode = f.querySelector('input[name="image_mode"]:checked')?.value || "script";
  const el = f.elements;
  const draft = {
    name: el.namedItem("name").value,
    description: el.namedItem("description").value,
    models: modelsChip ? modelsChip.value : [],
    default_model: $("sbDefaultModel").value,
    memory_mb: el.namedItem("memory_mb").value,
    cpus: el.namedItem("cpus").value,
    image: mode === "image" ? el.namedItem("image").value : "",
    setup_script: mode === "script" ? el.namedItem("setup_script").value : "",
    instructions: el.namedItem("instructions").value,
    review_checklist: el.namedItem("review_checklist").value,
    enabled: el.namedItem("enabled").checked,
  };

  const check = validateSandboxForm(draft);
  if (!check.ok) {
    showFieldError(check.field, check.message);
    selectTab(check.tab);
    focusField(check.field);
    return;
  }

  const body = {
    name: draft.name,
    image: draft.image,
    description: draft.description,
    setup_script: draft.setup_script,
    instructions: draft.instructions,
    review_checklist: draft.review_checklist,
    memory_mb: Number(draft.memory_mb),
    cpus: Number(draft.cpus),
    models: draft.models,
    default_model: draft.default_model || null,
    enabled: draft.enabled,
  };
  const btn = $("sbSubmit");
  btn.setAttribute("aria-busy", "true");
  btn.disabled = true;
  let ok = false;
  try {
    ok = editingSandbox === null
      ? await send("POST", "api/sandboxes", body, $("sbErr"), "Песочница создана")
      : await send("PUT", "api/sandboxes/" + encodeURIComponent(editingSandbox), body, $("sbErr"), "Песочница сохранена");
  } finally {
    btn.removeAttribute("aria-busy");
    btn.disabled = false;
  }
  if (ok) {
    $("sbDialog").close();
    return;
  }
  const message = $("sbErr").textContent;
  const tab = tabForServerError(message);
  selectTab(tab);
  focusServerErrorField(tab, message);
}

async function removeSandbox(name) {
  const ok = await confirmDialog({
    title: `Удалить песочницу ${name}?`,
    text: "Задачи и сборки останутся, но песочница исчезнет из списка.",
    action: "Удалить песочницу",
    danger: true,
  });
  if (ok) await send("DELETE", "api/sandboxes/" + encodeURIComponent(name), null, null, "Песочница удалена");
}

async function rebuildSandbox(name) {
  await send("POST", "api/sandboxes/" + encodeURIComponent(name) + "/rebuild", null, null, "Пересборка запрошена");
}

function closePopover(node) {
  const pop = node && node.closest && node.closest("[popover]");
  if (!pop) return;
  if (typeof pop.hidePopover === "function") pop.hidePopover();
  else pop.removeAttribute("open");
}

function placeMenu(pop) {
  const btn = document.querySelector(`[popovertarget="${pop.id}"]`);
  if (!btn) return;
  const r = btn.getBoundingClientRect();
  const width = pop.offsetWidth || 180;
  const height = pop.offsetHeight || 0;
  const margin = 8;
  const left = Math.max(margin, Math.min(window.innerWidth - width - margin, r.right - width));
  const below = r.bottom + 4;
  const top = below + height > window.innerHeight - margin
    ? Math.max(margin, r.top - height - 4)
    : below;
  pop.style.left = `${left}px`;
  pop.style.top = `${top}px`;
}

function repositionMenus(root) {
  if (!root || typeof root.querySelectorAll !== "function") return;
  for (const pop of root.querySelectorAll(".sb-menu[popover]")) {
    if (typeof pop.matches === "function" && pop.matches(":popover-open")) placeMenu(pop);
  }
}

function buildHtml(b, now) {
  const cls = b.state === "ready" ? "s-merged" : b.state === "building" ? "s-running" : "s-failed";
  const mark = b.state === "ready" ? ICON.check : b.state === "building" ? ICON.hammer : ICON.x;
  let detail = "";
  let title = "";
  let line = "";
  let error = "";

  if (b.state === "building") {
    if (b.started_at_unix != null) {
      const elapsed = Math.max(0, now - Number(b.started_at_unix));
      detail = `<span class="sb-build-time">сборка <span data-bstart="${esc(b.started_at_unix)}">${esc(secs(elapsed))}</span></span>`;
    } else {
      detail = '<span class="sb-build-time">сборка идёт</span>';
    }
    if (b.last_line) {
      line = `<div class="sb-build-last mono" title="${esc(b.last_line)}">${esc(b.last_line)}</div>`;
    }
    title = b.last_line || "";
  } else if (b.state === "failed") {
    detail = `<span class="sb-build-time">${b.duration_sec != null ? `ошибка · сборка ${esc(secs(b.duration_sec))}` : "ошибка сборки"}</span>`;
    title = [b.duration_sec != null ? "сборка " + secs(b.duration_sec) : "", b.error || ""].filter(Boolean).join(" · ");
    if (b.error) {
      error = `<details class="sb-build-error"><summary>ошибка сборки</summary><pre>${esc(b.error)}</pre></details>`;
    }
  } else {
    detail = `<span class="sb-build-time">${b.duration_sec != null ? `готово · сборка ${esc(secs(b.duration_sec))}` : "готово"}</span>`;
    title = [b.tools || "", b.duration_sec != null ? "сборка " + secs(b.duration_sec) : ""].filter(Boolean).join(" · ");
  }

  return `<div class="sb-build ${cls}" data-key="build-${esc(b.worker)}"${title ? ` title="${esc(title)}"` : ""}>
    <div class="sb-build-row">
      <span class="sb-build-icon ${cls}">${mark}</span>
      <span class="sb-build-worker">${esc(b.worker)}</span>
      ${detail}
    </div>
    ${line}
    ${error}
  </div>`;
}

function sandboxCard(s, d, index, now) {
  const menuId = `sb-menu-${index}`;
  const models = (s.models || []).map(m => {
    const c = (d.models && d.models[m]) || { keys: 0, slots: 0, busy: 0, queued: 0 };
    const noKey = c.keys === 0;
    const cls = ["sb-model", noKey ? "nokey" : "", m === s.default_model ? "def" : ""].filter(Boolean).join(" ");
    const info = noKey ? "нет ключа" : `${c.busy}/${c.slots}${c.queued ? " · ждут " + c.queued : ""}`;
    const title = m === s.default_model ? "по умолчанию" : "";
    return `<span class="chip ${cls}"${title ? ` title="${esc(title)}"` : ""}><span class="m-name">${esc(m)}</span><span class="c-meta">· ${esc(info)}</span></span>`;
  }).join("");
  const image = s.image
    ? `<code class="sb-image">${esc(s.image)}</code>`
    : `<span class="muted">из скрипта${s.setup_script ? "" : " (базовый)"}</span>`;
  const builds = (d.builds || []).filter(b => b.sandbox === s.name);

  return `<article class="card sb-card" data-key="sandbox-${esc(s.name)}">
    <div class="sb-head">
      <span class="sb-name" title="${esc(s.name)}">${esc(s.name)}</span>
      ${s.enabled ? "" : '<span class="badge s-cancelled">выкл</span>'}
    </div>
    ${s.description ? `<div class="sb-desc">${esc(s.description)}</div>` : ""}
    <div class="sb-meta">
      <div>${esc(gb(s.memory_mb))} · ${esc(s.cpus)} CPU</div>
      <div class="sb-source"><span class="sb-meta-label">образ:</span> ${image}</div>
    </div>
    <div class="chips sb-models">${models || '<span class="muted">моделей нет</span>'}</div>
    <div class="sb-builds">${builds.length ? builds.map(b => buildHtml(b, now)).join("") : '<span class="muted">—</span>'}</div>
    <div class="sb-actions">
      <button class="btn-ghost sm" type="button" data-sb-edit="${esc(s.name)}">Изменить</button>
      <button class="btn-ghost sm menu-btn" type="button" popovertarget="${menuId}" aria-label="Действия с песочницей ${esc(s.name)}" title="Действия">⋯</button>
      <div class="menu sb-menu" popover id="${menuId}">
        <button type="button" data-sb-rebuild="${esc(s.name)}">${ICON.refresh} Пересобрать</button>
        <button type="button" class="danger" data-sb-del="${esc(s.name)}">${ICON.x} Удалить</button>
      </div>
    </div>
  </article>`;
}

export function renderSandboxes(d) {
  lastData = d;
  const el = $("sandboxes-box");
  if (!el) return;
  const hint = $("sandboxes-hint");
  if (hint) hint.textContent = d.sandboxes.length ? `${d.sandboxes.length} шт.` : "";
  const now = Math.floor(Date.now() / 1000);
  const html = d.sandboxes.length
    ? d.sandboxes.map((s, i) => sandboxCard(s, d, i, now)).join("")
    : `<div class="empty-state" data-key="sandboxes-empty">${ICON.alert}<p>Песочниц нет. Добавь хотя бы одну: образ агента и модели, которые в нём доступны.</p></div>`;
  morph(el, html);
  repositionMenus(el);
  if ($("sbDialog")?.open) updateFitsHint();
}

export function mount(root) {
  root.innerHTML = `
    <section class="sec" id="sandboxes">
      <div class="sec-head">
        <h2>Песочницы</h2>
        <span class="hint" id="sandboxes-hint"></span>
        <span class="grow"></span>
        <button class="btn-ghost sm" type="button" id="add-sb-btn">+ песочница</button>
      </div>
      <div class="sb-grid" id="sandboxes-box"></div>
    </section>
    <dialog id="sbDialog" class="sb-dialog">
      <div class="dlg-head">
        <h3 id="sbTitle">Песочница</h3>
        <button class="icon-btn" type="button" data-sb-close aria-label="Закрыть">${ICON.x}</button>
      </div>
      <form id="sbForm" autocomplete="off" novalidate>
        <div class="sb-tabs" role="tablist" aria-label="Разделы песочницы">
          <button type="button" class="sb-tab" role="tab" id="sb-tab-basic" aria-controls="sb-panel-basic" aria-selected="true" data-sb-tab="basic">Основное</button>
          <button type="button" class="sb-tab" role="tab" id="sb-tab-image" aria-controls="sb-panel-image" aria-selected="false" data-sb-tab="image">Образ</button>
          <button type="button" class="sb-tab" role="tab" id="sb-tab-resources" aria-controls="sb-panel-resources" aria-selected="false" data-sb-tab="resources">Ресурсы</button>
        </div>
        <div class="sb-panel wide" id="sb-panel-basic" role="tabpanel" aria-labelledby="sb-tab-basic" data-sb-panel="basic">
          <div class="field wide">
            <label for="sbName">Имя</label>
            <input id="sbName" name="name" placeholder="rust">
            <span data-sb-error="name"></span>
          </div>
          <div class="field wide">
            <label for="sbDescription">Описание</label>
            <input id="sbDescription" name="description" placeholder="Rust, cargo, clippy">
            <span data-sb-error="description"></span>
          </div>
          <div class="field wide">
            <span class="label">Модели</span>
            <div id="sbModels"></div>
            <input type="hidden" name="models_text" id="sbModelsText">
            <span class="hint">Модели, доступные агенту в этой песочнице. Начни вводить или выбери из ключей.</span>
            <span data-sb-error="models"></span>
          </div>
          <div class="field wide">
            <label for="sbDefaultModel">Модель по умолчанию</label>
            <select id="sbDefaultModel" name="default_model"></select>
            <span class="hint">Из выбранных моделей.</span>
            <span data-sb-error="default_model"></span>
          </div>
          <label class="check wide"><input class="switch" name="enabled" type="checkbox" role="switch" checked> Включена</label>
        </div>
        <div class="sb-panel wide" id="sb-panel-image" role="tabpanel" aria-labelledby="sb-tab-image" data-sb-panel="image" hidden>
          <div class="field wide">
            <span class="label">Источник образа</span>
            <div class="segmented" role="radiogroup" aria-label="Источник образа">
              <label><input type="radio" name="image_mode" value="script" checked> Скрипт установки</label>
              <label><input type="radio" name="image_mode" value="image"> Готовый образ</label>
            </div>
            <span class="hint">С образом скрипт не выполняется.</span>
          </div>
          <div class="field wide" data-sb-image-panel="script">
            <label for="sbSetupScript">Скрипт установки (bash, от root; образ собирается на воркерах сам)</label>
            <textarea id="sbSetupScript" name="setup_script" class="code" rows="6" placeholder="apt-get update && apt-get install -y --no-install-recommends pkg-config libssl-dev"></textarea>
            <span data-sb-error="setup_script"></span>
          </div>
          <div class="field wide" data-sb-image-panel="image" hidden>
            <label for="sbImage">Готовый образ</label>
            <input id="sbImage" name="image" placeholder="ghcr.io/me/agent-rust:1">
            <span class="hint">Необязательно, если выбран скрипт.</span>
            <span data-sb-error="image"></span>
          </div>
          <div class="field wide">
            <label for="sbInstructions">Инструкции для агента (попадут в промпт)</label>
            <textarea id="sbInstructions" name="instructions" rows="4" placeholder="Сборка: cargo build. Тесты: cargo test --workspace. Перед отчётом прогони cargo clippy."></textarea>
            <span data-sb-error="instructions"></span>
          </div>
          <div class="field wide">
            <label for="sbChecklist">Чек-лист ревью (необязательно)</label>
            <textarea id="sbChecklist" name="review_checklist" rows="4"></textarea>
            <span data-sb-error="review_checklist"></span>
          </div>
        </div>
        <div class="sb-panel wide" id="sb-panel-resources" role="tabpanel" aria-labelledby="sb-tab-resources" data-sb-panel="resources" hidden>
          <div class="field">
            <label for="sbMemory">Память агента, МБ</label>
            <input id="sbMemory" name="memory_mb" type="number" min="256" step="any" value="2048">
            <span class="hint">Жёсткий лимит контейнера для задач этой песочницы; важнее agent.memory_mb воркера (он только для задач без песочницы).</span>
            <span data-sb-error="memory_mb"></span>
          </div>
          <div class="field">
            <label for="sbCpus">CPU агента, ядер</label>
            <input id="sbCpus" name="cpus" type="number" min="0.1" step="any" value="2">
            <span class="hint">От 0.1 до 64 ядер.</span>
            <span data-sb-error="cpus"></span>
          </div>
          <div class="wide"><div class="hint" id="sbFits"></div></div>
        </div>
        <div class="buttons">
          <span class="err" id="sbErr"></span>
          <button class="btn-ghost" type="button" data-sb-close>Отмена</button>
          <button class="btn" type="submit" id="sbSubmit">Сохранить</button>
        </div>
      </form>
    </dialog>`;

  $("add-sb-btn").addEventListener("click", () => editSandbox());
  root.querySelectorAll("[data-sb-close]").forEach(btn => {
    btn.addEventListener("click", () => $("sbDialog").close());
  });
  $("sbForm").addEventListener("submit", submitSandbox);
  $("sbForm").addEventListener("input", e => {
    if (e.target.name === "memory_mb") updateFitsHint();
    clearFieldError(e.target.name);
  });
  $("sbForm").addEventListener("change", e => {
    if (e.target.name === "image_mode") updateImageMode();
  });
  $("sbForm").querySelectorAll("[data-sb-tab]").forEach(tab => {
    tab.addEventListener("click", () => selectTab(tab.dataset.sbTab));
    tab.addEventListener("keydown", e => {
      if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
      e.preventDefault();
      const tabs = [...$("sbForm").querySelectorAll("[data-sb-tab]")];
      const i = tabs.indexOf(tab);
      const next = tabs[(i + (e.key === "ArrowRight" ? 1 : -1) + tabs.length) % tabs.length];
      selectTab(next.dataset.sbTab, true);
    });
  });
  selectTab("basic");
  root.addEventListener("click", e => {
    const sbEdit = e.target.closest("[data-sb-edit]");
    if (sbEdit) {
      closePopover(e.target);
      editSandbox(sbEdit.dataset.sbEdit);
      return;
    }
    const sbRebuild = e.target.closest("[data-sb-rebuild]");
    if (sbRebuild) {
      closePopover(e.target);
      rebuildSandbox(sbRebuild.dataset.sbRebuild);
      return;
    }
    const sbDel = e.target.closest("[data-sb-del]");
    if (sbDel) {
      closePopover(e.target);
      removeSandbox(sbDel.dataset.sbDel);
      return;
    }
  });
  document.addEventListener("toggle", e => {
    const el = e.target;
    if (!el || !el.matches || !el.matches(".sb-menu[popover]")) return;
    const open = e.newState ? e.newState === "open" : el.matches(":popover-open");
    if (open) placeMenu(el);
  }, true);
}

export function render(d) {
  renderSandboxes(d);
}
