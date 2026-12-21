import test from "node:test";
import assert from "node:assert/strict";
import { matchPlan } from "../js/morph.mjs";

const n = (key, tag) => ({ key, tag });

test("matchPlan keeps same order", () => {
  const oldNodes = [n("a", "li"), n("b", "li")];
  const newNodes = [n("a", "li"), n("b", "li")];
  assert.deepEqual(matchPlan(oldNodes, newNodes), { pairs: [0, 1], removed: [] });
});

test("matchPlan matches reversed keyed order", () => {
  const oldNodes = [n("a", "li"), n("b", "li"), n("c", "li")];
  const newNodes = [n("c", "li"), n("b", "li"), n("a", "li")];
  assert.deepEqual(matchPlan(oldNodes, newNodes), { pairs: [2, 1, 0], removed: [] });
});

test("matchPlan inserts at the start, middle and end", () => {
  assert.deepEqual(
    matchPlan([n("b", "li"), n("c", "li")], [n("a", "li"), n("b", "li"), n("c", "li")]),
    { pairs: [-1, 0, 1], removed: [] },
  );
  assert.deepEqual(
    matchPlan([n("a", "li"), n("c", "li")], [n("a", "li"), n("b", "li"), n("c", "li")]),
    { pairs: [0, -1, 1], removed: [] },
  );
  assert.deepEqual(
    matchPlan([n("a", "li"), n("b", "li")], [n("a", "li"), n("b", "li"), n("c", "li")]),
    { pairs: [0, 1, -1], removed: [] },
  );
});

test("matchPlan reports removed indexes in ascending order", () => {
  const oldNodes = [n("a", "li"), n("b", "li"), n("c", "li")];
  const newNodes = [n("c", "li"), n("a", "li")];
  assert.deepEqual(matchPlan(oldNodes, newNodes), { pairs: [2, 0], removed: [1] });
});

test("matchPlan does not match a tag change under the same key", () => {
  const oldNodes = [n("a", "div")];
  const newNodes = [n("a", "span")];
  assert.deepEqual(matchPlan(oldNodes, newNodes), { pairs: [-1], removed: [0] });
});

test("matchPlan duplicate new keys: first wins, later count as unkeyed", () => {
  const oldNodes = [n("a", "li"), n(null, "li")];
  const newNodes = [n("a", "li"), n("a", "li")];
  assert.deepEqual(matchPlan(oldNodes, newNodes), { pairs: [0, 1], removed: [] });
});

test("matchPlan duplicate old keys: first wins, later count as unkeyed", () => {
  const oldNodes = [n("a", "li"), n("a", "li")];
  const newNodes = [n("a", "li"), n(null, "li")];
  assert.deepEqual(matchPlan(oldNodes, newNodes), { pairs: [0, 1], removed: [] });
});

test("matchPlan mixes keyed and unkeyed nodes", () => {
  const oldNodes = [n(null, "li"), n("a", "li"), n(null, "p")];
  const newNodes = [n("b", "li"), n(null, "li"), n(null, "p"), n("a", "li")];
  assert.deepEqual(matchPlan(oldNodes, newNodes), { pairs: [-1, 0, 2, 1], removed: [] });
});

test("matchPlan matches unkeyed nodes by tag in order", () => {
  const oldNodes = [n(null, "p"), n(null, "li"), n(null, "p")];
  const newNodes = [n(null, "p"), n(null, "p")];
  assert.deepEqual(matchPlan(oldNodes, newNodes), { pairs: [0, 2], removed: [1] });
});

test("matchPlan handles both lists empty", () => {
  assert.deepEqual(matchPlan([], []), { pairs: [], removed: [] });
});

test("matchPlan handles 5000 reversed keyed nodes in linear time", () => {
  const oldNodes = Array.from({ length: 5000 }, (_, i) => n(`k${i}`, "li"));
  const newNodes = oldNodes.slice().reverse();
  const started = performance.now();
  const plan = matchPlan(oldNodes, newNodes);
  const elapsed = performance.now() - started;
  assert.equal(plan.pairs.length, 5000);
  for (let i = 0; i < 5000; i++) assert.equal(plan.pairs[i], 4999 - i);
  assert.deepEqual(plan.removed, []);
  assert.ok(elapsed < 200, `matchPlan took ${elapsed}ms`);
});
