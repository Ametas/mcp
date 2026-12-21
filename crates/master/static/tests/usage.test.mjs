import test from "node:test";
import assert from "node:assert/strict";
import { niceTicks, modelRows, chartModel, labelEvery, tooltipText } from "../js/usage.mjs";

test("niceTicks: zero gives three round ticks", () => {
  assert.deepEqual(niceTicks(0), [0, 1, 2]);
  assert.deepEqual(niceTicks(-5), [0, 1, 2]);
  assert.deepEqual(niceTicks(NaN), [0, 1, 2]);
});

test("niceTicks: small money values", () => {
  assert.deepEqual(niceTicks(0.003), [0, 0.002, 0.004]);
});

test("niceTicks: seven gives 0, 5, 10", () => {
  assert.deepEqual(niceTicks(7), [0, 5, 10]);
});

test("niceTicks: large token counts", () => {
  assert.deepEqual(niceTicks(1234567), [0, 1000000, 2000000]);
});

test("niceTicks: always three increasing ticks with the max covered", () => {
  for (const max of [1, 2, 3, 4, 5, 9, 10, 11, 99, 100, 150, 168, 250, 999, 1e5, 5.5]) {
    const t = niceTicks(max);
    assert.equal(t.length, 3, `max ${max}`);
    assert.equal(t[0], 0, `max ${max}`);
    assert.ok(t[1] > 0, `max ${max}`);
    assert.ok(t[2] > t[1], `max ${max}`);
    assert.ok(t[2] >= max, `max ${max}: top ${t[2]} covers ${max}`);
  }
});

const group = (over = {}) => ({
  key_name: "key-1",
  model: "cluster/model-a",
  runs: 1,
  input_tokens: 100,
  cache_read_tokens: 200,
  cache_write_tokens: 50,
  output_tokens: 10,
  reasoning_tokens: 5,
  cost_usd: 1,
  ...over,
});

test("modelRows: strips the cluster/ prefix and tags the role", () => {
  const rows = modelRows([
    group({ model: "cluster/model-a", cost_usd: 2 }),
    group({ model: "model-b", cost_usd: 3 }),
  ], 5);
  const agent = rows.find(r => r.model === "model-a");
  const reviewer = rows.find(r => r.model === "model-b");
  assert.ok(agent, "prefix is stripped");
  assert.equal(agent.role, "агент");
  assert.equal(reviewer.role, "ревьюер");
  assert.equal(reviewer.model, "model-b");
});

test("modelRows: sorts by cost, then by tokens", () => {
  const rows = modelRows([
    group({ model: "cheap", cost_usd: 1 }),
    group({ model: "tie-small", cost_usd: 2, input_tokens: 10, cache_read_tokens: 0, cache_write_tokens: 0, output_tokens: 0, reasoning_tokens: 0 }),
    group({ model: "tie-big", cost_usd: 2, input_tokens: 1000, cache_read_tokens: 0, cache_write_tokens: 0, output_tokens: 0, reasoning_tokens: 0 }),
  ], 5);
  assert.deepEqual(rows.map(r => r.model), ["tie-big", "tie-small", "cheap"]);
});

test("modelRows: share is relative to the period total", () => {
  const rows = modelRows([
    group({ model: "a", cost_usd: 3 }),
    group({ model: "b", cost_usd: 1 }),
  ], 4);
  assert.equal(rows[0].model, "a");
  assert.equal(rows[0].share, 0.75);
  assert.equal(rows[1].share, 0.25);
});

test("modelRows: zero total gives zero shares, not NaN", () => {
  const rows = modelRows([group({ cost_usd: 0 })], 0);
  assert.equal(rows.length, 1);
  assert.equal(rows[0].share, 0);
  assert.ok(Number.isFinite(rows[0].share));
  assert.equal(modelRows([], 0).length, 0);
  assert.equal(modelRows(null, 0).length, 0);
});

test("modelRows: missing model and key are named", () => {
  const rows = modelRows([group({ model: null, key_name: null, cost_usd: 1 })], 1);
  assert.equal(rows[0].model, "модель не указана");
  assert.equal(rows[0].keyName, "без ключа");
  assert.equal(rows[0].role, "ревьюер");
});

test("modelRows: sums all token columns and keeps cache hit percent", () => {
  const rows = modelRows([group({ cost_usd: 1 })], 1);
  assert.equal(rows[0].tokens, 365);
  assert.equal(rows[0].cache_hit_percent, 200 * 100 / 350);
});

test("chartModel: all-zero days report hasData false", () => {
  const days = Array.from({ length: 14 }, (_, i) => ({ day: `2026-12-${String(8 + i).padStart(2, "0")}`, cost_usd: 0, tokens: 0, runs: 0 }));
  const cm = chartModel(days, "money");
  assert.equal(cm.hasData, false);
  assert.equal(cm.bars.length, 14);
  assert.ok(cm.bars.every(b => b.h === 0));
  assert.equal(cm.bars[13].today, true);
  assert.equal(cm.bars[0].today, false);
});

test("chartModel: bar heights follow the metric and the tick top", () => {
  const days = [
    { day: "2026-12-20", cost_usd: 5, tokens: 1000, runs: 2 },
    { day: "2026-12-21", cost_usd: 10, tokens: 500, runs: 1 },
  ];
  const money = chartModel(days, "money");
  assert.equal(money.hasData, true);
  assert.deepEqual(money.ticks, [0, 5, 10]);
  assert.ok(Math.abs(money.bars[1].h - money.plot.h) < 1e-9);
  assert.ok(Math.abs(money.bars[0].h - money.plot.h / 2) < 1e-9);
  const tokens = chartModel(days, "tokens");
  assert.ok(tokens.bars[0].h > tokens.bars[1].h);
});

test("chartModel: label is day.month and weekday is Russian", () => {
  const cm = chartModel([{ day: "2026-12-21", cost_usd: 1, tokens: 1, runs: 1 }], "money");
  assert.equal(cm.bars[0].label, "21.12");
  assert.equal(cm.bars[0].weekday, "пн");
});

test("chartModel: one bar per day, 14 for a full period", () => {
  const days = Array.from({ length: 14 }, (_, i) => ({ day: `2026-12-${String(8 + i).padStart(2, "0")}`, cost_usd: i, tokens: i, runs: i }));
  const cm = chartModel(days, "money");
  assert.equal(cm.bars.length, 14);
  assert.equal(cm.bars[13].day, "2026-12-21");
});

test("labelEvery thins labels on narrow screens", () => {
  assert.equal(labelEvery(1000), 1);
  assert.equal(labelEvery(560), 1);
  assert.equal(labelEvery(480), 2);
  assert.equal(labelEvery(400), 2);
  assert.equal(labelEvery(360), 4);
});

test("tooltipText names date, cost, tokens and runs", () => {
  const cm = chartModel([{ day: "2026-12-21", cost_usd: 1.5, tokens: 1500, runs: 3 }], "money");
  const text = tooltipText(cm.bars[0], "$");
  assert.match(text, /2026-12-21/);
  assert.match(text, /\$1\.50/);
  assert.match(text, /1\.5k ток\./);
  assert.match(text, /прогонов 3/);
});
