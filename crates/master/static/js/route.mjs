export const VIEWS = [
  { id: "overview", title: "Обзор" },
  { id: "tasks", title: "Задачи" },
  { id: "usage", title: "Расход" },
  { id: "workers", title: "Воркеры" },
  { id: "sandboxes", title: "Песочницы" },
  { id: "keys", title: "Модели и ключи" },
  { id: "settings", title: "Настройки" },
];

const VIEW_IDS = new Set(VIEWS.map(v => v.id));

function parseTask(value) {
  if (value == null || !/^\d+$/.test(value)) return null;
  const n = Number(value);
  return Number.isSafeInteger(n) && n > 0 ? n : null;
}

export function parseHash(hash) {
  const raw = String(hash || "");
  const old = raw.match(/^#task-(\d+)$/);
  if (old) return { view: "tasks", task: parseTask(old[1]) };
  if (!raw.startsWith("#/")) return { view: "overview", task: null };
  const body = raw.slice(2);
  const q = body.indexOf("?");
  const id = q === -1 ? body : body.slice(0, q);
  const query = q === -1 ? "" : body.slice(q + 1);
  const view = VIEW_IDS.has(id) ? id : "overview";
  const task = query ? parseTask(new URLSearchParams(query).get("task")) : null;
  return { view, task };
}

export function formatHash({ view, task } = {}) {
  const id = VIEW_IDS.has(view) ? view : "overview";
  const n = typeof task === "number" && Number.isSafeInteger(task) && task > 0 ? task : null;
  return "#/" + id + (n != null ? "?task=" + n : "");
}
