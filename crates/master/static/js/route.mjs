export function parseTaskHash(hash) {
  const m = String(hash || "").match(/^#task-(\d+)$/);
  return m ? Number(m[1]) : null;
}

export function taskHash(id) {
  return "#task-" + id;
}
