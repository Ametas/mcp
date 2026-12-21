import test from "node:test";
import assert from "node:assert/strict";
import { VIEWS, parseHash, formatHash, shortcut, SHORTCUT_G_DELAY } from "../js/route.mjs";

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

test("shortcut starts a g prefix and resolves every g combination within 1.5s", () => {
  assert.equal(shortcut(null, { key: "g", timeStamp: 1000 }), "pending");
  for (const [letter, view] of [
    ["o", "overview"],
    ["t", "tasks"],
    ["u", "usage"],
    ["w", "workers"],
    ["s", "sandboxes"],
    ["k", "keys"],
  ]) {
    assert.equal(shortcut(1000, { key: letter, timeStamp: 1000 }), "view:" + view, `g ${letter} at 0ms`);
    assert.equal(shortcut(1000, { key: letter, timeStamp: 2500 }), "view:" + view, `g ${letter} at 1500ms`);
  }
});

test("shortcut ignores unknown combinations and expired or missing g", () => {
  assert.equal(shortcut(null, { key: "o", timeStamp: 1000 }), null);
  assert.equal(shortcut(1000, { key: "x", timeStamp: 1100 }), null);
  assert.equal(shortcut(1000, { key: "o", timeStamp: 1000 + SHORTCUT_G_DELAY + 1 }), null);
  assert.equal(shortcut({ key: "g", at: 1000 }, { key: "o", timeStamp: 2501 }), null);
  assert.equal(shortcut({ g: true, at: 1000 }, { key: "o", timeStamp: 2500 }), "view:overview");
  assert.equal(shortcut(2000, { key: "o", timeStamp: 1000 }), null);
});

test("shortcut handles /, r and ?", () => {
  assert.equal(shortcut(null, { key: "/" }), "search");
  assert.equal(shortcut(null, { key: "r" }), "refresh");
  assert.equal(shortcut(null, { key: "?", shiftKey: true }), "help");
  assert.equal(shortcut(1000, { key: "/", timeStamp: 1100 }), "search");
  assert.equal(shortcut(1000, { key: "r", timeStamp: 1100 }), "refresh");
  assert.equal(shortcut(1000, { key: "?", timeStamp: 1100, shiftKey: true }), "help");
});

test("shortcut does nothing while typing in a field", () => {
  for (const target of [
    { tagName: "INPUT" },
    { tagName: "input" },
    { tagName: "TEXTAREA" },
    { tagName: "SELECT" },
    { tagName: "DIV", isContentEditable: true },
  ]) {
    for (const key of ["g", "o", "/", "r", "?"]) {
      assert.equal(shortcut(1000, { key, timeStamp: 1100, target }), null, `${target.tagName} ${key}`);
    }
  }
  assert.equal(shortcut(1000, { key: "o", timeStamp: 1100, target: { tagName: "BUTTON" } }), "view:overview");
});

test("shortcut ignores modifier keys and open dialogs", () => {
  for (const mod of ["ctrlKey", "metaKey", "altKey"]) {
    assert.equal(shortcut(null, { key: "r", [mod]: true }), null, mod);
    assert.equal(shortcut(1000, { key: "o", timeStamp: 1100, [mod]: true }), null, "g o " + mod);
  }
  assert.equal(shortcut(1000, { key: "O", timeStamp: 1100, shiftKey: true }), null);
  assert.equal(shortcut(null, { key: "?", shiftKey: true, ctrlKey: true }), null);
  assert.equal(shortcut(null, { key: "r", dialogOpen: true }), null);
  assert.equal(shortcut(1000, { key: "o", timeStamp: 1100, dialogOpen: true }), null);
});
