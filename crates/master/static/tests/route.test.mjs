import test from "node:test";
import assert from "node:assert/strict";
import { VIEWS, parseHash, formatHash } from "../js/route.mjs";

test("VIEWS lists the seven views in order", () => {
  assert.deepEqual(VIEWS, [
    { id: "overview", title: "Обзор" },
    { id: "tasks", title: "Задачи" },
    { id: "usage", title: "Расход" },
    { id: "workers", title: "Воркеры" },
    { id: "sandboxes", title: "Песочницы" },
    { id: "keys", title: "Модели и ключи" },
    { id: "settings", title: "Настройки" },
  ]);
});

test("parseHash parses every view", () => {
  for (const { id } of VIEWS) {
    assert.deepEqual(parseHash("#/" + id), { view: id, task: null });
  }
});

test("parseHash parses a task over any view", () => {
  assert.deepEqual(parseHash("#/tasks?task=34"), { view: "tasks", task: 34 });
  for (const { id } of VIEWS) {
    assert.deepEqual(parseHash("#/" + id + "?task=34"), { view: id, task: 34 });
  }
});

test("parseHash maps the old task link to tasks", () => {
  assert.deepEqual(parseHash("#task-34"), { view: "tasks", task: 34 });
  assert.deepEqual(parseHash("#task-0"), { view: "tasks", task: null });
});

test("parseHash falls back to overview on empty or unknown hashes", () => {
  assert.deepEqual(parseHash(""), { view: "overview", task: null });
  assert.deepEqual(parseHash(null), { view: "overview", task: null });
  assert.deepEqual(parseHash("#"), { view: "overview", task: null });
  assert.deepEqual(parseHash("#/unknown"), { view: "overview", task: null });
  assert.deepEqual(parseHash("#/tasks/extra"), { view: "overview", task: null });
});

test("parseHash rejects invalid task ids", () => {
  assert.deepEqual(parseHash("#/tasks?task=0"), { view: "tasks", task: null });
  assert.deepEqual(parseHash("#/tasks?task=abc"), { view: "tasks", task: null });
  assert.deepEqual(parseHash("#/tasks?task=1e3"), { view: "tasks", task: null });
  assert.deepEqual(parseHash("#/tasks?task=-5"), { view: "tasks", task: null });
  assert.deepEqual(parseHash("#/tasks?task="), { view: "tasks", task: null });
});

test("formatHash formats views and tasks", () => {
  assert.equal(formatHash({ view: "tasks" }), "#/tasks");
  assert.equal(formatHash({ view: "tasks", task: null }), "#/tasks");
  assert.equal(formatHash({ view: "tasks", task: 34 }), "#/tasks?task=34");
  assert.equal(formatHash({ view: "unknown" }), "#/overview");
});

test("parseHash(formatHash(x)) round-trips every view with and without a task", () => {
  for (const { id } of VIEWS) {
    assert.deepEqual(parseHash(formatHash({ view: id, task: null })), { view: id, task: null });
    assert.deepEqual(parseHash(formatHash({ view: id, task: 34 })), { view: id, task: 34 });
  }
});
