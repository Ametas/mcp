import test from "node:test";
import assert from "node:assert/strict";
import { filterTasks, normalizeFilter, filterChips, visibleChips, ACTIVE_STATUSES } from "../js/tasks.mjs";

const T = (id, over = {}) => ({
  id, title: `Задача ${id}`, repo: "acme/app", worker: "worker-01", review_worker: null,
  model: "cluster/sonnet", status: "queued", ...over,
});

const tasks = [
  T(1, { status: "queued" }),
  T(2, { status: "running", title: "Fix Login" }),
  T(3, { status: "pre_review", review_worker: "reviewer-02" }),
  T(4, { status: "review", model: "Opus-4" }),
  T(5, { status: "needs_input" }),
  T(6, { status: "merged", title: "Done", worker: "worker-07" }),
  T(7, { status: "failed", repo: "other/repo" }),
  T(8, { status: "cancelled" }),
  T(12, { status: "running", title: "Twelve" }),
];

const ids = list => list.map(t => t.id);

test("active is the default filter and covers the five active statuses", () => {
  assert.deepEqual(ids(filterTasks(tasks)), [1, 2, 3, 4, 5, 12]);
  assert.deepEqual(ids(filterTasks(tasks, { filter: "active" })), [1, 2, 3, 4, 5, 12]);
  for (const s of ACTIVE_STATUSES) {
    assert.ok(filterTasks(tasks, { filter: "active" }).some(t => t.status === s), s);
  }
});

test("all returns every task", () => {
  assert.deepEqual(ids(filterTasks(tasks, { filter: "all" })), [1, 2, 3, 4, 5, 6, 7, 8, 12]);
});

test("each status filters to that status", () => {
  for (const s of ["queued", "running", "pre_review", "review", "needs_input", "merged", "failed", "cancelled"]) {
    const out = filterTasks(tasks, { filter: s });
    assert.ok(out.length > 0, s);
    assert.ok(out.every(t => t.status === s), s);
  }
});

test("unknown stored filter falls back to active", () => {
  assert.equal(normalizeFilter("nonsense"), "active");
  assert.equal(normalizeFilter(""), "active");
  assert.equal(normalizeFilter(null), "active");
  assert.equal(normalizeFilter("all"), "all");
  assert.equal(normalizeFilter("failed"), "failed");
  assert.deepEqual(ids(filterTasks(tasks, { filter: "nonsense" })), [1, 2, 3, 4, 5, 12]);
});

test("query matches number with and without #", () => {
  assert.deepEqual(ids(filterTasks(tasks, { filter: "all", query: "2" })), [2, 3, 12]);
  assert.deepEqual(ids(filterTasks(tasks, { filter: "all", query: "#2" })), [2]);
  assert.deepEqual(ids(filterTasks(tasks, { filter: "all", query: "6" })), [6]);
  assert.deepEqual(ids(filterTasks(tasks, { filter: "all", query: "#12" })), [12]);
  assert.deepEqual(ids(filterTasks(tasks, { filter: "all", query: "#999" })), []);
});

test("query matches title, repo, worker, review worker and model in any case", () => {
  assert.deepEqual(ids(filterTasks(tasks, { filter: "all", query: "login" })), [2]);
  assert.deepEqual(ids(filterTasks(tasks, { filter: "all", query: "LOGIN" })), [2]);
  assert.deepEqual(ids(filterTasks(tasks, { filter: "all", query: "OTHER/REPO" })), [7]);
  assert.deepEqual(ids(filterTasks(tasks, { filter: "all", query: "WORKER-07" })), [6]);
  assert.deepEqual(ids(filterTasks(tasks, { filter: "all", query: "Reviewer-02" })), [3]);
  assert.deepEqual(ids(filterTasks(tasks, { filter: "all", query: "opus-4" })), [4]);
  assert.deepEqual(ids(filterTasks(tasks, { filter: "all", query: "CLUSTER/SONNET" })), [1, 2, 3, 5, 6, 7, 8, 12]);
});

test("query combines with the active filter", () => {
  assert.deepEqual(ids(filterTasks(tasks, { query: "login" })), [2]);
  assert.deepEqual(ids(filterTasks(tasks, { query: "Done" })), []);
  assert.deepEqual(ids(filterTasks(tasks, { filter: "merged", query: "done" })), [6]);
});

test("empty list and empty query", () => {
  assert.deepEqual(filterTasks([], { filter: "all", query: "x" }), []);
  assert.deepEqual(filterTasks([], {}), []);
  assert.deepEqual(ids(filterTasks(tasks, { filter: "all", query: "   " })), ids(tasks));
  assert.deepEqual(filterTasks(undefined, { filter: "all" }), []);
});

test("chips have counts and hide zero-count statuses unless selected", () => {
  const counts = { queued: 1, running: 2, merged: 1, failed: 0 };
  const chips = filterChips(counts, 4);
  assert.deepEqual(chips.slice(0, 2), [
    { key: "active", label: "Активные", count: 3 },
    { key: "all", label: "Все", count: 4 },
  ]);
  assert.equal(chips.find(c => c.key === "failed").count, 0);
  const shown = visibleChips(counts, "active", 4).map(c => c.key);
  assert.deepEqual(shown, ["active", "all", "queued", "running", "merged"]);
  const selectedZero = visibleChips(counts, "failed", 4).map(c => c.key);
  assert.ok(selectedZero.includes("failed"));
  assert.ok(!selectedZero.includes("cancelled"));
});

test("zero counts and empty counts", () => {
  const chips = filterChips({}, 0);
  assert.equal(chips[0].count, 0);
  assert.equal(chips[1].count, 0);
  assert.deepEqual(visibleChips({}, "active", 0).map(c => c.key), ["active"]);
  assert.deepEqual(visibleChips(undefined, "failed", 0).map(c => c.key), ["failed"]);
});

test("all chip sums all task counts instead of the capped task list", () => {
  const counts = { queued: 30, running: 25, merged: 10, failed: 5 };
  const chips = filterChips(counts, 50);
  assert.equal(chips.find(c => c.key === "all").count, 70);
  assert.equal(chips.find(c => c.key === "active").count, 55);
});

test("statusLabel and statusClass show the resolution for resolved tasks", async () => {
  const { statusLabel, statusClass, LABEL } = await import("../js/core.mjs");
  assert.equal(LABEL.resolved, "закрыта");
  assert.equal(statusLabel({ status: "resolved", resolution: "integrated" }), "использовано");
  assert.equal(statusLabel({ status: "resolved", resolution: "superseded" }), "заменено");
  assert.equal(statusLabel({ status: "resolved", resolution: "rejected" }), "отклонено");
  assert.equal(statusClass({ status: "resolved", resolution: "integrated" }), "s-merged");
  assert.equal(statusClass({ status: "resolved", resolution: "superseded" }), "s-cancelled");
  assert.equal(statusClass({ status: "resolved", resolution: "rejected" }), "s-cancelled");
  assert.equal(statusClass({ status: "running" }), "s-running");
});

test("resolved filter chip shows when resolved tasks exist", async () => {
  const { visibleChips } = await import("../js/tasks.mjs");
  const chips = visibleChips({ resolved: 2, merged: 1 }, "active");
  assert.ok(chips.some(c => c.key === "resolved" && c.label === "закрыта" && c.count === 2));
});

test("task card shows batch_id when set, escaped", async () => {
  const { taskCardHtml } = await import("../js/tasks.mjs");
  const base = { id: 1, title: "T", repo: "acme/app", status: "queued", updated_at: "2026-12-22T12:00:00Z" };
  const withBatch = taskCardHtml({ ...base, batch_id: "grp<a>&1" }, { currency: "USD" });
  assert.ok(withBatch.includes('<span class="batch">grp&lt;a&gt;&amp;1</span>'));
  assert.ok(!withBatch.includes("grp<a>"));
  const without = taskCardHtml({ ...base, batch_id: null }, { currency: "USD" });
  assert.ok(!without.includes('class="batch"'));
  const empty = taskCardHtml({ ...base, batch_id: "" }, { currency: "USD" });
  assert.ok(!empty.includes('class="batch"'));
});

test("a resolved card shows its result instead of the old error", async () => {
  const { taskCardHtml } = await import("../js/tasks.mjs");
  const t = { id: 3, title: "t", status: "resolved", resolution: "integrated", failure_reason: "cancelled" };
  const html = taskCardHtml({ ...t, resolution_commit: "27fe1a9", resolution_note: "<b>" }, {});
  assert.ok(html.includes("коммит 27fe1a9 — &lt;b&gt;"));
  assert.ok(!html.includes("cancelled"));
  assert.ok(!taskCardHtml(t, {}).includes("tc-note"));
});
