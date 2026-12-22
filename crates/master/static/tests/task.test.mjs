import test from "node:test";
import assert from "node:assert/strict";
import { taskSteps, taskTabs } from "../js/taskview.mjs";
import { menuHtml, resolvePayload } from "../js/task.mjs";

const ids = steps => steps.map(s => s.id);
const states = steps => Object.fromEntries(steps.map(s => [s.id, s.state]));
const labels = steps => Object.fromEntries(steps.map(s => [s.id, s.label]));

test("taskSteps returns the five steps in order", () => {
  assert.deepEqual(ids(taskSteps({ status: "queued" })), [
    "queue", "agent", "prereview", "review", "merged",
  ]);
});

test("taskSteps: queued", () => {
  const s = taskSteps({ status: "queued" });
  assert.deepEqual(states(s), {
    queue: "current", agent: "todo", prereview: "todo", review: "todo", merged: "todo",
  });
});

test("taskSteps: running", () => {
  const s = taskSteps({ status: "running" });
  assert.deepEqual(states(s), {
    queue: "done", agent: "current", prereview: "todo", review: "todo", merged: "todo",
  });
});

test("taskSteps: pre_review", () => {
  const s = taskSteps({ status: "pre_review" });
  assert.deepEqual(states(s), {
    queue: "done", agent: "done", prereview: "current", review: "todo", merged: "todo",
  });
});

test("taskSteps: review without pre-review skips the prereview step", () => {
  const s = taskSteps({ status: "review", reviews: [] });
  assert.deepEqual(states(s), {
    queue: "done", agent: "done", prereview: "skipped", review: "current", merged: "todo",
  });
  assert.equal(labels(s).prereview, "Пред-ревью: пропущено");
});

test("taskSteps: review with pre-review keeps it done", () => {
  const s = taskSteps({ status: "review", reviews: [{ kind: "review" }] });
  assert.deepEqual(states(s), {
    queue: "done", agent: "done", prereview: "done", review: "current", merged: "todo",
  });
  assert.equal(labels(s).prereview, "Пред-ревью");
});

test("taskSteps: answer reviews do not count as pre-review", () => {
  const s = taskSteps({ status: "review", reviews: [{ kind: "answer" }] });
  assert.equal(states(s).prereview, "skipped");
});

test("taskSteps: merged without pre-review has all steps done or skipped", () => {
  const s = taskSteps({ status: "merged", reviews: [{ kind: "answer" }] });
  assert.deepEqual(states(s), {
    queue: "done", agent: "done", prereview: "skipped", review: "done", merged: "done",
  });
  assert.equal(labels(s).prereview, "Пред-ревью: пропущено");
  for (const step of s) assert.ok(step.state === "done" || step.state === "skipped");
});

test("taskSteps: merged with pre-review has all steps done", () => {
  const s = taskSteps({ status: "merged", reviews: [{ kind: "review" }] });
  assert.deepEqual(states(s), {
    queue: "done", agent: "done", prereview: "done", review: "done", merged: "done",
  });
});

test("taskSteps: needs_input marks the agent step as a question", () => {
  const s = taskSteps({ status: "needs_input" });
  assert.equal(states(s).agent, "question");
  assert.equal(labels(s).agent, "Вопрос");
  assert.equal(states(s).queue, "done");
  assert.equal(states(s).review, "todo");
});

test("taskSteps: failed marks the agent step as failed", () => {
  const s = taskSteps({ status: "failed" });
  assert.equal(states(s).agent, "failed");
  assert.equal(labels(s).agent, "Ошибка");
  assert.equal(states(s).queue, "done");
  assert.equal(states(s).review, "todo");
});

test("taskSteps: cancelled queued task stops at queue", () => {
  const s = taskSteps({ status: "cancelled" });
  assert.deepEqual(states(s), {
    queue: "stopped", agent: "todo", prereview: "todo", review: "todo", merged: "todo",
  });
  assert.equal(labels(s).queue, "Отменено");
});

test("taskSteps: cancelled started task stops at agent", () => {
  const s = taskSteps({ status: "cancelled", started_at: "2026-12-21T10:00:00Z" });
  assert.deepEqual(states(s), {
    queue: "done", agent: "stopped", prereview: "todo", review: "todo", merged: "todo",
  });
  assert.equal(labels(s).agent, "Отменено");
});

test("taskSteps: cancelled task with a PR stops at review", () => {
  const s = taskSteps({ status: "cancelled", started_at: "2026-12-21T10:00:00Z", pr_number: 12 });
  assert.deepEqual(states(s), {
    queue: "done", agent: "done", prereview: "skipped", review: "stopped", merged: "todo",
  });
  assert.equal(labels(s).prereview, "Пред-ревью: пропущено");
  assert.equal(labels(s).review, "Отменено");
});

test("taskSteps: cancelled task with a PR and pre-review keeps it done", () => {
  const s = taskSteps({
    status: "cancelled",
    started_at: "2026-12-21T10:00:00Z",
    pr_number: 12,
    reviews: [{ kind: "review" }],
  });
  assert.deepEqual(states(s), {
    queue: "done", agent: "done", prereview: "done", review: "stopped", merged: "todo",
  });
  assert.equal(labels(s).prereview, "Пред-ревью");
  assert.equal(labels(s).review, "Отменено");
});

test("taskTabs: queued task without a report", () => {
  const { tabs, selected } = taskTabs({ status: "queued" }, "overview");
  assert.deepEqual(tabs.map(t => t.id), ["overview", "spec"]);
  assert.equal(selected, "overview");
});

test("taskTabs: finished task has all non-empty tabs with counts", () => {
  const t = {
    status: "merged",
    report: { agent_summary: "ok" },
    reviews: [{ kind: "review" }, { kind: "answer" }, { kind: "review" }],
    questions: [{ question: "q" }],
    feedback: [{ feedback: "f" }],
    events: [{ kind: "created", message: "m" }],
  };
  const { tabs, selected } = taskTabs(t, "review");
  assert.deepEqual(tabs.map(x => [x.id, x.label, x.count]), [
    ["overview", "Обзор", 0],
    ["report", "Отчёт", 0],
    ["review", "Ревью", 2],
    ["spec", "Постановка", 0],
    ["events", "События", 0],
  ]);
  assert.equal(selected, "review");
});

test("taskTabs: review tab appears for questions or feedback alone, count 0", () => {
  const q = taskTabs({ questions: [{ question: "?" }] });
  assert.equal(q.tabs.find(x => x.id === "review").count, 0);
  const f = taskTabs({ feedback: [{ feedback: "f" }] });
  assert.equal(f.tabs.find(x => x.id === "review").count, 0);
});

test("taskTabs: empty review tab is absent", () => {
  const { tabs } = taskTabs({ reviews: [], questions: [], feedback: [] });
  assert.equal(tabs.some(x => x.id === "review"), false);
  assert.equal(tabs.some(x => x.id === "events"), false);
  assert.equal(tabs.some(x => x.id === "report"), false);
});

test("taskTabs: selected falls back to overview when its tab disappears", () => {
  assert.equal(taskTabs({}, "report").selected, "overview");
  assert.equal(taskTabs({ report: {} }, "report").selected, "report");
  assert.equal(taskTabs({ report: {} }, "events").selected, "overview");
  assert.equal(taskTabs({ report: {} }, "spec").selected, "spec");
  assert.equal(taskTabs({}, null).selected, "overview");
});

test("taskSteps: resolved ends with the resolution step and label", () => {
  for (const [res, label, state] of [
    ["integrated", "Использовано", "resolved"],
    ["superseded", "Заменено", "superseded"],
    ["rejected", "Отклонено", "rejected"],
  ]) {
    const s = taskSteps({ status: "resolved", resolution: res, reviews: [] });
    const last = s[s.length - 1];
    assert.equal(last.id, "merged");
    assert.equal(last.label, label);
    assert.equal(last.state, state);
    assert.equal(states(s).review, "done");
  }
});

test("task parameters show the task group escaped when set", async () => {
  const { taskDetailRows } = await import("../js/task.mjs");
  const base = { id: 1, title: "T", repo: "acme/app", branch: "b", base_branch: "main" };
  const rows = taskDetailRows({ ...base, batch_id: 'g<"x">&1' }, "m");
  assert.deepEqual(rows.find(r => r[0] === "Группа"), ["Группа", "g&lt;&quot;x&quot;&gt;&amp;1"]);
  assert.equal(taskDetailRows({ ...base, batch_id: null }, "m").some(r => r[0] === "Группа"), false);
  assert.equal(taskDetailRows({ ...base, batch_id: "" }, "m").some(r => r[0] === "Группа"), false);
});


test("resolvePayload: commit is only kept for integrated and empty values become null", () => {
  assert.deepEqual(
    resolvePayload({ resolution: "integrated", commit: " 27fe1a9 ", note: "  взял кусок " }),
    { resolution: "integrated", commit: "27fe1a9", note: "взял кусок" },
  );
  assert.deepEqual(
    resolvePayload({ resolution: "integrated", commit: "", note: "" }),
    { resolution: "integrated", commit: null, note: null },
  );
  assert.deepEqual(
    resolvePayload({ resolution: "integrated", commit: "   ", note: "  " }),
    { resolution: "integrated", commit: null, note: null },
  );
  assert.deepEqual(
    resolvePayload({ resolution: "superseded", commit: "27fe1a9", note: "заменил" }),
    { resolution: "superseded", commit: null, note: "заменил" },
  );
  assert.deepEqual(
    resolvePayload({ resolution: "rejected", commit: "27fe1a9", note: "" }),
    { resolution: "rejected", commit: null, note: null },
  );
  assert.deepEqual(
    resolvePayload({ resolution: "rejected" }),
    { resolution: "rejected", commit: null, note: null },
  );
});

test("menuHtml shows resolve for review, failed, needs_input and cancelled only", () => {
  const resolvable = new Set(["review", "failed", "needs_input", "cancelled"]);
  for (const status of ["queued", "running", "pre_review", "review", "merged", "failed", "needs_input", "cancelled", "resolved"]) {
    const html = menuHtml({ status, branch: "b" });
    assert.equal(
      html.includes('data-menu-action="resolve"'),
      resolvable.has(status),
      `resolve menu item for ${status}`,
    );
    if (resolvable.has(status)) {
      assert.ok(html.includes("Закрыть с итогом…"), `label for ${status}`);
      if (status !== "cancelled") {
        assert.ok(html.indexOf('data-menu-action="resolve"') < html.indexOf('data-menu-action="cancel"'));
      }
    }
  }
});
