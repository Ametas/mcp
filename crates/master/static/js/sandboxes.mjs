import { $, esc, secs, gb, listOf, ICON, state, send } from "./core.mjs";
import { openDialog, confirmDialog } from "./ui.mjs";

/* ---------- sandboxes ---------- */
let editingSandbox = null;
function editSandbox(name) {
  const s = state.sandboxes.find(x => x.name === name);
  editingSandbox = s ? s.name : null;
  const f = $("sbForm");
  f.reset();
  $("sbErr").textContent = "";
  $("sbTitle").textContent = s ? "Песочница " + s.name : "Новая песочница";
  if (s) {
    f.name.value = s.name; f.image.value = s.image; f.description.value = s.description;
    f.setup_script.value = s.setup_script; f.instructions.value = s.instructions;
    f.review_checklist.value = s.review_checklist;
    f.memory_mb.value = s.memory_mb; f.cpus.value = s.cpus;
    f.models.value = s.models.join("\n"); f.default_model.value = s.default_model; f.enabled.checked = s.enabled;
  }
  openDialog($("sbDialog"));
}
async function removeSandbox(name) {
  if (await confirmDialog({ title: `Удалить песочницу ${name}?`, action: "Удалить песочницу", danger: true })) await send("DELETE", "api/sandboxes/" + encodeURIComponent(name), null, null, "Песочница удалена");
}
async function rebuildSandbox(name) {
  await send("POST", "api/sandboxes/" + encodeURIComponent(name) + "/rebuild", null, null, "Пересборка запрошена");
}

export function buildCell(bs) {
  if (!bs.length) return '<span class="muted">—</span>';
  const now = Math.floor(Date.now() / 1000);
  return bs.map(b => {
    const [cls, mark] = b.state === "ready" ? ["s-merged", ICON.check] : b.state === "building" ? ["s-running", ICON.hammer] : ["s-failed", ICON.x];
    let text = "";
    let title = "";
    if (b.state === "building") {
      if (b.started_at_unix != null) {
        const elapsed = Math.max(0, now - b.started_at_unix);
        text = ` · <span data-bstart="${esc(b.started_at_unix)}">${esc(secs(elapsed))}</span>`;
      }
      title = b.last_line || "";
    } else if (b.state === "failed") {
      title = [b.duration_sec != null ? "сборка " + secs(b.duration_sec) : "", b.error || ""].filter(Boolean).join(" · ");
    } else {
      title = [b.tools || "", b.duration_sec != null ? "сборка " + secs(b.duration_sec) : ""].filter(Boolean).join(" · ");
    }
    return `<div class="build ${cls}" title="${esc(title)}">${mark}<span>${esc(b.worker)}${text}</span></div>`;
  }).join("");
}

export function renderSandboxes(d) {
  $("sandboxes-hint").textContent = d.sandboxes.length ? `${d.sandboxes.length} шт.` : "";
  const el = $("sandboxes-box");
  if (!d.sandboxes.length) {
    el.innerHTML = `<div class="card empty">Песочниц нет. Добавь хотя бы одну: образ агента и модели, которые в нём доступны.</div>`;
    return;
  }
  el.innerHTML = `<div class="table-wrap"><div class="table-scroll"><table>
    <thead><tr><th>Песочница</th><th class="hide-sm">Образ</th><th>Модели</th><th>Сборка</th><th></th></tr></thead>
    <tbody>${d.sandboxes.map(s => `<tr>
      <td><b>${esc(s.name)}</b>${s.enabled ? "" : ' <span class="badge s-cancelled">выкл</span>'}
        ${s.description ? `<div class="cell-sub">${esc(s.description)}</div>` : ""}
        <div class="cell-sub show-sm">${gb(s.memory_mb)} · ${s.cpus} CPU</div></td>
      <td class="hide-sm">${s.image ? `<code>${esc(s.image)}</code>` : `<span class="muted">из скрипта${s.setup_script ? "" : " (базовый)"}</span>`}
        <div class="cell-sub">${gb(s.memory_mb)} · ${s.cpus} CPU</div></td>
      <td><div class="chips">${s.models.map(m => {
        const c = d.models[m] || { keys: 0, slots: 0, busy: 0, queued: 0 };
        const cls = c.keys === 0 ? "nokey" : m === s.default_model ? "def" : "";
        const info = c.keys === 0 ? "нет ключа" : `${c.busy}/${c.slots}${c.queued ? " · ждут " + c.queued : ""}`;
        return `<span class="chip ${cls}" title="${esc(m === s.default_model ? "по умолчанию" : "")}">${esc(m)}<span class="c-meta">· ${info}</span></span>`;
      }).join("")}</div></td>
      <td>${buildCell((d.builds || []).filter(b => b.sandbox === s.name))}</td>
      <td><div class="actions"><button class="btn-ghost sm" data-sb-edit="${esc(s.name)}">Изменить</button>
        <button class="btn-ghost sm" data-sb-rebuild="${esc(s.name)}">Пересобрать</button>
        <button class="btn-ghost sm danger" data-sb-del="${esc(s.name)}">Удалить</button></div></td>
    </tr>`).join("")}</tbody></table></div></div>`;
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
      <div class="sec-body">
        <div id="sandboxes-box"></div>
      </div>
    </section>
    <dialog id="sbDialog">
      <div class="dlg-head"><h3 id="sbTitle">Песочница</h3><button class="icon-btn" type="button" onclick="sbDialog.close()" aria-label="Закрыть"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M6 6l12 12M18 6 6 18"/></svg></button></div>
      <form id="sbForm" autocomplete="off">
        <label>Имя<input name="name" required placeholder="rust"></label>
        <label>Описание<input name="description" placeholder="Rust, cargo, clippy"></label>
        <label class="wide">Скрипт установки (bash, от root; образ собирается на воркерах сам)<textarea name="setup_script" class="code" rows="6"
          placeholder="apt-get update && apt-get install -y --no-install-recommends pkg-config libssl-dev"></textarea></label>
        <label class="wide">Инструкции для агента (попадут в промпт)<textarea name="instructions" rows="4"
          placeholder="Сборка: cargo build. Тесты: cargo test --workspace. Перед отчётом прогони cargo clippy."></textarea></label>
        <label class="wide">Готовый образ вместо скрипта (необязательно)<input name="image" placeholder="ghcr.io/me/agent-rust:1"></label>
        <label class="wide">Чек-лист ревью (необязательно)<textarea name="review_checklist" rows="4"></textarea></label>
        <label class="wide">Память агента, МБ — жёсткий лимит контейнера для задач этой песочницы; важнее \`agent.memory_mb\` воркера (он только для задач без песочницы)<input name="memory_mb" type="number" min="256" step="any" value="2048" required></label>
        <label>CPU агента, ядер<input name="cpus" type="number" min="0.1" step="any" value="2" required></label>
        <label class="wide">Модели (через запятую или с новой строки)<textarea name="models" required></textarea></label>
        <label class="wide">Модель по умолчанию (пусто: первая из списка)<input name="default_model"></label>
        <label class="check wide"><input name="enabled" type="checkbox" checked> Включена</label>
        <div class="buttons"><span class="err" id="sbErr"></span>
          <button class="btn-ghost" type="button" onclick="sbDialog.close()">Отмена</button><button class="btn" type="submit">Сохранить</button></div>
      </form>
    </dialog>`;
  $("add-sb-btn").addEventListener("click", () => editSandbox());
  $("sbForm").addEventListener("submit", async e => {
    e.preventDefault();
    const f = e.target;
    const body = {
      name: f.name.value, image: f.image.value, description: f.description.value,
      setup_script: f.setup_script.value, instructions: f.instructions.value, review_checklist: f.review_checklist.value,
      memory_mb: Number(f.memory_mb.value), cpus: Number(f.cpus.value),
      models: listOf(f.models.value), default_model: f.default_model.value || null, enabled: f.enabled.checked,
    };
    const ok = editingSandbox === null ? await send("POST", "api/sandboxes", body, $("sbErr"), "Песочница создана")
                                       : await send("PUT", "api/sandboxes/" + encodeURIComponent(editingSandbox), body, $("sbErr"), "Песочница сохранена");
    if (ok) $("sbDialog").close();
  });
  document.addEventListener("click", e => {
    const sbEdit = e.target.closest("[data-sb-edit]");
    if (sbEdit) { editSandbox(sbEdit.dataset.sbEdit); return; }
    const sbRebuild = e.target.closest("[data-sb-rebuild]");
    if (sbRebuild) { rebuildSandbox(sbRebuild.dataset.sbRebuild); return; }
    const sbDel = e.target.closest("[data-sb-del]");
    if (sbDel) { removeSandbox(sbDel.dataset.sbDel); return; }
  });
}

export function render(d) {
  renderSandboxes(d);
}
