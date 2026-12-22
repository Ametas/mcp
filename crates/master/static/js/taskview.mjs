/* Pure task-panel logic: steps path and visible tabs. No DOM access. */

const STEPS = [
  ["queue", "Очередь"],
  ["agent", "Агент"],
  ["prereview", "Пред-ревью"],
  ["review", "Ревью"],
  ["merged", "Смержено"],
];

const RESOLUTION_LABEL = {
  integrated: "Использовано",
  superseded: "Заменено",
  rejected: "Отклонено",
};
const RESOLUTION_STATE = {
  integrated: "resolved",
  superseded: "superseded",
  rejected: "rejected",
};

export function taskSteps(t) {
  const task = t || {};
  const reviews = Array.isArray(task.reviews) ? task.reviews : [];
  const hadPre = reviews.some(r => r && r.kind === "review");
  const status = task.status || "queued";

  let states = ["todo", "todo", "todo", "todo", "todo"];

  if (status === "queued") {
    states = ["current", "todo", "todo", "todo", "todo"];
  } else if (status === "running") {
    states = ["done", "current", "todo", "todo", "todo"];
  } else if (status === "pre_review") {
    states = ["done", "done", "current", "todo", "todo"];
  } else if (status === "review") {
    states = ["done", "done", hadPre ? "done" : "skipped", "current", "todo"];
  } else if (status === "merged") {
    states = ["done", "done", hadPre ? "done" : "skipped", "done", "done"];
  } else if (status === "needs_input") {
    states = ["done", "question", "todo", "todo", "todo"];
  } else if (status === "failed") {
    states = ["done", "failed", "todo", "todo", "todo"];
  } else if (status === "resolved") {
    const res = task.resolution;
    const last = RESOLUTION_STATE[res] || "resolved";
    states = ["done", "done", hadPre ? "done" : "skipped", "done", last];
  } else if (status === "cancelled") {
    if (task.pr_number != null) {
      states = ["done", "done", hadPre ? "done" : "skipped", "stopped", "todo"];
    } else if (task.started_at != null) {
      states = ["done", "stopped", "todo", "todo", "todo"];
    } else {
      states = ["stopped", "todo", "todo", "todo", "todo"];
    }
  }

  return STEPS.map(([id, baseLabel], i) => {
    const state = states[i];
    let label = baseLabel;
    if (state === "skipped" && id === "prereview") label = "Пред-ревью: пропущено";
    if (id === "agent" && state === "question") label = "Вопрос";
    if (id === "agent" && state === "failed") label = "Ошибка";
    if (state === "stopped") label = "Отменено";
    if (id === "merged" && (state === "resolved" || state === "superseded" || state === "rejected")) {
      label = RESOLUTION_LABEL[task.resolution] || "Закрыта";
    }
    return { id, label, state };
  });
}

export function taskTabs(t, selected) {
  const task = t || {};
  const reviews = Array.isArray(task.reviews) ? task.reviews : [];
  const questions = Array.isArray(task.questions) ? task.questions : [];
  const feedback = Array.isArray(task.feedback) ? task.feedback : [];
  const events = Array.isArray(task.events) ? task.events : [];

  const tabs = [{ id: "overview", label: "Обзор", count: 0 }];
  if (task.report) tabs.push({ id: "report", label: "Отчёт", count: 0 });
  if (reviews.length || questions.length || feedback.length) {
    const count = reviews.filter(r => r && r.kind === "review").length;
    tabs.push({ id: "review", label: "Ревью", count });
  }
  tabs.push({ id: "spec", label: "Постановка", count: 0 });
  if (events.length) tabs.push({ id: "events", label: "События", count: 0 });

  const active = tabs.some(tab => tab.id === selected) ? selected : "overview";
  return { tabs, selected: active };
}
