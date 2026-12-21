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

export const SHORTCUT_G_DELAY = 1500;

export const SHORTCUT_VIEWS = Object.freeze({
  o: "overview",
  t: "tasks",
  u: "usage",
  w: "workers",
  s: "sandboxes",
  k: "keys",
});

function shortcutTyping(target) {
  if (!target || typeof target !== "object") return false;
  if (target.isContentEditable === true) return true;
  const tag = typeof target.tagName === "string" ? target.tagName.toLowerCase() : "";
  return tag === "input" || tag === "textarea" || tag === "select";
}

function shortcutTime(event) {
  for (const key of ["timeStamp", "timestamp", "at", "time", "now"]) {
    const value = event[key];
    if (typeof value === "number" && Number.isFinite(value)) return value;
  }
  return 0;
}

function shortcutPendingG(prev, now) {
  if (prev == null) return null;
  if (typeof prev === "number") return Number.isFinite(prev) ? prev : null;
  if (typeof prev === "string") return prev === "g" ? now : null;
  if (typeof prev !== "object") return null;
  if (typeof prev.g === "number") return prev.g;
  if (prev.g === true) {
    for (const key of ["at", "time", "timeStamp", "timestamp", "ts"]) {
      if (typeof prev[key] === "number" && Number.isFinite(prev[key])) return prev[key];
    }
    return now;
  }
  for (const key of ["at", "time", "timeStamp", "timestamp", "ts"]) {
    if (typeof prev[key] === "number" && Number.isFinite(prev[key])) return prev[key];
  }
  if (prev.key === "g") return now;
  return null;
}

export function shortcut(prev, event) {
  if (!event || typeof event !== "object") return null;
  const key = event.key;
  if (typeof key !== "string" || key.length === 0) return null;
  if (event.ctrlKey || event.metaKey || event.altKey) return null;
  if (event.shiftKey && key !== "?") return null;
  if (event.dialogOpen === true) return null;
  if (shortcutTyping(event.target)) return null;

  const now = shortcutTime(event);
  const gAt = shortcutPendingG(prev, now);
  const gFresh = gAt != null && now >= gAt && now - gAt <= SHORTCUT_G_DELAY;

  if (key === "g") return "pending";
  if (key === "/") return "search";
  if (key === "r") return "refresh";
  if (key === "?") return "help";
  if (gFresh && Object.prototype.hasOwnProperty.call(SHORTCUT_VIEWS, key)) {
    return "view:" + SHORTCUT_VIEWS[key];
  }
  return null;
}
