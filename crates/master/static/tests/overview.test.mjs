import test from "node:test";
import assert from "node:assert/strict";
import { attentionItems } from "../js/overview.mjs";

const NOW = "2026-12-21T12:00:00Z";
const recent = "2026-12-21T11:00:00Z";
const task = (over = {}) => ({
  id: 1, title: "Задача", status: "queued", updated_at: recent, failure_reason: null, activity: null, ...over,
});

test("attentionItems returns nothing for an empty overview", () => {
  assert.deepEqual(attentionItems({}), []);
  assert.deepEqual(attentionItems({ tasks: [], workers: [], sandboxes: [], models: {}, github: { connected: true } }), []);
});

test("attentionItems reports needs_input with task title and link", () => {
  const items = attentionItems({ now: NOW, tasks: [task({ id: 7, status: "needs_input", title: "Вопрос" })] });
  assert.equal(items.length, 1);
  assert.equal(items[0].kind, "needs_input");
  assert.equal(items[0].text, "Агент задал вопрос");
  assert.equal(items[0].detail, "Вопрос");
  assert.equal(items[0].at, recent);
  assert.equal(items[0].href, "#/tasks?task=7");
});

test("attentionItems reports failed tasks from the last 24 hours with reason", () => {
  const items = attentionItems({
    now: NOW,
    tasks: [task({ id: 8, status: "failed", title: "Упала", failure_reason: "тест не прошёл" })],
  });
  assert.equal(items.length, 1);
  assert.equal(items[0].kind, "failed");
  assert.equal(items[0].text, "Упала");
  assert.equal(items[0].detail, "тест не прошёл");
  assert.equal(items[0].href, "#/tasks?task=8");
});

test("attentionItems skips failed tasks older than 24 hours", () => {
  const old = "2026-12-20T11:59:59Z";
  const items = attentionItems({
    now: NOW,
    tasks: [task({ id: 9, status: "failed", updated_at: old, failure_reason: "старое" })],
  });
  assert.deepEqual(items, []);
});

test("attentionItems reports review and stalled activity", () => {
  const items = attentionItems({
    now: NOW,
    tasks: [
      task({ id: 10, status: "review", title: "Ревью" }),
      task({ id: 11, status: "running", title: "Молчит", activity: { stalled: "10 мин" } }),
    ],
  });
  assert.deepEqual(items.map(i => i.kind), ["review", "stalled"]);
  assert.equal(items[0].text, "Готово к ревью");
  assert.equal(items[0].detail, "Ревью");
  assert.equal(items[1].text, "Агент молчит");
  assert.equal(items[1].detail, "Молчит");
  assert.equal(items[1].href, "#/tasks?task=11");
});

test("attentionItems reports offline workers and online workers with a conflict", () => {
  const items = attentionItems({
    now: NOW,
    workers: [
      { name: "worker-01", online: false, conflict: false, last_seen_sec: 600 },
      { name: "worker-02", online: true, conflict: true, last_seen_sec: 1 },
    ],
  });
  assert.deepEqual(items.map(i => i.kind), ["worker_offline", "worker_conflict"]);
  assert.equal(items[0].href, "#/workers");
  assert.match(items[0].text, /worker-01/);
  assert.equal(items[1].href, "#/workers");
  assert.match(items[1].text, /worker-02/);
});

test("attentionItems ignores disabled sandboxes and reports each sandbox/model without a key once", () => {
  const d = {
    now: NOW,
    sandboxes: [
      { name: "disabled", enabled: false, models: ["no-key"] },
      { name: "rust", enabled: true, models: ["no-key", "no-key", "ok"] },
      { name: "go", enabled: true, models: ["no-key"] },
    ],
    models: { "no-key": { keys: 0 }, ok: { keys: 2 } },
  };
  const items = attentionItems(d);
  assert.deepEqual(items.map(i => i.kind), ["model_no_key", "model_no_key"]);
  assert.deepEqual(items.map(i => i.detail), ["Песочница rust", "Песочница go"]);
  assert.ok(items.every(i => i.href === "#/sandboxes"));
});

test("attentionItems reports disconnected GitHub", () => {
  const items = attentionItems({ now: NOW, github: { connected: false } });
  assert.equal(items.length, 1);
  assert.equal(items[0].kind, "github");
  assert.equal(items[0].text, "GitHub не подключён");
  assert.equal(items[0].href, "#/settings");
});

test("attentionItems keeps the order of section 9.1 across rules", () => {
  const items = attentionItems({
    now: NOW,
    tasks: [
      task({ id: 4, status: "review", title: "review" }),
      task({ id: 1, status: "needs_input", title: "question" }),
      task({ id: 2, status: "failed", title: "failed", failure_reason: "reason" }),
      task({ id: 3, status: "running", title: "stalled", activity: { stalled: "yes" } }),
    ],
    workers: [
      { name: "w-off", online: false, conflict: false },
      { name: "w-conf", online: true, conflict: true },
    ],
    sandboxes: [{ name: "sb", enabled: true, models: ["m"] }],
    models: { m: { keys: 0 } },
    github: { connected: false },
  });
  assert.deepEqual(items.map(i => i.kind), [
    "needs_input", "failed", "review", "stalled",
    "worker_offline", "worker_conflict", "model_no_key", "github",
  ]);
  assert.deepEqual(items.slice(0, 4).map(i => i.href), [
    "#/tasks?task=1", "#/tasks?task=2", "#/tasks?task=4", "#/tasks?task=3",
  ]);
});
